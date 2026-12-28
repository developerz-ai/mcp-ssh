//! `move`: rename `src` to `dest`, never clobbering, never leaving stray
//! directories from a move that was always going to fail, and falling back to
//! copy+remove for a regular file across filesystems.
use std::fs::Metadata;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

use tokio::fs;

use super::access::keep_access;
use super::guards::{FileGuards, is_unchanged};
use super::open::{open_regular, refuse_live, temp_sibling};
use super::sys::{blocking, c_path};
use super::{FileError, FileOutcome, ensure_parent, io_err};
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
    let (from, to) = (PathBuf::from(src), PathBuf::from(dest));
    let renamed = blocking(move || noreplace(&from, &to)).await;
    match renamed.and_then(|renamed| renamed) {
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
    let (mut input, read) = open_regular(live, "move", src, Path::new(src)).await?;
    let (tmp, mut out) = temp_sibling(Path::new(dest), true)
        .await
        .map_err(io_err("move to", dest))?;
    let moved = async {
        tokio::io::copy(&mut input, &mut out)
            .await
            .map_err(io_err("move", src))?;
        out.sync_all().await.map_err(io_err("move to", dest))?;
        let (tmp, from, to) = (tmp.clone(), src.to_string(), dest.to_string());
        blocking(move || settle(&tmp, &from, &to, &read))
            .await
            .map_err(io_err("move", src))?
    }
    .await;
    if moved.is_err() {
        // Best effort: the error being reported is the copy's, not the cleanup's.
        let _ = fs::remove_file(&tmp).await;
    }
    moved
}

/// Put the copy `tmp` in place, open to whom `src` is, and remove `src`, if that is
/// still what was `copied`: whatever was written to it since would be removed with it.
/// Blocks, so that little can be written between the last look and the removal.
fn settle(tmp: &Path, src: &str, dest: &str, copied: &Metadata) -> Result<(), FileError> {
    let look = || match std::fs::metadata(src) {
        Ok(now) if is_unchanged(copied, &now) => Ok(()),
        Err(e) if e.kind() != ErrorKind::NotFound => Err(io_err("move", src)(e)),
        _ => Err(FileError::ChangedMeanwhile {
            path: src.to_string(),
        }),
    };
    look()?; // so that what `copied` says of its access still holds
    keep_access("move", src, Path::new(src), copied, tmp)?;
    look()?; // again: setting it took several system calls
    noreplace(tmp, Path::new(dest)).map_err(|e| match e.raw_os_error() {
        Some(libc::EEXIST) => destination_exists(dest),
        _ => io_err("move to", dest)(e),
    })?;
    // `dest` now holds the full copy; a failure here leaves both — reported, so
    // the agent knows `src` still needs removing.
    std::fs::remove_file(src).map_err(io_err("remove the moved source", src))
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
fn noreplace(src: &Path, dest: &Path) -> std::io::Result<()> {
    let s = c_path(src)?;
    let d = c_path(dest)?;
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
            if std::fs::symlink_metadata(dest).is_ok() {
                return Err(Error::from_raw_os_error(libc::EEXIST));
            }
            std::fs::rename(src, dest)
        }
        _ => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::files::steps_tests;
    use crate::tools::files::tests::{get_acl, nobody_may_read, set_acl};
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn noreplace_refuses_an_existing_dest_with_eexist() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        let err = noreplace(&a, &b).unwrap_err();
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

    /// A copy takes time, and removes its source at the end: a line logged to it
    /// meanwhile must be in the copy, or still in the source.
    #[tokio::test]
    async fn copy_across_never_removes_what_it_did_not_copy() {
        use std::io::Write;
        let mut refused = 0;
        for step in 0..60 {
            let dir = tempfile::tempdir().unwrap();
            let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
            std::fs::write(&src, "old\n").unwrap();
            let live = LiveFiles::default();
            let copy = copy_across(&live, src.to_str().unwrap(), dest.to_str().unwrap());
            let mut copy = std::pin::pin!(copy);
            if steps_tests::advance(copy.as_mut(), step).is_some() {
                break;
            }
            let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(&src) else {
                continue; // Already moved.
            };
            log.write_all(b"new\n").unwrap();
            let outcome = copy.await;
            let at = if outcome.is_ok() { &dest } else { &src };
            let text = std::fs::read_to_string(at).unwrap();
            assert_eq!(text, "old\nnew\n", "logged at step {step}: {outcome:?}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            refused += usize::from(outcome.is_err());
        }
        assert!(refused > 0);
    }

    /// The last look at the source comes after the copy got its access. Here the copy is
    /// a second name of the source, so giving it access changes the source just then.
    #[test]
    fn settle_sees_a_change_made_while_access_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
        let (src, tmp, dest) = (path("src"), path("tmp"), path("dest"));
        std::fs::write(&src, "payload").unwrap();
        std::fs::hard_link(&src, &tmp).unwrap();
        let copied = std::fs::metadata(&src).unwrap();
        // A file's times only move with the kernel's clock tick.
        std::thread::sleep(std::time::Duration::from_millis(20));

        let settled = settle(Path::new(&tmp), &src, &dest, &copied);
        assert!(
            matches!(settled, Err(FileError::ChangedMeanwhile { .. })),
            "{settled:?}"
        );
        assert!(Path::new(&src).exists(), "source kept");
        assert!(!Path::new(&dest).exists(), "nothing published");
    }

    /// A deploy that repoints the destination's directory midway costs no temp file.
    #[tokio::test]
    async fn copy_across_cleans_up_where_its_temp_file_is() {
        for step in 0..60 {
            let dir = tempfile::tempdir().unwrap();
            let at = |name: &str| dir.path().join(name);
            let point = |release: &str| {
                std::os::unix::fs::symlink(release, at("next")).unwrap();
                std::fs::rename(at("next"), at("current")).unwrap();
            };
            std::fs::create_dir(at("r1")).unwrap();
            std::fs::create_dir(at("r2")).unwrap();
            std::fs::write(at("src"), "x").unwrap();
            point("r1");
            let (live, src, dest) = (LiveFiles::default(), at("src"), at("current/dest"));
            let copy = copy_across(&live, src.to_str().unwrap(), dest.to_str().unwrap());
            let mut copy = std::pin::pin!(copy);
            if steps_tests::advance(copy.as_mut(), step).is_some() {
                break;
            }
            point("r2");
            let outcome = copy.await;
            for release in ["r1", "r2"] {
                for entry in std::fs::read_dir(at(release)).unwrap() {
                    let file = entry.unwrap().file_name();
                    assert_eq!(file, "dest", "step {step}: {outcome:?}");
                }
            }
        }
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
