//! Telling the library scanner to look at a directory now.
//!
//! A seam, like [`crate::notify`]. The scanner watches the library tree and picks new files up on
//! its own, but a file placed by the importer should appear in the UI in seconds rather than
//! whenever the watcher gets to it, so the importer asks for an immediate pass.
//!
//! The real implementation lands with `um-media` in Phase 3. Until then the importer runs against
//! [`Deferred`], which places the files and lets the watcher find them — slower, and correct.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

/// Something that can index a directory on request.
#[async_trait]
pub trait LibraryScanner: Send + Sync {
    /// Best-effort by contract: a scanner that cannot be reached must not fail an import that has
    /// already put the files where they belong.
    async fn scan(&self, path: &Path);
}

/// Places the files and leaves them for the filesystem watcher.
#[derive(Debug, Default, Clone, Copy)]
pub struct Deferred;

#[async_trait]
impl LibraryScanner for Deferred {
    async fn scan(&self, _path: &Path) {}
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
