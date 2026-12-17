//! The local actions cache (internal/runner/cache): a store of archives with the matching rules of GitHub's cache,
//! and a service that speaks the protocols of @actions/cache so that actions which cache work unmodified.

mod lock;
mod service;
mod store;
mod time;

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub use lock::lock_file;
pub use lock::{DirLock, lock_dir};
pub use service::{LogFn, Service};
pub use store::{CacheError, Clock, DEFAULT_MAX_BYTES, DEFAULT_TTL, Entry, Pending, Store};
