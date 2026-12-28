use std::time::Duration;

use tokio::time::timeout;

use super::*;
use crate::tools::args::{FileAction, FileArgs};
use crate::tools::file_action;
use crate::tools::files::{append, edit, rename};

const SOON: Duration = Duration::from_secs(20);

/// Every change is made, none refused for being simultaneous — by whatever name the
/// file is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_changes_to_one_file_all_land() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    std::fs::create_dir(at("d")).unwrap();
    std::os::unix::fs::symlink("d", at("dirlink")).unwrap();
    std::os::unix::fs::symlink("d/f", at("link")).unwrap();
    let names = [at("d/f"), at("link"), at("dirlink/f"), at("d/../d/f")];
    let lines: Vec<String> = (0..24).map(|i| format!("line {i:02} old\n")).collect();
    std::fs::write(&names[0], lines.concat()).unwrap();

    let guards = FileGuards::default();
    let mut changes = tokio::task::JoinSet::new();
    for i in 0..24 {
        let (guards, path) = (guards.clone(), names[i % 4].clone());
        changes.spawn(async move {
            let (old, new) = (format!("line {i:02} old"), format!("line {i:02} new"));
            edit(&guards, &path, &old, &new, false).await.unwrap();
            append(&guards, &path, &format!("tail {i:02}\n"))
                .await
                .unwrap();
        });
    }
    timeout(SOON, changes.join_all()).await.unwrap();
    let text = std::fs::read_to_string(&names[0]).unwrap();
    for i in 0..24 {
        assert!(text.contains(&format!("line {i:02} new\n")), "{i}: {text}");
        assert!(text.contains(&format!("tail {i:02}\n")), "{i}: {text}");
    }
}

/// One change stuck for good (a dead network mount) holds up its own file only.
#[tokio::test]
async fn another_file_never_waits() {
    let dir = tempfile::tempdir().unwrap();
    let guards = FileGuards::default();
    let _stuck = guards.hold([&dir.path().join("stuck")]).await.unwrap();
    for i in 0..500 {
        let path = dir.path().join(format!("f{i}"));
        timeout(SOON, guards.hold([&path])).await.unwrap().unwrap();
    }
    let known = guards.locks.lock().await.len();
    assert!(known <= 2, "{known} locks kept for two files in use");
}

/// Two moves over the same two files, opposite ways, and one onto itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moves_in_opposite_directions_never_wait_on_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_string();
    std::fs::write(at("a"), "x").unwrap();
    let guards = FileGuards::default();
    let mut moves = tokio::task::JoinSet::new();
    for (src, dest) in [("a", "b"), ("b", "a"), ("a", "a")] {
        for _ in 0..2 {
            let (guards, src, dest) = (guards.clone(), at(src), at(dest));
            moves.spawn(async move {
                for _ in 0..200 {
                    // Refused whenever the file is at the other name just then.
                    let _ = rename(&guards, &src, &dest).await;
                    let both = [Path::new(&src), Path::new(&dest)];
                    drop(guards.hold(both).await.unwrap());
                }
            });
        }
    }
    timeout(SOON, moves.join_all()).await.expect("deadlock");
    let left = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(left, 1, "one file, under one of its names");
}

/// Giving up on a lock leaves nothing behind that would keep the next one waiting.
#[tokio::test]
async fn an_abandoned_wait_frees_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    let guards = FileGuards::default();
    let held = guards.hold([&path]).await.unwrap();
    let waiting = timeout(Duration::from_millis(50), guards.hold([&path])).await;
    assert!(waiting.is_err(), "held twice");
    drop(held);
    timeout(SOON, guards.hold([&path])).await.unwrap().unwrap();
}

/// A request that goes away does not take its change with it halfway: dropped here
/// while it waits, the edit is still made, whole, and under the lock.
#[tokio::test]
async fn a_change_outlives_its_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, "old").unwrap();
    let guards = FileGuards::default();
    let held = guards.hold([&path]).await.unwrap();
    let args: FileArgs = serde_json::from_value(serde_json::json!({
        "action": "edit", "path": path, "old": "old", "new": "new",
    }))
    .unwrap();
    assert!(matches!(args.action, FileAction::Edit));
    let request = timeout(Duration::from_millis(50), file_action::run(args, &guards));
    assert!(request.await.is_err(), "the file was not held");
    drop(held);

    // First come, first served: this waits for the edit, which waited before it.
    let _held = timeout(SOON, guards.hold([&path])).await.unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "temp left"
    );
}

/// The file to change and the key it is locked and checked by come from one look at
/// the directory. From two, with `current` repointed in between, a change went to the
/// old release under the name of the new one, which then passed as current.
#[test]
fn the_lock_is_on_the_directory_the_file_is_in() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("r1")).unwrap();
    std::fs::create_dir(at("r2")).unwrap();
    std::os::unix::fs::symlink("r1", at("current")).unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                for release in ["r2", "r1"] {
                    std::os::unix::fs::symlink(release, at("next")).unwrap();
                    std::fs::rename(at("next"), at("current")).unwrap();
                }
            }
        });
        let mut apart = 0;
        for _ in 0..20_000 {
            let Ok(resolved) = Resolved::from(at("current/conf")) else {
                continue; // Looked up in the instant of the swap.
            };
            let real = resolved.file.parent().unwrap().metadata().unwrap();
            apart += usize::from((real.dev(), real.ino()) != (resolved.name.0, resolved.name.1));
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(apart, 0, "locked one directory, changed another");
    });
}
