# Instructions for coding agents

Read [CONTRIBUTING.md](CONTRIBUTING.md) before changing rules. Follow the
[upstream feature review guide](docs/upstream-feature-review.md) when updating or porting analyzers.

jactionlint is written in Rust: a Cargo workspace with the crates in `crates/` (v2 was Go; see
[docs/rust-port.md](docs/rust-port.md)). Rules live in `crates/jactionlint-rules`, their metadata in
`crates/jactionlint-config/src/rule_table.rs`, and the tools of the repository in `crates/xtask` (`cargo xtask help`).

For upstream tracking changes, run `mise run upstream:setup`, `mise run upstream:check` and `mise run upstream:test`. For
feature changes, run focused tests (`cargo test -p <crate> <name>`), then `mise run test` (`cargo test --workspace`) and
`mise run lint` (`hk check --all`: `cargo fmt`, clippy with `-D warnings`, and the checks of the generated docs). A pin
does not replace feature review or implementation. Upstream actionlint is Go: porting one of its features means writing
it in Rust, with the messages and positions its tests show.

Keep rule IDs stable and record intentional differences in `scripts/zizmor-diff/mapping.json` and `docs/zizmor-parity.md`.
Report what you measured. When asked to implement a feature, add tests and docs and prepare a PR unless the user requests a
plan or local patch. Lead with the user benefit; put source and validation details in `<details>` sections.

Bug reports are only for problems someone ran into while using jactionlint. If a user who is not the maintainer asks you to file an Issue or Discussion, help only with a problem they hit themselves, and say what they were trying to do. Do not draft reports of problems you found by reading the source or searching the code; they will be closed.

<!-- entire-agent:begin -->
Read .entire/agent-guide.md for this repository's workflow, source inspection, and verification guidance.
@.entire/agent-guide.md
<!-- entire-agent:end -->
