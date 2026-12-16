# The Rust port (v3)

jactionlint v3 is a rewrite of the Go implementation in Rust, so that the project uses the same language, crates and
tooling as the maintainer's other projects (mise, hk, pitchfork, fnox). This document is the plan of the port and
tracks where it stands. It is for contributors; users keep using the Go releases of v2 until v3 ships.

## How the port works

- **Next to the Go code, on main.** The Cargo workspace is at the root of the repository (`Cargo.toml`, `crates/`),
  beside the Go package. Go stays the shipped implementation: releases, the action, Docker, Homebrew and the
  playground all build from Go until the port reaches parity. A long-lived v3 branch was not chosen, because
  several pull requests a week change the Go rules, and a branch would conflict with every one of them.
- **The Go golden files are the specification.** `crates/jactionlint/tests/golden.rs` lints every workflow fixture of
  `testdata/examples` and `testdata/err` and compares the findings with the `.out` files, the same files
  `TestLinterLintError` reads. Only the kinds listed in `jactionlint::PORTED_KINDS` are compared, on both sides,
  so a rule counts as ported when every golden line of its kind matches exactly.
- **The gaps list is the progress bar.** `crates/jactionlint/tests/golden_gaps.txt` lists the fixtures whose ported findings still
  differ. The test fails when a fixture outside the list differs (a regression) and when a listed fixture matches
  (the list is stale). After porting something, run `UPDATE_GOLDEN_GAPS=1 cargo test --test golden` and commit the
  shorter list.
- **New behavior still lands in Go first.** A change to a Go rule updates its golden files. If the rule is ported,
  the Rust test fails until the port follows, so the two implementations cannot drift apart unnoticed.
- **Output stays the same.** The messages, positions, rule IDs, configuration file and command line options of v3
  are the ones of v2, byte for byte, because the golden files say so. Intentional changes for v3 are listed in
  [v3.md](../v3.md) and made after the port reaches parity, not during it.

## Where the port differs from v2 on purpose

Only on input where v2 crashes, runs out of memory or takes minutes. Each limit is far above real workflows:

- **Expression nesting.** An expression nested deeper than 128 levels (parentheses, `!`, arguments, indexes, chains
  of operators or of `.a` and `[0]`) is an `expression-syntax` error. Go's stacks grow, Rust's do not, and GitHub
  itself rejects expressions deeper than 50.
- **Deep JSON in `fromJSON`.** The JSON is read up to 10,000 levels, as in v2, with the same error past that, but
  what is nested inside more than 128 arrays or objects has the type `any`. A type thousands of levels deep would
  exhaust the stack when a message prints it.
- **Aliases.** A YAML document whose aliases add more than a million nodes is a YAML syntax error, `document contains
  excessive aliasing`, as in yaml.v3. v2 (yaml.v4) expands such a "billion laughs" document until it runs out of
  memory.
- **No arguments.** Until the port finds the workflows of the repository by itself, the command requires files or
  `-` and exits 2 without them, instead of checking nothing and succeeding.

Two known differences are not on purpose, both about a file with more than one YAML document:

- yaml.v4 decodes the file in chunks of 512 bytes as its scanner reads on, so bytes which are not valid text are an
  error only in a chunk that the scanner reaches; past it, v2 checks the first document as usual. The scanner reads
  two tokens into the next document, which `scanned_after` in jactionlint-yaml follows with libyaml's rules for
  them. After a YAML syntax error in the first document the port does not follow it: when the tokens after the
  error run into a later chunk which holds such bytes, the port reports the syntax error and v2 the decoding error.
- An error of libyaml's scanner in those two tokens of the next document, such as `mapping keys are not allowed in
  this context` for `&a ? b`, is the YAML error of the file in v2. The port only checks the first document.

## What v3 drops

- **The Go library.** `github.com/jdx/jactionlint/v2` has no v3 successor. This replaces the "Go library" section
  of [v3.md](../v3.md): there is no package split to do, because the Go code goes away. A Rust library API, if
  any, is a later decision; until then everything in the crates is internal and may change.

## Where things go

| Go dependency | Rust crate | Status |
| --- | --- | --- |
| go.yaml.in/yaml/v4 (`yaml.Node`) | saphyr-parser, with our own node tree in `jactionlint-yaml` | done: positions, tags and error messages match yaml.v4 on the goldens |
| spf13/pflag | clap | started |
| strconv, fmt `%q` `%v` | `jactionlint_core::gofmt` (`go_quote`, `go_atoi`, `go_parse_float`, ...) | done for the parser and expressions |
| encoding/json (for `fromJSON()`) | `jactionlint-expr` (`json.rs`, the behavior of Go 1.27) | done |
| mvdan.cc/sh/v3 (shell parser) | to decide, see below | |
| bmatcuk/doublestar | globset | |
| fatih/color, mattn/go-colorable, go-isatty | anstream / owo-colors | |
| mattn/go-runewidth | unicode-width | |
| mattn/go-shellwords | shell-words | |
| robfig/cron | croner, or a port of the few functions used | |
| yuin/goldmark | pulldown-cmark | |
| net/http, golang.org/x/net | reqwest with rustls, as in mise | |
| golang.org/x/sync | rayon (lint in parallel), tokio only where the online checks need it | |
| text/template (`--format '{{ }}'`) | to decide, see below | |
| GoReleaser, release-please `go` | to decide, see below | |

## Crates

The port is a Cargo workspace with one crate per step of the port, so that a change to a rule does not rebuild the
parsers, and so that the dependency order of the port is the dependency order of the code. Unported crates are stubs
that name the Go files they will hold.

| Crate | Holds | Step |
| --- | --- | --- |
| `jactionlint` | the command, the linter and the golden harness | 7 |
| `jactionlint-core` | findings (`Error`) and Go-compatible formatting | 1 |
| `jactionlint-yaml` | the YAML node tree | 1 |
| `jactionlint-workflow` | the syntax tree and parser of workflows | 2 |
| `jactionlint-expr` | the `${{ }}` expression language | 3 |
| `jactionlint-config` | configuration, profiles, rule registry, ignores, baseline | 5 |
| `jactionlint-data` | generated data | 6 |
| `jactionlint-rules` | the rules | 8 |
| `jactionlint-shell` | the analysis of `run:` scripts | 9 |
| `jactionlint-dependabot` | Dependabot configuration, action metadata, actions.lock | 10 |
| `jactionlint-fix` | fixes and `update` | 11 |
| `jactionlint-github` | online checks and their clients | 12 |
| `jactionlint-runner` | `jactionlint run` | 13 |

Builds go through [mbx](https://github.com/jdx/mr-boxington), the `cargo` wrapper that mise.toml configures, as in
the other Rust projects of the maintainer. Rust itself comes from rustup.

## Publishing

Every crate is published to crates.io, because `cargo install jactionlint` needs its dependencies there. Publishing
uses trusted publishing only: `.github/workflows/release-plz.yaml` exchanges the OIDC token of the run for a
short-lived crates.io token, and each crate has a Trusted Publisher on crates.io naming this repository and that
file. No registry token is stored anywhere.

Versions come in two tiers (see release-plz.toml). `jactionlint` continues the version of the Go releases and stays a
pre-release (3.0.0-alpha.N) until the port reaches parity. The other crates are internals with no stability promise
and share one 0.x version.

Releases work as in mr-boxington. On every push to main, release-plz opens or updates a release pull request that
bumps the versions and writes `crates/*/CHANGELOG.md`. Merging it publishes the new versions, tags every crate
(`jactionlint-v3.0.0-alpha.1`, `jactionlint-core-v0.0.2`, ...) and drafts a GitHub pre-release of `jactionlint` only.
communique rewrites the notes of the draft from the commits of the port (the `rust` package in communique.toml:
`crates/`, `Cargo.toml`, `Cargo.lock`, compared with the previous `jactionlint-v*` tag), then the workflow publishes
it. A communique failure keeps the release-plz notes and does not stop the release.

v2 is still released from Go by release-please, which owns the `v*` tags, the "Latest" release and CHANGELOG.md. The
two do not meet:

- the Rust tags start with the crate name, so release.yaml, which builds the Go release on `v*.*.*`, ignores them
- the Rust release is a pre-release and is never marked "Latest"
- release-please-config.json excludes `crates/` from v2: a commit that changes only files in it does not count for a
  v2 release or its changelog. The auto-merge of releases only merges the release-please branch.

`exclude-paths` of release-please only matches directories (a changed file must start with the path and a `/`), so
the root files of the workspace (`Cargo.toml`, `Cargo.lock`, release-plz.toml, rustfmt.toml) cannot be excluded. A
`feat` or `fix` commit of the port which also changes one of them, such as one adding a dependency, counts for v2 too
and is listed in its changelog. To keep it out, add the dependency in a commit of its own with a type that v2 does not
release (`build(rust):` or `chore(rust):`), or give the merged pull request such a type for release-please with a
`BEGIN_COMMIT_OVERRIDE` block in its description. Moving the workspace out of the root (`crates/Cargo.toml`) would
exclude it all, at the cost of running `cargo` from `crates/`.

When v3 replaces v2, `jactionlint` takes the `v{{ version }}` tags and "Latest", and release-please is retired.

A new crate cannot be created through trusted publishing: publish its first version by hand with a token that has
the `publish-new` scope, then add its Trusted Publisher (crate settings on crates.io, or `POST
/api/v1/trusted_publishing/github_configs` with a token that has the `trusted-publishing` scope).

Two things bit the first publish:

- crates.io limits how many new crates an account creates in a short time (five, then one every ten minutes or so).
  `cargo publish --workspace` stops at the limit with a 429 that says when to try again; publish the rest one by one
  in dependency order.
- `cargo publish` verifies each crate against the packaged versions of the others, and treats a packaged version as
  immutable, as if it came from crates.io. A dry run before a change to a dependency leaves a stale build of that
  version in `target/`, and the next run fails to compile against it. Run `cargo clean -p <crate>` for the internal
  crates, and remove `target/package`, before publishing again.

Secrets of the repository used by release-plz.yaml, both shared with the v2 release:

- `RELEASE_PLZ_TOKEN`: a token with `contents: write` and `pull-requests: write`. Release pull requests made with the
  token of the run would not run CI, and communique cannot find a draft release by its tag with that token.
- `ANTHROPIC_API_KEY`: for communique.

No crates.io token is stored: the token comes from OIDC.

## Order of work

The Go code is about 139,000 lines without tests. The port follows the dependency order, from the leaves up:

| Step | Go files | Go lines | Status |
| --- | --- | ---: | --- |
| 1. YAML node tree | (yaml.v4) | | done |
| 2. AST and workflow parser | `ast.go`, `parse.go`, `scalar_map.go`, `source_offsets.go`, `comments.go` | 4,000 | parser done (`jactionlint-workflow`, all syntax-check goldens but the one of inline ignores match); the comment index and the caches of `String` are left |
| 3. Expressions: lexer, parser, types, type checker | `expr*.go` | 4,000 | done (`jactionlint-expr`, every case of the Go tests); `expr_literal.go`, `expr_scan.go`, `expr_cache.go` and the availability tables wait for step 7 |
| 4. Output formats | `error.go`, `format*.go`, `diagnostic.go` | 2,500 | |
| 5. Config, profiles, rule registry, ignores, baseline | `config*.go`, `rule_registry.go`, `rule_id.go`, `select.go`, `inline_ignore.go`, `baseline.go`, `zizmor_ignore.go` | 4,400 | |
| 6. Generated data | `popular_actions.go`, `all_webhooks.go`, `availability.go`, `event_payloads.go`, `runner_label*.go`, `fix_permissions_table.go`, `facts*.go` and their generators in `scripts/` | 9,200 | |
| 7. Linter, project discovery, the command line | `linter*.go`, `project.go`, `command*.go`, `process.go`, `pass.go` | 3,500 | |
| 8. Rules, in families (one pull request per family) | `rule_*.go` | 37,500 | |
| 9. Shell and taint analysis | `shell_scan.go`, `script_*.go`, `run_script.go`, `untrusted_*.go`, `template_injection.go`, `internal/runscript` | 5,700 + | |
| 10. Dependabot, action metadata, actions.lock | `dependabot*.go`, `action_*.go`, `actions_lock*.go` | 4,800 | |
| 11. Fixes and `update` | `fix*.go`, `update*.go` | 4,000 | |
| 12. Online checks | `github_*.go`, `registry_*.go`, `online*.go` | 7,400 | |
| 13. `jactionlint run` | `internal/runner` | 10,700 | |
| 14. Playground (wasm), release, Docker, Homebrew, action.yml | `playground/`, `.goreleaser.yaml`, `Dockerfile` | | |

The golden harness covers steps 2 to 9. Steps 10 to 13 have golden files of their own (`testdata/fix`,
`testdata/nofix`, `testdata/online`, `testdata/format`, `testdata/actions_lock`, ...), and each step adds a harness
for its directory the same way. `testdata/ok` (files with no finding) joins the harness once the default rules are
ported.

Once every step is done and every gaps list is empty, v3 switches the release to Rust and deletes the Go code.

## Open decisions

These need the maintainer's call before the step that depends on them starts:

1. **Shell parser (step 9).** The shell rules parse `run:` scripts with mvdan.cc/sh and report positions inside
   them. Candidates: `brush-parser` (bash-compatible, maintained, positions), `tree-sitter-bash` (error-tolerant,
   C dependency), or a port of the parts of mvdan.cc/sh that the rules use. The choice decides whether the golden
   positions can match exactly.
2. **`--format` templates (step 4).** v2 accepts a Go `text/template` (`{{range $ := .}}...{{end}}`). Keep that
   syntax with a Rust implementation of it (for example the `gtmpl` crate), or switch to another template language
   in v3 and say so in [v3.md](../v3.md).
3. **`jactionlint run` (step 13).** Port it for v3.0, or ship v3.0 without it and port it in a minor release.
4. **Release binaries (step 14).** release-plz already versions, tags and drafts the Rust releases, and communique
   writes their notes (see Publishing). Still open: build the v3 binaries, packages and the container image with
   GoReleaser (it builds Rust too) or with a workflow like the release.yml of mr-boxington that release-plz.yaml
   calls before it publishes the draft.

## Working on the port

- Build and test: `cargo build`, `cargo test --workspace`. Formatting and lints: `cargo fmt`,
  `cargo clippy --workspace --all-targets`
  (hk runs both). CI runs them in the `Rust port` job.
- Port a Go file faithfully first, idiomatically second: same messages, same positions, same order of checks. Name
  the Go function in a comment where the Rust code is not an obvious translation.
- Go's `%q` and `%v` formatting appear in many messages. Use the shared helpers instead of `{:?}`, which escapes
  differently.
- When a golden line cannot match for a good reason, do not change the golden file from the Rust side. Fix the
  port, or change the Go behavior first in its own pull request.
