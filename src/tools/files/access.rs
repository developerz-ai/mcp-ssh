//! Who may access a file, carried over to the new file that takes its place.
use std::ffi::CStr;
use std::fs::Metadata;
use std::io::{Error, Result};
use std::os::unix::fs::{MetadataExt, chown};
use std::path::Path;

use super::c_path;

const ACL: &CStr = c"system.posix_acl_access";

/// The kernel's limit on any extended attribute (`XATTR_SIZE_MAX`).
const MAX_ACL_BYTES: usize = 64 * 1024;

/// Give `new` the group, ACL and mode of `old`, which `meta` describes. The owner
/// becomes the service user.
///
/// The group is best effort: a new file gets the service user's own, which locks out
/// whoever reads through the old one (`app:www-data 0640`), but only root can keep a
/// group the service user is not in, and that must not make the file unwritable.
/// The ACL is not: under one, the mode's group bits are its mask, so without it
/// they would grant the group what the ACL withholds.
pub(super) async fn keep_access(old: &Path, meta: &Metadata, new: &Path) -> Result<()> {
    let (gid, permissions) = (meta.gid(), meta.permissions());
    let (old, new_c, new) = (c_path(old)?, c_path(new)?, new.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let _ = chown(&new, None, Some(gid));
        match read_acl(&old)? {
            Some(acl) => write_acl(&new_c, &acl),
            // `new` may have inherited one from its directory's default.
            None => remove_acl(&new_c),
        }
        .map_err(|e| Error::new(e.kind(), format!("could not keep its ACL: {e}")))?;
        // Last: the mode means what it says only under the right ACL, and a chown
        // clears setuid and setgid.
        std::fs::set_permissions(&new, permissions)
    })
    .await
    .map_err(Error::other)?
}

/// `None` for a file without an ACL, or on a filesystem without them.
fn read_acl(path: &CStr) -> Result<Option<Vec<u8>>> {
    let mut acl = vec![0u8; MAX_ACL_BYTES];
    // SAFETY: both strings are NUL-terminated and outlive the call, which writes at
    // most `acl.len()` bytes into `acl`.
    let read = unsafe {
        libc::getxattr(
            path.as_ptr(),
            ACL.as_ptr(),
            acl.as_mut_ptr().cast(),
            acl.len(),
        )
    };
    let Ok(read) = usize::try_from(read) else {
        return no_acl(None);
    };
    acl.truncate(read);
    Ok(Some(acl))
}

fn write_acl(path: &CStr, acl: &[u8]) -> Result<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call, which reads
    // `acl.len()` bytes from `acl`.
    let rc = unsafe {
        libc::setxattr(
            path.as_ptr(),
            ACL.as_ptr(),
            acl.as_ptr().cast(),
            acl.len(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

fn remove_acl(path: &CStr) -> Result<()> {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let rc = unsafe { libc::removexattr(path.as_ptr(), ACL.as_ptr()) };
    if rc == 0 { Ok(()) } else { no_acl(()) }
}

/// `value` if the call that just failed did so for want of an ACL, else its error.
fn no_acl<T>(value: T) -> Result<T> {
    let error = Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(value),
        _ => Err(error),
    }
}

#[cfg(test)]
mod tests;
