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
        let at = Instant::now().checked_add(d);
        let deadline = match (self.0.deadline, at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.child_with(deadline)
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
        let until = Instant::now() + timeout;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_and_deadline() {
        let root = Context::background();
        let a = root.child();
        let b = a.with_timeout(Duration::from_millis(30));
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
}
