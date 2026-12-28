//! `edit`: replace an exact string in a text file, so changing one line doesn't
//! take reading and rewriting all of it.
use tokio::io::AsyncReadExt;

use super::guards::FileGuards;
use super::open::open_regular;
use super::write::replace;
use super::{FileError, FileOutcome, io_err};

/// Largest file `edit` takes, before and after the edit: both texts are held in
/// memory, and `replace_all` multiplies `new` by the number of matches.
pub(in crate::tools) const MAX_EDIT_BYTES: usize = 8 * 1024 * 1024;

/// Replace `old` (never empty) with `new` in `path`: its one occurrence, or with
/// `all` every one, left to right, each starting after the one before it ends.
/// Written as `write` does it — atomically, keeping who may access it, through a
/// symlink. Other changes made through this server wait from the read to the
/// rename; one made around it is refused, not overwritten (but see [`replace`]).
pub async fn edit(
    guards: &FileGuards,
    path: &str,
    old: &str,
    new: &str,
    all: bool,
) -> Result<FileOutcome, FileError> {
    let target = guards.hold_target("edit", path).await?;
    let (file, read_from) = open_regular(&guards.live, "edit", path, &target.resolved.file).await?;
    let text = read_text(file, path).await?;
    let replacements = text.matches(old).count();
    if replacements == 0 {
        return Err(FileError::TextNotFound {
            path: path.to_string(),
            crlf: old.contains('\n') && !old.contains('\r') && text.contains("\r\n"),
        });
    }
    // `matches` skips an occurrence that overlaps the one before it; the first and
    // the last are the same only if there is one.
    if !all && text.find(old) != text.rfind(old) {
        return Err(FileError::TextNotUnique {
            path: path.to_string(),
            at_least: replacements.max(2),
        });
    }
    let kept = text.len() - replacements * old.len();
    if replacements.saturating_mul(new.len()) > MAX_EDIT_BYTES.saturating_sub(kept) {
        return Err(too_large(path));
    }
    let text = text.replace(old, new);
    replace(&guards.live, &target, &text, Some(&read_from)).await?;
    Ok(FileOutcome::Edited {
        path: path.to_string(),
        replacements,
    })
}

/// The whole file as text. Invalid UTF-8 is refused: writing back a lossy
/// conversion would corrupt every byte it didn't understand.
async fn read_text(file: tokio::fs::File, path: &str) -> Result<String, FileError> {
    let mut bytes = Vec::new();
    // One byte past the limit tells "too large" without trusting the stat size.
    file.take(MAX_EDIT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(io_err("edit", path))?;
    if bytes.len() > MAX_EDIT_BYTES {
        return Err(too_large(path));
    }
    String::from_utf8(bytes).map_err(|_| FileError::NotUtf8 {
        path: path.to_string(),
    })
}

fn too_large(path: &str) -> FileError {
    FileError::TooLargeToEdit {
        path: path.to_string(),
    }
}

#[cfg(test)]
mod tests;
