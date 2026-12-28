//! Test support: stop an op between any two of its awaits, to see what a request
//! dropped there, or a path swapped there, does to it.
use std::pin::Pin;
use std::sync::{Arc, LazyLock, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};

/// Where an op under test does its blocking: on one thread, so that a gate put before
/// a step holds it back.
static ONE_THREAD: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap()
});

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Poll `op` until it has come to its end, or `steps` times, each time sitting out
/// the wait it stopped at: when this returns, nothing of the op is running. Each
/// blocking call is one step, however fast it is.
pub(super) fn advance<F: Future>(mut op: Pin<&mut F>, steps: usize) -> Option<F::Output> {
    let _runtime = ONE_THREAD.enter();
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    for _ in 0..steps {
        // Without it, a call that is done before the op looks would be no step.
        let (open, gate) = mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || gate.recv());
        // Unconstrained: tokio makes a task that has polled a lot yield, and this
        // one never does.
        let poll = std::pin::pin!(tokio::task::unconstrained(op.as_mut()))
            .poll(&mut Context::from_waker(&waker));
        drop(open);
        if let Poll::Ready(output) = poll {
            return Some(output);
        }
        std::thread::park_timeout(Duration::from_secs(5));
    }
    None
}
