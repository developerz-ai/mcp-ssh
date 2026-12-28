//! `file`: write/append/read/edit, device reads, symlink-safe delete, no-clobber
//! move.
use std::time::{Duration, Instant};

use serde_json::json;

use crate::harness::Server;

#[tokio::test]
async fn file_ops_and_their_edge_cases() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let root = server.dir.path();
    let p = |name: &str| root.join(name).display().to_string();

    let r = s
        .call(
            "file",
            json!({ "action": "write", "path": p("a.txt"), "content": "one\n" }),
        )
        .await;
    assert!(!r.is_error, "{r:?}");
    s.call(
        "file",
        json!({ "action": "append", "path": p("a.txt"), "content": "two\n" }),
    )
    .await;
    let r = s
        .call("file", json!({ "action": "read", "path": p("a.txt") }))
        .await;
    assert!(r.text.contains("one") && r.text.contains("two"), "{r:?}");

    // A device never ends: refuse it promptly instead of pinning a core.
    let start = Instant::now();
    let r = s
        .call("file", json!({ "action": "read", "path": "/dev/zero" }))
        .await;
    assert!(r.is_error, "{r:?}");
    assert!(start.elapsed() < Duration::from_secs(5));

    // `delete link/` removes the link, never the directory it points at.
    std::fs::create_dir(root.join("target")).unwrap();
    std::fs::write(root.join("target/keep.txt"), "keep").unwrap();
    std::os::unix::fs::symlink(root.join("target"), root.join("link")).unwrap();
    s.call(
        "file",
        json!({ "action": "delete", "path": format!("{}/", p("link")) }),
    )
    .await;
    assert!(
        root.join("target/keep.txt").exists(),
        "symlink target was emptied"
    );

    // A non-empty directory needs recursive=true.
    let r = s
        .call("file", json!({ "action": "delete", "path": p("target") }))
        .await;
    assert!(r.is_error && root.join("target/keep.txt").exists(), "{r:?}");

    // move never clobbers.
    std::fs::write(root.join("b.txt"), "b").unwrap();
    let r = s
        .call(
            "file",
            json!({ "action": "move", "src": p("a.txt"), "dest": p("b.txt") }),
        )
        .await;
    assert!(r.is_error, "{r:?}");
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b");
    assert!(root.join("a.txt").exists());
}

#[tokio::test]
async fn edit_changes_one_place_without_rewriting_the_file() {
    use std::os::unix::fs::PermissionsExt;

    let server = Server::start().await;
    let mut s = server.session().await;
    let conf = server.dir.path().join("app.conf");
    std::fs::write(&conf, "port = 80\nadmin_port = 80\nname = \u{e9}\n").unwrap();
    std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).unwrap();
    let edit =
        |old: &str, new: &str| json!({ "action": "edit", "path": conf, "old": old, "new": new });

    // Ambiguous: refused with the count, and nothing is written.
    let r = s.call("file", edit("port = 80", "port = 81")).await;
    assert!(r.is_error && r.text.contains("2 times"), "{r:?}");
    let r = s.call("file", edit("port = 443", "port = 81")).await;
    assert!(r.is_error && r.text.contains("not found"), "{r:?}");

    let r = s
        .call("file", edit("\nadmin_port = 80", "\nadmin_port = 81"))
        .await;
    assert!(!r.is_error && r.text.contains("1 occurrence"), "{r:?}");
    let mut all = edit("port = 8", "port = 9");
    all["replace_all"] = json!(true);
    let r = s.call("file", all).await;
    assert!(!r.is_error && r.text.contains("2 occurrences"), "{r:?}");
    assert_eq!(
        std::fs::read_to_string(&conf).unwrap(),
        "port = 90\nadmin_port = 91\nname = \u{e9}\n"
    );
    let mode = std::fs::metadata(&conf).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "an edited secret file stays private");
}

/// Clients send tool calls in parallel, and agents share files: every change that
/// reports success is in the file afterwards, and none is turned away for being
/// simultaneous.
#[tokio::test]
async fn simultaneous_changes_to_one_file_all_land() {
    let server = Server::start().await;
    let mut a = server.session_as("a").await;
    let mut b = server.session_as("b").await;
    let mut c = server.session_as("c").await;
    let real = server.dir.path().join("real.conf");
    let link = server.dir.path().join("link.conf");
    std::fs::write(&real, "").unwrap();
    std::os::unix::fs::symlink("real.conf", &link).unwrap();
    for round in 0..25 {
        std::fs::write(&real, "x = old\ny = old\n").unwrap();
        let edit = |path, key: &str| {
            let (old, new) = (format!("{key} = old"), format!("{key} = new"));
            json!({ "action": "edit", "path": path, "old": old, "new": new })
        };
        let replies = tokio::join!(
            a.call("file", edit(&real, "x")),
            b.call("file", edit(&link, "y")),
            c.call(
                "file",
                json!({ "action": "append", "path": real, "content": "z\n" })
            ),
        );
        let text = std::fs::read_to_string(&real).unwrap();
        assert_eq!(text, "x = new\ny = new\nz\n", "round {round}: {replies:?}");
    }
}

/// A write lock another process could not get on `path` now, by the pid holding
/// it off: SQLite marks a database in use with exactly these.
fn lock_holder(path: &std::path::Path) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path).unwrap();
    // SAFETY: an all-zero `flock` is valid: it names the whole file.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    // SAFETY: F_GETLK only fills in the `flock` it is given, for our own fd.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) };
    assert_eq!(rc, 0, "F_GETLK");
    (lock.l_type != libc::F_UNLCK as libc::c_short).then_some(lock.l_pid as u32)
}

/// Closing any descriptor of a file drops all of a process's POSIX locks on it, so
/// one read of the server's own database makes it look abandoned: the next process
/// to close it deletes the WAL the server still writes to, and from then on a
/// revoked session stays valid. Whatever name the file goes by, `file` refuses.
#[tokio::test]
async fn the_live_database_is_never_opened_replaced_or_removed() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let dir = server.dir.path();
    let db = server.db_path();
    let with = |suffix: &str| format!("{}{suffix}", db.display());
    let at = |name: &str| dir.join(name).display().to_string();
    std::os::unix::fs::symlink(&db, dir.join("symlink")).unwrap();
    std::fs::hard_link(&db, dir.join("hardlink")).unwrap();
    let locked = || [db.clone(), with("-shm").into()].map(|p| lock_holder(&p));
    let held = [Some(server.pid()); 2];
    assert_eq!(locked(), held, "the premise: a running server holds both");

    for path in [
        with(""),
        with("-wal"),
        with("-shm"),
        at("symlink"),
        at("hardlink"),
        at("home/../state/mcp-ssh.db"),
    ] {
        for args in [
            json!({ "action": "read", "path": path, "limit": 1 }),
            json!({ "action": "edit", "path": path, "old": "SQLite", "new": "sqlite" }),
            json!({ "action": "append", "path": path, "content": "" }),
            json!({ "action": "write", "path": path, "content": "" }),
        ] {
            let r = s.call("file", args.clone()).await;
            assert!(
                r.is_error && r.text.contains("mcp-ssh backup"),
                "{args}: {r:?}"
            );
            assert_eq!(locked(), held, "{args} dropped the server's locks");
        }
    }
    // Not opened, but gone all the same: the files, and the directory around them.
    for path in [with(""), with("-wal"), at("state")] {
        for args in [
            json!({ "action": "delete", "path": path, "recursive": true }),
            json!({ "action": "move", "src": path, "dest": at("moved") }),
        ] {
            let r = s.call("file", args.clone()).await;
            assert!(
                r.is_error && r.text.contains("mcp-ssh backup"),
                "{args}: {r:?}"
            );
        }
    }
    // A symlink to it is only a name, and goes like any other.
    let r = s
        .call("file", json!({ "action": "delete", "path": at("symlink") }))
        .await;
    assert!(!r.is_error && db.exists(), "{r:?}");

    // What the locks are for: another process comes and goes, the WAL stays.
    let other = rusqlite::Connection::open(&db).unwrap();
    let tokens = "SELECT count(*) FROM access_tokens";
    let n: i64 = other.query_row(tokens, [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    drop(other);
    assert!(std::path::Path::new(&with("-wal")).exists(), "WAL deleted");
}
