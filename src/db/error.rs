//! What opening, upgrading or copying the database can refuse, worded for the operator.
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database {0} does not exist (has the server been started?)")]
    Missing(PathBuf),
    #[error(
        "database schema v{found} is newer than this binary supports (v{supported}); \
         upgrade mcp-ssh, or to roll back follow \"Roll back\" in docs/deploy.md: \
         copying the `.bak` snapshot over a database that still has its `-wal` corrupts it"
    )]
    NewerSchema { found: i64, supported: i64 },
    #[error(
        "database schema v{found} is older than this binary's (v{supported}); \
         restart the server once to migrate it"
    )]
    OlderSchema { found: i64, supported: i64 },
    #[error(
        "database left unchanged at schema v{version}: no snapshot of it could be written \
         before the upgrade; free disk space and start again, or go back to the previous release"
    )]
    Snapshot {
        version: i64,
        #[source]
        cause: Box<DbError>,
    },
    #[error("{0} already exists and is never overwritten")]
    Exists(PathBuf),
    #[error(
        "{0} is a name the database beside it uses itself: an upgrade or the server \
         could delete a backup called that; choose another name or directory"
    )]
    Reserved(PathBuf),
    #[error(
        "{0} is on a filesystem without hard links (FAT, some network mounts), where a \
         backup can't be made without risking another file; back up to a local disk and copy \
         it from there"
    )]
    NoHardLinks(PathBuf),
    #[error("database file {0}: {1}")]
    Io(PathBuf, #[source] std::io::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}
