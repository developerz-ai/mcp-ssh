//! `sd_notify` against a real datagram socket standing in for the manager's.
use super::*;

/// The manager's end: a bound socket whose reads give up after 5s.
fn manager_at(address: &SocketAddr) -> UnixDatagram {
    let manager = UnixDatagram::bind_addr(address).expect("bind the manager's socket");
    manager
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    manager
}

fn manager_in(dir: &tempfile::TempDir) -> (UnixDatagram, OsString) {
    let path = dir.path().join("notify");
    let manager = manager_at(&SocketAddr::from_pathname(&path).unwrap());
    (manager, path.into_os_string())
}

/// The next message, received off the runtime's threads.
async fn next(manager: &UnixDatagram) -> String {
    let manager = manager.try_clone().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut buf = [0; 64];
        let _ = tx.send(manager.recv(&mut buf).map(|n| buf[..n].to_vec()));
    });
    String::from_utf8(rx.await.unwrap().expect("a message within 5s")).unwrap()
}

#[tokio::test]
async fn announces_readiness_then_pings_then_says_it_is_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, address) = manager_in(&dir);
    let notifier = Arc::new(Notifier::new(Some(address), Some("40000"), None));
    let announcing = tokio::spawn(notifier.clone().announce());

    assert_eq!(next(&manager).await, "READY=1", "before any ping");
    for _ in 0..3 {
        assert_eq!(next(&manager).await, "WATCHDOG=1");
    }
    announcing.abort();
    let _ = announcing.await;
    notifier.stopping();
    while next(&manager).await != "STOPPING=1" {}
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_abstract_address_is_reached() {
    let name = format!("mcp-ssh-notify-test-{}", std::process::id());
    let manager = manager_at(&SocketAddr::from_abstract_name(&name).unwrap());
    let notifier = Notifier::new(Some(format!("@{name}").into()), None, None);
    Arc::new(notifier).announce().await;
    assert_eq!(next(&manager).await, "READY=1");
}

/// The rule the watchdog hangs on: a restart kills every background job, so a
/// database that stopped answering must not cost a ping. Here one holds the only
/// blocking thread there is.
#[test]
fn a_wedged_database_does_not_stop_the_pings() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (manager, address) = manager_in(&dir);
    let (release, wedged) = std::sync::mpsc::channel::<()>();
    runtime.block_on(async {
        let database = crate::db::Db::memory();
        let stuck = tokio::spawn(async move {
            database
                .call(move |_| {
                    let _ = wedged.recv();
                    Ok(())
                })
                .await
        });
        let notifier = Notifier::new(Some(address), Some("40000"), None);
        tokio::spawn(Arc::new(notifier).announce());
        assert_eq!(next(&manager).await, "READY=1");
        for _ in 0..3 {
            assert_eq!(next(&manager).await, "WATCHDOG=1");
        }
        assert!(!stuck.is_finished(), "the database was wedged throughout");
        drop(release);
    });
}

#[tokio::test]
async fn a_full_queue_delays_readiness_but_does_not_lose_it() {
    let dir = tempfile::tempdir().unwrap();
    let (manager, address) = manager_in(&dir);
    // One sender hits its own buffer limit first: go on until a fresh one can't send.
    loop {
        let other = UnixDatagram::unbound().unwrap();
        other.set_nonblocking(true).unwrap();
        if other.send_to(b"X=1", &address).is_err() {
            break;
        }
        while other.send_to(b"X=1", &address).is_ok() {}
    }
    let notifier = Arc::new(Notifier::new(Some(address), None, None));
    let announcing = tokio::spawn(notifier.announce());
    tokio::time::sleep(RETRY).await;
    assert!(!announcing.is_finished(), "gave up on a full queue");
    while next(&manager).await != "READY=1" {}
}

#[tokio::test]
async fn without_a_socket_it_does_nothing() {
    let notifier = Arc::new(Notifier::new(None, Some("40000"), None));
    notifier.stopping();
    // Returns although a watchdog is armed: there is nobody to ping.
    notifier.announce().await;
}

#[tokio::test]
async fn a_failed_send_is_logged_and_survived() {
    let log = crate::log_capture_tests::capture();
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone").into_os_string();
    let notifier = Arc::new(Notifier::new(Some(gone), None, None));
    notifier.clone().announce().await;
    notifier.stopping();
    let text = log.text();
    assert!(
        text.contains("could not notify the service manager"),
        "{text}"
    );
    assert!(
        text.contains("could not tell the service manager"),
        "{text}"
    );

    // An address no socket can have (`sun_path` holds 108 bytes).
    let notifier = Notifier::new(Some("/x".repeat(100).into()), None, None);
    assert!(notifier.channel.is_none());
    assert!(log.text().contains("NOTIFY_SOCKET is unusable"));
}

#[test]
fn pings_at_half_the_watchdog_and_only_when_it_is_ours() {
    let me = std::process::id().to_string();
    let half = Some(Duration::from_secs(30));
    assert_eq!(ping_interval(Some("60000000"), None), half);
    assert_eq!(ping_interval(Some("60000000"), Some(&me)), half);
    assert_eq!(ping_interval(Some("60000000"), Some("1")), None);
    assert_eq!(ping_interval(Some("60000000"), Some("")), None);
    assert_eq!(ping_interval(Some("0"), None), None);
    assert_eq!(ping_interval(Some("soon"), None), None);
    assert_eq!(ping_interval(None, Some(&me)), None);
}
