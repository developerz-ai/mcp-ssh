//! `write` and `append`, and the atomic replacement `write` and `edit` share.
use std::fs::Metadata;
use std::io::{ErrorKind, Write};
use std::path::Path;

use tokio::{fs, io::AsyncWriteExt};

use super::access::keep_access;
use super::guards::{FileGuards, Resolved, Target, is_unchanged};
use super::open::{keep_off, open_append, temp_sibling};
use super::sys::blocking;
use super::{FileError, FileOutcome, ensure_parent, io_err};
use crate::db::LiveFiles;

/// Give `path` the whole new `content`, creating it and its parents if absent.
pub async fn write(
    guards: &FileGuards,
    path: &str,
    content: &str,
) -> Result<FileOutcome, FileError> {
    ensure_parent(path).await?;
    let target = guards.hold_target("write", path).await?;
    replace(&guards.live, &target, content, None).await?;
    Ok(FileOutcome::Wrote {
        path: path.to_string(),
        bytes: content.len(),
    })
}

/// Replace the target's content atomically: write a temp sibling, fsync, rename
/// over. Truncate-then-write left an empty `.env` behind on ENOSPC or a crash; now
/// the old content stays until the new is fully on disk. An existing file keeps its
/// mode, group and ACL, and an existing symlink keeps pointing at its target, whose
/// content is what changes. (A rename gives the path a new inode: hard links to
/// the old one keep the old content — the accepted cost of atomicity.) A device,
/// FIFO or socket is refused: the rename would put a plain file in its place. So
/// is a file of the live database.
///
/// Nothing is written if the path has come to lead to another file, or if the target
/// is no longer, untouched, the `read_from` that `content` was derived from. Without
/// a `read_from`, new content there is replaced like the old. Every other change made
/// through this server waits for the target; a program that bypasses it (a `bash`
/// command, say) does not, and what it does between that last look and the rename
/// right after goes unseen: rename(2) has no compare-and-swap.
pub(super) async fn replace(
    live: &LiveFiles,
    target: &Target<'_>,
    content: &str,
    read_from: Option<&Metadata>,
) -> Result<(), FileError> {
    let (op, path) = (target.op, target.path);
    let swap = Swap {
        live: live.clone(),
        op,
        path: path.to_string(),
        target: target.resolved.clone(),
        read_from: read_from.cloned(),
    };
    let (existing, swap) = blocking(move || (swap.existing(), swap))
        .await
        .map_err(io_err(op, path))?;
    let existed = existing?.is_some();
    let (tmp, mut out) = temp_sibling(&target.resolved.file, existed)
        .await
        .map_err(io_err(op, path))?;
    let replaced = async {
        out.write_all(content.as_bytes())
            .await
            .map_err(io_err(op, path))?;
        out.sync_all().await.map_err(io_err(op, path))?;
        let tmp = tmp.clone();
        blocking(move || swap.commit(&tmp, existed))
            .await
            .map_err(io_err(op, path))?
    }
    .await;
    if replaced.is_err() {
        // Best effort: what gets reported is why there was no rename.
        let _ = fs::remove_file(&tmp).await;
    }
    replaced
}

/// One replacement, for the steps of it that block.
struct Swap {
    live: LiveFiles,
    op: &'static str,
    path: String,
    target: Resolved,
    read_from: Option<Metadata>,
}

impl Swap {
    /// What is at the target now, if that may be replaced.
    fn existing(&self) -> Result<Option<Metadata>, FileError> {
        match self.target.file.metadata() {
            Ok(meta) if !meta.is_file() && !meta.is_dir() => Err(FileError::NotRegularFile {
                path: self.path.clone(),
            }),
            Ok(meta) => {
                keep_off(&self.live, self.op, &self.path, &meta)?;
                Ok(Some(meta))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io_err(self.op, &self.path)(e)),
        }
    }

    /// Put `tmp` in the target's place, open to whom the file there is open to by now,
    /// not when the change began. In one step: nothing comes between the look and the
    /// rename but the kernel.
    fn commit(&self, tmp: &Path, existed: bool) -> Result<(), FileError> {
        let (op, path, file) = (self.op, &self.path, &self.target.file);
        if !self.target.is_current().map_err(io_err(op, path))? {
            return Err(changed_meanwhile(path));
        }
        match self.existing()? {
            Some(now) => {
                if let Some(read_from) = &self.read_from
                    && !is_unchanged(read_from, &now)
                {
                    return Err(changed_meanwhile(path));
                }
                keep_access(op, path, file, &now, tmp)?;
            }
            // Deleted: there is no telling any more who may read it.
            None if existed || self.read_from.is_some() => return Err(changed_meanwhile(path)),
            None => {}
        }
        std::fs::rename(tmp, file).map_err(io_err(op, path))
    }
}

fn changed_meanwhile(path: &str) -> FileError {
    FileError::ChangedMeanwhile {
        path: path.to_string(),
    }
}

/// Add `content` at the end of `path`, creating it and its parents if absent.
pub async fn append(
    guards: &FileGuards,
    path: &str,
    content: &str,
) -> Result<FileOutcome, FileError> {
    ensure_parent(path).await?;
    // An `edit` that has already read the file would drop what is added now.
    let target = guards.hold_target("append to", path).await?;
    let (live, resolved) = (guards.live.clone(), target.resolved.clone());
    let (named, added) = (path.to_string(), content.to_string());
    blocking(move || {
        if !resolved.is_current().map_err(io_err("append to", &named))? {
            return Err(changed_meanwhile(&named));
        }
        open_append(&live, "append to", &named, &resolved.file)?
            .write_all(added.as_bytes())
            .map_err(io_err("append to", &named))
    })
    .await
    .map_err(io_err("append to", path))??;
    Ok(FileOutcome::Appended {
        path: path.to_string(),
        bytes: content.len(),
    })
}
