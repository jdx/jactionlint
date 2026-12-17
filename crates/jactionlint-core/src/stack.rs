//! The threads that read the YAML of the user.
//!
//! A YAML document can be nested 10,000 levels deep in block indentation and 10,000 more in flow collections (the
//! limits of yaml.v3, which the reader keeps), and many walkers over the nodes and over the values built from them
//! recurse once per level: the conversion of a matrix into its values, the options of the rules in the
//! configuration, the metadata of actions, the indexes of the fixes, and the `Clone`, `Debug` and `Drop` of those
//! values. Rather than bound each walker, the work that reads such a document runs on threads whose stack holds the
//! deepest of them: [`run`] moves the command off the main thread (8 MiB on Linux, 1 MiB on Windows), [`run_workers`]
//! starts the threads that check files in parallel and [`spawn`] the other ones.
//!
//! The deepest walker measured on Linux x86_64 is the conversion of a matrix value into its values. At those 20,000
//! levels, all of them mappings, it needs 59 MiB in a debug build and 27 MiB in a release build; Windows and macOS
//! have larger frames, so [`STACK_SIZE`] leaves four times the debug figure. The size only reserves address space: the
//! pages are used as the stack grows, so a thread that reads a shallow file costs what it did on the default stack.

use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{Builder, JoinHandle};

/// The stack of a thread that reads YAML.
pub const STACK_SIZE: usize = 256 << 20;

/// A builder of threads with [`STACK_SIZE`].
pub fn builder() -> Builder {
    Builder::new().stack_size(STACK_SIZE)
}

/// Runs `f` on a thread with [`STACK_SIZE`] and returns its result. A panic of `f` goes on in the calling thread.
/// Where the thread cannot be started (WebAssembly has no threads; the system may refuse the stack), `f` runs on the
/// calling thread.
pub fn run<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let f = Once::new(f);
    std::thread::scope(|s| match builder().spawn_scoped(s, || f.call()) {
        Ok(h) => h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
        Err(_) => f.call(),
    })
}

/// Runs `work` on `n` threads with [`STACK_SIZE`] at once and returns when they have all finished. Fewer threads start
/// when the system refuses one, and on 32-bit targets, where the stacks of many threads would take the address space
/// that the heap needs, at most 1 GiB goes to them. When none can start, `work` runs on the calling thread.
pub fn run_workers(n: usize, work: impl Fn() + Sync) {
    let n = if cfg!(target_pointer_width = "64") { n } else { n.min((1 << 30) / STACK_SIZE) };
    std::thread::scope(|s| {
        let started = (0..n).take_while(|_| builder().spawn_scoped(s, &work).is_ok()).count();
        if started == 0 {
            work();
        }
    });
}

/// [`std::thread::spawn`] with [`STACK_SIZE`]. Where a thread with that stack cannot be started, the thread has the
/// default stack.
pub fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    let f = Arc::new(Once::new(f));
    let g = f.clone();
    builder().spawn(move || g.call()).unwrap_or_else(|_| std::thread::spawn(move || f.call()))
}

/// A closure that stays with the caller when the thread it was given to cannot start: [`Builder::spawn`] drops it.
struct Once<F>(Mutex<Option<F>>);

impl<T, F: FnOnce() -> T> Once<F> {
    fn new(f: F) -> Self {
        Once(Mutex::new(Some(f)))
    }

    fn call(&self) -> T {
        let f = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        f.expect("the closure runs once")()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recurses `depth` times with a frame of 1 KiB or more, and returns `depth`.
    fn deep(depth: usize) -> usize {
        let frame = std::hint::black_box([depth as u8; 1024]);
        if depth == 0 { 0 } else { deep(depth - 1) + usize::from(frame[1023] == depth as u8) }
    }

    #[test]
    fn run_gives_the_closure_the_big_stack() {
        // 16 Ki frames of 1 KiB or more: more than the default stack of any thread, less than STACK_SIZE
        assert_eq!(run(|| deep(16 << 10)), 16 << 10);
    }

    #[test]
    fn run_returns_the_result_and_passes_a_panic_on() {
        let s = String::from("borrowed");
        assert_eq!(run(|| s.len()), 8);
        let p = std::panic::catch_unwind(|| run(|| panic!("in the thread"))).unwrap_err();
        assert_eq!(p.downcast_ref::<&str>(), Some(&"in the thread"));
    }

    #[test]
    fn run_workers_runs_every_worker_on_the_big_stack() {
        let n = std::sync::atomic::AtomicUsize::new(0);
        run_workers(3, || {
            deep(16 << 10);
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        });
        let want = if cfg!(target_pointer_width = "64") { 3 } else { 3.min((1 << 30) / STACK_SIZE) };
        assert_eq!(n.into_inner(), want);
    }

    #[test]
    fn spawn_gives_the_thread_the_big_stack() {
        assert_eq!(spawn(|| deep(16 << 10)).join().unwrap(), 16 << 10);
    }
}
