//! Internal crate of [jactionlint](https://github.com/jdx/jactionlint): the findings that every part of the linter
//! reports, and helpers that format text like Go does, so that the messages match the Go implementation byte for
//! byte.
//!
//! It has no stability promise: everything here may change in any release.

pub mod error;
pub mod gofmt;

pub use error::Error;
