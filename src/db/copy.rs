//! Consistent copies of the database file: `mcp-ssh backup`, and the snapshot kept
//! before an upgrade so a bad one can be rolled back.
//!
//! Both use `VACUUM INTO` rather than SQLite's backup API. It needs no extra cargo
//! feature, it reads in one transaction (the backup API starts over whenever another
//! process writes), and it leaves out free pages, so revoked token hashes and
//! aged-out job output do not live on in the copy.
//!
//! A copy is written under a `.partial` name, owner-only from its first byte, and
//! gets its real name in one step once complete. A process killed at any point leaves
//! at most that `.partial` file, never an empty or truncated one under the real name.
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::{DbError, sibling};

/// Pre-upgrade snapshots kept beside the database, the newest included. One is the
/// way back from the last upgrade; the other from the one before it.
const SNAPSHOTS_KEPT: usize = 2;

/// Follows the database's name in that of a snapshot still being written.
const PARTIAL_SNAPSHOT: &str = ".bak.partial";

/// Copy `conn`'s database to `dest`, which must not exist.
pub(super) fn backup(conn: &Connection, dest: &Path) -> Result<(), DbError> {
    let dest = absolute(dest)?;
    if is_reserved(conn, &dest)? {
        return Err(DbError::Reserved(dest));
    }
    // Only spares a pointless copy: the link below is the race-free refusal.
    if dest.symlink_metadata().is_ok() {
        return Err(DbError::Exists(dest));
    }
    let partial = sibling(&dest, &format!(".{}.partial", std::process::id()));
    write_copy(conn, &partial)?;
    // link(2), not rename(2): it never replaces a file, on any filesystem.
    let published = std::fs::hard_link(&partial, &dest).map_err(link_refused(&dest));
    if published.is_ok() {
        sync_dir_of(&dest);
    }
    discard(&partial); // the copy lives on as `dest`, or not at all
    published
}

/// Whether `dest` is, beside `conn`'s database, a name SQLite or an upgrade uses.
/// Directories are compared by inode, so a symlink or a `..` hides nothing.
fn is_reserved(conn: &Connection, dest: &Path) -> Result<bool, DbError> {
    let db = Path::new(conn.path().unwrap_or_default());
    let (Some(db_dir), Some(db_name)) = (db.parent(), db.file_name()) else {
        return Ok(false); // in memory
    };
    let (Some(dir), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Ok(false);
    };
    let (db_name, name) = (db_name.to_string_lossy(), name.to_string_lossy());
    let used = is_snapshot(&db_name, &name)
        || name.strip_prefix(&*db_name).is_some_and(|rest| {
            matches!(rest, "-wal" | "-shm" | "-journal") || rest.starts_with(PARTIAL_SNAPSHOT)
        });
    if !used {
        return Ok(false);
    }
    let (db_dir, dir) = (
        std::fs::metadata(db_dir).map_err(io(db_dir))?,
        std::fs::metadata(dir).map_err(io(dir))?,
    );
    Ok((db_dir.dev(), db_dir.ino()) == (dir.dev(), dir.ino()))
}

/// Why a finished copy could not be linked to `dest`. FAT, exFAT and some network
/// mounts have no hard links; every other way in either replaces a file or first shows
/// an incomplete one, so there a backup is refused.
fn link_refused(dest: &Path) -> impl FnOnce(Error) -> DbError {
    move |e| match e.raw_os_error() {
        Some(libc::EEXIST) => DbError::Exists(dest.to_path_buf()),
        Some(libc::EPERM | libc::EOPNOTSUPP | libc::ENOSYS) => {
            DbError::NoHardLinks(dest.to_path_buf())
        }
        _ => io(dest)(e),
    }
}

/// Copy the database at `db_file`, still at schema `version`, to `<db_file>.v<version>.bak`
/// and drop snapshots past [`SNAPSHOTS_KEPT`]. The caller holds the write lock, so
/// nothing changes meanwhile and no other process is in here. A snapshot of the same
/// version (from before an earlier rollback) is replaced. Symlinks are resolved first,
/// as SQLite does for its `-wal`: all of a database's files are in one directory.
pub(super) fn before_upgrade(db_file: &Path, version: i64) -> Result<PathBuf, DbError> {
    let db_file = db_file.canonicalize().map_err(io(db_file))?;
    let snapshot = sibling(&db_file, &format!(".v{version}.bak"));
    let partial = sibling(&db_file, PARTIAL_SNAPSHOT);
    discard(&partial); // left by an upgrade that was killed
    // `VACUUM` refuses to run inside the caller's transaction; a second connection
    // reads the same committed state past its lock.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(&db_file, flags)?;
    write_copy(&reader, &partial)?;
    if let Err(e) = std::fs::rename(&partial, &snapshot) {
        discard(&partial);
        return Err(io(&snapshot)(e));
    }
    sync_dir_of(&snapshot);
    if let Err(error) = prune(&db_file, &snapshot) {
        tracing::warn!(%error, "removing old database snapshots failed");
    }
    Ok(snapshot)
}

/// Remove the oldest snapshots of `db_file` until [`SNAPSHOTS_KEPT`] are left. `newest`
/// always stays: after a rollback its version can be lower than an older file's.
fn prune(db_file: &Path, newest: &Path) -> std::io::Result<()> {
    let (Some(dir), Some(name)) = (db_file.parent(), db_file.file_name()) else {
        return Ok(());
    };
    let name = name.to_string_lossy();
    let mut older = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if is_snapshot(&name, &entry.file_name().to_string_lossy()) && entry.path() != newest {
            older.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    older.sort_unstable();
    let excess = older.len().saturating_sub(SNAPSHOTS_KEPT - 1);
    for (_, path) in &older[..excess] {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Whether `name` is `<db_name>.v<N>.bak`: what `prune` deletes, `backup` refuses.
fn is_snapshot(db_name: &str, name: &str) -> bool {
    name.strip_prefix(db_name)
        .and_then(|rest| rest.strip_prefix(".v")?.strip_suffix(".bak"))
        .is_some_and(|version| version.parse::<u32>().is_ok())
}

/// Fill `partial`, a new file, with a synced copy of `conn`'s database; on failure
/// (a full disk) it is removed again.
fn write_copy(conn: &Connection, partial: &Path) -> Result<(), DbError> {
    create_new(partial)?;
    let written = vacuum_into(conn, partial);
    if written.is_err() {
        discard(partial);
    }
    written
}

/// SQLite accepts an existing target only while it is empty, and keeps its mode.
fn vacuum_into(conn: &Connection, target: &Path) -> Result<(), DbError> {
    let name = target
        .to_str()
        .ok_or_else(|| io(target)(Error::new(ErrorKind::InvalidInput, "path is not UTF-8")))?;
    conn.execute("VACUUM INTO ?1", [name])?;
    File::open(target)
        .and_then(|f| f.sync_all())
        .map_err(io(target))
}

/// Make a new name in `path`'s directory survive a power cut. Best effort, as in SQLite
/// itself: some filesystems refuse to sync a directory.
fn sync_dir_of(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
}

fn create_new(path: &Path) -> Result<(), DbError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    match opts.open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(DbError::Exists(path.to_path_buf())),
        Err(e) => Err(io(path)(e)),
    }
}

/// Remove a `.partial` file. Best effort: the caller already knows whether the copy
/// succeeded. SQLite's journal beside it is only there after a kill.
fn discard(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(sibling(path, "-journal"));
}

/// SQLite would read a relative `file:...` or `:memory:` as something else than a path.
fn absolute(path: &Path) -> Result<PathBuf, DbError> {
    std::path::absolute(path).map_err(io(path))
}

fn io(path: &Path) -> impl FnOnce(Error) -> DbError {
    move |e| DbError::Io(path.to_path_buf(), e)
}

#[cfg(test)]
mod tests;
