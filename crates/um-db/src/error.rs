use std::borrow::Cow;

/// Every failure this crate can return. Services convert into their own error type at the handler
/// boundary rather than leaking `sqlx::Error` through the stack.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// Query, connection or decode failure from sqlx.
    #[error("database query failed: {0}")]
    Query(#[from] sqlx::Error),

    /// A migration failed to apply, or the applied set does not match the files on disk.
    #[error("migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    /// The configured database path or URL could not be parsed.
    #[error("invalid database location {location:?}: {source}")]
    InvalidLocation {
        location: String,
        #[source]
        source: sqlx::Error,
    },

    /// The database is behind the compiled-in migration set.
    #[error("database is missing migrations: {versions:?}")]
    PendingMigrations { versions: Vec<i64> },

    /// A row that the caller required was not there.
    #[error("{entity} not found: {key}")]
    NotFound {
        entity: &'static str,
        key: Cow<'static, str>,
    },
}

impl DbError {
    /// Build a [`DbError::NotFound`] without the caller having to spell out the `Cow`.
    pub fn not_found(entity: &'static str, key: impl Into<Cow<'static, str>>) -> Self {
        DbError::NotFound {
            entity,
            key: key.into(),
        }
    }

    /// True when the underlying failure is a unique-constraint violation. The grab pipeline relies
    /// on this: duplicate prevention is an insert that is allowed to lose the race.
    pub fn is_unique_violation(&self) -> bool {
        match self {
            DbError::Query(sqlx::Error::Database(e)) => e.is_unique_violation(),
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, DbError>;
