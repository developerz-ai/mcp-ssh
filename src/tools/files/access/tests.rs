use std::os::unix::fs::PermissionsExt;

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
    let err = keep_access("write", "x", &old, &meta, Path::new(NO_ACLS))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("could not keep its ACL"), "{err}");
}

/// Another group's `0640` file, as this user finds one: with the group's bits copied
/// but not the group, this user's own group could read it.
#[tokio::test]
async fn a_group_that_cannot_be_kept_opens_the_file_to_no_other() {
    let (shadow, dir) = (Path::new("/etc/shadow"), tempfile::tempdir().unwrap());
    let meta = std::fs::metadata(shadow).unwrap();
    let new = dir.path().join("new");
    std::fs::write(&new, "").unwrap();
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o600)).unwrap();
    let kept = keep_access("write", "x", shadow, &meta, &new).await;
    let now = std::fs::metadata(&new).unwrap();
    if meta.mode() & 0o077 != 0o040 || now.gid() == meta.gid() {
        return; // Not Debian's shadow file, or a user who can keep its group.
    }
    assert!(kept.is_err());
    assert_eq!(now.mode() & 0o077, 0);
}

/// One ACL entry as the kernel stores it.
fn entry(tag: u16, permissions: u16, id: u32) -> Vec<u8> {
    let (tag, permissions) = (tag.to_le_bytes(), permissions.to_le_bytes());
    [&tag[..], &permissions, &id.to_le_bytes()].concat()
}

/// `user::rw- user:nobody:rw- group::<group> [group:7:r--] mask::rw- other::r--`
fn acl(group: u16, another_group: bool) -> Vec<u8> {
    let any = u32::MAX;
    let mut acl = 2u32.to_le_bytes().to_vec();
    acl.extend(entry(0x01, 6, any));
    acl.extend(entry(0x02, 6, 65534));
    acl.extend(entry(0x04, group, any));
    if another_group {
        acl.extend(entry(0x08, 4, 7));
    }
    acl.extend(entry(0x10, 6, any));
    acl.extend(entry(0x20, 4, any));
    acl
}

#[test]
fn the_group_matters_when_its_members_have_other_permissions_than_everyone() {
    for (mode, acl, matters) in [
        (0o644, None, false),
        (0o600, None, false),
        (0o755, None, false),
        (0o666, None, false),
        (0o640, None, true),
        (0o664, None, true),
        // Fewer than everyone: a group kept out.
        (0o604, None, true),
        // The group bits are the mask here, and say nothing about the group.
        (0o664, Some(acl(4, false)), false),
        (0o664, Some(acl(6, false)), true),
        (0o664, Some(acl(0, false)), true),
        (0o664, Some(acl(4, true)), true),
    ] {
        let case = format!("{mode:o} {acl:?}");
        let access = Access {
            uid: 0,
            gid: 0,
            mode,
            acl,
        };
        assert_eq!(access.singles_out_its_group(), matters, "{case}");
    }
}

/// `daemon`, on any Linux: a group no login user is in.
const FOREIGN: u32 = 1;

/// What a file of group `gid` becomes: its new mode, or `None` if refused.
fn given(gid: u32, mode: u32, acl: Option<Vec<u8>>) -> Option<u32> {
    let dir = tempfile::tempdir().unwrap();
    let new = dir.path().join("new");
    std::fs::write(&new, "").unwrap();
    std::fs::set_permissions(&new, Permissions::from_mode(0o600)).unwrap();
    let uid = std::fs::metadata(&new).unwrap().uid();
    let access = Access {
        uid,
        gid,
        mode,
        acl,
    };
    let given = access.give_to(&new);
    let mode = std::fs::metadata(&new).unwrap().mode() & 0o7777;
    match given {
        Ok(()) => Some(mode),
        Err(_) => {
            assert_eq!(mode, 0o600, "refused, yet opened");
            None
        }
    }
}

#[test]
fn a_foreign_group_is_let_go_only_where_it_makes_no_difference() {
    let dir = tempfile::tempdir().unwrap();
    let probe = dir.path().join("probe");
    std::fs::write(&probe, "").unwrap();
    let own = std::fs::metadata(&probe).unwrap().gid();
    if chown(&probe, None, Some(FOREIGN)).is_ok() {
        return; // Root, or a member: every group can be kept.
    }
    assert_eq!(given(FOREIGN, 0o644, None), Some(0o644));
    assert_eq!(given(FOREIGN, 0o640, None), None);
    // Setgid would now lend out the service user's own group.
    assert_eq!(given(FOREIGN, 0o2755, None), Some(0o755));
    // The common case, the service user's own group: every mode is kept as it is.
    for mode in [0o640, 0o664, 0o600, 0o2750, 0o755] {
        assert_eq!(given(own, mode, None), Some(mode));
    }
    if set_acl(&probe, ACL, &nobody_may_read()) {
        assert_eq!(given(FOREIGN, 0o664, Some(acl(4, false))), Some(0o664));
        assert_eq!(given(FOREIGN, 0o664, Some(acl(6, false))), None);
        assert_eq!(given(own, 0o664, Some(acl(6, true))), Some(0o664));
    }
}
