//! What a file op checks in with before it touches a file: the live database it
//! must stay off ([`LiveFiles`]), and the locks that give one file one change at a
//! time. Clients send tool calls in parallel and agents share files, and an edit is
//! a read, then a rename: two at once would each drop what the other wrote.
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::io::Result;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::fs;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::{FileError, io_err};
use crate::db::LiveFiles;

/// Symlink hops followed before giving up — the kernel's own ELOOP limit.
const MAX_SYMLINK_HOPS: usize = 40;

/// Clones share the locks: one value serves every session.
#[derive(Debug, Clone, Default)]
pub struct FileGuards {
    pub(super) live: LiveFiles,
    /// One lock per file being changed or waited for. A lock of its own keeps a
    /// change stuck on a dead mount from holding up any other file.
    locks: Arc<Mutex<HashMap<Name, Arc<Mutex<()>>>>>,
}

/// A file by the device and inode of its directory and its name in there: the same
/// through any symlinked directory, bind mount or `..`. Not by its own inode, which
/// every replacement changes.
type Name = (u64, u64, OsString);

/// Files no other change made through this server can touch until this is dropped.
#[derive(Debug)]
pub(super) struct Held {
    _locks: Vec<OwnedMutexGuard<()>>,
}

/// The file the agent's `path` leads to, held for `op` to change.
#[derive(Debug)]
pub(super) struct Target<'a> {
    pub op: &'static str,
    /// As the agent named it, for messages.
    pub path: &'a str,
    /// With final symlinks followed.
    pub file: PathBuf,
    _held: Held,
}

impl FileGuards {
    pub fn new(live: LiveFiles) -> Self {
        Self {
            live,
            locks: Arc::default(),
        }
    }

    /// Hold the file `path` leads to, so that a symlink and its target share a lock.
    /// The file may not exist yet; its directory must.
    pub(super) async fn hold_target<'a>(
        &self,
        op: &'static str,
        path: &'a str,
    ) -> std::result::Result<Target<'a>, FileError> {
        let file = follow_symlinks(Path::new(path))
            .await
            .map_err(io_err(op, path))?;
        let held = self.hold([&file]).await.map_err(io_err(op, path))?;
        Ok(Target {
            op,
            path,
            file,
            _held: held,
        })
    }

    /// Hold `paths` as they are named: a final symlink is itself, not its target.
    pub(super) async fn hold<const N: usize>(&self, paths: [&Path; N]) -> Result<Held> {
        // Sorted and unique: ops that share two files take them in the same order, so
        // they can't each hold what the other waits for, nor one wait for itself.
        let mut names = BTreeSet::new();
        for path in paths {
            names.insert(name(path).await?);
        }
        let mut held = Vec::with_capacity(names.len());
        for name in names {
            let lock = {
                let mut locks = self.locks.lock().await;
                // Whoever holds or awaits a lock has a clone of it, made in here.
                locks.retain(|_, lock| Arc::strong_count(lock) > 1);
                locks.entry(name).or_default().clone()
            };
            held.push(lock.lock_owned().await);
        }
        Ok(Held { _locks: held })
    }
}

async fn name(path: &Path) -> Result<Name> {
    let (dir, file) = match (path.parent(), path.file_name()) {
        (Some(dir), Some(file)) if dir.as_os_str().is_empty() => (Path::new("."), file),
        (Some(dir), Some(file)) => (dir, file),
        // `/` or `..`: a directory, which the op goes on to refuse.
        _ => (path, OsStr::new("")),
    };
    let dir = fs::metadata(dir).await?;
    Ok((dir.dev(), dir.ino(), file.to_os_string()))
}

/// Resolve a chain of symlinks at `path` to the path they finally name — which
/// may not exist yet (a dangling link is written *through*, as `fs::write` did).
/// A non-link or missing path resolves to itself.
async fn follow_symlinks(path: &Path) -> std::io::Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&p).await {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = fs::read_link(&p).await?;
                // `join` keeps an absolute link as-is and anchors a relative one
                // at the link's own directory, as the kernel does.
                p = match p.parent() {
                    Some(dir) => dir.join(link),
                    None => link,
                };
            }
            _ => return Ok(p),
        }
    }
    Err(std::io::Error::from_raw_os_error(libc::ELOOP))
}

#[cfg(test)]
mod tests;
