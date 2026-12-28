//! What a file op checks in with before it touches a file: the live database it
//! must stay off ([`LiveFiles`]), and the locks that give one file one change at a
//! time. Clients send tool calls in parallel and agents share files, and an edit is
//! a read, then a rename: two at once would each drop what the other wrote.
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard};

use super::sys::blocking;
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
    pub resolved: Resolved,
    _held: Held,
}

/// Where a path led when it was looked up. A change goes to `file` in all its steps,
/// whatever happens to the links on the way there, and asks before the last one
/// whether that is still where the path leads.
#[derive(Debug, Clone)]
pub(super) struct Resolved {
    path: PathBuf,
    /// Without a symlink in it.
    pub file: PathBuf,
    name: Name,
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
        let named = PathBuf::from(path);
        let resolved = blocking(move || Resolved::from(named))
            .await
            .and_then(|resolved| resolved)
            .map_err(io_err(op, path))?;
        let held = self.lock(BTreeSet::from([resolved.name.clone()])).await;
        Ok(Target {
            op,
            path,
            resolved,
            _held: held,
        })
    }

    /// Hold `paths` as they are named: a final symlink is itself, not its target.
    pub(super) async fn hold<const N: usize>(&self, paths: [&Path; N]) -> Result<Held> {
        let paths = paths.map(Path::to_path_buf);
        let name = |path: &PathBuf| locate(path).map(|(_, name)| name);
        let names = move || paths.iter().map(name).collect::<Result<_>>();
        let names = blocking(names).await??;
        Ok(self.lock(names).await)
    }

    /// Sorted and unique: ops that share two files take them in the same order, so they
    /// can't each hold what the other waits for, nor one wait for itself.
    async fn lock(&self, names: BTreeSet<Name>) -> Held {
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
        Held { _locks: held }
    }
}

// The rest blocks: one look at the filesystem, for `blocking` steps.

impl Resolved {
    fn from(path: PathBuf) -> Result<Self> {
        let end = follow_symlinks(&path)?;
        let (dir, name) = locate(&end)?;
        let mut file = dir.join(&name.2);
        let spelled = end.as_os_str().as_bytes();
        if spelled.ends_with(b"/") || spelled.ends_with(b"/.") {
            // It names a directory, which `Path` forgets: put back, so that it fails
            // for a file.
            file.push("");
        }
        Ok(Self { path, file, name })
    }

    /// Whether the path still leads to `file`.
    pub(super) fn is_current(&self) -> Result<bool> {
        match Self::from(self.path.clone()) {
            Ok(now) => Ok(now.name == self.name),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// Whether both describe the very same file, unchanged. Every write, truncation or
/// chmod moves the ctime, which (unlike the mtime) nobody can set back; a file
/// replaced by a rename has another inode.
pub(super) fn is_unchanged(read: &Metadata, now: &Metadata) -> bool {
    let version = |m: &Metadata| (m.dev(), m.ino(), m.size(), m.ctime(), m.ctime_nsec());
    version(read) == version(now)
}

/// The directory `path` is in, without a symlink in it, and the name that makes. The
/// name is that of the directory returned, not of a second look at `path`, which a
/// link repointed in between would lead elsewhere.
fn locate(path: &Path) -> Result<(PathBuf, Name)> {
    let (dir, file) = match (path.parent(), path.file_name()) {
        (Some(dir), Some(file)) if dir.as_os_str().is_empty() => (Path::new("."), file),
        (Some(dir), Some(file)) => (dir, file),
        // `/` or `..`: a directory, which the op goes on to refuse.
        _ => (path, OsStr::new("")),
    };
    let dir = dir.canonicalize()?;
    let meta = dir.metadata()?;
    Ok((dir, (meta.dev(), meta.ino(), file.to_os_string())))
}

/// Resolve a chain of symlinks at `path` to the path they finally name — which
/// may not exist yet (a dangling link is written *through*, as `fs::write` did).
/// A non-link or missing path resolves to itself.
fn follow_symlinks(path: &Path) -> Result<PathBuf> {
    let mut p = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match p.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                let link = p.read_link()?;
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
    Err(Error::from_raw_os_error(libc::ELOOP))
}

#[cfg(test)]
mod tests;
