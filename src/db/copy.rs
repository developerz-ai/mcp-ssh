//! Consistent copies of the database file: `mcp-ssh backup`, and the snapshot kept
//! before an upgrade so a bad one can be rolled back.
//!
//! Both use `VACUUM INTO` rather than SQLite's backup API. It needs no extra cargo
//! feature, it reads in one transaction (the backup API starts over whenever another
//! process writes), and it leaves out free pages, so revoked token hashes and
//! aged-out job output do not live on in the copy.
//!
//! A copy is written under a `.partial` name, owner-only from its first byte, and
//! gets its real name once complete. A process killed midway leaves at most that
//! `.partial` file, never a truncated copy that looks like a good one.
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::{DbError, sibling};

/// Pre-upgrade snapshots kept beside the database, the newest included. One is the
/// way back from the last upgrade; the other from the one before it.
const SNAPSHOTS_KEPT: usize = 2;

/// Copy `conn`'s database to `dest`, which must not exist.
pub(super) fn backup(conn: &Connection, dest: &Path) -> Result<(), DbError> {
    let dest = absolute(dest)?;
    // Only spares a pointless copy: `create_new` below is the race-free refusal.
    if dest.symlink_metadata().is_ok() {
        return Err(DbError::Exists(dest));
    }
    let partial = sibling(&dest, &format!(".{}.partial", std::process::id()));
    write_copy(conn, &partial)?;
    // Claim the name first, so the rename can only replace the empty file made here.
    let published =
        create_new(&dest).and_then(|()| publish(&partial, &dest).inspect_err(|_| discard(&dest)));
    if published.is_err() {
        discard(&partial);
    }
    published
}

/// Copy the database at `db_file`, still at schema `version`, to `<db_file>.v<version>.bak`
/// and drop snapshots past [`SNAPSHOTS_KEPT`]. The caller holds the write lock, so
/// nothing changes meanwhile and no other process is in here. A snapshot of the same
/// version (from before an earlier rollback) is replaced.
pub(super) fn before_upgrade(db_file: &Path, version: i64) -> Result<PathBuf, DbError> {
    let db_file = absolute(db_file)?;
    let snapshot = sibling(&db_file, &format!(".v{version}.bak"));
    let partial = sibling(&db_file, ".bak.partial");
    discard(&partial); // left by an upgrade that was killed
    // `VACUUM` refuses to run inside the caller's transaction; a second connection
    // reads the same committed state past its lock.
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let reader = Connection::open_with_flags(&db_file, flags)?;
    write_copy(&reader, &partial)?;
    publish(&partial, &snapshot).inspect_err(|_| discard(&partial))?;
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
    let prefix = format!("{}.v", name.to_string_lossy());
    let mut older = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let is_snapshot = entry
            .file_name()
            .to_str()
            .and_then(|n| n.strip_prefix(&prefix)?.strip_suffix(".bak"))
            .is_some_and(|version| version.parse::<u32>().is_ok());
        if is_snapshot && entry.path() != newest {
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

/// Give a complete copy its real name.
fn publish(partial: &Path, dest: &Path) -> Result<(), DbError> {
    std::fs::rename(partial, dest).map_err(io(dest))?;
    // Makes the rename survive a power cut. Best effort, as in SQLite itself: some
    // filesystems refuse to sync a directory.
    if let Some(dir) = dest.parent() {
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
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

/// Best effort: whoever calls this already has the error worth reporting. SQLite's
/// journal beside a copy only outlives it when the process was killed.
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
