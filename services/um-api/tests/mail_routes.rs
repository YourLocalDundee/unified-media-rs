//! The routes that send mail, end to end against a mail server run by the test: the reset link
//! that arrives has to work, once, and the registration code that arrives has to be the live one.
//! Nothing here can reach a real mail server.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use base64::Engine;
use lettre::transport::smtp::client::Certificate;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{self, ServerConfig};
use tokio_rustls::TlsAcceptor;
use um_api::mail::{Mailer, SmtpConfig};
use um_db::testing::TestDb;

use common::*;

const APP_URL: &str = "https://films.example.test";
const NEW_PASSWORD: &str = "N3w!Passphrase";

// ---------------------------------------------------------------------------------------------
// A mail server that keeps what it is given
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Received {
    login: String,
    from: String,
    to: String,
    raw: String,
}

/// How the server speaks: as port 25 without TLS, port 587 or port 465 do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speaks {
    Plain,
    StartTls,
    Tls,
}

struct FakeSmtp {
    port: u16,
    speaks: Speaks,
    inbox: Arc<Mutex<Vec<Received>>>,
}

const CERTIFICATE: &[u8] = include_bytes!("fixtures/smtp-tls/cert.pem");
const KEY: &[u8] = include_bytes!("fixtures/smtp-tls/key.pem");

/// The server's side of TLS, with a certificate for 127.0.0.1 it signed itself.
fn tls_acceptor() -> TlsAcceptor {
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(CERTIFICATE).expect("certificate")],
                PrivateKeyDer::from_pem_slice(KEY).expect("key"),
            )
            .expect("a matching pair");
    TlsAcceptor::from(Arc::new(config))
}

impl FakeSmtp {
    async fn start() -> Self {
        Self::speaking(Speaks::Plain).await
    }

    async fn speaking(speaks: Speaks) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&inbox);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, speaks, Arc::clone(&kept)));
            }
        });
        Self {
            port,
            speaks,
            inbox,
        }
    }

    fn mailer(&self) -> Mailer {
        mailer_on(self.port)
    }

    /// A mailer that expects this server's kind of TLS, trusting its certificate or not.
    fn tls_mailer(&self, trusted: bool) -> Mailer {
        let certificate = Certificate::from_pem(CERTIFICATE).expect("certificate");
        Mailer::smtp_with(
            config_on(self.port),
            self.speaks == Speaks::Tls,
            trusted.then_some(certificate),
        )
        .expect("mailer")
    }

    /// The next message, which is sent after the request that asked for it is answered.
    async fn take_one(&self) -> Received {
        eventually("a message", || {
            let mut inbox = self.inbox.lock().unwrap();
            assert!(inbox.len() <= 1, "expected one message");
            inbox.pop()
        })
        .await
    }

    fn is_empty(&self) -> bool {
        self.inbox.lock().unwrap().is_empty()
    }
}

/// Wait for something that happens on its own time.
async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..1000 {
        if let Some(found) = check() {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never came");
}

fn config_on(port: u16) -> SmtpConfig {
    SmtpConfig {
        host: "127.0.0.1".into(),
        port,
        user: "postman".into(),
        pass: "sekrit".into(),
        from: "Films <films@example.test>".into(),
    }
}

fn mailer_on(port: u16) -> Mailer {
    Mailer::smtp(config_on(port)).expect("mailer")
}

async fn serve(mut stream: TcpStream, speaks: Speaks, inbox: Arc<Mutex<Vec<Received>>>) {
    if speaks == Speaks::StartTls {
        // Nothing but the upgrade is offered, and nothing else is accepted, before it.
        let (read, mut write) = stream.split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 fake ready\r\n").await.unwrap();
        loop {
            let Ok(Some(line)) = lines.next_line().await else {
                return;
            };
            if line == "STARTTLS" {
                break;
            }
            assert!(line.starts_with("EHLO"), "sent in the clear: {line}");
            write
                .write_all(b"250-fake\r\n250 STARTTLS\r\n")
                .await
                .unwrap();
        }
        write.write_all(b"220 go on\r\n").await.unwrap();
    }
    if speaks == Speaks::Plain {
        return converse(stream, true, inbox).await;
    }
    // A client that does not trust the certificate hangs up here.
    if let Ok(stream) = tls_acceptor().accept(stream).await {
        converse(stream, speaks == Speaks::Tls, inbox).await;
    }
}

async fn converse(
    stream: impl AsyncRead + AsyncWrite,
    greet: bool,
    inbox: Arc<Mutex<Vec<Received>>>,
) {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    let mut mail = Received::default();
    if greet {
        write.write_all(b"220 fake ready\r\n").await.unwrap();
    }
    while let Ok(Some(line)) = lines.next_line().await {
        let answer = if line.starts_with("EHLO") {
            "250-fake\r\n250 AUTH PLAIN"
        } else if let Some(login) = line.strip_prefix("AUTH PLAIN ") {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(login)
                .unwrap();
            mail.login = String::from_utf8(bytes).unwrap().replace('\0', "|");
            "235 welcome"
        } else if let Some(from) = line.strip_prefix("MAIL FROM:") {
            mail.from = from.to_owned();
            "250 ok"
        } else if let Some(to) = line.strip_prefix("RCPT TO:") {
            mail.to = to.to_owned();
            "250 ok"
        } else if line == "DATA" {
            write.write_all(b"354 go on\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                if line == "." {
                    break;
                }
                mail.raw.push_str(line.strip_prefix('.').unwrap_or(&line));
                mail.raw.push('\n');
            }
            inbox.lock().unwrap().push(Received {
                raw: std::mem::take(&mut mail.raw),
                ..mail.clone()
            });
            "250 kept"
        } else {
            "250 ok"
        };
        if write
            .write_all(format!("{answer}\r\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
    }
}

/// Undo quoted-printable, which is what the mail builder uses for text with a dash in it. Text
/// that was never encoded comes back unchanged as long as it holds no `=`.
fn unquote(text: &str) -> String {
    let joined = text.replace("=\n", "");
    let mut out = Vec::new();
    let mut rest = joined.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'=' {
            if let Some(value) = after
                .get(..2)
                .and_then(|two| std::str::from_utf8(two).ok())
                .and_then(|two| u8::from_str_radix(two, 16).ok())
            {
                out.push(value);
                rest = &after[2..];
                continue;
            }
        }
        out.push(byte);
        rest = after;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The decoded text and HTML halves of a message.
fn parts(raw: &str) -> (String, String) {
    let part = |kind: &str| {
        let at = raw.find(&format!("Content-Type: {kind}")).expect(kind);
        let (head, body) = raw[at..].split_once("\n\n").expect("a body");
        let body = body.split("\n--").next().unwrap();
        if head.contains("quoted-printable") {
            unquote(body)
        } else {
            assert!(!head.contains("base64"), "{head}");
            body.to_owned()
        }
    };
    (part("text/plain"), part("text/html"))
}

/// The 64 hex digits after `token=`.
fn token_in(text: &str) -> String {
    let at = text.find("token=").expect("a link") + "token=".len();
    let token: String = text[at..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    assert_eq!(token.len(), 64, "{text}");
    token
}

// ---------------------------------------------------------------------------------------------

fn app_with_mail(pool: &SqlitePool, mailer: Mailer) -> axum::Router {
    // A trailing slash on the address must not double up in the link.
    app_with_state(pool.clone(), |state| {
        state.with_mail(mailer, Some(format!("{APP_URL}/")))
    })
}

async fn post(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    send(
        app,
        request("POST", uri, None, Some(ORIGIN), Some(&body.to_string())),
    )
    .await
}

async fn ask_for_reset(app: &axum::Router, email: &str) {
    let answer = post(app, "/api/auth/forgot-password", json!({ "email": email })).await;
    assert_eq!(answer, (StatusCode::OK, json!({ "ok": true })));
}

async fn reset(app: &axum::Router, token: &str, password: &str) -> (StatusCode, Value) {
    post(
        app,
        "/api/auth/reset-password",
        json!({ "token": token, "password": password, "confirmPassword": password }),
    )
    .await
}

fn refused_link() -> (StatusCode, Value) {
    (
        StatusCode::BAD_REQUEST,
        json!({ "error": "Reset link is invalid or expired." }),
    )
}

#[tokio::test]
async fn the_mailed_link_sets_a_new_password_once_and_signs_out_everywhere() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 1).await;
    insert_user(db.pool(), "u2", "ada", 0).await;
    insert_session(db.pool(), "s1", "u1").await;
    insert_session(db.pool(), "s2", "u1").await;
    insert_session(db.pool(), "s3", "u2").await;
    let smtp = FakeSmtp::start().await;
    let app = app_with_mail(db.pool(), smtp.mailer());

    ask_for_reset(&app, "  JOE@Example.test ").await;

    let mail = smtp.take_one().await;
    assert_eq!(mail.login, "|postman|sekrit");
    assert_eq!(mail.from, "<films@example.test>");
    assert_eq!(mail.to, "<joe@example.test>");
    let (text, html) = parts(&mail.raw);
    let token = token_in(&text);
    let link = format!("{APP_URL}/reset-password?token={token}");
    assert!(text.contains(&link), "{text}");
    assert!(text.contains("Hi joe,"), "{text}");
    assert!(html.contains(&format!("href=\"{link}\"")), "{html}");
    assert!(html.contains("your password won't change"), "{html}");

    // Only the hash is stored, good for an hour.
    let row = sqlx::query("SELECT * FROM password_resets")
        .fetch_one(db.pool())
        .await
        .expect("one reset");
    assert_eq!(row.get::<String, _>("user_id"), "u1");
    let expected: String = ring::digest::digest(&ring::digest::SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(row.get::<String, _>("token_hash"), expected);
    assert!(!token.contains(&row.get::<String, _>("id")));
    let left = row.get::<i64, _>("expires_at") - now_ms();
    assert!((3_590_000..=3_600_000).contains(&left), "{left}");

    // A password that breaks the rules says so and leaves the link usable.
    let (status, body) = reset(&app, &token, "short").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["errors"].as_array().is_some_and(|e| !e.is_empty()));

    assert_eq!(
        reset(&app, &token, NEW_PASSWORD).await,
        (StatusCode::OK, json!({ "ok": true }))
    );
    let row = sqlx::query("SELECT password_hash, force_pw_change FROM users WHERE id = 'u1'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(um_auth::password::verify_password(
        NEW_PASSWORD,
        &row.get::<String, _>("password_hash")
    ));
    assert_eq!(row.get::<i64, _>("force_pw_change"), 0);
    let sessions: Vec<String> = sqlx::query_scalar("SELECT id FROM sessions")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(sessions, ["s3"], "only the other account stays signed in");

    assert_eq!(reset(&app, &token, NEW_PASSWORD).await, refused_link());
}

#[tokio::test]
async fn an_old_link_stops_working_when_it_expires_or_a_new_one_is_sent() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    let smtp = FakeSmtp::start().await;
    let app = app_with_mail(db.pool(), smtp.mailer());

    ask_for_reset(&app, "joe@example.test").await;
    let first = token_in(&parts(&smtp.take_one().await.raw).0);
    ask_for_reset(&app, "joe@example.test").await;
    let second = token_in(&parts(&smtp.take_one().await.raw).0);
    assert_ne!(first, second);
    assert_eq!(reset(&app, &first, NEW_PASSWORD).await, refused_link());

    sqlx::query("UPDATE password_resets SET expires_at = ?")
        .bind(now_ms() - 1)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(reset(&app, &second, NEW_PASSWORD).await, refused_link());
}

#[tokio::test]
async fn nothing_is_mailed_to_an_unknown_or_suspended_address() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    sqlx::query("UPDATE users SET is_active = 0")
        .execute(db.pool())
        .await
        .unwrap();
    let smtp = FakeSmtp::start().await;
    let app = app_with_mail(db.pool(), smtp.mailer());

    ask_for_reset(&app, "joe@example.test").await;
    ask_for_reset(&app, "nobody@example.test").await;
    assert!(smtp.is_empty());
    let resets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM password_resets")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(resets, 0);
}

#[tokio::test]
async fn resending_mails_a_new_code_and_that_code_finishes_the_registration() {
    let db = TestDb::new().await.unwrap();
    sqlx::query(
        "INSERT INTO pending_registrations
             (id, email, username, password_hash, code, attempts, expires_at, created_at)
         VALUES ('p1', 'ada@example.test', 'ada', 'hash', 'old', 4, ?, 0)",
    )
    .bind(now_ms() + 5_000)
    .execute(db.pool())
    .await
    .unwrap();
    let smtp = FakeSmtp::start().await;
    let app = app_with_mail(db.pool(), smtp.mailer());

    let answer = post(
        &app,
        "/api/auth/resend-verification",
        json!({ "pendingId": "p1" }),
    )
    .await;
    assert_eq!(answer, (StatusCode::OK, json!({ "ok": true })));

    let mail = smtp.take_one().await;
    assert_eq!(mail.to, "<ada@example.test>");
    let (text, html) = parts(&mail.raw);
    let code: String = text
        .split_once("code is: ")
        .expect("a code")
        .1
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    assert_eq!(code.len(), 6, "{text}");
    assert!(html.contains(&format!(">{code}</div>")), "{html}");

    let row = sqlx::query("SELECT code, attempts, expires_at FROM pending_registrations")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("code"), code);
    assert_eq!(row.get::<i64, _>("attempts"), 0);
    let left = row.get::<i64, _>("expires_at") - now_ms();
    assert!((590_000..=600_000).contains(&left), "{left}");

    let (status, body) = post(
        &app,
        "/api/auth/verify-email",
        json!({ "pendingId": "p1", "code": code }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn mail_goes_out_over_both_kinds_of_tls() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    for speaks in [Speaks::StartTls, Speaks::Tls] {
        let smtp = FakeSmtp::speaking(speaks).await;
        let app = app_with_mail(db.pool(), smtp.tls_mailer(true));
        ask_for_reset(&app, "joe@example.test").await;
        let mail = smtp.take_one().await;
        assert_eq!(mail.login, "|postman|sekrit", "{speaks:?}");
        assert_eq!(mail.to, "<joe@example.test>", "{speaks:?}");
        token_in(&parts(&mail.raw).0);
    }
}

/// The password and the link go to nobody whose certificate does not check out.
#[tokio::test]
async fn a_mail_server_with_an_untrusted_certificate_gets_nothing() {
    for speaks in [Speaks::StartTls, Speaks::Tls] {
        let smtp = FakeSmtp::speaking(speaks).await;
        let log = log_of_a_reset(smtp.tls_mailer(false), |log| {
            log.contains("could not send mail")
        })
        .await;
        assert!(
            log.to_lowercase().contains("certificate"),
            "{speaks:?}: {log}"
        );
        assert!(smtp.is_empty(), "{speaks:?}");
    }
}

/// Waiting for the mail server only when the address has an account tells anyone who asks which
/// addresses do.
/// `127.1` is this machine to the resolver and not one of the names that may go unencrypted.
#[tokio::test]
async fn a_mail_server_elsewhere_that_offers_no_tls_is_not_even_logged_in_to() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&heard);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 fake ready\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            kept.lock().unwrap().push(line);
            let _ = write.write_all(b"250-fake\r\n250 AUTH PLAIN\r\n").await;
        }
    });
    let mailer = Mailer::smtp(SmtpConfig {
        host: "127.1".into(),
        ..config_on(port)
    })
    .expect("mailer");
    let log = log_of_a_reset(mailer, |log| log.contains("could not send mail")).await;
    assert!(log.contains("does not offer encryption"), "{log}");
    assert!(!log.contains("token="), "{log}");
    let heard = heard.lock().unwrap();
    assert!(!heard.is_empty(), "it was asked what it offers");
    assert!(
        heard
            .iter()
            .all(|line| line.starts_with("EHLO") || line == "QUIT"),
        "{heard:?}"
    );
}

#[tokio::test]
async fn asking_for_a_reset_does_not_wait_for_the_mail_server() {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    // Accepts connections and never says a word.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app = app_with_mail(db.pool(), mailer_on(silent.local_addr().unwrap().port()));
    tokio::time::timeout(
        Duration::from_secs(5),
        ask_for_reset(&app, "joe@example.test"),
    )
    .await
    .expect("answered without waiting");
}

// ---------------------------------------------------------------------------------------------
// What reaches the log
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything logged while a reset for `joe` was asked for with `mailer`, until it is `done`.
async fn log_of_a_reset(mailer: Mailer, done: impl Fn(&str) -> bool) -> String {
    let db = TestDb::new().await.unwrap();
    insert_user(db.pool(), "u1", "joe", 0).await;
    let app = app_with_mail(db.pool(), mailer);
    let log = Log::default();
    let writer = log.clone();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    ask_for_reset(&app, "joe@example.test").await;
    let text = eventually("the mail", || {
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        done(&text).then_some(text)
    })
    .await;
    drop(guard);
    text
}

#[tokio::test]
async fn without_a_mail_server_the_message_is_in_the_log() {
    let log = log_of_a_reset(Mailer::default(), |log| log.contains("TO: ")).await;
    assert!(log.contains("TO: joe@example.test"), "{log}");
    assert!(
        log.contains("SUBJECT: Unified Media — reset your password"),
        "{log}"
    );
    token_in(&log);
}

#[tokio::test]
async fn with_a_mail_server_the_link_is_never_in_the_log() {
    let smtp = FakeSmtp::start().await;
    let log = log_of_a_reset(smtp.mailer(), |_| !smtp.is_empty()).await;
    let token = token_in(&parts(&smtp.take_one().await.raw).0);
    assert!(!log.contains(&token) && !log.contains("token="), "{log}");

    // Nobody listening: the failure is logged, the link still is not.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let log = log_of_a_reset(mailer_on(closed), |log| log.contains("could not send mail")).await;
    assert!(log.contains("could not send mail"), "{log}");
    assert!(!log.contains("token="), "{log}");
}
