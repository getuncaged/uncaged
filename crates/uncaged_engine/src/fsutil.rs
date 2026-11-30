//! Writing the engine's own files (`connections.json`, `engine.json`) safely.
//!
//! Both hold API keys, and a half-written one is read as "no config", so
//! Agent Mode would silently stop using the user's model. A write therefore
//! goes to a private temporary file in the same directory and is renamed over
//! the old file only once it is complete and synced. A failed write leaves the
//! previous file as it was.

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Replace `path` with `contents`, atomically and readable only by the user.
///
/// If `path` is a symlink, its target is replaced, so a roster the user keeps
/// elsewhere (e.g. in a dotfiles repo) stays where it is.
pub(crate) fn write_private_atomic(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    // `NamedTempFile` is created exclusively, with a random name, and on Unix
    // with mode 0600. It removes itself if anything below fails.
    let mut staging = tempfile::NamedTempFile::new_in(parent)?;
    staging.write_all(contents)?;
    staging.as_file().sync_all()?;
    staging.persist(&path).map_err(|err| err.error)?;
    Ok(())
}

/// An exclusive lock on `<path>.lock`, held until the guard is dropped.
///
/// The roster is read, changed and written back as a whole. Separately
/// launched copies of the app (an installed one and a dev build, say) take
/// this lock around each change so that one can't overwrite the other's.
pub(crate) struct FileLock {
    _file: File,
}

impl FileLock {
    pub(crate) fn acquire(path: &Path) -> anyhow::Result<Self> {
        let mut lock_path = PathBuf::from(path);
        lock_path.as_mut_os_string().push(".lock");
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        file.lock()?;
        Ok(FileLock { _file: file })
    }
}

#[cfg(test)]
#[path = "fsutil_tests.rs"]
mod tests;
