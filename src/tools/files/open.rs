//! The only place the file ops open a file (a test holds them to it), so that none
//! can open the server's live database: closing it again would drop the locks that
//! keep other processes from deleting its WAL (see [`LiveFiles`]).
use std::fs::{Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::fd::IntoRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use tokio::fs::{self, File};

use super::sys::blocking;
use super::{FileError, io_err};
use crate::db::LiveFiles;

/// Open `file` to read it for `op`, `path` being what the agent called it; its
/// metadata comes along, as it was before a byte was read.
pub(super) async fn open_regular(
    live: &LiveFiles,
    op: &'static str,
    path: &str,
    file: &Path,
) -> Result<(File, Metadata), FileError> {
    let (live, named, file) = (live.clone(), path.to_string(), file.to_path_buf());
    let (file, meta) = blocking(move || {
        let how = &mut OpenOptions::new();
        open(&live, op, &named, &file, how.read(true))
    })
    .await
    .map_err(io_err(op, path))??;
    Ok((File::from_std(file), meta))
}

/// Open `file` to add to its end, creating it if absent. Blocks.
pub(super) fn open_append(
    live: &LiveFiles,
    op: &'static str,
    path: &str,
    file: &Path,
) -> Result<std::fs::File, FileError> {
    let how = &mut OpenOptions::new();
    let (file, _) = open(live, op, path, file, how.create(true).append(true))?;
    Ok(file)
}

/// Open `file` as `how` says if it is a regular file, and not one of the live
/// database — asked of a stat first: for the database a descriptor is already too
/// late, and opening a FIFO or device can have effects of its own. Asked again of
/// the *opened* fd, which nobody can swap.
///
/// Blocking on purpose: with an await between the open and the verdict on the
/// descriptor, a request dropped there would close it unasked.
fn open(
    live: &LiveFiles,
    op: &'static str,
    path: &str,
    file: &Path,
    how: &mut OpenOptions,
) -> Result<(std::fs::File, Metadata), FileError> {
    match file.metadata() {
        Ok(meta) => check(live, op, path, &meta)?,
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(op, path)(e)),
    }
    let file = how
        // A blocking open of a FIFO waits for its other end, forever if none comes.
        .custom_flags(libc::O_NONBLOCK)
        .open(file)
        .map_err(io_err(op, path))?;
    let meta = file.metadata().map_err(io_err(op, path))?;
    if let Err(refused) = check(live, op, path, &meta) {
        if meta.is_file() {
            // `path` came to name the database after the stat. Closing the descriptor
            // is what would do the harm, so it stays open for good.
            let _ = file.into_raw_fd();
        }
        return Err(refused);
    }
    Ok((file, meta))
}

/// Accept only a regular file that is not the live database's. A device or FIFO
/// never ends (`/dev/zero`), never starts, or takes only part of a write.
fn check(live: &LiveFiles, op: &'static str, path: &str, meta: &Metadata) -> Result<(), FileError> {
    if meta.is_dir() {
        return Err(FileError::IsDirectory {
            path: path.to_string(),
        });
    }
    if !meta.is_file() {
        return Err(FileError::NotRegularFile {
            path: path.to_string(),
        });
    }
    keep_off(live, op, path, meta)
}

/// Refuse to touch what `meta` describes if it is, or holds, the live database.
/// For an op that opens nothing but would replace, move or delete it: the server
/// would carry on with files no longer there, and lose every login and job in them
/// at its next start.
pub(super) async fn refuse_live(
    live: &LiveFiles,
    op: &'static str,
    path: &str,
    meta: &Metadata,
) -> Result<(), FileError> {
    let (live, named, meta) = (live.clone(), path.to_string(), meta.clone());
    blocking(move || keep_off(&live, op, &named, &meta))
        .await
        .map_err(io_err(op, path))?
}

/// [`refuse_live`] from within a blocking step.
pub(super) fn keep_off(
    live: &LiveFiles,
    op: &'static str,
    path: &str,
    meta: &Metadata,
) -> Result<(), FileError> {
    if live.include(meta).map_err(io_err(op, path))? {
        return Err(FileError::LiveDatabase {
            path: path.to_string(),
        });
    }
    Ok(())
}

/// Create a fresh, exclusively-owned temp file next to `target` (same directory,
/// so the final rename stays on one filesystem and is atomic), under its real path:
/// a directory symlink repointed meanwhile must not hide it from its cleanup.
/// `private`: start it `0600` because the caller will chmod it to a preserved mode;
/// otherwise it gets the default mode (umask applies), as a newly created file would.
pub(super) async fn temp_sibling(target: &Path, private: bool) -> std::io::Result<(PathBuf, File)> {
    let dir = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let dir = fs::canonicalize(dir).await?;
    let name = target
        .file_name()
        .ok_or_else(|| std::io::Error::from(ErrorKind::InvalidInput))?
        .to_string_lossy();
    loop {
        let tmp = dir.join(format!(
            ".{name}.mcp-ssh-{:016x}.tmp",
            rand::random::<u64>()
        ));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        if private {
            opts.mode(0o600);
        }
        match opts.open(&tmp).await {
            Ok(file) => return Ok((tmp, file)),
            // A 64-bit random collision: just draw again.
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}
