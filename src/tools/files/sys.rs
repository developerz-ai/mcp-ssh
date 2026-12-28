//! Running system calls from async code.
use std::ffi::CString;
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Run `step` where it may block. Once begun it runs to its end even if the caller is
/// dropped, which a chain of awaits does not: what must not be torn apart goes in one
/// step.
pub(super) async fn blocking<T: Send + 'static>(
    step: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(step)
        .await
        .map_err(Error::other)
}

/// `p` for a call that std has no wrapper for.
pub(super) fn c_path(p: &Path) -> Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| Error::from(ErrorKind::InvalidInput))
}
