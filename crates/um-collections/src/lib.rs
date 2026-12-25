//! Monitored collections: following a franchise so its films arrive on their own.
//!
//! Ported from `app/src/lib/automation/collections.ts`. Once a day every enabled collection is read
//! back from TMDB and any film not yet in that collection's ledger is added to `monitored_items` as
//! a long-term monitored movie.
//!
//! **The ledger is the point.** `collection_items` records what a collection has already put in the
//! library, and a film in it is never added again — not even once the user has deleted the item.
//! Re-adding something somebody removed on purpose is worse than missing a sequel, and without the
//! ledger every sync would do exactly that.
//!
//! Everything a collection adds goes in as a long-term monitored item, so the 48-hour auto-delete
//! window that quick requests carry never applies to one.
//!
//! ### Why this is a crate rather than part of `um-automation`
//!
//! Two callers run this: the daily job in `um-automation`, and `POST /api/admin/collections/{id}/sync`
//! in `um-api` when an admin does not want to wait for tomorrow. A service cannot depend on
//! another service, and a second implementation of the ledger rules would drift from the first —
//! which is the argument that moved the grab pipeline into `um-grab`, applied again.

use std::collections::HashSet;

use tracing::{info, warn};
use um_clients::tmdb::TmdbClient;
use um_db::queries::collections::MonitoredCollection;
use um_db::writes::monitored_items::NewItem;
use um_db::{queries, writes, SqlitePool};

/// Read the year out of a TMDB release date, which is `YYYY-MM-DD` or missing.
///
/// A malformed date is no year rather than a guess: the year is only a display and search hint, and
/// a wrong one is worse than none.
pub fn release_year(release_date: Option<&str>) -> Option<i64> {
    // `get`, since a slice through the middle of a character panics.
    release_date?.get(..4)?.parse::<i64>().ok()
}

/// What one collection's sync did.
///
/// `error` is `Some` when TMDB could not be read. It is carried rather than raised because both
/// callers need it and neither wants an exception: the job logs it and moves to the next
/// collection, and the admin route answers 502 with the message on it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncOutcome {
    pub added: u64,
    pub error: Option<String>,
}

/// Sync one collection.
///
/// A TMDB failure is recorded on the row as well as returned: the admin page is where anyone looks
/// when a franchise stops picking up its sequels, and "the collection was deleted" and "TMDB was
/// down" both need to be visible there after the request that saw it has gone.
pub async fn sync_one(
    pool: &SqlitePool,
    tmdb: &TmdbClient,
    collection: &MonitoredCollection,
    now_ms: i64,
) -> anyhow::Result<SyncOutcome> {
    let details = match tmdb.collection(collection.tmdb_collection_id).await {
        Ok(details) => details,
        Err(err) => {
            let message = format!(
                "TMDB collection {} could not be read: {err}",
                collection.tmdb_collection_id
            );
            warn!(collection = %collection.name, error = %message, "collection sync failed");
            writes::collections::record_sync_error(pool, collection.id, now_ms, &message).await?;
            return Ok(SyncOutcome {
                added: 0,
                error: Some(message),
            });
        }
    };

    let mut known: HashSet<i64> = queries::collections::ledger(pool, collection.id)
        .await?
        .into_iter()
        .collect();

    let mut added = 0;
    for part in &details.parts {
        if known.contains(&part.id) {
            continue;
        }
        let year = release_year(part.release_date.as_deref());
        writes::monitored_items::create(
            pool,
            &NewItem {
                media_type: "movie",
                title: &part.title,
                tmdb_id: Some(part.id),
                year,
                quality_profile_id: collection.quality_profile_id,
                scope_type: "movie",
                // A movie has one scope and `compute_scope_key` always answers `movie` for it.
                scope_key: "movie",
                // A collection import narrows nothing and constrains nothing.
                ..Default::default()
            },
            now_ms,
        )
        .await?;
        // Ledgered whether or not this call was the one that inserted the item: the collection has
        // dealt with this film either way, and the alternative is reconsidering it every day.
        writes::collections::remember(pool, collection.id, part.id, now_ms).await?;
        // Kept in step with the row, so a collection that lists the same film twice adds it once.
        known.insert(part.id);
        added += 1;
    }

    writes::collections::record_sync(pool, collection.id, now_ms, added as i64).await?;
    if added > 0 {
        info!(
            collection = %collection.name,
            added,
            total = details.parts.len(),
            "collection sync added new films"
        );
    }
    Ok(SyncOutcome { added, error: None })
}

/// Sync every enabled collection, returning how many films were added in total.
///
/// One collection failing does not stop the rest: a franchise TMDB has trouble with must not hold
/// up the others until tomorrow.
pub async fn sync_all(pool: &SqlitePool, tmdb: &TmdbClient, now_ms: i64) -> anyhow::Result<u64> {
    let collections = queries::collections::enabled(pool).await?;
    let mut total = 0;
    for collection in collections {
        match sync_one(pool, tmdb, &collection, now_ms).await {
            Ok(outcome) => total += outcome.added,
            Err(err) => warn!(
                collection = %collection.name,
                error = %err,
                "collection sync errored; continuing with the rest"
            ),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::release_year;

    #[test]
    fn a_release_date_gives_up_its_year() {
        assert_eq!(release_year(Some("2016-11-11")), Some(2016));
        assert_eq!(release_year(Some("1977")), Some(1977));
    }

    #[test]
    fn a_missing_or_malformed_date_is_no_year_rather_than_a_guess() {
        assert_eq!(release_year(None), None);
        assert_eq!(release_year(Some("")), None);
        assert_eq!(release_year(Some("TBA")), None);
        assert_eq!(release_year(Some("20")), None);
        // Four bytes in is the middle of a character here.
        assert_eq!(release_year(Some("20\u{5e74}")), None);
    }
}
