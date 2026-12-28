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
        Err(taken @ DbError::Exists(_)) => Err(NotDone(taken.to_string()).into()),
        Err(error) => Err(error.into()),
    }
}
