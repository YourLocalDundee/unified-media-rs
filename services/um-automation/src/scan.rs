//! Telling the library scanner to look at a directory now.
//!
//! A seam, like [`crate::notify`]. The `library-scan` job finds new files on its own, but only
//! every fifteen minutes, and the importer tells people their title is available as soon as it is
//! placed. [`Library`] gives what was just placed its rows straight away, as the reference's
//! `scanPath` does.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;
use tracing::warn;
use um_db::SqlitePool;

/// How long the client is given to finish moving files after it has answered the move. The
/// reference's two seconds.
pub const SETTLE: Duration = Duration::from_secs(2);

/// Something that can index a directory on request.
#[async_trait]
pub trait LibraryScanner: Send + Sync {
    /// Best-effort by contract: a scanner that cannot be reached must not fail an import that has
    /// already put the files where they belong.
    async fn scan(&self, path: &Path);
}

/// Adds the directory's files to the library. What it cannot read yet, the `library-scan` job
/// picks up later.
pub struct Library {
    pub pool: SqlitePool,
    pub roots: Vec<PathBuf>,
    pub duration: Arc<dyn um_library::scanner::Duration>,
    /// Waited before looking; see [`SETTLE`].
    pub settle: Duration,
}

#[async_trait]
impl LibraryScanner for Library {
    async fn scan(&self, path: &Path) {
        tokio::time::sleep(self.settle).await;
        if let Err(err) =
            um_library::scanner::scan_dir(&self.pool, &self.roots, self.duration.as_ref(), path)
                .await
        {
            warn!(path = %path.display(), error = %err, "could not index what was just placed");
        }
    }
}

/// Records what it was asked to scan, for tests.
#[derive(Debug, Default, Clone)]
pub struct Recorded(Arc<Mutex<Vec<String>>>);

impl Recorded {
    pub async fn scanned(&self) -> Vec<String> {
        self.0.lock().await.clone()
    }
}

#[async_trait]
impl LibraryScanner for Recorded {
    async fn scan(&self, path: &Path) {
        self.0
            .lock()
            .await
            .push(path.to_string_lossy().into_owned());
    }
}
