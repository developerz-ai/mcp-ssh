//! `write` and `append`, and the atomic replacement `write` and `edit` share.
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use tokio::{fs, io::AsyncWriteExt};

use super::access::keep_access;
use super::guards::{FileGuards, Target};
use super::open::{open_append, refuse_live, temp_sibling};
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
/// `read_from` is the file `content` was derived from: if the target is no longer
/// that file, untouched, nothing is written. Every other change made through this
/// server waits for the target; a program that bypasses it (a `bash` command, say)
/// does not, and what it writes between that last look and the rename right after
/// is lost: rename(2) has no compare-and-swap.
pub(super) async fn replace(
    live: &LiveFiles,
    target: &Target<'_>,
    content: &str,
    read_from: Option<&Metadata>,
) -> Result<(), FileError> {
    let Target { op, path, file, .. } = target;
    let existing = match fs::metadata(file).await {
        Ok(meta) if !meta.is_file() && !meta.is_dir() => {
            return Err(FileError::NotRegularFile {
                path: path.to_string(),
            });
        }
        Ok(meta) => {
            refuse_live(live, op, path, &meta).await?;
            Some(meta)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(op, path)(e)),
    };
    let (tmp, mut out) = temp_sibling(file, existing.is_some())
        .await
        .map_err(io_err(op, path))?;
    let renamed = async {
        out.write_all(content.as_bytes()).await?;
        out.sync_all().await?;
        if let Some(existing) = existing {
            keep_access(file, &existing, &tmp).await?;
        }
        if let Some(read_from) = read_from
            && !is_unchanged(file, read_from).await?
        {
            return Ok(false);
        }
        fs::rename(&tmp, file).await?;
        Ok(true)
    }
    .await;
    if !matches!(renamed, Ok(true)) {
        // Best effort: what gets reported is why there was no rename.
        let _ = fs::remove_file(&tmp).await;
    }
    match renamed {
        Ok(true) => Ok(()),
        Ok(false) => Err(FileError::ChangedMeanwhile {
            path: path.to_string(),
        }),
        Err(e) => Err(io_err(op, path)(e)),
    }
}

/// Whether `path` still names the very file `read_from` describes. Every write,
/// truncation or chmod moves the ctime, which (unlike the mtime) nobody can set
/// back; a file replaced by a rename has another inode.
async fn is_unchanged(path: &Path, read_from: &Metadata) -> std::io::Result<bool> {
    let version = |m: &Metadata| (m.dev(), m.ino(), m.size(), m.ctime(), m.ctime_nsec());
    match fs::metadata(path).await {
        Ok(now) => Ok(version(&now) == version(read_from)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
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
    let _held = guards.hold_target("append to", path).await?;
    let mut f = open_append(&guards.live, "append to", path).await?;
    f.write_all(content.as_bytes())
        .await
        .map_err(io_err("append to", path))?;
    // Flush before returning so a follow-up read is guaranteed to see the bytes.
    f.flush().await.map_err(io_err("append to", path))?;
    Ok(FileOutcome::Appended {
        path: path.to_string(),
        bytes: content.len(),
    })
}
