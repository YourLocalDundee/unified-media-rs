//! Web Push: send a notification to a browser subscription.
//!
//! Two standards, both done here on `ring` rather than a push crate, because `ring` is already in
//! the build for TLS and these are a page of code each:
//!
//! * **RFC 8291 / RFC 8188 (`aes128gcm`)** — the payload is encrypted to the subscription's P-256
//!   key: an ephemeral ECDH, two HKDF steps (the first keyed by the subscription's auth secret),
//!   AES-128-GCM, and a header carrying the salt and the ephemeral public key.
//! * **RFC 8292 (VAPID)** — the request carries a short-lived ES256 JWT, signed with the server's
//!   key and naming the push service's origin, so the push service knows who is sending.
//!
//! Configured from `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY` (both base64url, as `web-push
//! generate-vapid-keys` prints them) and `VAPID_SUBJECT`. Unset keys mean push is off, which the
//! caller treats as a no-op, as the reference does.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use ring::{aead, agreement, hkdf};
use serde::Serialize;

/// How long a push service should hold a message for an offline browser: four weeks, `web-push`'s
/// default.
pub const DEFAULT_TTL_SECS: u32 = 2_419_200;
/// The JWT lifetime. RFC 8292 caps it at 24 hours; twelve leaves room for clock skew.
const JWT_LIFETIME_SECS: i64 = 12 * 60 * 60;
/// The record size written in the header. One record holds any notification payload.
const RECORD_SIZE: u32 = 4096;

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("invalid VAPID key: {0}")]
    Key(&'static str),
    #[error("invalid subscription: {0}")]
    Subscription(&'static str),
    #[error("encryption failed")]
    Crypto,
    #[error("push request failed: {0}")]
    Transport(#[from] reqwest::Error),
}

/// One browser's subscription, as `PushSubscription.toJSON()` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub endpoint: String,
    /// base64url, the browser's P-256 public key (65 bytes uncompressed).
    pub p256dh: String,
    /// base64url, the 16-byte auth secret.
    pub auth: String,
}

/// What a notification says. Serialised as the reference's service worker expects it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notification {
    pub title: String,
    pub body: String,
    pub icon: String,
    pub data: NotificationData,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotificationData {
    pub url: String,
}

impl Notification {
    /// `{ title, body, icon: "/icons/icon-192.png", data: { url } }`, `url` defaulting to `/`.
    pub fn new(title: impl Into<String>, body: impl Into<String>, url: Option<String>) -> Self {
        Self {
            title: title.into(),
            body: body.into(),
            icon: "/icons/icon-192.png".to_owned(),
            data: NotificationData {
                url: url.unwrap_or_else(|| "/".to_owned()),
            },
        }
    }
}

/// The server's VAPID identity.
pub struct Vapid {
    key_pair: EcdsaKeyPair,
    /// base64url uncompressed public key, as sent in `k=` and handed to browsers.
    public_key: String,
    subject: String,
}

impl std::fmt::Debug for Vapid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vapid")
            .field("public_key", &self.public_key)
            .field("subject", &self.subject)
            .finish_non_exhaustive()
    }
}

fn decode(value: &str) -> Option<Vec<u8>> {
    // Browsers and `web-push` both use unpadded base64url; tolerate padding anyway.
    URL_SAFE_NO_PAD
        .decode(value.trim().trim_end_matches('='))
        .ok()
}

impl Vapid {
    /// From the two base64url keys and a contact URI.
    pub fn new(public_key: &str, private_key: &str, subject: &str) -> Result<Self, PushError> {
        let public = decode(public_key).ok_or(PushError::Key("public key is not base64url"))?;
        let private = decode(private_key).ok_or(PushError::Key("private key is not base64url"))?;
        if public.len() != 65 || public[0] != 0x04 {
            return Err(PushError::Key(
                "public key must be a 65-byte uncompressed P-256 point",
            ));
        }
        if private.len() != 32 {
            return Err(PushError::Key("private key must be a 32-byte P-256 scalar"));
        }
        let key_pair = EcdsaKeyPair::from_private_key_and_public_key(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &private,
            &public,
            &SystemRandom::new(),
        )
        .map_err(|_| PushError::Key("the private and public keys are not a pair"))?;
        Ok(Self {
            key_pair,
            public_key: URL_SAFE_NO_PAD.encode(&public),
            subject: subject.to_owned(),
        })
    }

    /// From `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY` and `VAPID_SUBJECT`. `None` when either key is
    /// unset (push is off); an unusable pair is logged and also `None`, as the reference does.
    pub fn from_env() -> Option<Self> {
        let var = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let (public, private) = (var("VAPID_PUBLIC_KEY")?, var("VAPID_PRIVATE_KEY")?);
        let subject =
            var("VAPID_SUBJECT").unwrap_or_else(|| "mailto:admin@unified.local".to_owned());
        match Self::new(&public, &private, &subject) {
            Ok(vapid) => Some(vapid),
            Err(err) => {
                tracing::error!(error = %err, "invalid VAPID configuration; push is off");
                None
            }
        }
    }

    /// The public key, for browsers to subscribe with.
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// The `Authorization` header value for a push to `endpoint` at `now_secs`.
    pub fn authorization(&self, endpoint: &str, now_secs: i64) -> Result<String, PushError> {
        let url = reqwest::Url::parse(endpoint)
            .map_err(|_| PushError::Subscription("endpoint is not a URL"))?;
        let audience = url.origin().ascii_serialization();
        let header = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = serde_json::json!({
            "aud": audience,
            "exp": now_secs + JWT_LIFETIME_SECS,
            "sub": self.subject,
        });
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let signing_input = format!("{header}.{claims}");
        let signature = self
            .key_pair
            .sign(&SystemRandom::new(), signing_input.as_bytes())
            .map_err(|_| PushError::Crypto)?;
        Ok(format!(
            "vapid t={signing_input}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
            self.public_key
        ))
    }
}

/// An HKDF output length, which `ring` asks for as a type.
struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf_expand(prk: &hkdf::Prk, info: &[u8], len: usize) -> Result<Vec<u8>, PushError> {
    let mut out = vec![0; len];
    prk.expand(&[info], Len(len))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| PushError::Crypto)?;
    Ok(out)
}

/// Encrypt `plaintext` to a subscription (RFC 8291), returning the `aes128gcm` body.
///
/// `salt` and the ephemeral key are drawn fresh for every message.
pub fn encrypt(subscription: &Subscription, plaintext: &[u8]) -> Result<Vec<u8>, PushError> {
    let rng = SystemRandom::new();
    let ua_public =
        decode(&subscription.p256dh).ok_or(PushError::Subscription("p256dh is not base64url"))?;
    let auth_secret =
        decode(&subscription.auth).ok_or(PushError::Subscription("auth is not base64url"))?;
    if ua_public.len() != 65 {
        return Err(PushError::Subscription(
            "p256dh must be a 65-byte P-256 point",
        ));
    }
    if auth_secret.len() != 16 {
        return Err(PushError::Subscription("auth must be 16 bytes"));
    }

    let ephemeral = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| PushError::Crypto)?;
    let as_public = ephemeral
        .compute_public_key()
        .map_err(|_| PushError::Crypto)?;
    let as_public = as_public.as_ref().to_vec();
    let shared = agreement::agree_ephemeral(
        ephemeral,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &ua_public),
        |secret| secret.to_vec(),
    )
    .map_err(|_| PushError::Subscription("p256dh is not a valid P-256 point"))?;

    // IKM = HKDF(auth_secret, ecdh_secret, "WebPush: info\0" || ua_public || as_public, 32)
    let prk_key = hkdf::Salt::new(hkdf::HKDF_SHA256, &auth_secret).extract(&shared);
    let mut key_info = b"WebPush: info\0".to_vec();
    key_info.extend_from_slice(&ua_public);
    key_info.extend_from_slice(&as_public);
    let ikm = hkdf_expand(&prk_key, &key_info, 32)?;

    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(|_| PushError::Crypto)?;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
    let cek = hkdf_expand(&prk, b"Content-Encoding: aes128gcm\0", 16)?;
    let nonce = hkdf_expand(&prk, b"Content-Encoding: nonce\0", 12)?;

    // One record: the payload, then the 0x02 delimiter that marks the last record.
    let mut record = plaintext.to_vec();
    record.push(0x02);
    let key = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_128_GCM, &cek).map_err(|_| PushError::Crypto)?,
    );
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce).map_err(|_| PushError::Crypto)?;
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut record)
        .map_err(|_| PushError::Crypto)?;

    let mut body = Vec::with_capacity(16 + 4 + 1 + as_public.len() + record.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public.len() as u8);
    body.extend_from_slice(&as_public);
    body.extend_from_slice(&record);
    Ok(body)
}

/// Send one notification. Returns the push service's HTTP status: 201 is delivered, 404 and 410
/// mean the subscription is gone and should be deleted.
pub async fn send(
    http: &reqwest::Client,
    vapid: &Vapid,
    subscription: &Subscription,
    notification: &Notification,
    now_secs: i64,
) -> Result<u16, PushError> {
    let payload = serde_json::to_vec(notification).map_err(|_| PushError::Crypto)?;
    let body = encrypt(subscription, &payload)?;
    let response = http
        .post(&subscription.endpoint)
        .header(
            "authorization",
            vapid.authorization(&subscription.endpoint, now_secs)?,
        )
        .header("content-encoding", "aes128gcm")
        .header("content-type", "application/octet-stream")
        .header("ttl", DEFAULT_TTL_SECS.to_string())
        .body(body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await?;
    Ok(response.status().as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};

    /// A VAPID pair made the way `web-push generate-vapid-keys` makes one: a PKCS#8 P-256 key,
    /// whose raw scalar is the 32 bytes after the fixed PKCS#8 prefix ring writes.
    fn vapid_pair() -> (String, String) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        // ring's P-256 PKCS#8 document puts the private scalar at bytes 36..68.
        let scalar = &pkcs8.as_ref()[36..68];
        (
            URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
            URL_SAFE_NO_PAD.encode(scalar),
        )
    }

    #[test]
    fn the_jwt_is_signed_by_the_vapid_key_for_the_push_origin() {
        let (public, private) = vapid_pair();
        let vapid = Vapid::new(&public, &private, "mailto:me@example.com").unwrap();
        let header = vapid
            .authorization("https://fcm.googleapis.com/fcm/send/abc", 1_000)
            .unwrap();
        let (token, key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, public);
        let parts: Vec<&str> = token.split('.').collect();
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["exp"], 1_000 + JWT_LIFETIME_SECS);
        assert_eq!(claims["sub"], "mailto:me@example.com");
        let signed = format!("{}.{}", parts[0], parts[1]);
        let signature = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let public_bytes = URL_SAFE_NO_PAD.decode(&public).unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &public_bytes)
            .verify(signed.as_bytes(), &signature)
            .expect("signature verifies");
    }

    #[test]
    fn a_mismatched_key_pair_is_refused() {
        let (public, _) = vapid_pair();
        let (_, other_private) = vapid_pair();
        assert!(Vapid::new(&public, &other_private, "mailto:x").is_err());
        assert!(Vapid::new("not base64!", "x", "mailto:x").is_err());
    }

    /// Decrypt as a browser would (RFC 8291 from the receiving side) and get the payload back.
    #[test]
    fn a_browser_can_decrypt_what_is_sent() {
        let rng = SystemRandom::new();
        let ua_private =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_public = ua_private.compute_public_key().unwrap().as_ref().to_vec();
        let mut auth = [0u8; 16];
        rng.fill(&mut auth).unwrap();
        let subscription = Subscription {
            endpoint: "https://push.example.com/x".to_owned(),
            p256dh: URL_SAFE_NO_PAD.encode(&ua_public),
            auth: URL_SAFE_NO_PAD.encode(auth),
        };
        let body = encrypt(&subscription, br#"{"title":"Ready"}"#).unwrap();

        let salt = &body[..16];
        assert_eq!(
            u32::from_be_bytes(body[16..20].try_into().unwrap()),
            RECORD_SIZE
        );
        let id_len = body[20] as usize;
        let as_public = &body[21..21 + id_len];
        let mut record = body[21 + id_len..].to_vec();

        let shared = agreement::agree_ephemeral(
            ua_private,
            &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_public),
            |s| s.to_vec(),
        )
        .unwrap();
        let prk_key = hkdf::Salt::new(hkdf::HKDF_SHA256, &auth).extract(&shared);
        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(&ua_public);
        info.extend_from_slice(as_public);
        let ikm = hkdf_expand(&prk_key, &info, 32).unwrap();
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
        let cek = hkdf_expand(&prk, b"Content-Encoding: aes128gcm\0", 16).unwrap();
        let nonce = hkdf_expand(&prk, b"Content-Encoding: nonce\0", 12).unwrap();
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).unwrap());
        let plain = key
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(&nonce).unwrap(),
                aead::Aad::empty(),
                &mut record,
            )
            .expect("decrypts");
        assert_eq!(plain.last(), Some(&0x02), "last-record delimiter");
        assert_eq!(&plain[..plain.len() - 1], br#"{"title":"Ready"}"#);
    }

    #[test]
    fn a_bad_subscription_is_refused_before_anything_is_sent() {
        let short = Subscription {
            endpoint: "https://x".to_owned(),
            p256dh: URL_SAFE_NO_PAD.encode([4u8; 10]),
            auth: URL_SAFE_NO_PAD.encode([0u8; 16]),
        };
        assert!(matches!(
            encrypt(&short, b"x"),
            Err(PushError::Subscription(_))
        ));
    }
}
