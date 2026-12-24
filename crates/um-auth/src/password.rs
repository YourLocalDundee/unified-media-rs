//! Password hashing and the account password policy.
//!
//! The hashes in the reference database are bcrypt at cost 12, written by `bcryptjs`. That is not
//! a choice this port gets to make: an existing account's hash has to verify, so the algorithm and
//! the cost come from the data rather than from preference.
//!
//! The policy returns *every* rule a candidate breaks rather than the first, because the forms list
//! them all at once.

use bcrypt::{hash, verify};
use rand::Rng;

/// What the reference used, and therefore what a new hash has to be written at. Named rather than
/// left to `bcrypt::DEFAULT_COST` so that a change to the crate's default cannot quietly re-cost
/// this app's hashes.
pub const BCRYPT_COST: u32 = 12;

/// Every policy rule a candidate password breaks.
///
/// Empty means it passes. The policy is the owner's (Dec 11, 2026): at least 8 characters, one
/// uppercase letter, one number and one special character, nothing else. A special character is
/// anything that is not a letter, a number or a space. `_username` is kept so the callers did not
/// have to change; no rule uses it any more.
pub fn validate(password: &str, _username: &str) -> Vec<String> {
    let mut errors = Vec::new();
    // Counted in characters rather than bytes, which is what a person would count.
    if password.chars().count() < 8 {
        errors.push("Password must be at least 8 characters".to_string());
    }
    if !password.chars().any(char::is_uppercase) {
        errors.push("Password must contain at least one uppercase letter".to_string());
    }
    if !password.chars().any(|c| c.is_ascii_digit()) {
        errors.push("Password must contain at least one number".to_string());
    }
    if !password
        .chars()
        .any(|c| !c.is_alphanumeric() && !c.is_whitespace())
    {
        errors.push("Password must contain at least one special character".to_string());
    }
    errors
}

/// Hash a password for storage, at the cost the existing rows use.
pub fn hash_password(password: &str) -> Result<String, bcrypt::BcryptError> {
    hash(password, BCRYPT_COST)
}

/// Whether `password` produced `stored`.
///
/// A malformed hash is a failed verification, not an error: a corrupt row must not be
/// distinguishable from a wrong password by anything the caller can observe, and the login route
/// answers both with the same 401.
pub fn verify_password(password: &str, stored: &str) -> bool {
    verify(password, stored).unwrap_or(false)
}

/// The alphabet a generated password is drawn from: upper case and digits, as the reference's
/// `genTempPw` draws it. Deliberately narrow — the thing is read off a screen and typed back in
/// once, so characters that are hard to tell apart in a sans-serif font cost more than the entropy
/// they add. Twelve draws from 36 characters is about 62 bits, for a credential that is single-use
/// and short-lived.
const TEMP_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// A handover password for an admin-initiated reset.
///
/// `x!` is spliced in after the eighth character so the result has the special character
/// [`validate`] asks for. The two fixed characters are not secret and are not counted towards the
/// entropy above.
///
/// The caller hashes this, returns it to the admin exactly once, and leaves the account owing a
/// password change. It is never stored in the clear.
///
/// **A draw that the policy would reject is discarded**: about one draw in 50 has no digit.
pub fn make_temp_password() -> String {
    let mut rng = rand::rng();
    loop {
        let drawn: String = (0..12)
            .map(|_| TEMP_ALPHABET[rng.random_range(0..TEMP_ALPHABET.len())] as char)
            .collect();
        // No username to check against: the account this is for is the caller's business, and a
        // generated password that happened to contain a username is refused at the point it is
        // typed into a form rather than here.
        let candidate = format!("{}x!{}", &drawn[..8], &drawn[8..]);
        if validate(&candidate, "").is_empty() {
            return candidate;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_handover_password_passes_the_policy() {
        // A draw with no digit fails the number rule and is redrawn; 500 runs makes sure.
        for _ in 0..500 {
            let generated = make_temp_password();
            assert_eq!(generated.len(), 14, "{generated}");
            assert!(
                validate(&generated, "someuser").is_empty(),
                "{generated} failed the policy"
            );
        }
    }

    #[test]
    fn two_generated_passwords_differ() {
        assert_ne!(make_temp_password(), make_temp_password());
    }

    #[test]
    fn eight_characters_with_upper_number_and_special_pass() {
        assert!(validate("Abcdef1!", "joe").is_empty());
        // The rules dropped on Dec 11: no lowercase needed, repeats, the username, "password".
        assert!(validate("ABCDEF1!", "").is_empty());
        assert!(validate("Joeee1!x", "joe").is_empty());
        assert!(validate("Password1!", "joe").is_empty());
    }

    #[test]
    fn each_missing_rule_is_reported() {
        let errors = validate("abc", "joe");
        assert_eq!(errors.len(), 4, "{errors:?}");
        assert_eq!(validate("abcdefg1!", "").len(), 1); // no uppercase
        assert_eq!(validate("Abcdefgh!", "").len(), 1); // no number
        assert_eq!(validate("Abcdefg12", "").len(), 1); // no special
        assert_eq!(validate("Abcde1!", "").len(), 1); // seven characters
    }

    #[test]
    fn any_non_letter_non_number_counts_as_special_but_a_space_does_not() {
        assert!(validate("Abcdefg1£", "").is_empty());
        assert_eq!(validate("Abcdefg 1", "").len(), 1);
    }

    #[test]
    fn length_is_counted_in_characters() {
        assert!(validate("Pä55wö!d", "").is_empty());
    }

    #[test]
    fn a_hash_verifies_against_its_own_password_and_nothing_else() {
        let stored = hash_password("Str0ng!Passphrase").expect("hashing failed");
        assert!(verify_password("Str0ng!Passphrase", &stored));
        assert!(!verify_password("Str0ng!Passphras", &stored));
    }

    /// Captured from `bcryptjs.hashSync("Str0ng!Passphrase", 12)` using the exact `bcryptjs` in
    /// the reference app's `node_modules` — not written by hand. The reference database's stored
    /// hashes are `$2b$` at cost 12, which is what this matches.
    const BCRYPTJS_2B: &str = "$2b$12$Br8I0JlM61UMLjxBZPgjOuoxME9m9nqD5pZpd47qrSpblcjjQ7Z96";

    #[test]
    fn a_bcryptjs_hash_from_the_reference_verifies() {
        assert!(verify_password("Str0ng!Passphrase", BCRYPTJS_2B));
        assert!(!verify_password("Str0ng!Passphras", BCRYPTJS_2B));
    }

    #[test]
    fn the_older_2a_prefix_verifies_too() {
        // `$2a$` and `$2b$` are the same digest; the prefix records which implementation wrote it,
        // and they diverge only on inputs this policy cannot produce (>72 bytes, embedded NULs).
        // Re-prefixing the captured hash is therefore a genuine `$2a$` hash of the same password.
        // Asserted because an account old enough to predate the current bcryptjs would carry it,
        // and such a row must still be able to log in.
        let older = BCRYPTJS_2B.replacen("$2b$", "$2a$", 1);
        assert!(verify_password("Str0ng!Passphrase", &older));
    }

    #[test]
    fn a_malformed_hash_is_a_failed_verification_not_a_panic() {
        assert!(!verify_password("anything", "not-a-bcrypt-hash"));
        assert!(!verify_password("anything", ""));
    }
}
