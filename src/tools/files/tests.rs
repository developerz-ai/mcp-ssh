use super::*;

// The ops one at a time, on a host where no path is the server's own database.

async fn read(path: &str, cursor: usize, limit: usize) -> Result<FileOutcome, FileError> {
    super::read(&FileGuards::default(), path, cursor, limit).await
}

async fn write(path: &str, content: &str) -> Result<FileOutcome, FileError> {
    super::write(&FileGuards::default(), path, content).await
}

async fn append(path: &str, content: &str) -> Result<FileOutcome, FileError> {
    super::append(&FileGuards::default(), path, content).await
}

async fn delete(path: &str, recursive: bool) -> Result<FileOutcome, FileError> {
    super::delete(&FileGuards::default(), path, recursive).await
}

async fn rename(src: &str, dest: &str) -> Result<FileOutcome, FileError> {
    super::rename(&FileGuards::default(), src, dest).await
}

/// The text a read/list/grep produced (a read page's lines joined, no footer).
/// Ops return a structured outcome, so a body assertion stays one line.
fn text(outcome: FileOutcome) -> String {
    match outcome {
        FileOutcome::Read(page) => lines(&page).join("\n"),
        FileOutcome::Listing(l) => l.text,
        other => panic!("expected output text, got {other:?}"),
    }
}

fn page(outcome: FileOutcome) -> ReadPage {
    match outcome {
        FileOutcome::Read(page) => page,
        other => panic!("expected a read page, got {other:?}"),
    }
}

fn lines(page: &ReadPage) -> Vec<&str> {
    page.lines.iter().map(|l| l.text.as_str()).collect()
}

fn listing(outcome: FileOutcome) -> Listing {
    match outcome {
        FileOutcome::Listing(l) => l,
        other => panic!("expected a listing, got {other:?}"),
    }
}

#[tokio::test]
async fn write_read_paginate_append_move_delete() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let a = a.to_str().unwrap();

    write(a, "l1\nl2\nl3").await.unwrap();
    let first = page(read(a, 0, 2).await.unwrap());
    assert_eq!(lines(&first), ["l1", "l2"]);
    assert_eq!(first.next, 2);
    assert_eq!(first.end, PageEnd::More { at_least: 3 });

    append(a, "\nl4").await.unwrap();
    assert!(text(read(a, 0, 100).await.unwrap()).contains("l4"));

    let b = dir.path().join("b.txt");
    let b = b.to_str().unwrap();
    rename(a, b).await.unwrap();
    assert!(read(a, 0, 10).await.is_err());

    delete(b, false).await.unwrap();
    assert!(read(b, 0, 10).await.is_err());
}

#[tokio::test]
async fn write_creates_missing_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    // Two levels that don't exist yet — write must `mkdir -p` them.
    let nested = dir.path().join("a/b/c.txt");
    let nested = nested.to_str().unwrap();
    write(nested, "hi").await.unwrap();
    assert_eq!(text(read(nested, 0, 10).await.unwrap()), "hi");

    // append to a fresh path under a new dir works too.
    let ap = dir.path().join("x/y/z.log");
    let ap = ap.to_str().unwrap();
    append(ap, "one\n").await.unwrap();
    assert!(text(read(ap, 0, 10).await.unwrap()).contains("one"));
}

/// A directory `read` must fail as its own variant, not as a raw "Is a directory"
/// errno — that's what lets the adapter redirect the agent to `list`.
#[tokio::test]
async fn read_on_directory_is_a_typed_error_not_an_errno() {
    let dir = tempfile::tempdir().unwrap();
    let err = read(dir.path().to_str().unwrap(), 0, 10).await.unwrap_err();
    assert!(
        matches!(err, FileError::IsDirectory { .. }),
        "dir read must be typed: {err:?}"
    );
}

/// A failed `ls`/`find`/`grep` must arrive as the typed `ShError` it was. The exit
/// code is load-bearing (grep's exit 1 = no matches); flattening to a string threw
/// it away and left the distinction to message text.
#[tokio::test]
async fn failed_shell_op_keeps_its_typed_exit_status() {
    let err = list("/does/not/exist-mcp-ssh-test", false)
        .await
        .unwrap_err();
    assert!(
        matches!(err, FileError::Shell { op: "list", source: ShError::Status { code, .. }, .. } if code != 0),
        "a failed listing must carry its exit status: {err:?}"
    );
}

#[tokio::test]
async fn oversized_no_newline_line_is_capped_not_slurped() {
    // A multi-MiB file with no newline must not be slurped into one buffer: the
    // per-line cap keeps the reply (and memory) bounded, and the dropped tail is
    // counted exactly (B9) — one marker, the true number.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("huge.txt");
    let big = vec![b'a'; 2 * 1024 * 1024];
    tokio::fs::write(&p, &big).await.unwrap();
    let pg = page(read(p.to_str().unwrap(), 0, 100).await.unwrap());
    assert_eq!(pg.lines.len(), 1);
    let line = &pg.lines[0];
    assert_eq!(
        line.text.len(),
        MAX_READ_LINE_BYTES,
        "head kept up to the cap"
    );
    assert!(line.text.starts_with("aaa"));
    assert_eq!(
        line.text.len() + line.dropped,
        big.len(),
        "dropped count is exact"
    );
    assert_eq!(pg.end, PageEnd::Eof { total: 1 });
}

#[tokio::test]
async fn first_page_of_large_file_reports_lower_bound_not_a_full_scan() {
    // Reading page 1 must not walk the whole file just to print an exact total: on a
    // multi-GB log that would defeat the line cursor.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("big.txt");
    let mut body = String::new();
    for i in 0..5000 {
        body.push_str(&format!("line-{i:05}\n"));
    }
    tokio::fs::write(&p, &body).await.unwrap();

    let pg = page(read(p.to_str().unwrap(), 0, 10).await.unwrap());
    assert_eq!(pg.lines.len(), 10);
    assert_eq!(pg.lines[0].text, "line-00000");
    assert_eq!(pg.lines[9].text, "line-00009");
    assert_eq!((pg.cursor, pg.next), (0, 10));
    assert_eq!(
        pg.end,
        PageEnd::More { at_least: 11 },
        "early stop reports a lower bound, not the true 5000"
    );
}

#[tokio::test]
async fn later_pages_advance_and_the_final_page_ends_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("multi.txt");
    tokio::fs::write(&p, b"a\nb\nc\nd\ne\n").await.unwrap();
    let p = p.to_str().unwrap();

    let mid = page(read(p, 1, 2).await.unwrap());
    assert_eq!(lines(&mid), ["b", "c"]);
    assert_eq!(mid.next, 3);
    assert_eq!(mid.end, PageEnd::More { at_least: 4 });

    // The last lines fit in the window: exact end.
    let last = page(read(p, 3, 10).await.unwrap());
    assert_eq!(lines(&last), ["d", "e"]);
    assert_eq!(last.end, PageEnd::Eof { total: 5 });

    // Reading past the end is an empty page that still knows the line count (F11).
    let past = page(read(p, 99, 10).await.unwrap());
    assert!(past.lines.is_empty());
    assert_eq!(past.end, PageEnd::Eof { total: 5 });
}

/// F11: a file of exactly `limit` lines is one complete page — no next cursor
/// that would only lead to an empty page.
#[tokio::test]
async fn exactly_limit_lines_is_a_complete_page() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("two.txt");
    tokio::fs::write(&p, b"x\ny\n").await.unwrap();
    let pg = page(read(p.to_str().unwrap(), 0, 2).await.unwrap());
    assert_eq!(lines(&pg), ["x", "y"]);
    assert_eq!(pg.end, PageEnd::Eof { total: 2 });
}

#[tokio::test]
async fn empty_file_is_an_empty_page_with_zero_total() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("empty.txt");
    tokio::fs::write(&p, b"").await.unwrap();
    let pg = page(read(p.to_str().unwrap(), 0, 10).await.unwrap());
    assert!(pg.lines.is_empty());
    assert_eq!(pg.end, PageEnd::Eof { total: 0 });
}

/// B4: `limit` is clamped and the page is byte-budgeted — `usize::MAX` can't
/// make one reply (or the server's memory) proportional to the file.
#[tokio::test]
async fn huge_limit_is_clamped_and_byte_budgeted() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("wide.txt");
    let line = "w".repeat(1000);
    let body = format!("{line}\n").repeat(5000);
    tokio::fs::write(&p, &body).await.unwrap();
    let pg = page(read(p.to_str().unwrap(), 0, usize::MAX).await.unwrap());
    let bytes: usize = pg.lines.iter().map(|l| l.text.len() + 1).sum();
    assert!(
        bytes <= 64 * 1024,
        "page stays within the byte budget: {bytes}"
    );
    assert!(
        matches!(pg.end, PageEnd::More { .. }),
        "more remains: {:?}",
        pg.end
    );
    assert_eq!(pg.next, pg.lines.len());

    let short = dir.path().join("short.txt");
    tokio::fs::write(&short, "s\n".repeat(5000)).await.unwrap();
    let pg = page(read(short.to_str().unwrap(), 0, usize::MAX).await.unwrap());
    assert_eq!(pg.lines.len(), read::MAX_READ_LINES, "line count clamped");
}

/// B4/B5 on a sparse 50 MiB file (one newline-free line of zeros): returns
/// promptly with one capped line and the true dropped count.
#[tokio::test]
async fn sparse_huge_file_reads_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("sparse.bin");
    let f = std::fs::File::create(&p).unwrap();
    f.set_len(50 * 1024 * 1024).unwrap();
    let pg = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        read(p.to_str().unwrap(), 0, usize::MAX),
    )
    .await
    .expect("bounded scan")
    .unwrap();
    let pg = page(pg);
    assert_eq!(pg.lines.len(), 1);
    assert_eq!(
        pg.lines[0].text.len() + pg.lines[0].dropped,
        50 * 1024 * 1024
    );
}

/// A FIFO in `dir`, with nobody at either end.
fn fifo(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    path
}

/// B5: a device never ends and a FIFO never starts — both are refused typed,
/// promptly, instead of pinning a core forever.
#[tokio::test]
async fn non_regular_files_are_refused_promptly() {
    let zero = tokio::time::timeout(std::time::Duration::from_secs(5), read("/dev/zero", 0, 10))
        .await
        .expect("must not spin on /dev/zero")
        .unwrap_err();
    assert!(matches!(zero, FileError::NotRegularFile { .. }), "{zero:?}");

    let dir = tempfile::tempdir().unwrap();
    let fifo = fifo(dir.path());
    let err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read(fifo.to_str().unwrap(), 0, 10),
    )
    .await
    .expect("opening a writer-less FIFO must not block")
    .unwrap_err();
    assert!(matches!(err, FileError::NotRegularFile { .. }), "{err:?}");
}

/// F7: an I/O failure names the op and the path, not just an errno.
#[tokio::test]
async fn io_errors_carry_op_and_path() {
    let err = read("/does/not/exist-mcp-ssh-test", 0, 10)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FileError::Io { op: "read", path, .. } if path == "/does/not/exist-mcp-ssh-test"),
        "{err:?}"
    );
    assert!(
        err.to_string()
            .starts_with("read /does/not/exist-mcp-ssh-test: ")
    );
}

#[tokio::test]
async fn grep_finds_match() {
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("c.txt");
    let c = c.to_str().unwrap();
    write(c, "alpha\nbeta\ngamma").await.unwrap();
    assert!(text(grep("beta", c, false).await.unwrap()).contains("beta"));
}

#[tokio::test]
async fn grep_pattern_starting_with_dash_is_a_pattern_not_an_option() {
    // An agent grepping Rust code for `->` (or worse, `-r`) must get matches,
    // not `grep: invalid option` or a silent argument shift.
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("code.rs");
    let c = c.to_str().unwrap();
    write(c, "fn f() -> i32 { 0 }").await.unwrap();
    let out = text(grep("->", c, false).await.unwrap());
    assert!(out.contains("-> i32"), "dash pattern must match: {out}");
    let out = grep("-r", c, false).await.unwrap();
    assert!(
        matches!(out, FileOutcome::NoMatches),
        "`-r` is a pattern with no hits, not a flag: {out:?}"
    );
}

#[tokio::test]
async fn grep_no_matches_is_ok_and_distinguishable() {
    let dir = tempfile::tempdir().unwrap();
    let c = dir.path().join("c.txt");
    let c = c.to_str().unwrap();
    write(c, "alpha").await.unwrap();
    let out = grep("zzz", c, false).await.unwrap();
    assert!(
        matches!(out, FileOutcome::NoMatches),
        "zero matches is its own outcome, not an error or a blank page: {out:?}"
    );
}

#[tokio::test]
async fn failed_shell_command_is_an_error_not_a_success() {
    // `ls` on a missing path exits non-zero; that must surface as Err, not as
    // an Ok body containing the error text.
    assert!(list("/does/not/exist-mcp-ssh-test", false).await.is_err());
    assert!(list("/does/not/exist-mcp-ssh-test", true).await.is_err());
    assert!(
        grep("x", "/does/not/exist-mcp-ssh-test", false)
            .await
            .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn delete_unlinks_symlinks_instead_of_following() {
    let dir = tempfile::tempdir().unwrap();
    // Symlink to a directory: delete must unlink the link, keep the target.
    let target = dir.path().join("target");
    tokio::fs::create_dir(&target).await.unwrap();
    write(target.join("keep.txt").to_str().unwrap(), "keep")
        .await
        .unwrap();
    let link = dir.path().join("link");
    tokio::fs::symlink(&target, &link).await.unwrap();
    delete(link.to_str().unwrap(), false).await.unwrap();
    assert!(!link.exists(), "the link itself must be gone");
    assert!(
        target.join("keep.txt").exists(),
        "the target must be untouched"
    );

    // Dangling symlink: previously undeletable (stat followed it to ENOENT).
    let dangling = dir.path().join("dangling");
    tokio::fs::symlink(dir.path().join("nope"), &dangling)
        .await
        .unwrap();
    delete(dangling.to_str().unwrap(), false).await.unwrap();
    assert!(
        tokio::fs::symlink_metadata(&dangling).await.is_err(),
        "dangling link must be removed"
    );
}

/// F1: `link/` (trailing slash) resolves *through* the link under POSIX rules, so
/// classifying it with lstat-on-the-raw-path recursed into the target and emptied
/// it. The link must be unlinked and the target left whole.
#[cfg(unix)]
#[tokio::test]
async fn delete_symlink_with_trailing_slash_keeps_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    tokio::fs::create_dir(&target).await.unwrap();
    tokio::fs::write(target.join("keep.txt"), "keep")
        .await
        .unwrap();
    let link = dir.path().join("link");
    tokio::fs::symlink(&target, &link).await.unwrap();

    let with_slash = format!("{}/", link.to_str().unwrap());
    let _ = delete(&with_slash, true).await;
    assert!(
        target.join("keep.txt").exists(),
        "the symlink target's contents must survive"
    );
    assert!(
        tokio::fs::symlink_metadata(&link).await.is_err(),
        "the link itself is what gets removed"
    );
}

#[tokio::test]
async fn list_non_recursive_shows_top_level_only() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    tokio::fs::create_dir(&sub).await.unwrap();
    let f_top = dir.path().join("top.txt");
    let f_nested = sub.join("nested.txt");
    write(f_top.to_str().unwrap(), "top").await.unwrap();
    write(f_nested.to_str().unwrap(), "nested").await.unwrap();

    let out = text(list(dir.path().to_str().unwrap(), false).await.unwrap());
    assert!(out.contains("top.txt"), "should list top-level file: {out}");
    assert!(out.contains("sub"), "should list sub dir: {out}");
    assert!(!out.contains("nested.txt"), "should not recurse: {out}");
}

#[tokio::test]
async fn list_recursive_finds_nested_files() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    tokio::fs::create_dir(&sub).await.unwrap();
    let f_nested = sub.join("deep.txt");
    write(f_nested.to_str().unwrap(), "deep").await.unwrap();

    let out = text(list(dir.path().to_str().unwrap(), true).await.unwrap());
    assert!(
        out.contains("deep.txt"),
        "recursive find should reach nested file: {out}"
    );
}

/// `list` on a symlinked directory (`/srv/app/current`, `/bin`) shows what is in
/// it, as `grep` searches it — not one line that reads like an empty directory.
#[tokio::test]
async fn list_follows_a_symlink_named_as_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let release = dir.path().join("release");
    std::fs::create_dir(&release).unwrap();
    std::fs::write(release.join("app.conf"), "x").unwrap();
    // Only the path itself is followed: a link met on the way stays a link.
    std::os::unix::fs::symlink(dir.path(), release.join("loop")).unwrap();
    let current = dir.path().join("current");
    std::os::unix::fs::symlink("release", &current).unwrap();
    let current = current.to_str().unwrap();

    for recursive in [false, true] {
        let out = text(list(current, recursive).await.unwrap());
        assert!(out.contains("app.conf"), "recursive={recursive}: {out}");
        assert!(!out.contains("loop/"), "recursive={recursive}: {out}");
    }
}

#[tokio::test]
async fn list_recursive_is_depth_bounded() {
    // A tree deeper than `MAX_FIND_DEPTH`: entries past the bound must not appear,
    // so a pathologically deep tree can't drive `find` into an unbounded descent.
    let dir = tempfile::tempdir().unwrap();

    // Nest `path/d/d/.../d` several levels beyond the depth bound.
    let mut deep = dir.path().to_path_buf();
    for _ in 0..(MAX_FIND_DEPTH as usize + 5) {
        deep = deep.join("d");
    }
    tokio::fs::create_dir_all(&deep).await.unwrap();
    let buried = deep.join("buried.txt");
    write(buried.to_str().unwrap(), "x").await.unwrap();

    // A shallow file within the bound must still be listed.
    let shallow = dir.path().join("shallow.txt");
    write(shallow.to_str().unwrap(), "y").await.unwrap();

    let l = listing(list(dir.path().to_str().unwrap(), true).await.unwrap());
    assert!(
        !l.truncated,
        "exclusion must be the depth bound, not the byte cap"
    );
    let out = l.text;
    assert!(
        out.contains("shallow.txt"),
        "within-bound file must be listed: {out}"
    );
    assert!(
        !out.contains("buried.txt"),
        "file past maxdepth must not be listed: {out}"
    );
}

#[tokio::test]
async fn delete_directory_removes_entire_tree() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("to_delete");
    tokio::fs::create_dir(&sub).await.unwrap();
    let f = sub.join("file.txt");
    write(f.to_str().unwrap(), "content").await.unwrap();

    // F2: without the opt-in, a populated tree is refused and left whole.
    let err = delete(sub.to_str().unwrap(), false).await.unwrap_err();
    assert!(
        matches!(err, FileError::DirectoryNotEmpty { .. }),
        "{err:?}"
    );
    assert!(f.exists(), "a refused delete removes nothing");

    delete(sub.to_str().unwrap(), true).await.unwrap();
    assert!(
        !sub.exists(),
        "directory and its contents should be removed"
    );
}

#[tokio::test]
async fn delete_empty_directory_needs_no_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("empty");
    tokio::fs::create_dir(&sub).await.unwrap();
    delete(sub.to_str().unwrap(), false).await.unwrap();
    assert!(!sub.exists());
}

#[tokio::test]
async fn grep_recursive_finds_match_in_subdirs() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    tokio::fs::create_dir(&sub).await.unwrap();
    let f = sub.join("d.txt");
    write(f.to_str().unwrap(), "alpha\nbeta\ngamma")
        .await
        .unwrap();

    let out = text(
        grep("beta", dir.path().to_str().unwrap(), true)
            .await
            .unwrap(),
    );
    assert!(
        out.contains("beta"),
        "recursive grep should find pattern in subdir: {out}"
    );
}

#[tokio::test]
async fn binary_file_reads_as_lossy_utf8_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bin.dat");
    // Write bytes that are not valid UTF-8.
    tokio::fs::write(&p, b"hello\xff\xfeworld\n").await.unwrap();
    let result = read(p.to_str().unwrap(), 0, 100).await;
    assert!(result.is_ok(), "binary read should not hard-error");
    let content = text(result.unwrap());
    assert!(content.contains("hello"), "ASCII prefix should survive");
    assert!(content.contains("world"), "ASCII suffix should survive");
}

#[tokio::test]
async fn move_onto_an_existing_dest_errs_and_leaves_both_files_intact() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.txt");
    let dst = dir.path().join("dst.txt");
    let (src, dst) = (src.to_str().unwrap(), dst.to_str().unwrap());
    write(src, "SRC").await.unwrap();
    write(dst, "DST").await.unwrap();

    let err = rename(src, dst).await.unwrap_err();
    assert!(
        matches!(err, FileError::DestinationExists { .. }),
        "a clobbering move must error, not overwrite: {err:?}"
    );
    // Move is all-or-nothing: neither file is touched.
    assert_eq!(
        text(read(src, 0, 10).await.unwrap()),
        "SRC",
        "source stays put"
    );
    assert_eq!(
        text(read(dst, 0, 10).await.unwrap()),
        "DST",
        "destination is untouched"
    );
}

#[tokio::test]
async fn move_onto_a_free_path_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.txt");
    let dst = dir.path().join("free.txt");
    let (src, dst) = (src.to_str().unwrap(), dst.to_str().unwrap());
    write(src, "hello").await.unwrap();

    rename(src, dst).await.unwrap();
    assert!(
        read(src, 0, 10).await.is_err(),
        "source is gone after a move"
    );
    assert_eq!(
        text(read(dst, 0, 10).await.unwrap()),
        "hello",
        "content lands at the free destination"
    );
}

/// F3: moving onto an existing directory is refused typed (the adapter then
/// suggests the full path), and both sides are untouched.
#[tokio::test]
async fn move_onto_a_directory_is_refused_typed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("app.tar");
    let releases = dir.path().join("releases");
    tokio::fs::create_dir(&releases).await.unwrap();
    tokio::fs::write(releases.join("v1"), "v1").await.unwrap();
    write(src.to_str().unwrap(), "new").await.unwrap();

    let err = rename(src.to_str().unwrap(), releases.to_str().unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(err, FileError::DestinationIsDirectory { .. }),
        "{err:?}"
    );
    assert!(src.exists() && releases.join("v1").exists());
}

/// F4: a move that can't succeed creates nothing — the missing source is named
/// and the destination's parents are not left behind.
#[tokio::test]
async fn failed_move_leaves_no_stray_directories() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.txt");
    let dest = dir.path().join("q/r/out.txt");
    let err = rename(missing.to_str().unwrap(), dest.to_str().unwrap())
        .await
        .unwrap_err();
    assert!(
        matches!(&err, FileError::SourceMissing { src } if src == missing.to_str().unwrap()),
        "{err:?}"
    );
    assert!(
        !dir.path().join("q").exists(),
        "no parent created for a doomed move"
    );

    // A directory into itself: refused before anything is created.
    let a = dir.path().join("a");
    tokio::fs::create_dir(&a).await.unwrap();
    let inner = a.join("x/y");
    let err = rename(a.to_str().unwrap(), inner.to_str().unwrap())
        .await
        .unwrap_err();
    assert!(matches!(err, FileError::MoveIntoItself { .. }), "{err:?}");
    assert!(!a.join("x").exists(), "no stray dir inside the source");
}

/// F6: a recursive listing with one unreadable subdir is a partial result, not
/// an error that throws the readable entries away.
#[cfg(unix)]
#[tokio::test]
async fn recursive_list_with_unreadable_subdir_is_partial() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    tokio::fs::write(dir.path().join("visible.txt"), "v")
        .await
        .unwrap();
    let locked = dir.path().join("locked");
    tokio::fs::create_dir(&locked).await.unwrap();
    tokio::fs::write(locked.join("hidden.txt"), "h")
        .await
        .unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // root reads through 000: the premise doesn't hold there, so the probe decides.
    let blocked = std::fs::read_dir(&locked).is_err();

    let result = list(dir.path().to_str().unwrap(), true).await;
    // Restore before asserting so tempdir cleanup always works.
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !blocked {
        return;
    }
    let l = listing(result.expect("partial results are not an error"));
    assert!(l.partial, "the non-zero exit is noted");
    assert!(
        l.text.contains("visible.txt"),
        "readable entries survive: {}",
        l.text
    );
}

/// F16: grep on a directory without `recursive` is typed, so the adapter can
/// point at `recursive=true`.
#[tokio::test]
async fn grep_on_directory_without_recursive_is_typed() {
    let dir = tempfile::tempdir().unwrap();
    let err = grep("x", dir.path().to_str().unwrap(), false)
        .await
        .unwrap_err();
    assert!(matches!(err, FileError::GrepDirectory { .. }), "{err:?}");
}

/// F15: write replaces atomically — an existing file keeps its mode, and no
/// temp file is left beside it.
#[cfg(unix)]
#[tokio::test]
async fn write_is_atomic_and_preserves_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let env = dir.path().join(".env");
    std::fs::write(&env, "OLD=1").unwrap();
    std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o600)).unwrap();

    write(env.to_str().unwrap(), "NEW=2").await.unwrap();
    assert_eq!(std::fs::read_to_string(&env).unwrap(), "NEW=2");
    let mode = std::fs::metadata(&env).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "mode preserved");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no temp left"
    );
}

/// F15: writing through a symlink updates the target; the link stays a link.
#[cfg(unix)]
#[tokio::test]
async fn write_follows_an_existing_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("real.conf");
    std::fs::write(&target, "old").unwrap();
    let link = dir.path().join("link.conf");
    std::os::unix::fs::symlink("real.conf", &link).unwrap();

    write(link.to_str().unwrap(), "new").await.unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
}

/// F7/F15: writing onto a directory fails naming the op and path, and the temp
/// file is cleaned up.
#[tokio::test]
async fn write_onto_a_directory_errs_with_context_and_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    tokio::fs::create_dir(&sub).await.unwrap();
    let err = write(sub.to_str().unwrap(), "x").await.unwrap_err();
    assert!(
        matches!(&err, FileError::Io { op: "write", path, .. } if path == sub.to_str().unwrap()),
        "{err:?}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "no temp left"
    );
}

/// `append` refuses a FIFO before opening it, whether or not somebody reads it:
/// without a reader the open could block for good, and with one the pipe fills up
/// halfway through a large write.
#[tokio::test]
async fn append_refuses_a_fifo_and_writes_nothing_to_it() {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let fifo = fifo(dir.path());
    let append = async |content: &str| {
        let append = append(fifo.to_str().unwrap(), content);
        let appended = tokio::time::timeout(std::time::Duration::from_secs(5), append).await;
        // A reader releases an open that did block, so a regression fails here
        // instead of hanging the runtime's shutdown.
        let reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        (appended.expect("a FIFO must not block"), reader)
    };
    let (refused, mut reader) = append("x").await;
    assert!(
        matches!(refused, Err(FileError::NotRegularFile { .. })),
        "{refused:?}"
    );
    let (refused, _) = append(&"y".repeat(200_000)).await;
    assert!(
        matches!(refused, Err(FileError::NotRegularFile { .. })),
        "{refused:?}"
    );
    let mut got = [0; 16];
    assert_eq!(
        reader.read(&mut got).unwrap(),
        0,
        "the reader got a piece of it"
    );
}

/// Replacing a FIFO or socket with a plain file cuts off whatever listens on it,
/// and used to report success.
#[tokio::test]
async fn write_onto_a_fifo_is_refused_and_keeps_it() {
    use std::os::unix::fs::FileTypeExt;
    let dir = tempfile::tempdir().unwrap();
    let fifo = fifo(dir.path());
    let err = write(fifo.to_str().unwrap(), "x").await.unwrap_err();
    assert!(matches!(err, FileError::NotRegularFile { .. }), "{err:?}");
    let kind = std::fs::symlink_metadata(&fifo).unwrap().file_type();
    assert!(kind.is_fifo(), "the FIFO is still there");
}

/// A group other than the test user's own that it may still give files to.
pub(super) fn another_group() -> Option<u32> {
    let mut groups = [0; 64];
    // SAFETY: `groups` holds the 64 entries getgroups(2) is told it may write;
    // getegid(2) has no preconditions.
    let (n, own) = unsafe { (libc::getgroups(64, groups.as_mut_ptr()), libc::getegid()) };
    let n = usize::try_from(n).ok()?;
    groups[..n].iter().copied().find(|&gid| gid != own)
}

/// `app:www-data 0640` must still be readable by www-data after a write: the
/// replacement is a new file, and new files get the service user's own group.
#[tokio::test]
async fn write_preserves_the_group() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let Some(gid) = another_group() else {
        return; // Nothing to preserve for a user in a single group.
    };
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("site.conf");
    std::fs::write(&conf, "old").unwrap();
    std::os::unix::fs::chown(&conf, None, Some(gid)).unwrap();
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o2750)).unwrap();

    write(conf.to_str().unwrap(), "new").await.unwrap();
    let meta = std::fs::metadata(&conf).unwrap();
    assert_eq!(meta.gid(), gid, "group preserved");
    assert_eq!(meta.mode() & 0o7777, 0o2750, "mode preserved, setgid too");
}

/// One POSIX ACL entry as the xattr stores it: tag, permissions, id.
fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, perm, id) in entries {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    acl
}

/// `user::rw- user:nobody:r-- group::--- mask::r-- other::---`: a mode of 0640
/// whose group bits are the mask, while the group itself may do nothing.
pub(super) fn nobody_may_read() -> Vec<u8> {
    const ANY: u32 = u32::MAX;
    acl(&[
        (1, 6, ANY),
        (2, 4, 65534),
        (4, 0, ANY),
        (16, 4, ANY),
        (32, 0, ANY),
    ])
}

fn c_string(path: &std::path::Path) -> std::ffi::CString {
    std::ffi::CString::new(path.to_str().unwrap()).unwrap()
}

/// Whether the filesystem took it: not every one has ACLs.
pub(super) fn set_acl(path: &std::path::Path, name: &std::ffi::CStr, acl: &[u8]) -> bool {
    let path = c_string(path);
    // SAFETY: NUL-terminated strings, and a buffer of the length given.
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    rc == 0
}

pub(super) fn get_acl(path: &std::path::Path) -> Option<Vec<u8>> {
    let (path, name) = (c_string(path), c"system.posix_acl_access");
    let mut acl = vec![0; 4096];
    // SAFETY: NUL-terminated strings, and a buffer of the length given.
    let n = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            acl.as_mut_ptr().cast(),
            acl.len(),
        )
    };
    acl.truncate(usize::try_from(n).ok()?);
    Some(acl)
}

/// With an ACL the mode's group bits are the mask: copied as a mode alone, the
/// file's group could read what the ACL kept from it, and `nobody` no longer could.
#[tokio::test]
async fn write_keeps_the_acl() {
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("secret");
    std::fs::write(&secret, "s=1").unwrap();
    if !set_acl(&secret, c"system.posix_acl_access", &nobody_may_read()) {
        return; // No ACLs here.
    }
    write(secret.to_str().unwrap(), "s=2").await.unwrap();
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "s=2");
    assert_eq!(get_acl(&secret), Some(nobody_may_read()));
}

/// A new file inherits its directory's default ACL; one standing in for a file that
/// has none must not, or whoever the default names gains access.
#[tokio::test]
async fn write_adds_no_acl_the_file_did_not_have() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let conf = dir.path().join("conf");
    std::fs::write(&conf, "old").unwrap();
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o640)).unwrap();
    if !set_acl(dir.path(), c"system.posix_acl_default", &nobody_may_read()) {
        return; // No ACLs here.
    }
    write(conf.to_str().unwrap(), "new").await.unwrap();
    assert_eq!(get_acl(&conf), None);
    let mode = std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    // A file that is new does inherit it.
    let fresh = dir.path().join("fresh");
    write(fresh.to_str().unwrap(), "new").await.unwrap();
    assert!(get_acl(&fresh).is_some());
}

/// How many POSIX locks this process holds on `path`: what every other process goes
/// by, and what closing any descriptor of the file silently drops to none.
fn locks_held(path: &std::path::Path) -> usize {
    use std::os::unix::fs::MetadataExt;
    let inode = std::fs::metadata(path).unwrap().ino().to_string();
    let pid = std::process::id().to_string();
    // `1: POSIX  ADVISORY  READ 4242 08:02:131 1073741826 1073742335`
    std::fs::read_to_string("/proc/locks")
        .unwrap()
        .lines()
        .map(|lock| lock.split_whitespace().collect::<Vec<_>>())
        .filter(|lock| lock[1] == "POSIX" && lock[4] == pid)
        .filter(|lock| lock[5].rsplit(':').next() == Some(&inode))
        .count()
}

/// The path comes to name the database between the check and the open. The refusal
/// must come without closing the descriptor that slipped through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_path_swapped_for_the_live_database_costs_no_lock() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let db = crate::db::Db::open(&at("live.db")).unwrap();
    let held = locks_held(&at("live.db"));
    assert!(held > 0, "the premise: an open database is locked");
    std::fs::write(at("plain"), "x").unwrap();
    std::fs::hard_link(at("plain"), at("path")).unwrap();

    // Hard links: ext4 can resolve a symlink that is being replaced to its directory.
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (swapping, root) = (stop.clone(), dir.path().to_path_buf());
    let swapper = std::thread::spawn(move || {
        while !swapping.load(Ordering::Relaxed) {
            for target in ["live.db", "plain"] {
                std::fs::hard_link(root.join(target), root.join("next")).unwrap();
                std::fs::rename(root.join("next"), root.join("path")).unwrap();
            }
        }
    });
    let (path, guards) = (at("path"), FileGuards::new(db.live_files()));
    let mut outcomes = [0, 0];
    let start = std::time::Instant::now();
    // 500 reads, and on a busy machine until it has been seen both ways.
    while outcomes.iter().sum::<i32>() < 500
        || (outcomes.contains(&0) && start.elapsed().as_secs() < 20)
    {
        match super::read(&guards, path.to_str().unwrap(), 0, 1).await {
            Ok(outcome) => {
                assert_eq!(text(outcome), "x", "read the database");
                outcomes[0] += 1;
            }
            Err(FileError::LiveDatabase { .. }) => outcomes[1] += 1,
            Err(e) => panic!("{e:?}"),
        }
    }
    stop.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
    assert!(
        outcomes.iter().all(|&n| n > 0),
        "never swapped: {outcomes:?}"
    );
    assert_eq!(locks_held(&at("live.db")), held, "a lock was dropped");
}

/// A request can be dropped at any await. Wherever that is, and wherever before it the
/// path came to name the database, no descriptor of it is closed.
#[tokio::test]
async fn a_dropped_open_of_the_live_database_costs_no_lock() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let db = crate::db::Db::open(&at("live.db")).unwrap();
    let guards = FileGuards::new(db.live_files());
    std::fs::write(at("plain"), "x").unwrap();
    let held = locks_held(&at("live.db"));
    let name = |target: &str| {
        let _ = std::fs::remove_file(at("path"));
        std::fs::hard_link(at(target), at("path")).unwrap();
    };
    for swapped in 0..12 {
        for dropped in 1..12 {
            name("plain");
            let path = at("path");
            let mut read = Box::pin(super::read(&guards, path.to_str().unwrap(), 0, 1));
            if steps_tests::advance(read.as_mut(), swapped).is_some() {
                break;
            }
            name("live.db");
            let _ = steps_tests::advance(read.as_mut(), dropped);
            drop(read);
            let now = locks_held(&at("live.db"));
            assert_eq!(now, held, "swapped at {swapped}, dropped {dropped} later");
        }
    }
}

/// A deploy points `current` at the next release while a change is under way. What it
/// has not yet written must not land in the release the path no longer leads to, and
/// be reported as done; nor may a temp file stay behind there.
#[tokio::test]
async fn a_change_never_lands_where_the_path_no_longer_leads() {
    let (mut refused, mut done) = (0, 0);
    for path in ["current/conf", "link"] {
        for action in ["edit", "write", "append"] {
            for step in 0..60 {
                let dir = tempfile::tempdir().unwrap();
                let at = |name: &str| dir.path().join(name);
                let read = |name: &str| std::fs::read_to_string(at(name)).unwrap();
                let point = |release: &str| {
                    for (link, to) in [
                        ("current", release.to_string()),
                        ("link", format!("{release}/conf")),
                    ] {
                        std::os::unix::fs::symlink(to, at("next")).unwrap();
                        std::fs::rename(at("next"), at(link)).unwrap();
                    }
                };
                for release in ["r1", "r2"] {
                    std::fs::create_dir(at(release)).unwrap();
                    std::fs::write(at(release).join("conf"), "old").unwrap();
                }
                point("r1");

                let (guards, path) = (FileGuards::default(), at(path));
                let path = path.to_str().unwrap();
                let change = async {
                    match action {
                        "edit" => super::edit(&guards, path, "old", "new", false).await,
                        "write" => super::write(&guards, path, "new").await,
                        _ => super::append(&guards, path, "new").await,
                    }
                };
                let mut change = std::pin::pin!(change);
                if steps_tests::advance(change.as_mut(), step).is_some() {
                    break;
                }
                let before = read("r1/conf");
                point("r2");
                let outcome = change.await;

                let case = format!("{action} {path}, repointed at step {step}: {outcome:?}");
                assert_eq!(read("r1/conf"), before, "{case}");
                match outcome {
                    Ok(_) => {
                        let changed = [before, read("r2/conf")].iter().any(|t| t != "old");
                        assert!(changed, "{case}");
                        done += 1;
                    }
                    Err(FileError::ChangedMeanwhile { .. }) => {
                        assert_eq!(read("r2/conf"), "old", "{case}");
                        refused += 1;
                    }
                    Err(e) => panic!("{case}: {e:?}"),
                }
                for release in ["r1", "r2"] {
                    let left = std::fs::read_dir(at(release)).unwrap().count();
                    assert_eq!(left, 1, "{case}: temp left in {release}");
                }
            }
        }
    }
    assert!(refused > 0 && done > 0, "{refused} refused, {done} done");
}

/// `file/` and `file/.` ask for a directory: no file is created or replaced by such a
/// name, nor by a symlink that spells its target so.
#[tokio::test]
async fn a_path_that_names_a_directory_is_never_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    let guards = FileGuards::default();
    std::fs::write(at("file"), "old").unwrap();
    std::os::unix::fs::symlink("file/.", at("link")).unwrap();
    let not_a_directory = |outcome: Result<FileOutcome, FileError>, case: &str| match outcome {
        Err(FileError::Io { source, .. }) => {
            assert_eq!(source.raw_os_error(), Some(libc::ENOTDIR), "{case}");
        }
        other => panic!("{case}: {other:?}"),
    };
    for name in ["file/", "file//", "file/.", "file/./", "file/./.", "link"] {
        let path = at(name);
        not_a_directory(write(&path, "new").await, &format!("write {name}"));
        not_a_directory(append(&path, "new").await, &format!("append {name}"));
        let edited = super::edit(&guards, &path, "old", "new", false).await;
        not_a_directory(edited, &format!("edit {name}"));
    }
    // Refused as well, with what making their parent directory runs into first.
    for name in ["file/..", "new/", "new/.", "new/./", "new/.."] {
        assert!(write(&at(name), "new").await.is_err(), "write {name}");
        assert!(append(&at(name), "new").await.is_err(), "append {name}");
    }
    let _ = std::fs::remove_dir(at("new"));
    assert_eq!(std::fs::read_to_string(at("file")).unwrap(), "old");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

/// What somebody does to the file while a `write` is under way, at every step of it:
/// the write replaces whatever content is there, but opens the file to nobody.
#[tokio::test]
async fn write_never_goes_by_a_mode_that_has_changed() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let chmod = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for event in ["closed", "appears closed", "rewritten", "deleted"] {
        let mut interfered = 0;
        for step in 0..60 {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("f");
            if event != "appears closed" {
                std::fs::write(&file, "old").unwrap();
                chmod(&file, 0o644);
            }
            let mut change = std::pin::pin!(write(file.to_str().unwrap(), "new"));
            if steps_tests::advance(change.as_mut(), step).is_some() {
                break;
            }
            if std::fs::read_to_string(&file).is_ok_and(|text| text == "new") {
                continue; // Already written.
            }
            interfered += 1;
            match event {
                "closed" => chmod(&file, 0o600),
                "rewritten" => std::fs::write(&file, "theirs").unwrap(),
                "deleted" => std::fs::remove_file(&file).unwrap(),
                _ => drop(
                    std::fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&file)
                        .unwrap(),
                ),
            }
            let outcome = change.await;
            let case = format!("{event} at step {step}: {outcome:?}");
            let left = std::fs::read_dir(dir.path()).unwrap().count();
            if let ("deleted", Err(FileError::ChangedMeanwhile { .. })) = (event, &outcome) {
                assert_eq!(left, 0, "{case}");
                continue;
            }
            outcome.unwrap();
            assert_eq!(left, 1, "{case}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "new", "{case}");
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            match event {
                "rewritten" => assert_eq!(mode, 0o644, "{case}"),
                // Written anew, as if it had never been there.
                "deleted" => {
                    std::fs::write(dir.path().join("any"), "").unwrap();
                    let any = std::fs::metadata(dir.path().join("any")).unwrap();
                    assert_eq!(mode, any.permissions().mode() & 0o777, "{case}");
                }
                _ => assert_eq!(mode, 0o600, "{case}"),
            }
        }
        assert!(interfered > 2, "{event}: {interfered}");
    }
}

/// The guard on the guard: an open anywhere else in the tools would skip the check.
#[test]
fn files_are_opened_only_through_the_checked_opener() {
    const OPENS: [&str; 8] = [
        "File::open",
        "File::create",
        "File::options",
        "OpenOptions",
        "fs::read(",
        "fs::read_to_string",
        "fs::write(",
        "fs::copy(",
    ];
    let mut dirs = vec![std::path::PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/tools"
    ))];
    let mut seen = 0;
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.ends_with("tests.rs") || path.ends_with("files/open.rs") {
                continue;
            }
            seen += 1;
            let source = std::fs::read_to_string(&path).unwrap();
            let code = source.split("\nmod tests {").next().unwrap();
            for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
                assert!(
                    !OPENS.iter().any(|open| line.contains(open)),
                    "{}: open it through files/open.rs, which keeps off the live database: {line}",
                    path.display()
                );
            }
        }
    }
    assert!(seen > 10, "scanned {seen} files");
}
