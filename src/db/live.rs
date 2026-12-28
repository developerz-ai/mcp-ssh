//! Which files on disk are this server's live database. Ask before this process
//! opens, replaces or removes a file somebody else named.
//!
//! SQLite marks a database as in use with POSIX locks, and a process loses all of
//! its locks on a file when it closes *any* descriptor of it. So one read of the
//! database in here makes it look abandoned: the next process to close it deletes
//! the WAL this server still writes to, and from then on the two see different
//! databases (`mcp-ssh sessions --revoke` succeeds, the token keeps working).
use std::fs::Metadata;
use std::io::{ErrorKind, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::sibling;

/// The database, its `-wal` and its `-shm`; none for an in-memory one.
#[derive(Debug, Clone, Default)]
pub struct LiveFiles {
    paths: Arc<[PathBuf]>,
}

impl LiveFiles {
    /// The files of the open database at `path`. SQLite resolves symlinks before it
    /// names the `-wal` and `-shm`, so this does too.
    pub(super) fn of(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let (wal, shm) = (sibling(&path, "-wal"), sibling(&path, "-shm"));
        Ok(Self {
            paths: Arc::new([path, wal, shm]),
        })
    }

    /// Whether `meta` describes one of the files, or a directory that holds them.
    ///
    /// `meta` must come from a stat: opening the file to ask already does the harm.
    /// Compared by device and inode, so a link, a bind mount or a `..` hides nothing,
    /// and looked up on each call, because `-wal` and `-shm` come and go. It blocks
    /// on a few stats, rather than await them: whoever asks about a descriptor must
    /// not be dropped before it has the answer.
    pub fn include(&self, meta: &Metadata) -> Result<bool> {
        // A file can only be one of the paths; a directory, only above them.
        let depth = if meta.is_dir() { usize::MAX } else { 1 };
        for path in self.paths.iter() {
            for path in path.ancestors().take(depth) {
                match std::fs::metadata(path) {
                    Ok(live) if (live.dev(), live.ino()) == (meta.dev(), meta.ino()) => {
                        return Ok(true);
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
