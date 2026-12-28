//! `bash` (inline, auto-background, `bg`, `timeout`, `cwd`, a scrubbed
//! environment) and `job` (poll paging and `wait`, list, kill escalation, bounded
//! reads of a huge live log).
use std::time::{Duration, Instant};

use serde_json::json;

use crate::client::{job_id, next_cursor, poll_until};
use crate::harness::{PASS, Server, rss_kib};

const GIB: u64 = 1 << 30;

/// Wait for a file the job writes (e.g. its pid) and return its trimmed content.
async fn read_when_ready(path: &std::path::Path) -> String {
    let start = Instant::now();
    loop {
        if let Ok(s) = std::fs::read_to_string(path)
            && s.ends_with('\n')
        {
            return s.trim().to_string();
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{} never written",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_dead(pid: &str) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn bash_inline_background_and_cwd() {
    let server = Server::start().await;
    let mut s = server.session().await;

    let r = s
        .call("bash", json!({ "cmd": "echo inline-$((1+1))" }))
        .await;
    assert!(!r.is_error && r.text.contains("inline-2"), "{r:?}");

    // Past the 1 s inline window (test env) → a job id, output reachable by poll.
    let r = s
        .call(
            "bash",
            json!({ "cmd": "sleep 2; echo auto-done", "title": "auto" }),
        )
        .await;
    let id = job_id(&r.text, "auto");
    poll_until(&mut s, &id, "auto-done").await;

    // `timeout` widens the inline window.
    let r = s
        .call(
            "bash",
            json!({ "cmd": "sleep 2; echo waited", "timeout": 10 }),
        )
        .await;
    assert!(r.text.contains("waited"), "{r:?}");

    let r = s
        .call(
            "bash",
            json!({ "cmd": "echo bg-marker", "bg": true, "title": "bgjob" }),
        )
        .await;
    let id = job_id(&r.text, "bgjob");
    poll_until(&mut s, &id, "bg-marker").await;

    let r = s
        .call("bash", json!({ "cmd": "pwd", "cwd": server.dir.path() }))
        .await;
    assert!(
        r.text.contains(&server.dir.path().display().to_string()),
        "{r:?}"
    );
    let r = s
        .call(
            "bash",
            json!({ "cmd": "pwd", "cwd": "/nonexistent-e2e-dir" }),
        )
        .await;
    assert!(r.is_error, "bad cwd must be an error: {r:?}");
}

/// The server is configured through its environment here, as in Docker: nothing it
/// starts for an agent may inherit the operator's password — an agent whose
/// session was revoked could log in again with it.
#[tokio::test]
async fn children_never_inherit_the_operators_password() {
    let server = Server::start().await;
    let mut s = server.session().await;

    for args in [
        json!({ "cmd": "env; cat /proc/self/environ" }),
        json!({ "cmd": "env", "interactive": true, "timeout": 20 }),
        json!({ "cmd": "env", "bg": true, "title": "bg-env" }),
    ] {
        let mut r = s.call("bash", args.clone()).await;
        if args["bg"] == true {
            let id = job_id(&r.text, "bg-env");
            r = s
                .call("job", json!({ "action": "poll", "id": id, "wait": 20 }))
                .await;
        }
        assert!(!r.is_error && r.text.contains("PATH="), "{args}: {r:?}");
        assert!(!r.text.contains(PASS), "{args}: leaked the password");
        assert!(!r.text.contains("MCP_SSH_PASS"), "{args}: {r:?}");
    }

    // `grep` runs as a child too, and its own environ is one path away.
    let r = s
        .call(
            "file",
            json!({ "action": "grep", "pattern": "MCP_SSH_PASS", "path": "/proc/self/environ" }),
        )
        .await;
    assert!(!r.is_error && r.text.contains("no matches"), "{r:?}");
}

/// One `poll` with `wait` replaces a polling loop: it answers when the job ends,
/// not when the wait runs out.
#[tokio::test]
async fn poll_with_wait_returns_when_the_job_ends() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let r = s
        .call(
            "bash",
            json!({ "cmd": "sleep 2; echo built; exit 3", "bg": true, "title": "build" }),
        )
        .await;
    let id = job_id(&r.text, "build");
    let start = Instant::now();
    let r = s
        .call("job", json!({ "action": "poll", "id": id, "wait": 25 }))
        .await;
    assert!(
        r.text.contains("built") && r.text.contains("\"code\":3"),
        "{r:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "sat out the wait"
    );
}

#[tokio::test]
async fn job_poll_pages_and_kill_really_kills() {
    let server = Server::start().await;
    let mut s = server.session().await;

    let r = s
        .call(
            "bash",
            json!({ "cmd": "seq 1 50", "bg": true, "title": "seq" }),
        )
        .await;
    let id = job_id(&r.text, "seq");
    poll_until(&mut s, &id, "50").await;
    let newest = s
        .call("job", json!({ "action": "poll", "id": id, "limit": 5 }))
        .await;
    assert!(
        newest.text.lines().any(|l| l == "50") && !newest.text.lines().any(|l| l == "44"),
        "{newest:?}"
    );
    let cursor = next_cursor(&newest.text);
    let older = s
        .call(
            "job",
            json!({ "action": "poll", "id": id, "limit": 5, "cursor": cursor }),
        )
        .await;
    assert!(
        // Compare whole lines: the job id's HH-MM-SS can itself contain "50".
        older.text.lines().any(|l| l == "45") && !older.text.lines().any(|l| l == "50"),
        "{older:?}"
    );
    let list = s.call("job", json!({ "action": "list" })).await;
    assert!(list.text.contains(&id), "{list:?}");

    // A job that ignores SIGTERM still dies: kill escalates to SIGKILL.
    let pid_file = server.dir.path().join("trap.pid");
    let cmd = format!(
        "trap '' TERM; echo $$ > {}; while :; do sleep 1; done",
        pid_file.display()
    );
    let r = s
        .call("bash", json!({ "cmd": cmd, "bg": true, "title": "trap" }))
        .await;
    let id = job_id(&r.text, "trap");
    let pid = read_when_ready(&pid_file).await;
    let r = s.call("job", json!({ "action": "kill", "id": id })).await;
    assert!(!r.is_error, "{r:?}");
    assert!(
        wait_dead(&pid).await,
        "TERM-trapping job {pid} survived kill"
    );

    // Killing it again must not claim a second success.
    let again = s.call("job", json!({ "action": "kill", "id": id })).await;
    assert!(
        again.is_error || again.text.contains("not running") || again.text.contains("already"),
        "{again:?}"
    );
}

#[tokio::test]
async fn polling_a_huge_live_log_keeps_memory_bounded() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let r = s
        .call(
            "bash",
            json!({ "cmd": "sleep 300", "bg": true, "title": "quiet" }),
        )
        .await;
    let id = job_id(&r.text, "quiet");

    // Sparse: 2 GiB of apparent size, no real bytes written to disk.
    let log = server.job_dir().join(format!("{id}.log"));
    std::fs::OpenOptions::new()
        .write(true)
        .open(&log)
        .unwrap()
        .set_len(2 * GIB)
        .unwrap();

    let before = rss_kib(server.pid());
    let start = Instant::now();
    let first = s.call("job", json!({ "action": "poll", "id": id })).await;
    assert!(!first.is_error, "{first:?}");
    let older = s
        .call("job", json!({ "action": "poll", "id": id, "cursor": 200 }))
        .await;
    assert!(!older.is_error, "{older:?}");
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "poll took {:?}",
        start.elapsed()
    );
    let grown = rss_kib(server.pid()).saturating_sub(before);
    assert!(
        grown < 128 * 1024,
        "server RSS grew {grown} KiB polling a 2 GiB log"
    );
    s.call("job", json!({ "action": "kill", "id": id })).await;
}
