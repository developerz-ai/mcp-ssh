//! `mcp-ssh backup <dest>`: copy the server's state while it runs.
use std::path::PathBuf;

use super::{NotDone, open_db};
use crate::db::DbError;

/// Write a consistent, owner-only copy of the database to `dest`, a new file.
pub async fn backup(dest: PathBuf) -> anyhow::Result<()> {
    match open_db()?.backup(dest.clone()).await {
        Ok(()) => {
            println!("backed up the database to {}", dest.display());
            Ok(())
        }
        // The operator's to sort out with another destination, not a fault.
        Err(refused @ (DbError::Exists(_) | DbError::Reserved(_) | DbError::NoHardLinks(_))) => {
            Err(NotDone(refused.to_string()).into())
        }
        Err(error) => Err(error.into()),
    }
}
