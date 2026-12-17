//! The monotonic clock of the linter, which times its stages for the debug log.
//!
//! `std::time::Instant::now` panics on `wasm32-unknown-unknown`, where the playground runs (crates/jactionlint-wasm).
//! There the clock is the one of the browser, through web-time; everywhere else it is the one of std.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use web_time::Instant;
