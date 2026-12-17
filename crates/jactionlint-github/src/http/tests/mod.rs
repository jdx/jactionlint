//! The tests of the HTTP client, ported from the Go tests (github_http_test.go, github_http_files_test.go,
//! github_http_purge_test.go, github_http_shared_test.go, github_release_date_http_test.go, github_resilience_test.go,
//! registry_*_test.go, online_ghes_fallback*_test.go). They use fake servers on 127.0.0.1 and fake clocks: no test
//! waits for real, reaches the network or runs the gh of the machine.

mod endpoints;
mod fake;
mod fallback;
mod files;
mod github;
mod registry;
mod resilience;
mod shared;
