//! `move`: rename `src` to `dest`, never clobbering, never leaving stray
//! directories from a move that was always going to fail, and falling back to
//! copy+remove for a regular file across filesystems.
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

use tokio::fs;

use super::access::keep_access;
use super::guards::FileGuards;
use super::open::{open_regular, refuse_live, temp_sibling};
use super::{FileError, FileOutcome, c_path, ensure_parent, io_err};
use crate::db::LiveFiles;

pub async fn rename(guards: &FileGuards, src: &str, dest: &str) -> Result<FileOutcome, FileError> {
    // Every check that can fail runs before `ensure_parent`, so a doomed move
    // (missing source, dir into itself, occupied dest) creates nothing.
    let src_meta = match fs::symlink_metadata(src).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(FileError::SourceMissing {
                src: src.to_string(),
            });
        }
        Err(e) => return Err(io_err("move", src)(e)),
    };
    refuse_live(&guards.live, "move", src, &src_meta).await?;
    if src_meta.is_dir() && dest_inside(Path::new(src), Path::new(dest)).await {
        return Err(FileError::MoveIntoItself {
            src: src.to_string(),
            dest: dest.to_string(),
        });
    }
    // symlink_metadata (don't follow): a symlink at `dest` occupies the path too.
    match fs::symlink_metadata(dest).await {
        Ok(meta) if meta.is_dir() => {
            return Err(FileError::DestinationIsDirectory {
                src: src.to_string(),
                dest: dest.to_string(),
            });
        }
        Ok(_) => return Err(destination_exists(dest)),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_err("move to", dest)(e)),
    }
    ensure_parent(dest).await?;
    // From here on: an `edit` under way would leave a second file at `src`, and an
    // `append` could reach `src` after a copy has read it.
    let _held = guards
        .hold([Path::new(src), Path::new(dest)])
        .await
        .map_err(io_err("move", src))?;
    match rename_noreplace(src.into(), dest.into()).await {
        Ok(()) => {}
        // The pre-check above is advisory; this is the race-free refusal.
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return Err(destination_exists(dest)),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_across(&guards.live, src, dest).await?;
        }
        Err(e) => return Err(io_err("move", src)(e)),
    }
    Ok(FileOutcome::Moved {
        src: src.to_string(),
        dest: dest.to_string(),
    })
}

fn destination_exists(dest: &str) -> FileError {
    FileError::DestinationExists {
        dest: dest.to_string(),
    }
}

/// Cross-filesystem move of a regular file: copy into a temp sibling of `dest`
/// (same filesystem as `dest`), fsync, no-replace rename into place, then remove
/// `src`. A directory or symlink is refused typed — copying a tree (or a link's
/// target) is `mv`'s job, not this tool's.
async fn copy_across(live: &LiveFiles, src: &str, dest: &str) -> Result<(), FileError> {
    let named = fs::symlink_metadata(src)
        .await
        .map_err(io_err("move", src))?;
    if !named.is_file() {
        return Err(FileError::CrossDeviceUnsupported {
            src: src.to_string(),
            dest: dest.to_string(),
        });
    }
    let (mut input, src_meta) = open_regular(live, "move", src).await?;
    let (tmp, mut out) = temp_sibling(Path::new(dest), true)
        .await
        .map_err(io_err("move to", dest))?;
    let copied = async {
        tokio::io::copy(&mut input, &mut out).await?;
        out.sync_all().await?;
        keep_access(Path::new(src), &src_meta, &tmp).await?;
        rename_noreplace(tmp.clone(), dest.into()).await
    }
    .await;
    if let Err(e) = copied {
        // Best effort: the error being reported is the copy's, not the cleanup's.
        let _ = fs::remove_file(&tmp).await;
        return Err(match e.raw_os_error() {
            Some(libc::EEXIST) => destination_exists(dest),
            _ => io_err("move", src)(e),
        });
    }
    // `dest` now holds the full copy; a failure here leaves both — reported, so
    // the agent knows `src` still needs removing.
    fs::remove_file(src)
        .await
        .map_err(io_err("remove the moved source", src))
}

/// Whether `dest` would land at or under the directory `src` (`mv a a/b`). The
/// kernel refuses that too, but only after `ensure_parent` has created `a/b`'s
/// parents. `dest` may not exist yet: resolve its deepest existing ancestor and
/// re-append the rest.
async fn dest_inside(src: &Path, dest: &Path) -> bool {
    let Ok(src) = fs::canonicalize(src).await else {
        return false;
    };
    for ancestor in dest.ancestors() {
        let probe = if ancestor.as_os_str().is_empty() {
            Path::new(".")
        } else {
            ancestor
        };
        if let Ok(base) = fs::canonicalize(probe).await {
            let rest = dest.strip_prefix(ancestor).unwrap_or(dest);
            return base.join(rest).starts_with(&src);
        }
    }
    false
}

/// `renameat2(RENAME_NOREPLACE)`: the kernel refuses with `EEXIST` if `dest`
/// exists, atomically — no check-then-rename window. A filesystem without the
/// flag (`EINVAL`) or a kernel/seccomp without the syscall (`ENOSYS`) falls back
/// to check-then-rename: the race returns only there.
async fn rename_noreplace(src: PathBuf, dest: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let s = c_path(&src)?;
        let d = c_path(&dest)?;
        // SAFETY: `s` and `d` are valid NUL-terminated strings that outlive the
        // call; AT_FDCWD makes relative paths resolve against the cwd, as rename(2).
        let rc = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                s.as_ptr(),
                libc::AT_FDCWD,
                d.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINVAL | libc::ENOSYS) => {
                if std::fs::symlink_metadata(&dest).is_ok() {
                    return Err(Error::from_raw_os_error(libc::EEXIST));
                }
                std::fs::rename(&src, &dest)
            }
            _ => Err(err),
        }
    })
    .await
    .map_err(Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::files::tests::{get_acl, nobody_may_read, set_acl};
    use std::os::unix::fs::MetadataExt;

    #[tokio::test]
    async fn noreplace_refuses_an_existing_dest_with_eexist() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        let err = rename_noreplace(a.clone(), b.clone()).await.unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EEXIST));
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "B", "dest untouched");
        assert!(a.exists(), "src untouched");
    }

    /// The EXDEV branch: a cross-device move of a regular file copies, preserves
    /// the mode, and removes the source. Driven directly — a test box rarely
    /// offers two filesystems the test user can write to.
    #[tokio::test]
    async fn copy_across_moves_a_regular_file_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
        std::fs::write(&src, "payload").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o640)).unwrap();
        let (s, d) = (src.to_str().unwrap(), dest.to_str().unwrap());

        let live = LiveFiles::default();
        copy_across(&live, s, d).await.unwrap();
        assert!(!src.exists(), "source removed after the copy");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "payload");
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "mode preserved");
        let leftovers = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp file left behind");
    }

    /// A rename keeps the group, so the copy standing in for one must too.
    #[tokio::test]
    async fn copy_across_keeps_the_group() {
        let Some(gid) = crate::tools::files::tests::another_group() else {
            return; // Nothing to preserve for a user in a single group.
        };
        let dir = tempfile::tempdir().unwrap();
        let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
        std::fs::write(&src, "payload").unwrap();
        std::os::unix::fs::chown(&src, None, Some(gid)).unwrap();

        let (src, dest_path) = (src.to_str().unwrap(), dest.to_str().unwrap());
        copy_across(&LiveFiles::default(), src, dest_path)
            .await
            .unwrap();
        assert_eq!(std::fs::metadata(&dest).unwrap().gid(), gid);
    }

    /// With an ACL the mode alone would let the file's group read it.
    #[tokio::test]
    async fn copy_across_keeps_the_acl() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
        std::fs::write(&src, "payload").unwrap();
        if !set_acl(&src, c"system.posix_acl_access", &nobody_may_read()) {
            return; // No ACLs here.
        }
        let (src, dest_path) = (src.to_str().unwrap(), dest.to_str().unwrap());
        copy_across(&LiveFiles::default(), src, dest_path)
            .await
            .unwrap();
        assert_eq!(get_acl(&dest), Some(nobody_may_read()));
    }

    /// A copy reads its source in this process: never the live database.
    #[tokio::test]
    async fn copy_across_never_opens_the_live_database() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dest) = (dir.path().join("a.db"), dir.path().join("dest"));
        let db = crate::db::Db::open(&src).unwrap();
        let (src, dest_path) = (src.to_str().unwrap(), dest.to_str().unwrap());
        let err = copy_across(&db.live_files(), src, dest_path)
            .await
            .unwrap_err();
        assert!(matches!(err, FileError::LiveDatabase { .. }), "{err:?}");
        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn copy_across_refuses_a_directory_typed() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("elsewhere");
        let (src, dest_path) = (dir.path().to_str().unwrap(), dest.to_str().unwrap());
        let err = copy_across(&LiveFiles::default(), src, dest_path)
            .await
            .unwrap_err();
        assert!(
            matches!(err, FileError::CrossDeviceUnsupported { .. }),
            "{err:?}"
        );
        assert!(!dest.exists());
    }
}
