//! Restart persistence, bounded shutdown drain, private state files and process
//! memory, and what the service manager is told.
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::json;

use crate::client::{Session, job_id, poll_until};
use crate::harness::{PASS, Server};

#[tokio::test]
async fn restart_keeps_tokens_and_history() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let r = s
        .call(
            "bash",
            json!({ "cmd": "echo persisted", "bg": true, "title": "hist" }),
        )
        .await;
    let id = job_id(&r.text, "hist");
    poll_until(&mut s, &id, "persisted").await;
    let token = s.token().to_string();

    let (dir, exited) = server.terminate(Duration::from_secs(15));
    assert!(exited, "server did not stop");
    let server = Server::start_in(dir).await;

    let mut s = Session::open(&server.base, &token).await;
    let list = s.call("job", json!({ "action": "list" })).await;
    assert!(
        list.text.contains(&id),
        "history lost across restart: {list:?}"
    );
    let r = s.call("job", json!({ "action": "poll", "id": id })).await;
    assert!(r.text.contains("persisted"), "{r:?}");
}

#[tokio::test]
async fn sigterm_with_an_open_stream_exits_within_the_drain_deadline() {
    let server = Server::start().await;
    // An initialized session holding its standalone SSE stream (GET /mcp) open
    // across the shutdown.
    let s = server.session().await;
    let stream = s.stream().await;
    assert_eq!(stream.status(), StatusCode::OK, "no SSE stream held open");

    let start = Instant::now();
    let (_dir, exited) = server.terminate(Duration::from_secs(15));
    assert!(exited, "still running {:?} after SIGTERM", start.elapsed());
    drop(stream);
}

#[tokio::test]
async fn db_and_job_logs_are_private() {
    let server = Server::start().await;
    let mut s = server.session().await;
    let r = s
        .call(
            "bash",
            json!({ "cmd": "echo mode-marker", "bg": true, "title": "mode" }),
        )
        .await;
    let id = job_id(&r.text, "mode");
    poll_until(&mut s, &id, "mode-marker").await;

    let mode = |p: std::path::PathBuf| std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(server.db_path()), 0o600, "DB holds tokens");
    assert_eq!(
        mode(server.job_dir().join(format!("{id}.log"))),
        0o600,
        "job output"
    );
}

#[tokio::test]
async fn the_server_environment_is_closed_to_its_tools_and_commands() {
    // SAFETY: geteuid(2) has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("SKIPPED: root reads any /proc/<pid>/environ, whatever the server does");
        return;
    }
    let server = Server::start().await;
    let mut s = server.session().await;
    let by_pid = format!("/proc/{}/environ", server.pid());

    for path in ["/proc/self/environ", by_pid.as_str()] {
        let r = s
            .call("file", json!({ "action": "read", "path": path }))
            .await;
        assert!(r.is_error, "{path} was readable");
        assert!(!r.text.contains(PASS), "{path} returned the password");
    }
    let r = s
        .call("bash", json!({ "cmd": format!("cat {by_pid}") }))
        .await;
    assert!(!r.text.contains(PASS), "a command read the password");
    assert!(r.text.contains("Permission denied"), "{r:?}");

    // The flag ends at exec: a command can still inspect itself.
    let r = s
        .call("bash", json!({ "cmd": "cat /proc/self/environ" }))
        .await;
    assert!(!r.is_error, "{r:?}");
    assert!(r.text.contains("PATH="), "{r:?}");
}

#[tokio::test]
async fn the_service_manager_hears_ready_then_pings_then_stopping() {
    let dir = tempfile::tempdir().expect("tempdir");
    let address = dir.path().join("notify");
    let manager = UnixDatagram::bind(&address).expect("bind the manager's socket");
    manager
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let next = || {
        let mut buf = [0; 64];
        let n = manager.recv(&mut buf).expect("a notification within 5s");
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };

    let env = [
        ("NOTIFY_SOCKET", address.to_str().expect("utf-8 path")),
        ("WATCHDOG_USEC", "400000"),
    ];
    let server = Server::start_with(dir, &env).await;
    assert_eq!(next(), "READY=1");
    assert_eq!(next(), "WATCHDOG=1");
    assert_eq!(next(), "WATCHDOG=1");

    let (_dir, exited) = server.terminate(Duration::from_secs(15));
    assert!(exited, "server did not stop");
    while next() != "STOPPING=1" {}
}
