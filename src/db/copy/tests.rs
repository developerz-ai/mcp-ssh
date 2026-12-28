use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;
use crate::db::Db;
use crate::db::migrations::SCHEMA_VERSION;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The file names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn count(path: &Path, sql: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn version_of(path: &Path) -> i64 {
    count(path, "PRAGMA user_version")
}

/// A database as releases before versioning left it: tables, and `user_version` 0.
fn unversioned(path: &Path) {
    Connection::open(path)
        .unwrap()
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE access_tokens (token TEXT PRIMARY KEY, expires_unix INTEGER NOT NULL);
             CREATE TABLE refresh_tokens (token TEXT PRIMARY KEY, expires_unix INTEGER NOT NULL);
             CREATE TABLE clients (client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL,
                                   PRIMARY KEY (client_id, redirect_uri));
             INSERT INTO access_tokens VALUES ('old-login', 9999999999);
             INSERT INTO clients VALUES ('c0', 'https://app/cb');",
        )
        .unwrap();
}

/// A database that reads as version `v` but has today's tables, so that opening it
/// fails at step `v + 1`. Enough to see what is snapshotted, and that it is once.
fn relabelled(path: &Path, v: i64) {
    Db::open(path).unwrap();
    Connection::open(path)
        .unwrap()
        .pragma_update(None, "user_version", v)
        .unwrap();
}

// ---- before an upgrade ----

#[test]
fn an_upgrade_keeps_an_owner_only_snapshot_of_the_unversioned_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    unversioned(&path);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    Db::open(&path).unwrap();

    assert_eq!(version_of(&path), SCHEMA_VERSION);
    assert_eq!(names(dir.path()), ["mcp-ssh.db", "mcp-ssh.db.v0.bak"]);
    let snapshot = dir.path().join("mcp-ssh.db.v0.bak");
    assert_eq!(
        mode(&snapshot),
        0o600,
        "whatever the database's own mode was"
    );
    assert_eq!(version_of(&snapshot), 0, "what the old release opens");
    // The upgrade drops plaintext logins; the snapshot still has them.
    assert_eq!(count(&path, "SELECT COUNT(*) FROM access_tokens"), 0);
    assert_eq!(count(&snapshot, "SELECT COUNT(*) FROM access_tokens"), 1);
}

#[test]
fn neither_a_new_database_nor_a_current_one_is_snapshotted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    Db::open(&path).unwrap();
    Db::open(&path).unwrap();
    assert_eq!(names(dir.path()), ["mcp-ssh.db"]);
}

/// The old release may still be writing when the new one starts. Whatever it
/// committed before the upgrade is in the snapshot: no row can fall between the two.
#[test]
fn the_snapshot_is_exactly_what_the_upgrade_started_from() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    unversioned(&path);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let old = Connection::open(&path).unwrap();
            old.busy_timeout(Duration::from_secs(5)).unwrap();
            for i in 1..200_000 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                old.execute(
                    "INSERT INTO clients (client_id, redirect_uri) VALUES (?1, 'https://app/cb')",
                    [format!("c{i}")],
                )
                .unwrap();
                // Room for the upgrade to take the lock between two writes.
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        std::thread::sleep(Duration::from_millis(50));
        let opened = Db::open(&path);
        stop.store(true, Ordering::Relaxed);
        opened.unwrap();
    });

    // The upgrade stamps the clients it finds; a row the old release adds later
    // reads 0.
    let upgraded = count(&path, "SELECT COUNT(*) FROM clients WHERE created_unix > 0");
    let kept = count(
        &dir.path().join("mcp-ssh.db.v0.bak"),
        "SELECT COUNT(*) FROM clients",
    );
    assert!(kept > 1, "the old release was writing");
    assert_eq!(kept, upgraded);
}

#[test]
fn two_processes_upgrading_at_once_make_one_good_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    unversioned(&path);
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|s| {
        let open = || {
            start.wait();
            Db::open(&path).map(drop)
        };
        let (a, b) = (s.spawn(open), s.spawn(open));
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
    });
    assert_eq!(names(dir.path()), ["mcp-ssh.db", "mcp-ssh.db.v0.bak"]);
    assert_eq!(version_of(&dir.path().join("mcp-ssh.db.v0.bak")), 0);
}

#[test]
fn no_snapshot_means_no_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    unversioned(&path);
    // Something that can't be replaced sits at the snapshot's name.
    let blocked = dir.path().join("mcp-ssh.db.v0.bak");
    std::fs::create_dir(&blocked).unwrap();

    let error = Db::open(&path).unwrap_err();

    assert!(
        matches!(error, DbError::Snapshot { version: 0, .. }),
        "{error:?}"
    );
    assert_eq!(version_of(&path), 0, "left as it was");
    assert_eq!(count(&path, "SELECT COUNT(*) FROM access_tokens"), 1);
    assert_eq!(names(dir.path()), ["mcp-ssh.db", "mcp-ssh.db.v0.bak"]);

    std::fs::remove_dir(&blocked).unwrap();
    Db::open(&path).expect("the next start upgrades");
}

#[test]
fn what_a_killed_upgrade_left_behind_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    unversioned(&path);
    for leftover in ["mcp-ssh.db.bak.partial", "mcp-ssh.db.bak.partial-journal"] {
        std::fs::write(dir.path().join(leftover), "half a page").unwrap();
    }

    Db::open(&path).unwrap();

    assert_eq!(names(dir.path()), ["mcp-ssh.db", "mcp-ssh.db.v0.bak"]);
    assert_eq!(version_of(&dir.path().join("mcp-ssh.db.v0.bak")), 0);
}

#[test]
fn old_snapshots_go_but_the_newest_and_unrelated_files_stay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    relabelled(&path, 3);
    // Oldest first. v5 is what is left of an upgrade that was rolled back, so the
    // snapshot about to be made has a lower version than an existing one.
    let aged = |name: &str, days: u64| {
        let file = File::create(dir.path().join(name)).unwrap();
        let age = Duration::from_secs(days * 24 * 3600);
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    };
    aged("mcp-ssh.db.v1.bak", 30);
    aged("mcp-ssh.db.v2.bak", 20);
    aged("mcp-ssh.db.v5.bak", 10);
    aged("mcp-ssh.db.bak", 90);
    aged("mcp-ssh.db.v1.bak.mine", 90);
    aged("other.db.v1.bak", 90);

    // The snapshot comes before the first step, which fails here.
    assert!(Db::open(&path).is_err());

    assert_eq!(
        names(dir.path()),
        [
            "mcp-ssh.db",
            "mcp-ssh.db.bak",
            "mcp-ssh.db.v1.bak.mine",
            "mcp-ssh.db.v3.bak",
            "mcp-ssh.db.v5.bak",
            "other.db.v1.bak",
        ]
    );
}

// ---- mcp-ssh backup ----

/// Two rows per transaction, so a copy that caught half of one shows.
fn insert_pairs(path: &Path, stop: &AtomicBool) {
    let conn = Connection::open(path).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    for i in 0..200_000 {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        conn.execute_batch(&format!(
            "BEGIN IMMEDIATE;
             INSERT INTO jobs (id, status, started_unix) VALUES ('a{i}', 'running', 1);
             INSERT INTO jobs (id, status, started_unix) VALUES ('b{i}', 'running', 1);
             COMMIT;"
        ))
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_taken_under_a_writer_is_consistent_and_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    let _server = Db::open(&path).unwrap();
    let cli = Db::open_existing(&path).unwrap();
    let out = tempfile::tempdir().unwrap();

    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let (path, stop) = (path.clone(), stop.clone());
        move || insert_pairs(&path, &stop)
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    for i in 0..5 {
        cli.backup(out.path().join(format!("{i}.db")))
            .await
            .unwrap();
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();

    assert_eq!(names(out.path()), ["0.db", "1.db", "2.db", "3.db", "4.db"]);
    let mut seen = 0;
    for i in 0..5 {
        let copy = out.path().join(format!("{i}.db"));
        assert_eq!(mode(&copy), 0o600);
        let db = Db::open_existing(&copy).expect("a backup is a database");
        let (jobs, check): (i64, String) = db
            .call(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get(0))?,
                    c.query_row("PRAGMA integrity_check", [], |r| r.get(0))?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(check, "ok");
        assert_eq!(jobs % 2, 0, "half a transaction in the copy");
        assert!(jobs >= seen);
        seen = jobs;
    }
    assert!(seen > 0, "the writer was writing");
}

#[tokio::test]
async fn a_backup_never_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("mcp-ssh.db")).unwrap();
    let out = tempfile::tempdir().unwrap();
    let taken = out.path().join("taken");
    std::fs::write(&taken, "precious").unwrap();
    let dangling = out.path().join("dangling");
    std::os::unix::fs::symlink("nowhere", &dangling).unwrap();

    for dest in [taken.clone(), dangling, out.path().to_path_buf()] {
        let error = db.backup(dest).await.unwrap_err();
        assert!(matches!(error, DbError::Exists(_)), "{error:?}");
    }

    assert_eq!(std::fs::read_to_string(&taken).unwrap(), "precious");
    assert_eq!(names(out.path()), ["dangling", "taken"], "nothing added");
}

/// The names in `dir` that were given or written to while `run` ran, in order, one per
/// event. The kernel queues each event before the call causing it returns, so nothing
/// here depends on which thread runs when.
fn recorded(dir: &Path, run: impl FnOnce()) -> Vec<String> {
    let events = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_MODIFY | libc::IN_CLOSE_WRITE;
    let c_dir = CString::new(dir.as_os_str().as_bytes()).unwrap();
    // SAFETY: plain inotify calls; the new descriptor is owned by `queue` alone, and
    // `c_dir` outlives the call that reads it.
    let mut queue = unsafe {
        let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(fd >= 0, "{}", Error::last_os_error());
        let queue = File::from_raw_fd(fd);
        let watch = libc::inotify_add_watch(fd, c_dir.as_ptr(), events);
        assert!(watch >= 0, "{}", Error::last_os_error());
        queue
    };
    run();
    let mut names = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let read = match queue.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return names,
            Err(e) => panic!("{e}"),
        };
        let mut rest = &buf[..read];
        while !rest.is_empty() {
            // `struct inotify_event`: 16 bytes, the last 4 the length of the padded name.
            let len = u32::from_ne_bytes(rest[12..16].try_into().unwrap()) as usize;
            let name = CStr::from_bytes_until_nul(&rest[16..16 + len]).unwrap();
            names.push(name.to_str().unwrap().to_string());
            rest = &rest[16 + len..];
        }
    }
}

/// Killed at any moment, a backup must not leave something at its name that is not
/// one. So the name is given once, and that is the last thing to happen to any file:
/// an empty one claiming it first, or a write after it, shows up as another event.
#[test]
fn a_backup_gets_its_name_only_when_it_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    Db::open(&path).unwrap();
    let conn = Connection::open(&path).unwrap();
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("b.db");

    let seen = recorded(out.path(), || backup(&conn, &dest).unwrap());

    let (last, before) = seen.split_last().unwrap();
    assert_eq!(last, "b.db", "{seen:?}");
    assert!(!before.is_empty(), "the copy was made under another name");
    assert!(!before.contains(last), "{seen:?}");
    assert_eq!(names(out.path()), ["b.db"], "no partial file left");
}

/// An upgrade deletes old snapshots by their name, so a backup may not carry one.
#[tokio::test]
async fn a_backup_is_refused_a_name_the_database_uses_itself() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    // The operator may well name the directory by another path.
    std::os::unix::fs::symlink(&state, dir.path().join("link")).unwrap();
    let db = Db::open(&state.join("mcp-ssh.db")).unwrap();
    let before = names(&state);

    for name in [
        "mcp-ssh.db.v42.bak",
        "mcp-ssh.db.bak.partial",
        "mcp-ssh.db.bak.partial-journal",
        "mcp-ssh.db-journal",
        "mcp-ssh.db-wal",
    ] {
        for dest in [state.join(name), dir.path().join("link").join(name)] {
            let error = db.backup(dest.clone()).await.unwrap_err();
            assert!(matches!(error, DbError::Reserved(_)), "{dest:?}: {error}");
        }
    }
    assert_eq!(names(&state), before, "nothing written");

    // Only these names, and only beside the database.
    for dest in [
        state.join("mcp-ssh.db.v42.bak.db"),
        state.join("mcp-ssh.db.bak"),
        state.join("other.db.v42.bak"),
        dir.path().join("mcp-ssh.db.v42.bak"),
    ] {
        db.backup(dest.clone()).await.unwrap();
        assert!(Db::open_existing(&dest).is_ok(), "{dest:?}");
    }
}

/// The names to keep clear of are those beside the real file, where SQLite puts its
/// own. A snapshot goes there too when the configured path is a symlink.
#[tokio::test]
async fn a_symlinked_database_has_its_snapshots_beside_the_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let (real, conf) = (dir.path().join("real"), dir.path().join("conf"));
    std::fs::create_dir(&real).unwrap();
    std::fs::create_dir(&conf).unwrap();
    unversioned(&real.join("state.db"));
    let link = conf.join("mcp-ssh.db");
    std::os::unix::fs::symlink(real.join("state.db"), &link).unwrap();

    let db = Db::open(&link).unwrap();

    assert_eq!(names(&conf), ["mcp-ssh.db"]);
    assert!(real.join("state.db.v0.bak").exists());
    let reserved = db.backup(real.join("state.db.v1.bak")).await;
    assert!(matches!(reserved, Err(DbError::Reserved(_))));
}

/// A database damaged past its first pages opens, and fails the copy midway.
#[tokio::test]
async fn a_failed_backup_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mcp-ssh.db");
    Db::open(&path).unwrap();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO jobs (id, status, started_unix, output_tail) VALUES ('j', 'exited', 1, ?1)",
            ["x".repeat(400_000)],
        )
        .unwrap();
    }
    let mut bytes = std::fs::read(&path).unwrap();
    let half = bytes.len() / 2;
    bytes[half..].fill(0xff);
    std::fs::write(&path, bytes).unwrap();
    let out = tempfile::tempdir().unwrap();

    let db = Db::open_existing(&path).unwrap();
    assert!(db.backup(out.path().join("b.db")).await.is_err());
    assert_eq!(names(out.path()), [""; 0]);

    let nowhere = db.backup(out.path().join("missing/b.db")).await;
    assert!(matches!(nowhere, Err(DbError::Io(..))), "{nowhere:?}");
}

/// How link(2) answers on FAT (`EPERM`), and on network and FUSE mounts without it.
#[test]
fn a_filesystem_without_hard_links_is_named_as_the_reason() {
    let dest = Path::new("/mnt/usb/b.db");
    let refused = |errno| link_refused(dest)(Error::from_raw_os_error(errno));
    for errno in [libc::EPERM, libc::EOPNOTSUPP, libc::ENOSYS] {
        assert!(matches!(refused(errno), DbError::NoHardLinks(_)), "{errno}");
    }
    assert!(matches!(refused(libc::EEXIST), DbError::Exists(_)));
    assert!(matches!(refused(libc::EIO), DbError::Io(..)));
}

/// Names SQLite gives a meaning of its own are still just file names here.
#[test]
fn a_destination_is_always_a_path() {
    for name in [":memory:", "file:x.db?mode=memory"] {
        let resolved = absolute(Path::new(name)).unwrap();
        assert!(resolved.is_absolute() && resolved.ends_with(name));
    }
    assert!(absolute(Path::new("")).is_err());
}
