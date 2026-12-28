//! The admin commands as an operator runs them: the real binary, its exit codes, and
//! files created under a umask that hides nothing. No HTTP; `tests/e2e` drives that.
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;

/// `mcp-ssh <args>` on the state in `dir`, from a shell that first runs `setup`.
fn mcp_ssh(dir: &Path, setup: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(format!("umask 0; {setup} exec \"$0\" \"$@\""))
        .arg(env!("CARGO_BIN_EXE_mcp-ssh"))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("MCP_SSH_CONFIG", dir.join("absent-config.toml"))
        .env("MCP_SSH_BIND", "127.0.0.1:0")
        .env("MCP_SSH_USER", "admin-cli")
        .env("MCP_SSH_PASS", "admin-cli-password")
        .env("MCP_SSH_DB", db_path(dir))
        .env("MCP_SSH_JOB_DIR", dir.join("jobs"))
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null());
    cmd
}

fn run(dir: &Path, args: &[&str]) -> Output {
    mcp_ssh(dir, "", args).output().expect("run mcp-ssh")
}

fn db_path(dir: &Path) -> PathBuf {
    dir.join("mcp-ssh.db")
}

/// Cap every file the command writes at `kib`, failing the write as a full disk does
/// (the default would be a signal).
fn file_limit(kib: u32) -> String {
    format!("trap '' XFSZ; ulimit -f {};", kib * 2)
}

struct Server(Child);

impl Server {
    fn start(dir: &Path) -> Self {
        let child = mcp_ssh(dir, "", &["serve"]).spawn().expect("spawn server");
        let server = Self(child);
        let start = Instant::now();
        // The admin commands refuse a database the server has not migrated yet.
        while !run(dir, &["sessions"]).status.success() {
            assert!(start.elapsed() < Duration::from_secs(20), "server not up");
            std::thread::sleep(Duration::from_millis(50));
        }
        server
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The database of a release from before schema versions, with 1 MiB of job output.
fn old_database(dir: &Path) {
    Connection::open(db_path(dir))
        .unwrap()
        .execute_batch(
            "CREATE TABLE access_tokens (token TEXT PRIMARY KEY, expires_unix INTEGER NOT NULL);
             CREATE TABLE refresh_tokens (token TEXT PRIMARY KEY, expires_unix INTEGER NOT NULL);
             CREATE TABLE clients (client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL,
                                   PRIMARY KEY (client_id, redirect_uri));
             CREATE TABLE jobs (id TEXT PRIMARY KEY, title TEXT, status TEXT NOT NULL,
                                code INTEGER, error TEXT, started_unix INTEGER NOT NULL,
                                output_tail TEXT, pgid INTEGER);
             INSERT INTO jobs (id, status, started_unix, output_tail)
                 VALUES ('old', 'exited', unixepoch(), hex(zeroblob(524288)));",
        )
        .unwrap();
}

fn query(path: &Path, sql: &str) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn an_upgrade_and_a_backup_leave_private_copies() {
    let dir = tempfile::tempdir().unwrap();
    old_database(dir.path());
    let _server = Server::start(dir.path());

    let snapshot = dir.path().join("mcp-ssh.db.v0.bak");
    assert_eq!(mode(&snapshot), 0o600, "snapshot");
    assert_eq!(query(&snapshot, "PRAGMA user_version"), 0);
    assert_eq!(query(&snapshot, "SELECT COUNT(*) FROM jobs"), 1);

    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("backup.db");
    let dest_arg = dest.to_str().unwrap();
    let made = run(dir.path(), &["backup", dest_arg]);
    assert!(made.status.success(), "{}", stderr(&made));
    assert_eq!(mode(&dest), 0o600, "backup");
    assert_eq!(query(&dest, "SELECT COUNT(*) FROM jobs"), 1);

    let before = std::fs::read(&dest).unwrap();
    let again = run(dir.path(), &["backup", dest_arg]);
    assert_eq!(again.status.code(), Some(1));
    assert!(stderr(&again).contains("already exists"), "{again:?}");
    assert_eq!(std::fs::read(&dest).unwrap(), before);
    assert_eq!(entries(out.path()), 1);
}

#[test]
fn a_full_disk_fails_a_backup_without_leaving_a_file() {
    let dir = tempfile::tempdir().unwrap();
    old_database(dir.path());
    let _server = Server::start(dir.path());
    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("backup.db");

    let full = mcp_ssh(
        dir.path(),
        &file_limit(256),
        &["backup", dest.to_str().unwrap()],
    )
    .output()
    .unwrap();

    assert_eq!(full.status.code(), Some(1), "{full:?}");
    assert_eq!(entries(out.path()), 0);
}

#[test]
fn a_full_disk_stops_an_upgrade_before_it_changes_anything() {
    let dir = tempfile::tempdir().unwrap();
    old_database(dir.path());

    let full = mcp_ssh(dir.path(), &file_limit(256), &["serve"])
        .output()
        .unwrap();

    assert_eq!(full.status.code(), Some(1), "{full:?}");
    assert!(
        stderr(&full).contains("left unchanged at schema v0"),
        "{full:?}"
    );
    assert_eq!(entries(dir.path()), 1, "only the database");
    assert_eq!(query(&db_path(dir.path()), "PRAGMA user_version"), 0);
    let _server = Server::start(dir.path()); // with room again, it upgrades
}

#[test]
fn a_mistyped_agent_revokes_nobody_and_fails() {
    let dir = tempfile::tempdir().unwrap();
    let _server = Server::start(dir.path());
    let conn = Connection::open(db_path(dir.path())).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute_batch("INSERT INTO access_tokens VALUES ('hash', 'c', 'f', unixepoch() + 3600)")
        .unwrap();
    let logins = || query(&db_path(dir.path()), "SELECT COUNT(*) FROM access_tokens");

    let unknown = run(dir.path(), &["sessions", "--revoke", "Nobody#0000"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).contains("Nobody#0000"), "{unknown:?}");
    for empty in [
        &["sessions", "--revoke", ""][..],
        &["sessions", "--revoke="],
    ] {
        assert_eq!(run(dir.path(), empty).status.code(), Some(2));
    }
    assert_eq!(logins(), 1);

    assert!(run(dir.path(), &["sessions", "--revoke"]).status.success());
    assert_eq!(logins(), 0);
}

/// A process loses its locks on a file when it closes *any* descriptor of it, so an
/// agent reading the database files with the `file` tool leaves the server looking
/// gone. An admin command must not take the WAL away from it then: the server would
/// go on writing to a deleted file, and lose all of it at its next restart.
#[test]
fn an_admin_command_never_removes_the_wal_of_a_live_server() {
    let dir = tempfile::tempdir().unwrap();
    drop(Server::start(dir.path())); // killed: its database and WAL stay
    let db = db_path(dir.path());
    // This process stands in for the server.
    let server = Connection::open(&db).unwrap();
    server
        .execute_batch("INSERT INTO clients VALUES ('before', 'u', 0, NULL, NULL)")
        .unwrap();
    for name in ["mcp-ssh.db", "mcp-ssh.db-shm"] {
        drop(std::fs::File::open(dir.path().join(name)).unwrap());
    }

    assert!(run(dir.path(), &["sessions"]).status.success());

    server
        .execute_batch("INSERT INTO clients VALUES ('after', 'u', 0, NULL, NULL)")
        .unwrap();
    let copy = dir.path().join("copy.db");
    let copied = run(dir.path(), &["backup", copy.to_str().unwrap()]);
    assert!(copied.status.success(), "{}", stderr(&copied));
    assert_eq!(query(&copy, "SELECT COUNT(*) FROM clients"), 2);
}
