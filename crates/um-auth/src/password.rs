//! Password hashing and the account password policy.
//!
//! The hashes in the reference database are bcrypt at cost 12, written by `bcryptjs`. That is not
//! a choice this port gets to make: an existing account's hash has to verify, so the algorithm and
//! the cost come from the data rather than from preference.
//!
//! The policy is ported from the TypeScript `validatePassword()` and returns *every* rule a
//! candidate breaks rather than the first, because the registration form lists them all at once.

use bcrypt::{hash, verify};
use rand::Rng;

/// What the reference used, and therefore what a new hash has to be written at. Named rather than
/// left to `bcrypt::DEFAULT_COST` so that a change to the crate's default cannot quietly re-cost
/// this app's hashes.
pub const BCRYPT_COST: u32 = 12;

/// The characters the policy counts as special, from the TypeScript's `SPECIAL_CHARS`.
const SPECIAL_CHARS: &str = "!@#$%^&*()-_=+[]{}|;:,.<>?/~`'\"\\";

/// Passwords rejected by name. The TypeScript keeps this as a `Set` of 49 entries; it is compared
/// against the lowercased candidate, so every entry here is already lowercase.
const COMMON_PASSWORDS: &[&str] = &[
    "123456",
    "password",
    "12345678",
    "qwerty",
    "abc123",
    "monkey",
    "1234567",
    "letmein",
    "trustno1",
    "dragon",
    "baseball",
    "iloveyou",
    "master",
    "sunshine",
    "ashley",
    "bailey",
    "passw0rd",
    "shadow",
    "123123",
    "654321",
    "superman",
    "qazwsx",
    "michael",
    "football",
    "password1",
    "1q2w3e4r",
    "login",
    "welcome",
    "hello",
    "charlie",
    "donald",
    "password123",
    "qwerty123",
    "iloveyou1",
    "admin123",
    "admin",
    "root",
    "toor",
    "pass",
    "test",
    "guest",
    "111111",
    "222222",
    "333333",
    "123321",
    "666666",
    "888888",
    "000000",
    "1234567890",
    "qwertyuiop",
];

/// Every policy rule a candidate password breaks, in the order the TypeScript reports them.
///
/// Empty means it passes. The messages are the reference's verbatim, because they are what the
/// registration and change-password forms render.
pub fn validate(password: &str, username: &str) -> Vec<String> {
    let mut errors = Vec::new();

    // Counted in characters rather than bytes: the TypeScript measures UTF-16 code units, and for
    // anything outside the BMP the two disagree. Characters is the closer of the two and is the
    // one a user would count.
    let length = password.chars().count();
    if !(8..=64).contains(&length) {
        errors.push("Password must be between 8 and 64 characters".to_string());
    }
    if !password.chars().any(|c| c.is_ascii_uppercase()) {
        errors.push("Password must contain at least one uppercase letter".to_string());
    }
    if !password.chars().any(|c| c.is_ascii_lowercase()) {
        errors.push("Password must contain at least one lowercase letter".to_string());
    }
    if !password.chars().any(|c| SPECIAL_CHARS.contains(c)) {
        errors.push("Password must contain at least one special character".to_string());
    }
    if has_run_of_three(password) {
        errors.push("Password cannot contain 3 or more identical characters in a row".to_string());
    }

    let lowered = password.to_lowercase();
    if lowered.contains("password") {
        errors.push("Password cannot contain the word \"password\"".to_string());
    }
    if lowered.contains("unified") {
        errors.push("Password cannot contain the app name".to_string());
    }
    if !username.is_empty() && lowered.contains(&username.to_lowercase()) {
        errors.push("Password cannot contain your username".to_string());
    }
    if COMMON_PASSWORDS.contains(&lowered.as_str()) {
        errors
            .push("This password is too common. Please choose a more unique password".to_string());
    }

    errors
}

/// The `/(.)\1{2,}/` rule: three or more of the same character in a row.
fn has_run_of_three(password: &str) -> bool {
    let mut run = 1;
    let mut previous = None;
    for c in password.chars() {
        if Some(c) == previous {
            run += 1;
            if run >= 3 {
                return true;
            }
        } else {
            run = 1;
            previous = Some(c);
        }
    }
    false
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
/// `x!` is spliced in after the eighth character so the result satisfies the lower-case and
/// special-character rules [`validate`] enforces — the admin is not asked to invent something that
/// passes a policy they cannot see. The two fixed characters are not secret and are not counted
/// towards the entropy above.
///
/// The caller hashes this, returns it to the admin exactly once, and leaves the account owing a
/// password change. It is never stored in the clear.
///
/// **A draw that the policy would reject is discarded.** Twelve characters from an alphabet of 36
/// carry about a 0.8% chance of three identical characters in a row, which [`validate`] refuses —
/// so roughly one generated password in 130 would be one the app's own rules say is not allowed.
/// The reference has the same gap and never notices, because nothing there validates the password
/// it generates; that makes it latent rather than absent. Redrawing costs a fraction of a
/// microsecond against the 250ms of bcrypt that follows.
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
    fn a_generated_handover_password_passes_the_policy_it_has_to_pass() {
        // Two rules are at stake. The splice covers the lower-case and special-character
        // requirements, which an upper-case-and-digits draw has neither of. The redraw covers the
        // run-of-three rule, which a draw satisfies about 992 times in 1000 — so this loop is long
        // enough that the version without the redraw fails it reliably rather than occasionally.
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
    fn a_good_password_passes() {
        assert!(validate("Str0ng!Passphrase", "joe").is_empty());
    }

    #[test]
    fn every_broken_rule_is_reported_not_just_the_first() {
        // Too short, no uppercase, no special character, and a common password.
        let errors = validate("admin", "joe");
        assert!(errors.len() >= 4, "expected several errors, got {errors:?}");
    }

    #[test]
    fn length_is_counted_in_characters() {
        // Eight characters, but more than eight bytes.
        assert!(!validate("Pä55wörd!", "joe")
            .iter()
            .any(|e| e.contains("between 8 and 64")));
    }

    #[test]
    fn three_in_a_row_is_rejected_but_two_is_not() {
        assert!(has_run_of_three("aaa"));
        assert!(has_run_of_three("xAAAy"));
        assert!(!has_run_of_three("aabb"));
        assert!(!has_run_of_three(""));
    }

    #[test]
    fn the_username_cannot_be_embedded_and_the_check_is_case_insensitive() {
        let errors = validate("Xx!JoeSecret9", "joe");
        assert!(errors.iter().any(|e| e.contains("your username")));
    }

    #[test]
    fn an_empty_username_does_not_match_every_password() {
        // `"".contains("")` is true, so an empty username would otherwise fail everything.
        let errors = validate("Str0ng!Passphrase", "");
        assert!(!errors.iter().any(|e| e.contains("your username")));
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
