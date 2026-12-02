//! Work on a thread of its own, awaited. A listener's handlers and the MCP
//! tools run as they are called, so a call that takes long (an announcement
//! that plays, a fade, a DJ start asking Spotify, the doctor probing the LAN)
//! would hold one of the listener's few worker threads for all that time;
//! enough of them at once and every other request waits. Through
//! [`off_thread`] the thread waits instead, and the workers stay free. At most
//! [`MAX_CALLS`] run at once: past that a call is refused as busy rather than
//! queued, so a caller looping on a slow request cannot exhaust the host.
//! Shutdown closes admission before draining accepted work. A disconnected
//! request does not release its place while its worker may still change a
//! speaker; HTTP, MCP and the compatibility bridge share the same accounting.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use crate::failure::{ErrorCode, Failure};

/// The most calls on threads of their own at once, across the daemon.
pub const MAX_CALLS: usize = 64;

static CALLS: Calls = Calls::new();

struct Admission {
    accepting: bool,
    running: usize,
}

/// Closing admission and reserving a worker share one short critical section.
/// Once closed, a zero count cannot race a worker that has yet to be admitted.
struct Calls {
    state: Mutex<Admission>,
}

impl Calls {
    const fn new() -> Self {
        Self {
            state: Mutex::new(Admission {
                accepting: true,
                running: 0,
            }),
        }
    }

    fn reserve(&'static self, max: usize) -> Result<Place, Failure> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.accepting {
            return Err(Failure::new(ErrorCode::NotReady, "the daemon is stopping")
                .with_hint("No command was started. Wait for the daemon to restart."));
        }
        if state.running >= max {
            return Err(Failure::new(
                ErrorCode::NotReady,
                format!("the daemon is answering {max} calls that take long already"),
            )
            .with_hint("Retry in a moment."));
        }
        state.running += 1;
        Ok(Place(self))
    }

    fn stop(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .accepting = false;
    }

    fn pending(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .running
    }
}

/// Permanently close this process's call admission. Already admitted workers
/// keep their places until they end, even if their clients disconnect.
pub fn stop_accepting() {
    CALLS.stop();
}

/// Accepted workers still running, including ones whose awaiting request was
/// cancelled. The daemon retains its live state until this count drains or its
/// shutdown deadline expires. Call [`stop_accepting`] before using zero as a
/// completed drain.
#[must_use]
pub fn pending() -> usize {
    CALLS.pending()
}

/// What the thread came back with.
struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
    done: bool,
}

/// `work`'s answer, once its thread has it: `None` if the work panicked.
pub struct OffThread<T>(Arc<Mutex<Slot<T>>>);

/// Run `work` on a thread of its own; await its answer.
///
/// # Errors
/// `NOT_READY` while stopping, when [`MAX_CALLS`] are running already, or when
/// no thread could start. A refused closure never runs.
pub fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<OffThread<T>, Failure> {
    bounded(&CALLS, MAX_CALLS, work)
}

/// A started worker stopped without an answer. Its writes may have completed,
/// so only a known read-only call may receive the ordinary retry guidance.
#[must_use]
pub fn interrupted(may_have_mutated: bool) -> Failure {
    if may_have_mutated {
        Failure::new(
            ErrorCode::OutcomeUncertain,
            "the call stopped before it answered; its changes may have completed",
        )
        .with_hint(
            "Read the current state and action log before another action; do not automatically replay the command.",
        )
    } else {
        Failure::new(ErrorCode::Internal, "the read stopped before it answered")
    }
}

/// Gives a reserved place back when its thread ends, however it ends.
struct Place(&'static Calls);

impl Drop for Place {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .running -= 1;
    }
}

fn bounded<T: Send + 'static>(
    calls: &'static Calls,
    max: usize,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<OffThread<T>, Failure> {
    let place = calls.reserve(max)?;
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
        done: false,
    }));
    let feed = Arc::clone(&slot);
    let spawned = std::thread::Builder::new()
        .name("fsonos-call".into())
        .spawn(move || {
            let _place = place;
            let value = std::panic::catch_unwind(AssertUnwindSafe(work)).ok();
            let mut s = feed.lock().unwrap_or_else(PoisonError::into_inner);
            s.value = value;
            s.done = true;
            let waker = s.waker.take();
            drop(s);
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    spawned.map_err(|error| {
        // The closure (and its place) went with the failed spawn. No work ran.
        Failure::new(
            ErrorCode::NotReady,
            format!("the daemon could not start a call worker: {error}"),
        )
        .with_hint("No command was started. Retry when the daemon has capacity.")
    })?;
    Ok(OffThread(slot))
}

impl<T> Future for OffThread<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut s = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if s.done {
            return Poll::Ready(s.value.take());
        }
        s.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// Drive `f` to completion on this thread (a test has no runtime).
    fn block_on<F: Future>(f: F) -> F::Output {
        struct Wake(std::thread::Thread);
        impl std::task::Wake for Wake {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Wake(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut f = std::pin::pin!(f);
        loop {
            if let Poll::Ready(out) = f.as_mut().poll(&mut cx) {
                return out;
            }
            std::thread::park();
        }
    }

    fn wait_idle(calls: &Calls) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while calls.pending() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.pending(), 0, "every worker returned its place");
    }

    #[test]
    fn the_work_happens_on_a_thread_of_its_own() {
        let (go, wait) = mpsc::channel::<()>();
        let waiting = off_thread(move || {
            wait.recv_timeout(Duration::from_secs(5))
                .expect("released by the caller, which did not wait for this");
            7
        })
        .unwrap();
        // Here while the work still waits for us: it runs elsewhere.
        go.send(()).unwrap();
        assert_eq!(block_on(waiting), Some(7));
    }

    #[test]
    fn a_panic_is_an_answer_too() {
        let failed = off_thread(|| -> u8 { panic!("the work broke") }).unwrap();
        assert_eq!(block_on(failed), None, "never left waiting");
    }

    #[test]
    fn past_the_limit_a_call_is_refused_busy_and_its_place_comes_back() {
        static CALLS: Calls = Calls::new();
        let (release, held) = mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let waiting: Vec<_> = (0..3)
            .map(|_| {
                let held = Arc::clone(&held);
                bounded(&CALLS, 3, move || {
                    let _ = held.lock().unwrap().recv();
                })
                .unwrap()
            })
            .collect();
        let busy = bounded(&CALLS, 3, || ())
            .err()
            .expect("a fourth is refused");
        assert_eq!(busy.code, ErrorCode::NotReady);
        for _ in 0..3 {
            release.send(()).unwrap();
        }
        for w in waiting {
            assert_eq!(block_on(w), Some(()));
        }
        // Every place is back once the threads have ended.
        wait_idle(&CALLS);
        assert_eq!(block_on(bounded(&CALLS, 3, || 1).unwrap()), Some(1));
    }

    #[test]
    fn shutdown_refuses_new_work_but_finishes_every_admitted_call() {
        static CALLS: Calls = Calls::new();
        let (release, held) = mpsc::channel();
        let working = bounded(&CALLS, 2, move || {
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            7
        })
        .unwrap();
        CALLS.stop();
        CALLS.stop(); // Repeated signals cannot reopen admission or lose a place.
        assert_eq!(CALLS.pending(), 1);
        let refused = bounded(&CALLS, 2, || panic!("a refused call must never run"))
            .err()
            .expect("shutdown closes admission even with capacity free");
        assert_eq!(refused.code, ErrorCode::NotReady);
        assert!(refused.detail.contains("stopping"));
        assert!(refused.hint.contains("No command was started"));
        assert_eq!(CALLS.pending(), 1);
        release.send(()).unwrap();
        assert_eq!(block_on(working), Some(7));
        wait_idle(&CALLS);
        assert!(bounded(&CALLS, 2, || ()).is_err(), "draining never reopens");
    }

    #[test]
    fn cancelled_waiters_keep_their_worker_in_the_shutdown_drain() {
        static CALLS: Calls = Calls::new();
        let (started, entered) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let writes = Arc::new(AtomicUsize::new(0));
        let changed = Arc::clone(&writes);
        let waiting = bounded(&CALLS, 1, move || {
            started.send(()).unwrap();
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            changed.fetch_add(1, Ordering::AcqRel);
        })
        .unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(waiting); // The HTTP/MCP client left, but its work was admitted.
        CALLS.stop();
        assert_eq!(CALLS.pending(), 1);
        assert_eq!(writes.load(Ordering::Acquire), 0);
        release.send(()).unwrap();
        wait_idle(&CALLS);
        assert_eq!(
            writes.load(Ordering::Acquire),
            1,
            "the call ran exactly once"
        );
    }

    #[test]
    fn a_panicked_worker_releases_its_shutdown_place() {
        static CALLS: Calls = Calls::new();
        let (release, held) = mpsc::channel();
        let working = bounded(&CALLS, 1, move || -> u8 {
            held.recv_timeout(Duration::from_secs(5)).unwrap();
            panic!("failed after admission");
        })
        .unwrap();
        CALLS.stop();
        assert_eq!(CALLS.pending(), 1);
        release.send(()).unwrap();
        assert_eq!(block_on(working), None);
        wait_idle(&CALLS);
    }

    #[test]
    fn racing_shutdown_and_admission_account_for_every_started_worker() {
        static CALLS: Calls = Calls::new();
        let start = Arc::new(std::sync::Barrier::new(17));
        let invoked = Arc::new(AtomicUsize::new(0));
        let requests: Vec<_> = (0..16)
            .map(|_| {
                let start = Arc::clone(&start);
                let invoked = Arc::clone(&invoked);
                std::thread::spawn(move || {
                    start.wait();
                    bounded(&CALLS, 16, move || {
                        invoked.fetch_add(1, Ordering::AcqRel);
                    })
                })
            })
            .collect();
        start.wait();
        CALLS.stop();
        let mut accepted = 0;
        for request in requests {
            match request.join().unwrap() {
                Ok(working) => {
                    accepted += 1;
                    assert_eq!(block_on(working), Some(()));
                }
                Err(failure) => assert_eq!(failure.code, ErrorCode::NotReady),
            }
        }
        wait_idle(&CALLS);
        assert_eq!(invoked.load(Ordering::Acquire), accepted);
        assert!(bounded(&CALLS, 16, || ()).is_err());
    }
}
