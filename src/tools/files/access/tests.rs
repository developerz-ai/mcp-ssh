use super::*;
use crate::tools::files::tests::{nobody_may_read, set_acl};

/// procfs has no ACLs, and this file of it is ours.
const NO_ACLS: &str = "/proc/self/comm";

#[test]
fn a_filesystem_without_acls_has_none_to_read_or_remove() {
    let path = c_path(Path::new(NO_ACLS)).unwrap();
    assert_eq!(read_acl(&path).unwrap(), None);
    remove_acl(&path).unwrap();
}

/// The replacement is given up rather than let in whom the ACL kept out: an error
/// here is an error of the whole write or move, before anything is renamed.
#[tokio::test]
async fn an_acl_that_cannot_be_kept_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    std::fs::write(&old, "s=1").unwrap();
    if !set_acl(&old, ACL, &nobody_may_read()) {
        return; // No ACLs here.
    }
    let meta = std::fs::metadata(&old).unwrap();
    let err = keep_access(&old, &meta, Path::new(NO_ACLS))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("could not keep its ACL"), "{err}");
}
