//! The escape suite of the sandbox (escape_linux_test.go, escape_darwin_test.go). It runs real commands under the
//! real sandbox and checks that what the plan lists fails the way it should. It skips (with the reason) on a kernel
//! without Landlock, and needs `python3` for the system-call probes.
//!
//! The sandbox starts this binary again as its helper, so `main` calls `maybe_helper` first and the suite has its own
//! small harness: arguments that are not flags filter the tests by name.

use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

use jactionlint_runner::sandbox;

/// The payload of a skipped test.
struct Skip(String);

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn skip(msg: impl Into<String>) -> ! {
    panic_any(Skip(msg.into()))
}

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "linux")]
mod linux;

type Test = (&'static str, fn());

/// The tests of this OS; there are none where the sandbox refuses to run.
fn tests() -> &'static [Test] {
    #[cfg(target_os = "linux")]
    return linux::TESTS;
    #[cfg(target_os = "macos")]
    return darwin::TESTS;
    #[allow(unreachable_code)]
    &[]
}

fn main() {
    sandbox::maybe_helper();
    let filters: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let selected: Vec<Test> = tests()
        .iter()
        .copied()
        .filter(|(name, _)| filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())))
        .collect();
    std::panic::set_hook(Box::new(|info| {
        if info.payload().downcast_ref::<Skip>().is_none() {
            eprintln!("{info}");
        }
    }));
    println!("\nrunning {} tests", selected.len());
    let (mut passed, mut failed, mut skipped) = (0, Vec::new(), 0);
    for (name, f) in selected {
        match catch_unwind(AssertUnwindSafe(f)) {
            Ok(()) => {
                passed += 1;
                println!("test {name} ... ok");
            }
            Err(p) => match p.downcast_ref::<Skip>() {
                Some(Skip(why)) => {
                    skipped += 1;
                    println!("test {name} ... skipped: {why}");
                }
                None => {
                    failed.push(name);
                    println!("test {name} ... FAILED");
                }
            },
        }
    }
    let result = if failed.is_empty() { "ok" } else { "FAILED" };
    println!("\ntest result: {result}. {passed} passed; {} failed; {skipped} skipped\n", failed.len());
    if !failed.is_empty() {
        println!("failures: {}", failed.join(", "));
        std::process::exit(101);
    }
}
