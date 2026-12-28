//! Telling the service manager the truth: the `sd_notify(3)` protocol over std's
//! `UnixDatagram`. `READY=1` once the listener is bound, `WATCHDOG=1` for as long
//! as the runtime schedules tasks, `STOPPING=1` when draining starts.
//!
//! Without `NOTIFY_SOCKET` (Docker, a shell, `Type=simple`) every call is a no-op,
//! and a failed send is logged, never fatal.
//!
//! A ping proves only that the runtime runs tasks. It must never wait on the
//! database, the disk or the blocking pool: the manager answers missed pings by
//! killing the whole cgroup, every background job included.
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
#[cfg(target_os = "linux")]
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::sync::Arc;
use std::time::Duration;

/// How soon a message is offered again while the manager's queue is full.
const RETRY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Notifier {
    channel: Option<Channel>,
    /// `None` when no watchdog is armed for this process.
    ping_every: Option<Duration>,
}

#[derive(Debug)]
struct Channel {
    socket: UnixDatagram,
    manager: SocketAddr,
}

impl Notifier {
    pub fn from_env() -> Self {
        Self::new(
            std::env::var_os("NOTIFY_SOCKET"),
            std::env::var("WATCHDOG_USEC").ok().as_deref(),
            std::env::var("WATCHDOG_PID").ok().as_deref(),
        )
    }

    fn new(socket: Option<OsString>, watchdog_usec: Option<&str>, pid: Option<&str>) -> Self {
        let channel = socket.and_then(|address| {
            Channel::open(&address)
                .inspect_err(|error| tracing::warn!(?address, %error, "NOTIFY_SOCKET is unusable"))
                .ok()
        });
        Self {
            channel,
            ping_every: ping_interval(watchdog_usec, pid),
        }
    }

    /// `READY=1`, then `WATCHDOG=1` for as long as this task is polled (or return,
    /// if no watchdog is armed). Spawn it: neither may hold up serving.
    pub async fn announce(self: Arc<Self>) {
        let Some(channel) = &self.channel else {
            return;
        };
        channel.deliver("READY=1").await;
        let Some(every) = self.ping_every else {
            return;
        };
        tracing::info!(?every, "pinging the service manager's watchdog");
        loop {
            channel.deliver("WATCHDOG=1").await;
            tokio::time::sleep(every).await;
        }
    }

    /// `STOPPING=1`, offered once: the drain must not wait for the manager.
    pub fn stopping(&self) {
        if let Some(channel) = &self.channel
            && let Err(error) = channel.send("STOPPING=1")
        {
            tracing::warn!(%error, "could not tell the service manager we are stopping");
        }
    }
}

impl Channel {
    /// `address` is a path, or `@name` for Linux's abstract namespace.
    fn open(address: &OsStr) -> std::io::Result<Self> {
        let manager = match address.as_bytes().strip_prefix(b"@") {
            #[cfg(target_os = "linux")]
            Some(name) => SocketAddr::from_abstract_name(name)?,
            _ => SocketAddr::from_pathname(address)?,
        };
        let socket = UnixDatagram::unbound()?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, manager })
    }

    fn send(&self, state: &str) -> std::io::Result<()> {
        self.socket
            .send_to_addr(state.as_bytes(), &self.manager)
            .map(drop)
    }

    /// Send `state`, waiting out a full queue: a lost `READY=1` or ping would have
    /// the manager kill a healthy server.
    async fn deliver(&self, state: &str) {
        loop {
            match self.send(state) {
                Ok(()) => return,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    tokio::time::sleep(RETRY).await;
                }
                Err(error) => {
                    tracing::warn!(state, %error, "could not notify the service manager");
                    return;
                }
            }
        }
    }
}

/// Half of `WATCHDOG_USEC`, the margin `sd_watchdog_enabled(3)` recommends; `None`
/// when no watchdog is armed, or `WATCHDOG_PID` says it is for another process.
fn ping_interval(usec: Option<&str>, pid: Option<&str>) -> Option<Duration> {
    if pid.is_some_and(|pid| pid.parse() != Ok(std::process::id())) {
        return None;
    }
    match usec?.parse() {
        Ok(0) => None,
        Ok(usec) => Some(Duration::from_micros(usec) / 2),
        Err(error) => {
            tracing::warn!(%error, "WATCHDOG_USEC is not a number; sending no pings");
            None
        }
    }
}

#[cfg(test)]
#[path = "notify_tests.rs"]
mod tests;
