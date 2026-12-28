//! Who may access a file, carried over to the new file that takes its place.
use std::ffi::CStr;
use std::fs::{Metadata, Permissions};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::Path;

use super::FileError;
use super::sys::{blocking, c_path};

const ACL: &CStr = c"system.posix_acl_access";

/// The kernel's limit on any extended attribute (`XATTR_SIZE_MAX`).
const MAX_ACL_BYTES: usize = 64 * 1024;

/// Give `new` the group, ACL and mode of the file at `old`, which `meta` describes, or
/// fail: a replacement never lets in anyone the old file kept out. The owner becomes
/// the service user.
///
/// A file can only be given to a group its owner is in. Where that rules out the old
/// group, the service user's own takes over its permissions. That changes nothing if
/// everyone else had the same ones (`0644`, `0600`). If not (`app:secret 0640`), it
/// would open the file to one group and close it to the other, so it is refused; to
/// narrow the bits instead would still lock out the readers they were set for, in a
/// change that reports success.
pub(super) async fn keep_access(
    op: &'static str,
    path: &str,
    old: &Path,
    meta: &Metadata,
    new: &Path,
) -> std::result::Result<(), FileError> {
    let (old, meta, new) = (old.to_path_buf(), meta.clone(), new.to_path_buf());
    blocking(move || Access::of(&old, &meta)?.give_to(&new))
        .await
        .and_then(|given| given)
        .map_err(|source| FileError::AccessNotKept {
            op,
            path: path.to_string(),
            source,
        })
}

/// Who may do what with a file.
#[derive(Debug)]
struct Access {
    uid: u32,
    gid: u32,
    mode: u32,
    /// As the kernel hands it out. The mode's group bits are then its mask.
    acl: Option<Vec<u8>>,
}

impl Access {
    fn of(path: &Path, meta: &Metadata) -> Result<Self> {
        Ok(Self {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode() & 0o7777,
            acl: read_acl(&c_path(path)?)?,
        })
    }

    fn give_to(&self, new: &Path) -> Result<()> {
        // Whether it worked is read off the file: it may have the group already.
        let _ = chown(new, None, Some(self.gid));
        let now = std::fs::metadata(new)?;
        if now.gid() != self.gid && self.singles_out_its_group() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "its group has access of its own, and the service user is not in that group",
            ));
        }
        let new_c = c_path(new)?;
        match &self.acl {
            Some(acl) => write_acl(&new_c, acl),
            // `new` may have inherited one from its directory's default.
            None => remove_acl(&new_c),
        }
        .map_err(|e| Error::new(e.kind(), format!("could not keep its ACL: {e}")))?;
        // Setuid and setgid lend out the owner and the group, so only the same ones.
        let same = (now.uid(), now.gid()) == (self.uid, self.gid);
        let mode = if same { self.mode } else { self.mode & 0o1777 };
        // Last: the mode means what it says only under the right ACL, and a chown
        // clears setuid and setgid.
        std::fs::set_permissions(new, Permissions::from_mode(mode))
    }

    /// Whether it matters which group this is: its members have other permissions than
    /// everyone else, or the ACL gives another group its own, which add up with them.
    fn singles_out_its_group(&self) -> bool {
        const GROUP_OBJ: u16 = 0x04;
        const GROUP: u16 = 0x08;
        const MASK: u16 = 0x10;
        let other = (self.mode & 0o7) as u16;
        let (mut group, mut mask) = ((self.mode >> 3 & 0o7) as u16, 0o7);
        // A version, then entries of tag, permissions (two bytes each) and id (four).
        let acl = self.acl.as_deref().unwrap_or_default();
        let (entries, _) = acl.get(4..).unwrap_or_default().as_chunks::<8>();
        for &[t0, t1, p0, p1, ..] in entries {
            let permissions = u16::from_le_bytes([p0, p1]);
            match u16::from_le_bytes([t0, t1]) {
                GROUP_OBJ => group = permissions,
                GROUP => return true,
                MASK => mask = permissions,
                _ => {}
            }
        }
        group & mask != other
    }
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
