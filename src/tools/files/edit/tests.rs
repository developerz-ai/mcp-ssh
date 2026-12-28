use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::*;

/// A file named `name` in `dir` holding `content`.
fn file(dir: &Path, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).unwrap();
    path
}

/// `edit` on `path`, unwrapped to the number of replacements it reports.
async fn edited(path: &Path, old: &str, new: &str, all: bool) -> Result<usize, FileError> {
    match super::edit(
        &FileGuards::default(),
        path.to_str().unwrap(),
        old,
        new,
        all,
    )
    .await?
    {
        FileOutcome::Edited { replacements, .. } => Ok(replacements),
        other => panic!("expected Edited, got {other:?}"),
    }
}

fn content(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[tokio::test]
async fn a_unique_match_is_replaced_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let conf = file(dir.path(), "app.conf", "port = 80\nhost = a\n");
    assert_eq!(
        edited(&conf, "port = 80", "port = 8080", false)
            .await
            .unwrap(),
        1
    );
    assert_eq!(content(&conf), "port = 8080\nhost = a\n");
    // A multi-line `old`, deleted by an empty `new`.
    assert_eq!(edited(&conf, "8080\nhost = a", "", false).await.unwrap(), 1);
    assert_eq!(content(&conf), "port = \n");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no temp left"
    );
}

#[tokio::test]
async fn several_matches_need_replace_all() {
    let dir = tempfile::tempdir().unwrap();
    let conf = file(dir.path(), "app.conf", "a=1\nb=1\nc=1\n");
    let err = edited(&conf, "=1", "=2", false).await.unwrap_err();
    assert!(
        matches!(err, FileError::TextNotUnique { at_least: 3, .. }),
        "{err:?}"
    );
    assert_eq!(
        content(&conf),
        "a=1\nb=1\nc=1\n",
        "a refused edit changes nothing"
    );

    assert_eq!(edited(&conf, "=1", "=2", true).await.unwrap(), 3);
    assert_eq!(content(&conf), "a=2\nb=2\nc=2\n");
}

/// Occurrences that overlap are as ambiguous as ones that don't: here the braces
/// at lines 1-2 and at lines 2-3. `replace_all` takes them left to right, each
/// starting after the one before it ends.
#[tokio::test]
async fn overlapping_matches_are_ambiguous_too() {
    let dir = tempfile::tempdir().unwrap();
    let code = file(dir.path(), "code", "}\n}\n}\n");
    let err = edited(&code, "}\n}", "x", false).await.unwrap_err();
    assert!(
        matches!(err, FileError::TextNotUnique { at_least: 2, .. }),
        "{err:?}"
    );
    assert_eq!(content(&code), "}\n}\n}\n");

    assert_eq!(edited(&code, "}\n}", "x", true).await.unwrap(), 1);
    assert_eq!(content(&code), "x\n}\n");
}

#[tokio::test]
async fn no_match_is_an_error_that_knows_about_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let unix = file(dir.path(), "unix", "a\nb\n");
    let err = edited(&unix, "a\nc", "x", false).await.unwrap_err();
    assert!(
        matches!(err, FileError::TextNotFound { crlf: false, .. }),
        "{err:?}"
    );

    // `read` shows these lines as "a" and "b": the same text, no visible reason.
    let dos = file(dir.path(), "dos", "a\r\nb\r\n");
    let err = edited(&dos, "a\nb", "x", false).await.unwrap_err();
    assert!(
        matches!(err, FileError::TextNotFound { crlf: true, .. }),
        "{err:?}"
    );
    // One line, or explicit \r\n, needs no hint.
    let err = edited(&dos, "zzz", "x", false).await.unwrap_err();
    assert!(
        matches!(err, FileError::TextNotFound { crlf: false, .. }),
        "{err:?}"
    );
    assert_eq!(edited(&dos, "a\r\nb", "x\r\ny", false).await.unwrap(), 1);
    assert_eq!(content(&dos), "x\r\ny\r\n");
}

/// Writing a lossy conversion back would corrupt the bytes around the edit.
#[tokio::test]
async fn invalid_utf8_is_refused_and_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"name=caf\xe9\nport=80\n";
    let latin1 = file(dir.path(), "latin1", bytes);
    let err = edited(&latin1, "port=80", "port=81", false)
        .await
        .unwrap_err();
    assert!(matches!(err, FileError::NotUtf8 { .. }), "{err:?}");
    assert_eq!(std::fs::read(&latin1).unwrap(), bytes);
}

/// Both ends are bounded: a huge file is not loaded, and a small one cannot be
/// multiplied into a huge one.
#[tokio::test]
async fn size_is_bounded_before_and_after_the_edit() {
    let dir = tempfile::tempdir().unwrap();
    let huge = dir.path().join("huge");
    let sparse = std::fs::File::create(&huge).unwrap();
    sparse.set_len(1 << 30).unwrap();
    let err = edited(&huge, "a", "b", false).await.unwrap_err();
    assert!(matches!(err, FileError::TooLargeToEdit { .. }), "{err:?}");

    let small = file(dir.path(), "small", "a".repeat(10_000));
    let err = edited(&small, "a", &"b".repeat(1000), true)
        .await
        .unwrap_err();
    assert!(matches!(err, FileError::TooLargeToEdit { .. }), "{err:?}");
    assert_eq!(content(&small).len(), 10_000);

    // Exactly the limit is still fine, on both sides.
    let full = file(dir.path(), "full", "a".repeat(MAX_EDIT_BYTES - 1) + "z");
    assert_eq!(edited(&full, "z", "y", false).await.unwrap(), 1);
}

#[tokio::test]
async fn only_existing_regular_files_are_edited() {
    let dir = tempfile::tempdir().unwrap();
    let err = edited(dir.path(), "a", "b", false).await.unwrap_err();
    assert!(matches!(err, FileError::IsDirectory { .. }), "{err:?}");
    let err = edited(Path::new("/dev/null"), "a", "b", false)
        .await
        .unwrap_err();
    assert!(matches!(err, FileError::NotRegularFile { .. }), "{err:?}");
    let missing = dir.path().join("missing");
    let err = edited(&missing, "a", "b", false).await.unwrap_err();
    assert!(matches!(err, FileError::Io { op: "edit", .. }), "{err:?}");
    assert!(!missing.exists(), "edit never creates a file");
}

#[tokio::test]
async fn the_mode_and_a_symlink_survive() {
    let dir = tempfile::tempdir().unwrap();
    let real = file(dir.path(), "real.sh", "echo a\n");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o750)).unwrap();
    let link = dir.path().join("link.sh");
    std::os::unix::fs::symlink("real.sh", &link).unwrap();

    edited(&link, "echo a", "echo b", false).await.unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(content(&real), "echo b\n");
    assert_eq!(std::fs::metadata(&real).unwrap().mode() & 0o777, 0o750);
}

/// A change from outside made after the read is never overwritten — whether it wrote
/// in place, replaced the file, pointed the link elsewhere or deleted it.
#[tokio::test]
async fn a_file_changed_since_it_was_read_is_not_overwritten() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 4] = [
        ("in place", |dir| {
            std::fs::write(dir.join("a"), "THEIRS").unwrap()
        }),
        ("replaced", |dir| {
            std::fs::write(dir.join("new"), "theirs").unwrap();
            std::fs::rename(dir.join("new"), dir.join("a")).unwrap();
        }),
        ("relinked", |dir| {
            std::fs::write(dir.join("b"), "theirs").unwrap();
            std::fs::remove_file(dir.join("link")).unwrap();
            std::os::unix::fs::symlink("b", dir.join("link")).unwrap();
        }),
        ("deleted", |dir| {
            std::fs::remove_file(dir.join("a")).unwrap()
        }),
    ];
    for (name, change) in changes {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), "a", "before");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("a", &link).unwrap();
        let link = link.to_str().unwrap();
        let guards = FileGuards::default();
        let target = guards.hold_target("edit", link).await.unwrap();
        let (_, read_from) = open_regular(&guards.live, "edit", link, &target.resolved.file)
            .await
            .unwrap();
        // The kernel stamps times with a clock that ticks every few ms.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        change(dir.path());
        let files = || ["a", "b"].map(|f| std::fs::read_to_string(dir.path().join(f)).ok());
        let theirs = files();

        let err = replace(&guards.live, &target, "mine", Some(&read_from))
            .await
            .unwrap_err();
        assert!(
            matches!(err, FileError::ChangedMeanwhile { .. }),
            "{name}: {err:?}"
        );
        assert_eq!(files(), theirs, "{name}");
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            assert!(!file.ends_with(".tmp"), "{name}: {file} left");
        }
    }
}
