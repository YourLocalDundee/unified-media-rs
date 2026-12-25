//! The first admin account of a new install.
//!
//! Registration is closed and accounts are made by an admin, so a database with no users at all
//! would have no way in. At start, when the `users` table is empty, one admin is made from
//! `ADMIN_USERNAME` (`admin` when unset) and `ADMIN_PASSWORD`. A password that is missing or
//! breaks the rules is replaced by a generated one, printed once to the log, that has to be
//! changed at the first sign-in. A database with any account in it is never touched.

use anyhow::Context;
use um_auth::password;
use um_db::SqlitePool;

/// The account that was made.
#[derive(Debug, PartialEq, Eq)]
pub struct Seeded {
    pub username: String,
    /// The password to print, when it had to be generated.
    pub generated: Option<String>,
}

/// Make the first admin from the environment, if there is no account yet.
pub async fn from_env(pool: &SqlitePool, now: i64) -> anyhow::Result<()> {
    let var = |key: &str| std::env::var(key).ok().filter(|value| !value.is_empty());
    let username = var("ADMIN_USERNAME").unwrap_or_else(|| "admin".to_owned());
    let Some(seeded) = first_admin(pool, &username, var("ADMIN_PASSWORD"), now).await? else {
        return Ok(());
    };
    if let Some(generated) = &seeded.generated {
        // Straight to stderr rather than through the log filter: this is shown once and nobody
        // can sign in without it.
        eprintln!("[seed] ============================================");
        eprintln!("[seed] GENERATED ADMIN PASSWORD - SAVE THIS NOW:");
        eprintln!("[seed] {generated}");
        eprintln!("[seed] ============================================");
        eprintln!("[seed] You will be required to change it on first login.");
    }
    tracing::info!(username = %seeded.username, "first admin account created");
    Ok(())
}

/// Make the first admin account. `None` when the database already has a user.
pub async fn first_admin(
    pool: &SqlitePool,
    username: &str,
    chosen: Option<String>,
    now: i64,
) -> anyhow::Result<Option<Seeded>> {
    if um_db::queries::users::any(pool)
        .await
        .context("looking for existing accounts")?
    {
        return Ok(None);
    }
    let chosen = match chosen {
        Some(password) => {
            let broken = password::validate(&password, username);
            if broken.is_empty() {
                Some(password)
            } else {
                tracing::warn!(rules = %broken.join(", "), "ADMIN_PASSWORD breaks the rules");
                None
            }
        }
        None => {
            tracing::warn!("ADMIN_PASSWORD is not set");
            None
        }
    };
    let generated = chosen.is_none();
    // The ending satisfies every rule whatever the random part holds.
    let password = chosen.unwrap_or_else(|| format!("{}!Aa1", &um_auth::session::make_id()[..24]));
    let hash = {
        let password = password.clone();
        tokio::task::spawn_blocking(move || password::hash_password(&password))
            .await
            .context("hashing the first admin password")?
            .context("hashing the first admin password")?
    };
    let id = &um_auth::session::make_id()[..8];
    um_db::writes::admin::insert_first_admin(pool, id, username, &hash, generated, now)
        .await
        .context("creating the first admin account")?;
    Ok(Some(Seeded {
        username: username.to_owned(),
        generated: generated.then_some(password),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use um_db::testing::TestDb;

    async fn admin(pool: &SqlitePool) -> (String, String, String, i64, i64) {
        sqlx::query_as(
            "SELECT username, role, password_hash, is_active, force_pw_change FROM users",
        )
        .fetch_one(pool)
        .await
        .expect("exactly one account")
    }

    #[tokio::test]
    async fn an_empty_database_gets_the_configured_admin_once() {
        let db = TestDb::new().await.unwrap();
        let chosen = "Str0ng!Passphrase";
        let seeded = first_admin(db.pool(), "joe", Some(chosen.into()), 5)
            .await
            .unwrap();
        assert_eq!(
            seeded,
            Some(Seeded {
                username: "joe".into(),
                generated: None
            })
        );
        let (username, role, hash, active, forced) = admin(db.pool()).await;
        assert_eq!((username.as_str(), role.as_str()), ("joe", "admin"));
        assert!(password::verify_password(chosen, &hash));
        assert_eq!((active, forced), (1, 0));

        let again = first_admin(db.pool(), "other", Some(chosen.into()), 6)
            .await
            .unwrap();
        assert_eq!(again, None);
        assert_eq!(admin(db.pool()).await.0, "joe");
    }

    #[tokio::test]
    async fn a_missing_or_weak_password_is_generated_and_has_to_be_changed() {
        for chosen in [None, Some("weak".to_owned())] {
            let db = TestDb::new().await.unwrap();
            let seeded = first_admin(db.pool(), "admin", chosen, 5)
                .await
                .unwrap()
                .expect("seeded");
            let generated = seeded.generated.expect("a generated password");
            assert!(password::validate(&generated, "admin").is_empty());
            let (_, _, hash, _, forced) = admin(db.pool()).await;
            assert!(password::verify_password(&generated, &hash));
            assert_eq!(forced, 1);
        }
    }
}
