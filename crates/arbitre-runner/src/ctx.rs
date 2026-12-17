//! Cancellation of work, as `context.Context` of Go does it for the runner: a context is done when it is cancelled,
//! when its deadline passes, or when its parent is done.

use std::fmt;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// Why a context is done (`context.Canceled`, `context.DeadlineExceeded`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxError {
    Canceled,
    DeadlineExceeded,
}

impl fmt::Display for CtxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CtxError::Canceled => "context canceled",
            CtxError::DeadlineExceeded => "context deadline exceeded",
        })
    }
}

impl std::error::Error for CtxError {}

struct Inner {
    deadline: Option<Instant>,
    /// Keeps the parent alive while this context lives: the parent holds only weak references to its children, and
    /// a dropped parent could not pass its cancellation on (`root.child().child()`).
    _parent: Option<Arc<Inner>>,
    state: Mutex<State>,
    cv: Condvar,
}

struct State {
    err: Option<CtxError>,
    children: Vec<Weak<Inner>>,
}

/// A context. Clones are the same context; [`Context::child`] and [`Context::with_timeout`] make new ones under it.
#[derive(Clone)]
pub struct Context(Arc<Inner>);

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context").field("deadline", &self.0.deadline).field("err", &self.err()).finish()
    }
}

impl Default for Context {
    fn default() -> Context {
        Context::background()
    }
}

impl Context {
    /// A context that is done only when it is cancelled (`context.Background` with `WithCancel`).
    pub fn background() -> Context {
        Context::new(None, None)
    }

    fn new(deadline: Option<Instant>, parent: Option<Arc<Inner>>) -> Context {
        Context(Arc::new(Inner {
            deadline,
            _parent: parent,
            state: Mutex::new(State { err: None, children: Vec::new() }),
            cv: Condvar::new(),
        }))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A context under this one, which can be cancelled on its own (`context.WithCancel`).
    pub fn child(&self) -> Context {
        self.child_with(self.0.deadline)
    }

    /// A context under this one that is done after the duration (`context.WithTimeout`).
    pub fn with_timeout(&self, d: Duration) -> Context {
        let at = saturating_add(Instant::now(), d);
        let deadline = match self.0.deadline {
            Some(a) => a.min(at),
            None => at,
        };
        self.child_with(Some(deadline))
    }

    fn child_with(&self, deadline: Option<Instant>) -> Context {
        let c = Context::new(deadline, Some(Arc::clone(&self.0)));
        let mut st = self.state();
        if let Some(err) = st.err {
            c.finish(err);
        } else {
            st.children.retain(|w| w.strong_count() > 0);
            st.children.push(Arc::downgrade(&c.0));
        }
        c
    }

    /// Cancels the context and every context under it.
    pub fn cancel(&self) {
        self.finish(CtxError::Canceled);
    }

    fn finish(&self, err: CtxError) {
        let children = {
            let mut st = self.state();
            if st.err.is_some() {
                return;
            }
            st.err = Some(err);
            std::mem::take(&mut st.children)
        };
        self.0.cv.notify_all();
        for c in children.iter().filter_map(Weak::upgrade) {
            Context(c).finish(err);
        }
    }

    /// Why the context is done, or `None` while it is not (`Err`).
    pub fn err(&self) -> Option<CtxError> {
        if let Some(err) = self.state().err {
            return Some(err);
        }
        if self.0.deadline.is_some_and(|d| Instant::now() >= d) {
            self.finish(CtxError::DeadlineExceeded);
            return self.state().err;
        }
        None
    }

    /// Whether the context is done.
    pub fn is_done(&self) -> bool {
        self.err().is_some()
    }

    /// Waits until the context is done or the time has passed, and says whether it is done.
    pub fn wait(&self, timeout: Duration) -> bool {
        let until = saturating_add(Instant::now(), timeout);
        let mut st = self.state();
        loop {
            if st.err.is_some() {
                return true;
            }
            let now = Instant::now();
            if self.0.deadline.is_some_and(|d| now >= d) {
                drop(st);
                return self.is_done();
            }
            if now >= until {
                return false;
            }
            let mut wake = until;
            if let Some(d) = self.0.deadline {
                wake = wake.min(d);
            }
            st = self.0.cv.wait_timeout(st, wake - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// How far ahead [`saturating_add`] goes when the sum cannot be represented: as good as never, and beyond the 292
/// years that a `time.Duration` of Go can say.
const FAR_FUTURE: Duration = Duration::from_secs(1000 * 365 * 24 * 60 * 60);

/// `t + d`, or a time so far ahead that it never comes when `t + d` cannot be represented (a timeout of
/// `Duration::MAX`): a deadline that is too far away is still a deadline, and waiting for it does not panic.
fn saturating_add(t: Instant, d: Duration) -> Instant {
    if let Some(at) = t.checked_add(d) {
        return at;
    }
    let mut d = d.min(FAR_FUTURE);
    loop {
        if let Some(at) = t.checked_add(d) {
            return at;
        }
        d /= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_and_deadline() {
        let root = Context::background();
        let a = root.child();
        // long enough that a slow runner doesn't reach it before the first two checks, which assert it is not done
        let b = a.with_timeout(Duration::from_secs(1));
        assert!(!a.is_done() && !b.is_done());
        assert!(!b.wait(Duration::from_millis(1)));
        assert!(b.wait(Duration::from_secs(5)));
        assert_eq!(b.err(), Some(CtxError::DeadlineExceeded));
        assert!(!a.is_done());
        let c = a.child();
        let waiter = std::thread::spawn(move || c.wait(Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(10));
        root.cancel();
        assert!(waiter.join().unwrap(), "a cancelled parent wakes the waiting child");
        assert_eq!(a.err(), Some(CtxError::Canceled));
        assert_eq!(a.child().err(), Some(CtxError::Canceled), "a child of a done context is done");
        assert_eq!(b.err(), Some(CtxError::DeadlineExceeded), "the first reason stays");
    }

    #[test]
    fn cancel_reaches_a_child_of_a_dropped_child() {
        let root = Context::background();
        let work = root.child().child();
        let timed = root.with_timeout(Duration::from_secs(60)).child();
        root.cancel();
        assert_eq!(work.err(), Some(CtxError::Canceled));
        assert_eq!(timed.err(), Some(CtxError::Canceled));
    }

    #[test]
    fn huge_timeouts_saturate() {
        let root = Context::background();
        let forever = root.with_timeout(Duration::MAX);
        assert!(forever.0.deadline.is_some(), "an unrepresentable timeout is a far deadline, not none");
        assert!(!forever.is_done());
        let near = root.with_timeout(Duration::from_secs(60)).with_timeout(Duration::MAX);
        assert!(near.0.deadline.unwrap() <= Instant::now() + Duration::from_secs(60), "the parent's deadline stays");
        root.cancel();
        assert!(forever.wait(Duration::MAX), "a done context does not panic on a huge wait");
        let other = Context::background();
        let c = other.clone();
        let waiter = std::thread::spawn(move || c.wait(Duration::MAX));
        std::thread::sleep(Duration::from_millis(20));
        other.cancel();
        assert!(waiter.join().unwrap(), "a huge wait still wakes on cancel");
    }
}
