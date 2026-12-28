use super::*;
use crate::db::Db;

async fn includes(live: &LiveFiles, path: &Path) -> bool {
    live.include(&std::fs::metadata(path).unwrap())
        .await
        .unwrap()
}

/// The database is itself reached through a symlink here, as a relocated state dir
/// is: SQLite puts the `-wal` and `-shm` beside the real file.
#[tokio::test]
async fn the_three_files_are_known_by_any_name() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    std::fs::create_dir(at("state")).unwrap();
    std::fs::write(at("state/real.db"), "").unwrap();
    std::os::unix::fs::symlink("state/real.db", at("configured.db")).unwrap();
    let db = Db::open(&at("configured.db")).unwrap();
    let live = db.live_files();

    std::fs::hard_link(at("state/real.db"), at("hard")).unwrap();
    std::os::unix::fs::symlink("state/real.db-wal", at("soft")).unwrap();
    for name in [
        "configured.db",
        "state/real.db",
        "state/real.db-wal",
        "state/real.db-shm",
        "state/../hard",
        "soft",
    ] {
        assert!(includes(&live, &at(name)).await, "{name}");
    }
    // The directories they are in, but no neighbour.
    std::fs::create_dir(at("state/sub")).unwrap();
    std::fs::write(at("state/real.db.bak"), "").unwrap();
    assert!(includes(&live, &at("state")).await);
    assert!(includes(&live, dir.path()).await);
    assert!(includes(&live, Path::new("/")).await);
    assert!(!includes(&live, &at("state/sub")).await);
    assert!(!includes(&live, &at("state/real.db.bak")).await);
    // Asked by lstat, a symlink is itself, not what it points to.
    let link = std::fs::symlink_metadata(at("soft")).unwrap();
    assert!(!live.include(&link).await.unwrap());
}

/// SQLite deletes and recreates the `-wal`: neither its absence nor its new inode
/// may confuse the answer.
#[tokio::test]
async fn siblings_are_looked_up_on_each_call() {
    let dir = tempfile::tempdir().unwrap();
    let (db, wal) = (dir.path().join("a.db"), dir.path().join("a.db-wal"));
    std::fs::write(&db, "").unwrap();
    let live = LiveFiles::of(&db).unwrap();
    assert!(includes(&live, &db).await, "without -wal and -shm");
    std::fs::write(&wal, "").unwrap();
    assert!(includes(&live, &wal).await);
}

#[tokio::test]
async fn an_in_memory_database_has_no_files() {
    let live = Db::memory().live_files();
    assert!(!includes(&live, Path::new("/")).await);
}
