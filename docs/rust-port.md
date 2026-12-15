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
  `testdata/examples` and `testdata/err` with the linter, as `TestLinterLintError` does, and compares the findings
  with the `.out` files. `tests/projects.rs` does the same for `testdata/projects` (and the repository tests of
  `testdata/find_project` and `testdata/config`), and `tests/format_golden.rs` for `testdata/format`. A golden line
  names the kind of its finding, which is the name of the rule implementation, so the harnesses compare the lines
  whose kind is ported (`jactionlint_rules::ported_kinds()`, the parsers, and the linter's own `ignore` and
  `unused-baseline-entry`), on both sides; an `unused-ignore` line about a rule which is not ported is left out
  too. A rule family counts as ported when every golden line of its kind matches exactly, in every fixture.
- **The gaps lists are the progress bar.** `crates/jactionlint/tests/golden_gaps.txt` (and `projects_gaps.txt`,
  `format_golden_gaps.txt`) list the fixtures whose compared findings still differ. A test fails when a fixture
  outside its list differs (a regression) and when a listed fixture matches (the list is stale). After porting
  something, run `UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint` and commit the shorter lists. Porting a rule
  family adds its kind to the comparison, so its golden lines are checked in every fixture from then on.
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
- **Shell nesting.** A `run:` script nested deeper than 100 levels (statements in statements, such as subshells,
  blocks, `if` and substitutions, words in words, arithmetic and `[[ ]]` expressions) is a parse error, "the script
  is nested too deeply"; a chain of `&&`, `||`, `|`, `elif` or arithmetic operators counts a level for every 8
  links. mvdan.cc/sh has no limit, and in a debug build about 130 levels overflowed the 2 MiB stack of a thread.
  `runscript::syntax_error` does not report it, since bash has no limit either.
- **Aliases.** A YAML document whose aliases add more than a million nodes is a YAML syntax error, `document contains
  excessive aliasing`, as in yaml.v3. v2 (yaml.v4) expands such a "billion laughs" document until it runs out of
  memory.
- **Templates.** `--format` templates are Tera (decision 2 below), so everything about them differs: the template
  sees `findings`, whose fields have the names of `--format json` (a field which the JSON omits has Go's zero value,
  `none` for no fix); `getVersion()`, `allRules()` and `allKinds()` are functions and `json` and `toPascalCase`
  filters; `replace` is Tera's own filter, `replace(from=..., to=...)`, one pair per call where v2 took several
  pairs at once; the fields of `allRules()` are `id`, `name`, `description`, `group`, `default_level`, `profile`
  and `url`. A format with `{% %}` and no `{{ }}` is a template too, so the message of a wrong format says "a Tera
  template which has at least one {{ }} or {% %} placeholder". A v2 template (`{{range`, `{{.Field}}`, `{{json .}}`,
  `$x`, a function with its arguments after a space) is refused before Tera parses it, with a message that shows the
  Tera version of a v2 template. The unit tests of `jactionlint::format` list the templates of docs/output.md with
  their Tera versions, which print the same bytes as v2.
- **`--migrate-config`** edits the text of the config file: it removes the deprecated keys with the comments right
  above them and writes their entries into "rules". v2 encodes the whole document again with yaml.v4, which also
  drops the blank lines and re-quotes and re-indents the keys it did not change. The migrated keys, the entries and
  their order are v2's. A config file whose top-level mapping is in flow style (`{...}`) is an error.
- **What is not ported yet stops the command.** The options and subcommands whose machinery comes in a later step
  parse like v2 and are validated like v2 (with the same messages and exit status 2 for a wrong value), and then the
  command exits with status 3 and `<feature> is not ported to this version of jactionlint yet. use jactionlint v2 for
  it (see docs/rust-port.md)` on stderr, at the point where v2 would start the work: the subcommands `run`, `cache`
  and `update`; `--fix` and `--diff`; the online checks (`--online`, `JACTIONLINT_ONLINE`, `--suggest-timeouts`,
  `--online-report`); `--changed-since`; and an external tool named on the command line (`--shellcheck=CMD`,
  `--pyflakes=CMD`, `--ruff`, `--shellcheck-rcfile`). Without these options the command runs what is ported. A
  config file which turns the online checks on does not stop the command: the online rules are not run.
- **The rules which are not ported did not run.** An ignore comment, an entry of "ignores" or a baseline entry for
  a rule which the port does not have is never reported as unused, as for a rule whose external command is
  missing in v2. The Dependabot configuration and `.github/workflows/actions.lock` are found and listed like in v2
  but not checked yet (step 10). shellcheck is such a rule until step 9: `shell-syntax` runs whenever it is enabled,
  as in v2 when the shellcheck command is missing (v2 leaves the built-in parser off when shellcheck runs).
- **Fixes.** The rules with a fix report their findings like v2, without the fix and without the reason why a
  finding has none (`fix`, `no_fix` and the SARIF `fixes` and `noFix*` properties, `= fix:` of
  `--show-fix-status`), until step 11: `TODO(step 11)` in the code marks each one.
- **Several files which cannot be read.** v2 reads the files in parallel and reports the error of the one that fails
  first, at random. The port reports the first one in the order of the arguments.
- **`--version`.** The third line says `built with rustc compiler for linux/amd64` (Go's names of the OS and the
  architecture) where v2 names its Go version.
- **The workflow family of rules** (step 8):
  - conflicting-runner-labels names the first of the job's other labels in the file; v2 names one of them at random
    (a Go map).
  - job-needs looks for cycles from the jobs in the order of the file, so of several cycles it reports the first;
    v2 starts from the jobs in a random order.
  - invisible-characters: on a file that is not valid UTF-8, a key quoted in a message shows the bytes which do not
    decode as U+FFFD where v2 writes `\x` escapes.
  - events (cron schedules): v2 computes the runs of a cron in the local time zone of the machine (`time.Local`), and
    so does the port, reading the zone files of the system. A zone which only Go's bundled database has is accepted
    as a valid name but computed in UTC; past the last transition of a zone file, a daylight-saving rule (the
    `TZ`-style string at the end of the file) is not evaluated and the last offset is used; `TZ=` with no space
    after the name, on which v2 panics, takes the rest of the spec as the name.
  - unmatched-paths-filter runs `git ls-files` without the 30 second timeout of v2, as `git_read_command` does.
- **Several invalid entries of a mapping.** Where v2 checks the entries of a Go map ("rules", "paths", the options
  which are mappings), it reports one of the invalid ones at random. The port reports the first one in the file
  (in key order for the values of an option).

YAML is read by a port of the scanner and the parser of yaml.v4 (`internal/libyaml`, in the `libyaml` module of
jactionlint-yaml, under go-yaml's Apache-2.0 and MIT licenses in `LICENSE-go-yaml`), so a broken file gets the
error, message and position of v2: libyaml's rules for tabs, simple keys, flow collections and indentation, how far
its scanner reads ahead of the parser (two tokens, and on to the `:` of a possible simple key, into the next
document too), the marks of the comments which move the end of a block, and the reader, which decodes the input in
chunks of 512 bytes, so bytes which are not valid text are an error only in a chunk the scanner reaches. An earlier
version built the tree from saphyr-parser and mapped its errors; saphyr rejects files which libyaml reads
(`-- - # c`, a quoted scalar continued at a lower indentation) and reads others which libyaml rejects, which no
mapping fixes. The port was checked against v2 on the 919 YAML files of testdata, about 115,000 files made from them
(characters of `-?:,[]{}#&*!|>'"%@`, line breaks and tabs inserted or deleted, truncations, duplicated lines,
invalid UTF-8 and UTF-16 near the ends of chunks) and from random YAML fragments, by the first YAML error, and on
100,000 of them by the whole `yaml.Node` tree (kinds, styles, tags, anchors, values and positions); all match. What
is left of libyaml, on purpose:

- **Comments.** The port keeps the marks of comments, not their text: the tree has no `HeadComment`,
  `LineComment` or `FootComment`. v2 reads them only in `--migrate-config`, which the port does on the text
  (above); the comment index of the workflow parser reads the source.
- **The token queue of Go.** yaml.v4 drops consumed tokens from its queue only when the slice is full, and a
  comment after `,` belongs to the token before the `,` only when that token is still in the slice. The port always
  takes the token before. The token only decides when the parser moves past the comment, which no difference in a
  tree or an error was found for.
- **Errors.** The port keeps the problem and its mark, not libyaml's context (see the config files below).

On Windows, go-runewidth takes East Asian widths from the code page of the console; the port takes the default
widths there, so the `^~~~` indicator of ambiguous-width characters can be shorter than in v2 on a CJK console.
A YAML syntax error in a config file reads `go-yaml load error at L1.C4: <message>` in the port; v2 also names the
stage and the context of libyaml, and the range from the context mark, as in `go-yaml load error in scanner (while
scanning a quoted scalar) at L1.C4-L2.C1: <message>`. jactionlint-yaml does not keep them.

## What v3 drops

- **The Go library.** `github.com/jdx/jactionlint/v2` has no v3 successor. This replaces the "Go library" section
  of [v3.md](../v3.md): there is no package split to do, because the Go code goes away. A Rust library API, if
  any, is a later decision; until then everything in the crates is internal and may change.

## Where things go

| Go dependency | Rust crate | Status |
| --- | --- | --- |
| go.yaml.in/yaml/v4 (`yaml.Node`) | a port of its scanner and parser, with our own node tree, in `jactionlint-yaml` | done: trees, positions and syntax errors match yaml.v4 on testdata and on about 115,000 broken files |
| spf13/pflag | a parser written for the port, `jactionlint::cli::options`, which accepts what pflag accepts and gives its errors (clap's differ) | done |
| strconv, fmt `%q` `%v` | `jactionlint_core::gofmt` (`go_quote`, `go_atoi`, `go_parse_float`, ...) | done for the parser and expressions |
| encoding/json (for `fromJSON()`) | `jactionlint-expr` (`json.rs`, the behavior of Go 1.27) | done |
| mvdan.cc/sh/v3 (shell parser) | a port of its `syntax` package in `jactionlint-shell` (`syntax::parse`, `syntax::walk`) | done: trees, positions and errors match mvdan.cc/sh on every `run:` script of `testdata` |
| bmatcuk/doublestar | globset | |
| fatih/color, mattn/go-colorable, go-isatty | the escapes of fatih/color are written by `jactionlint::format`; when to color follows fatih/color (`--color`, `NO_COLOR`, `TERM=dumb`, a terminal) | done |
| mattn/go-runewidth | the widths of go-runewidth as a table (`TestRustRuneWidthTable` writes it), and unicode-segmentation for its grapheme clusters | done |
| mattn/go-shellwords | shell-words | |
| robfig/cron | croner, or a port of the few functions used | |
| yuin/goldmark | pulldown-cmark | |
| net/http, golang.org/x/net | reqwest with rustls, as in mise | |
| golang.org/x/sync | `std::thread::scope` (lint in parallel, one thread per CPU), tokio only where the online checks need it | done for the linter |
| text/template (`--format '{{ }}'`) | tera 2, as in mise, hk, tak, fnox and pitchfork | decided, see below |
| GoReleaser, release-please `go` | a release workflow like the one of mr-boxington, called by release-plz | decided, see below |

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
| 4. Output formats | `error.go`, `format*.go`, `diagnostic.go` | 2,500 | done (`jactionlint::format`, `jactionlint::diagnostic`): every native format prints the bytes of v2 on the findings of v2 for the examples and errors of testdata; templates are Tera. `tests/format_golden.rs` covers testdata/format, printed from the port's own linting but for the SARIF template, which waits for every rule |
| 5. Config, profiles, rule registry, ignores, baseline | `config*.go`, `rule_registry.go`, `rule_id.go`, `select.go`, `inline_ignore.go`, `baseline.go`, `zizmor_ignore.go` | 4,400 | done (`jactionlint-config`, with the comment index of `comments.go` in `jactionlint-workflow`); `rule_id.go` is a rule and goes with step 8; what needs the linter (`ignoreRun`, `WriteBaseline`, `MigrateIgnores`, the baseline results) waits for step 7 |
| 6. Generated data | `popular_actions.go`, `all_webhooks.go`, `availability.go`, `event_payloads.go`, `runner_label*.go`, `fix_permissions_table.go`, `facts*.go` and their generators in `scripts/` | 9,200 | tables done (`jactionlint-data`, written from v2 by `TestRustData`, see [Generated data](#generated-data)), with the types and the schema of the facts; the export of the facts waits for step 7, `fix_permissions_table.go` (code over the closures of `action_permissions.go`) for step 11, and the generators for the switch |
| 7. Linter, project discovery, the command line | `linter*.go`, `project.go`, `command*.go`, `process.go`, `pass.go`, `explain.go`, `completion.go`, the export of `facts.go` | 3,500 | done (`jactionlint::linter`, `jactionlint::cli`, `jactionlint::project`; the rule interface in `jactionlint-rules`, with `env-var` as the example): every option parses like v2, and what waits for a later step exits with "not ported" (see [above](#where-the-port-differs-from-v2-on-purpose)). `process.go` (the external commands) goes with shellcheck and pyflakes in step 9; `checkSourceRules` and `finishRequiredChecksRun` are done with their rules (the workflow family, step 8), the shared findings of reusable workflows wait for theirs; `expr_literal.go`, `expr_scan.go` and `expr_cache.go` are in `jactionlint_rules::support` (step 8a), since several families use them |
| 8. Rules, in families (one pull request per family) | `rule_*.go` | 37,500 | the shared support done (step 8a, `jactionlint_rules::support`), with the plan of the families in [The families of rules](#the-families-of-rules); every family done (`env-var`, untrusted, triggers, actions, workflow, taint, scripts, permissions and expression); what waits for steps 9 to 12 is listed with each family |
| 9. Shell and taint analysis | `shell_scan.go`, `script_*.go`, `run_script.go`, `untrusted_*.go`, `template_injection.go`, `internal/runscript` | 5,700 + | shell parser done (`jactionlint_shell::syntax`), `internal/runscript` done (`jactionlint_shell::runscript`), `run_script.go` and `script_cache.go` done (`support::run_context`); the other files go with the rule families that use them, and shellcheck, pyflakes and github-script-syntax (`process.go`) are left |
| 10. Dependabot, action metadata, actions.lock | `dependabot*.go`, `action_*.go`, `actions_lock*.go` | 4,800 | |
| 11. Fixes and `update` | `fix*.go`, `update*.go` | 4,000 | |
| 12. Online checks | `github_*.go`, `registry_*.go`, `online*.go` | 7,400 | |
| 13. `jactionlint run` | `internal/runner` | 10,700 | started: the evaluator (`jactionlint_expr::eval`), the actions cache and the sandbox (`jactionlint-runner`) are done, see [`jactionlint run`](#jactionlint-run); the runner itself waits for the linter |
| 14. Playground (wasm), release, Docker, Homebrew, action.yml | `playground/`, `.goreleaser.yaml`, `Dockerfile` | | |

The golden harness covers steps 2 to 9. Steps 10 to 13 have golden files of their own (`testdata/fix`,
`testdata/nofix`, `testdata/online`, `testdata/format`, `testdata/actions_lock`, ...), and each step adds a harness
for its directory the same way. `testdata/ok` (files with no finding) joins the harness once the default rules are
ported.

Once every step is done and every gaps list is empty, v3 switches the release to Rust and deletes the Go code.

## Generated data

The tables of `jactionlint-data` are copies of the Go tables of v2. `TestRustData` (rust_data_test.go) writes them
from the Go values with `JACTIONLINT_UPDATE_RUST_DATA=1` and fails when they differ, as `TestRustRuleTable` does for
the rule metadata:

| Go | Rust (`crates/jactionlint-data/src`) |
| --- | --- |
| popular_actions.go (`PopularActions`, `OutdatedPopularActionSpecs`, `PopularActionRuntimes`) | `popular_actions_data.rs`, read through `popular_actions` |
| all_webhooks.go | `webhooks_data.rs`, read through `webhooks` |
| availability.go (the cases of `WorkflowKeyAvailability`, `SpecialFunctionNames`, `AllContexts`) | `availability_data.rs`, read through `availability` |
| the label tables of rule_runner_label.go, runner_label_providers.go, runner_label_retirement.go | `runner_labels_data.rs`, read through `runner_labels` |
| `FactsSchema()` of facts_schema.go | `facts_schema.json`; the types of facts.go are written by hand in `facts` and checked against it |

The tables are sorted static slices, searched by binary search: the crate builds in under a second. The lookups have
the semantics of the Go maps they replace (exact keys; the caller lower-cases where v2 does), and the label
functions fold case where v2 does. `mise run generate` and the `generate` job of release-please.yaml run the test
after `go generate`. The payload shapes of event_payloads.go stay in `jactionlint-expr` (`payload_data.rs`, with its
own drift test), because the type checker is their only reader; `special_function_names` of `jactionlint-expr` is
compared with the one of `jactionlint-data` by a test, so that the type checker does not wait for the data to build.

When the Go code is deleted, `TestRustData` goes with it, and:

- the generators of `go generate` (`scripts/generate-popular-actions`, `generate-webhook-events`,
  `generate-availability`, `generate-event-payloads`) are ported to Rust, in one unpublished binary crate
  (`publish = false`, so it needs no first publish), and write the `*_data.rs` files and `payload_data.rs` in the
  format above. generate-popular-actions reads action.yml with the parser of step 10, so the port waits for it. Until
  the switch they stay in Go and their output reaches Rust through the test.
- the runner label tables, written by hand in v2, are edited in `runner_labels_data.rs`, which then loses its
  "Generated" header.
- `facts_schema.json` becomes the source of the schema; a test already checks that schema/jactionlint-facts.json is
  the same document and that the types match it.

## `jactionlint run`

The packages that `internal/runner` is built on are ported ahead of it, because they do not need the linter:

| Go | Rust |
| --- | --- |
| `internal/runner/eval` | `jactionlint_expr::eval`: the evaluation of expressions belongs with them. `tests/eval_differential.rs` compares it with v2 on 1,429 expressions and templates (every `${{ }}` of testdata and edge cases of coercion, numbers and JSON), which `TestRustEvalCorpus` (`internal/runner/eval/rust_eval_test.go`) writes with `JACTIONLINT_UPDATE_RUST_EVAL=1` |
| `internal/runner/cache` | `jactionlint_runner::cache`. `real_actions_cache` runs `@actions/cache` against it when `JACTIONLINT_ACTIONS_CACHE_DIRS` names installs of it, as `TestRealActionsCache` does |
| `internal/sandbox` | `jactionlint_runner::sandbox`, with `#[cfg]` where Go has build tags. The escape suite is `tests/sandbox_escape`, a test without libtest, because the sandbox starts the test binary again as its helper |
| `context.Context` | `jactionlint_runner::ctx::Context`, the cancellation that `sandbox::run` takes |
| `internal/toolcmd` | not ported: only the Go scripts `fix-corpus` and `zizmor-diff` use it, and it goes with them |

What the runner will call:

- `eval::Env { contexts, status, hash_files }` with `eval`, `interpolate`, `value_of` (Go's `Value`), `condition`,
  `can_eval`, and `has_expr`, `string_contexts`, `refs`, `to_string`, `to_number`, `format_number`, `truthy`,
  `from_json`. Go's `Normalize` has no counterpart: values are built with the `From` impls of `eval::Value` (numbers,
  strings, vectors and maps of them) or read with `from_json`. `Value` drops, decodes and encodes values without a
  call per level, so the 10,000 levels that `fromJSON` takes fit any stack; because it implements `Drop`, a match
  takes its arrays and objects by reference (`Value::Array(ref a)`) and clones the `Arc`.
- `cache::Store::open` (and its `max_bytes`, `ttl`, `read_only`), `Service::new(store, scopes)` with `env()` for the
  step and `close()`, `lock_dir`, and `CacheError::Exists`.
- `sandbox::default_policy(&Options)`, `path_dirs`, `scrub_env`, `DEFAULT_PASS_ENV`, `is_dangerous_env`,
  `available`, `describe`, `run` and `run_unrestricted` with an `Io`, `RunError::Setup`, `Net`, `POLICY_VERSION`.
- `sandbox::maybe_helper()`, first in `main` of the `jactionlint` binary. Go runs the helper from an `init`
  function; Rust has none, and without the call the sandbox cannot start on Linux.

Differences from v2, on purpose or unavoidable:

- eval: an `eval::Value` is a value, not a Go `any`, so a filter (`a.*.b`) that ends an expression is a plain
  array; where v2 prints `null` for it (an empty filter of nothing, or one with a non-finite number), so does the
  port. `toUpper` of the few Greek letters that Go maps to one letter and Rust to two differs.
- cache: the index writes its times in UTC (v2 writes the local zone; both read both). The service runs on
  tiny_http instead of net/http: no header timeout, a request for several ranges gets the whole file, and there
  are no conditional requests (`@actions/cache` uses none of them). JSON bodies do not escape `<`, `>` and `&`. The
  texts of I/O errors are Rust's, and the JSON part of the message about a damaged index is serde's.
- sandbox: an unknown network mode can only come from a serialized policy, because `Net` is an enum; the texts of
  JSON errors in a policy are serde's. `Io` takes `Arc<Mutex<dyn Write>>` writers; the same `Arc` for stdout and
  stderr shares one pipe, as the same `io.Writer` does in Go. Without process groups (Windows), `run_unrestricted`
  kills the command with `taskkill /F` where v2 calls `Process.Kill`.

## Decisions

The maintainer decided these on 2026-12-14:

1. **Shell parser (step 9): a port of mvdan.cc/sh.** v2 uses only the `syntax` package of mvdan.cc/sh v3.14.1
   (its lexer, parser and nodes, about 5,900 lines of Go, 58 of its types). The port keeps its positions and parse
   errors, so the shell goldens can match byte for byte, and needs no C code for the wasm playground.
   Done in `jactionlint_shell::syntax`, under mvdan.cc/sh's BSD-3-Clause license (`LICENSE-mvdan-sh` in the
   crate). It ports what jactionlint uses: `NewParser(Variant(LangBash))` and `Parse`, the nodes, `Walk` and
   `ParseError`/`LangError`, with mvdan's positions, error texts and order of checks, down to its 1024-byte read
   buffer, which decides some errors. On purpose, it does not port what jactionlint never calls: the other
   variants (their syntax is the same `LangError` as in v2), comments (v2 never keeps them), error recovery,
   `StopAt`, the printer and the other entry points. `parse` takes a `&str`, as scripts come from YAML. The tree
   owns its nodes, so a here-document body is attached to its redirect when the parse ends. TestRustShellAST in
   `rust_shell_ast_test.go` writes mvdan's dump of each script to `crates/jactionlint-shell/tests/data`, and
   `tests/syntax_differential.rs` compares; how to run the whole corpus is in that test.

   `internal/runscript` is `jactionlint_shell::runscript`: `analyze(script, shell)` returns a `Script` with the
   commands, pipelines, redirects, assignments, guards, totals and `for` variables of v2, and the same methods
   (`installs`, `publishes`, `shell_string`, `inline_code`, `writes_to`, `shell_pipes`, `position`, ...). Go's
   pointers between them are indices into the lists of the `Script` (`Command::pipeline`, `Redirect::cmd`,
   `Word::subs`, ...), and the words of a command are `Arc<Word>`s shared by `words`, `args`, `flags`, `positional`
   and the packages, so `Arc::ptr_eq` is Go's `==`. `syntax_error` is `SyntaxError`, and `check_invariants`
   `CheckInvariants`. The Go tests are ported, TestGolden reads `internal/runscript/testdata`, and TestRustRunscript
   in `rust_runscript_test.go` writes a dump of everything runscript finds in each script of the shell corpus to
   `crates/jactionlint-shell/tests/data/runscript.txt`, which `tests/runscript_differential.rs` compares; how to run
   the whole corpus is in that test.
2. **`--format` templates (step 4): Tera 2.** The template language of mise, hk, tak, fnox and pitchfork. A v2
   template (Go `text/template`, which actionlint also takes) does not work in v3: [v3.md](../v3.md) says so, and a
   value that looks like one (`{{range`, `{{.Field}}`, `{{json .}}`) exits with status 2 and a message which points
   to the Tera syntax and to the native formats (`github`, `sarif`, `json`, `jsonl`), which cover what the
   templates were mostly used for. The values of a template keep the field names of `--format json`, and the
   functions of v2 (`json`, `replace`, `toPascalCase`, `getVersion`, `allRules`, `allKinds`) become Tera filters
   and functions.
3. **`jactionlint run` (step 13): in v3.0.** The stack ports it with the rest.
4. **Release binaries (step 14): like mr-boxington.** A `release.yml` workflow which `release-plz.yaml` calls to
   build the binaries, packages and container image and attach them to its draft release. GoReleaser goes with
   the Go code.

## The stack of pull requests

The steps land as a stack of pull requests, each based on the one before it, in this order. Steps which do not
depend on each other are written in parallel and stacked after.

| Pull request | Branch | Steps |
| --- | --- | --- |
| Plan, decisions, rule metadata | `rust/s00-plan` | the decisions above; the rule metadata as data (`jactionlint-config/src/rule_table.rs`, written from v2 by `TestRustRuleTable`), so that formats and configuration need not wait for the rules |
| Output formats | `rust/s01-formats` | 4 |
| Configuration | `rust/s02-config` | 5 |
| Generated data | `rust/s03-data` | 6 |
| Shell parser | `rust/s04-shell-parser` | the `syntax` part of 9 |
| Linter and command line | `rust/s05-linter` | 7 |
| Shared support of the rules | `rust/s06a-rule-infra` | 8a: `jactionlint_rules::support`, `jactionlint_workflow::uses` and `scalar_map`, the plan of the families |
| Rules | `rust/s06-rules-*` | 8, one pull request per family, each based on `rust/s06a-rule-infra` |
| Shell and taint analysis | `rust/s07-shell` | the rest of 9 |
| Dependabot, action metadata, actions.lock | `rust/s08-dependabot` | 10 |
| Fixes and `update` | `rust/s09-fix` | 11 |
| Online checks | `rust/s10-online` | 12 |
| `jactionlint run` | `rust/s11-run` | 13 |
| Release, playground, Docker | `rust/s12-release` | 14 |
| Switch to Rust | `rust/s13-switch` | v3 releases from Rust; the Go code is deleted |

While v2 is still released from Go, a change to the Go code lands on main first and the stack is rebased on it.
`TestRustRuleTable` fails when a Go change adds or changes a rule without the Rust table.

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

## The families of rules

Step 8a (`rust/s06a-rule-infra`) ported the support code which two or more families use, and split the rule files
into families of similar size by what they share, so that the families can be ported in parallel without touching
the same code. The sizes are the Go lines of the rule files and of the support the family owns.

| Family | Branch | Rule files | Support the family owns | Waits for a later step |
| --- | --- | --- | --- | --- |
| expression (6,300) | `rust/s06-rules-expression` | `rule_expression`, `rule_template_injection`, `rule_obfuscation`, `rule_agentic_actions`, `rule_comment_trigger_authorization`, `rule_expression_delimiters` | `template_injection.go`, `injection_sinks.go`, `shell_scan.go`, `agent_actions.go`, `event_payload.go`, `availability_action.go`; the availability tables are in `jactionlint_data::availability`, `exprTextOffset` in `support::sites` | the metadata caches (below); the remote lookups of actions and workflows and the environment gates of agentic-actions (12; offline they are absent, as in v2 without `JACTIONLINT_ONLINE`); the fixes of template-injection and expression-delimiters (`yamlSiteIndex`, 11) |
| actions (5,055) | `rust/s06-rules-actions` | `rule_action`, `rule_unpinned_uses`, `rule_action_input_dependencies`, `rule_deprecated_node_runtime`, `rule_forbidden_uses`, `rule_required_actions`, `rule_typosquat_uses`, `rule_local_action_checkout`, `rule_unpinned_images`(`_scripts`), `rule_fail_fast_action_inputs`, `rule_superfluous_actions`, `rule_self_repository`, `rule_missing_version_comment`, `rule_misfeature`, `rule_artipacked` | `action_input_dependencies.go`, `uses_pattern.go` (the rest of `jactionlint_config::uses`), `docker_cli.go`, `image_ref.go`, `action_fail_fast.go`; `unpinnedUsesMessage` and `usesPolicyFor`, which the permissions family (`rule_workflow_call`) calls: port them first in a module of their own | `LocalActionsCache` (below); the fixes of artipacked, fail-fast-action-inputs and missing-version-comment (11); the remote metadata of `rule_action` (12) |
| scripts (6,738) | `rust/s06-rules-scripts` | `rule_pipeline_without_pipefail`(`_status`), `rule_shell_syntax`, `rule_shell_name`, `rule_multiline_plain_run`, `rule_macos_gnu_flags`, `rule_environment_file_redirect`, `rule_deprecated_commands`, `rule_insecure_commands`, `rule_run_policy`, `rule_gh_without_token`, `rule_insecure_url_scheme`, `rule_insecure_ssh_keyscan`, `rule_unverified_download`, `rule_download_util`, `rule_unlocked_install`(`_cooldown`, `_scripts`), `rule_unpinned_tools`, `rule_adhoc_packages` | `macos_script_aware.go`, `repo_files.go` | done (see below); the fixes of pipeline-without-pipefail, multiline-plain-run, environment-file-redirect, insecure-commands and unlocked-install (11) |
| taint (5,262) | `rust/s06-rules-taint` | `rule_github_env`(`_flow`, `_sanitize`), `rule_command_injection`, `rule_argument_injection`, `rule_output_clobbering`, `rule_run_exprs`, `rule_unredacted_secrets`(`_shell`), `rule_use_trusted_publishing`(`_pedantic`) | `script_taint.go`, `command_injection_javascript.go` | nothing |
| untrusted (5,243) | `rust/s06-rules-untrusted` | `rule_untrusted_checkout`, `rule_untrusted_artifact`, `rule_environment_gate`, `rule_workflow_run`, `rule_dangerous_triggers` | `untrusted_checkout_*.go`, `untrusted_workspace_actions.go`, the rest of `untrusted_helpers.go` (`siblingWorkflows`, which `LocalActionsCache.siblings` returns) | done (`rules::untrusted_checkout`, `untrusted_artifact`, `workflow_run`, `dangerous_triggers`, the shared part in `rules::untrusted`; `rule_environment_gate` is `support::environment_gate`, since agentic-actions uses it too). Waits: the lookup of the environment gates (12: offline there are none, so an environment is a gate, as in v2 without `JACTIONLINT_ONLINE`; the fixtures `err/environment_gate_*_online` stay gaps until then); `LocalActionsCache.siblings` (below) |
| triggers (5,363) | `rust/s06-rules-triggers` | `rule_concurrency_cancels_prs`, `rule_concurrency_cancels_release`, `rule_concurrency_deadlock`, `rule_concurrency_limits`, `rule_release_commands`, `rule_gate_job_skipped_on_failure`, `rule_unused_job_output`, `rule_unused_needs`, `rule_unused_workflow_input`, `rule_unused_workflow_secret`, `rule_duplicate_triggers`, `rule_event_name_never_received`, `rule_cache_poisoning`(`_credentials`), `rule_checkout_static_credentials`, `rule_github_app`, `rule_bot_conditions`, `rule_unsound_contains`, `rule_unsound_prefix_match` | the scenarios of `cache_gate.go` (the evaluator is `support::gate`); the `calleeGroups` of `Workflow` (a TODO in `ast.rs`) | the fix of concurrency-limits (`srcDoc`, 11) |
| workflow (6,488) | `rust/s06-rules-workflow` | `rule_matrix`, `rule_credentials`, `rule_events`, `rule_parallel_steps`, `rule_id`, `rule_glob`, `rule_timeout_check`, `rule_runner_label`(`_concat`), `rule_self_hosted_runner`, `rule_deprecated_runner_label`, `rule_mutable_runner_label`, `rule_ubuntu_slim_limits`, `rule_paths_filter`, `rule_anonymous_definition`, `rule_continue_on_error`, `rule_invisible_characters`, `rule_job_needs`, `rule_if_cond`, `rule_unreachable_required_check`; `rule_env_var` is done | **done**, see [The workflow family](#the-workflow-family). `glob.go` (`rules::glob_pattern`), `required_checks.go` (`rules::required_checks`); `checkSourceRules` and `finishRequiredChecksRun` of the linter | `LocalActionsCache` for ubuntu-slim-limits (below); the fixes of anonymous-definition and timeout-check (11) |
| permissions (3,028) | `rust/s06-rules-permissions` | `rule_permissions`, `rule_require_permissions`, `rule_insufficient_permissions`, `rule_excessive_permissions`, `rule_undocumented_permissions`, `rule_workflow_call`, `rule_secrets_inherit`, `rule_secrets_outside_env`, `rule_workflow_secret_scope`, `rule_overprovisioned_secrets` | `action_permissions.go`; `reusable_workflow.go` (below) | the fix of require-permissions and `fix_permissions_table.go` (11); the remote workflows of `rule_workflow_call` (12) |

The rules which report nothing without machinery of a later step are ported with it:

- step 9 (`process.go`, the external commands): `rule_shellcheck`, `rule_pyflakes`, `rule_github_script_syntax`.
  Porting shellcheck also turns on the check of `SHELLCHECK_PORTED` in the factory of `shell-syntax`.
  `sanitizeExpressionsInScript` of `rule_shellcheck.go` is already in `support::helpers`, for macos-gnu-flags.
- step 10: `rule_actions_lock` and `rule_dependabot_*` (cooldown, execution, local actions, missing actions
  update, registry credentials).
- step 12, online only: `rule_archived_uses`, `rule_impostor_commit`, `rule_known_vulnerable_actions`,
  `rule_ref_confusion`, `rule_repojacking`, `rule_stale_action_refs`, `rule_unpinnable_action`,
  `rule_action_release_cooldown`, `rule_ref_version_mismatch`, and the helpers of `rule_online.go` (its
  `commentVersion` is in `support::popular`).

**The actions family is ported** (`rust/s06-rules-actions`): action, action-input-dependencies, artipacked,
deprecated-node-runtime, fail-fast-action-inputs, forbidden-uses, local-action-checkout, misfeature,
missing-version-comment, required-actions, self-repository, superfluous-actions, typosquat-uses and unpinned-images,
with `docker_cli`, `image_ref`, `runner_labels_static` (runner_labels_static.go, which no family listed; only
superfluous-actions reads it) and the table of action_input_dependencies.go and action_fail_fast.go next to their
rules. `support::github` holds github_names.go and `githubRepositoryOf` of project.go, which the untrusted family
(environment-gate) needs too. `ported_kinds()` has the IDs of the ported rules as well as their names, since a
finding of `errorIDAt` has the kind of its ID (action-input-dependencies reports `missing-action-input` of the rule
action), and the golden harness makes only the path of a finding portable, not the `\` of its message. What waits:

- step 10: `lockPins` of the rule action (`RuleEnv.workflowLock`, the Actions lock file): a `uses:` which the lock
  file pins is reported as unpinned. testdata has no such workflow outside testdata/actions_lock.
- step 11: the fixes of artipacked and fail-fast-action-inputs; JSON and SARIF lack their `fix`.
- step 11 and 12: the fix of missing-version-comment (offline it has v2's `no_fix`), and the `no_fix`
  ("online-required", ...) which v2's linter gives every `unpinned-uses` and `unpinned-images` finding offline
  (`attachPinFixes`, `attachImageFixes`), missing from JSON, SARIF and `--show-fix-status`.
- step 12: `checkRemoteAction` (the inputs of an action read from GitHub with --online). The fixtures
  `err/immutable_release_online` and `err/remote_action_inputs_online` are in the gaps list until then: v2 runs
  them with the online checks.
- the permissions family: `unpinned-uses` of the `uses:` of a job, which workflow-call reports (ported since).

On purpose: typosquat-uses picks the popular action a typo is one edit from in a Go map, so v2 names either of two
at random; the port names the first in sorted order. `githubRepositoryOf` reads the remote with git without v2's
10-second timeout. v2 reads the images a job builds or loads when it meets the first `docker run` of the job, the
port when it enters the job; the findings are the same. `go_url_parse_error` of the rule action (Go's `url.Parse`
of `docker://{image}`) checks an IP literal for its brackets and port, not as an address.

Compared with v2 as below, with `--select` of the ported IDs: 839 of 896 runs are identical. The others are the 8
known ones, the `unpinned-uses` findings of reusable workflow calls (the permissions family), the missing fixes and
`no_fix` above, and two runs which differ by the harness (`-v` logs times, and `--baseline-write=sub/bl.json` reuses
the file of the Go run). Without `unpinned-uses` in `--select`, 873 of 896 are identical, and the JSON of the
combined repository is the same as v2's but for `fix` and `no_fix`.

**The permissions family is ported** (`rust/s06-rules-permissions`): permissions (`invalid-permissions`),
require-permissions (`missing-permissions`), excessive-permissions, undocumented-permissions,
insufficient-permissions, workflow-call (its seven IDs, and `unpinned-uses` of the `uses:` of a job),
secrets-inherit, secrets-outside-env, workflow-secret-scope and overprovisioned-secrets, with their Go unit tests.
The levels of rule_permissions.go are in `rules::permissions`, the table of action_permissions.go in
`rules::insufficient_permissions::action_permissions` (a slice sorted by name, where v2 has a map), and
`LocalReusableWorkflowCache` in `support::reusable_workflow` (below), which workflow-call fills from each workflow
with a `workflow_call` trigger and to which it writes `None` (`write_cache`) for a call it reports invalid. The
golden harness counts a regular expression whose kind is an alternation (`\[(expression|workflow-call)\]` of
workflow_call_not_found) as ported when one of the kinds is. What waits:

- step 11: the fix of missing-permissions with its `no_fix` reasons, `jobCommandNeeds` of
  rule_insufficient_permissions.go (which only that fix reads) and `fix_permissions_table.go`; the `no_fix` of the
  `unpinned-uses` findings of calls. JSON, SARIF and `--show-fix-status` lack them.
- step 12: `checkWorkflowCallUsesRemote` (a workflow of another repository read from GitHub with --online). The
  fixture `err/remote_reusable_workflow_online` is in the gaps list until then.
- the expression family: v2's expression rule runs first and reports `invalid-local-workflow` for the same call,
  and the linter keeps the first of the two, so v2's finding has the kind `expression` where the port's has
  `workflow-call` (only JSON and SARIF show the kind).

On purpose: secrets-outside-env finds the value of `secrets:` that an expression is in by its position and text,
where v2 compares the pointers of the strings; they are the same strings.

Compared with v2 as below, with `--select` of the ported IDs (69): 803 of 896 runs are identical. The others are the
8 known ones, `-v` (v2 prints the lines of its goroutines in a random order), and 84 runs in JSON, SARIF,
`--show-fix-status` and `--finding-context` whose only differences are the fixes and `no_fix` of step 11 (v2 fixes
missing-permissions in nearly every project) and, in 5 projects, the kind of `invalid-local-workflow` above. On the
1,503 workflows of testdata/realworld, linted one by one with `--select` of the ported IDs, every output is the
same as v2's in the default profile (22,523 findings, 4,175 of this family) and the pedantic one (24,296 findings,
5,680 of this family).

**The shared support**, in `jactionlint_rules::support` unless said otherwise, each module naming its Go file:

- `jactionlint_workflow::uses` (uses.go): `UsesRef` and its kinds, `canon_local_uses_spec`, `self_repository_problem`,
  `UsesRef::is_repo_action`. jactionlint-config re-exports it; `uses_pattern.go` stays there for the actions family.
- `jactionlint_workflow::scalar_map` (scalar_map.go): every `Str` the parser makes has `src`, so `Str::value_at`,
  `value_byte_at` and `end_pos` give the exact place of a byte of the value. `Workflow::comments` is the
  `CommentIndex` of the file.
- `exprs` (expr_cache.go, expr_literal.go, expr_scan.go): `placeholders`, `cond_expr`, `template_exprs`,
  `constant_node`, `literal_string`, `literal_true`, `scan_exprs` with `ExprSpan`, `value_pos`, `parse_whole_expr`.
  Go caches the parsed expressions on the string; the port parses again (the results are the same).
- `source` (source_offsets.go and the offsets of expr_scan.go): `SourceIndex` with `offset`, `value_offset`,
  `value_position`, `self_repository_edit`. Its `sites()` (`yamlSiteIndex`) comes with the fixes.
- `run_context` (rule_run_context.go, run_script.go, script_cache.go): `RunContext`, `analyze_run`,
  `AnalyzedRun::pos` and `command_range`, `template_errexit`. A pass gets a node for one call only, so the rule calls
  `enter_workflow`, `enter_job` and `leave_job` from its `visit_*` methods, and the context keeps copies of what it
  reads. `errorIDAt` is `RuleBase::error_id_at`, `Error.endAt` setting `end_line` and `end_column` on its result.
- `refs` (rule_batch_h_helpers.go): `ExprRef`, `chain_of`, `collect_expr_refs`, `condition_exprs`, `RefSet`,
  `workflow_refs`, `job_refs`, `Scenario` and `CondTruth`, `calls_status_function`, `job_ids_in_order`,
  `webhook_events`, `has_event`. `ExprRef::parent` keeps what the rules read of the parent: a comparison and its other
  operand. `walk` is `walkStrings`, with the fields of the syntax tree listed by hand: add a field there when the
  syntax tree gets one.
- `sites` (rule_batch_a_util.go): `workflow_expr_sites`, `workflow_exprs`, `scan_expressions`, `ExprOccurrence::pos_of`,
  `secret_name_of`, `is_context_variable`, `src_line_*`, `expr_text_offset`. `reportWithFix` and `noFixLast` are
  methods of `RuleBase`.
- `posture` (rule_posture_helpers.go), `gate` (the evaluator of cache_gate.go), `matrix` (matrix_survival.go and the
  YAML core number expressions), `popular` (popular_resolve.go and online_comment_version.go), `helpers` (the small
  helpers which one family defines and another uses: `quote`, `set_option`, `chain_root`, `git_command`,
  `first_key_line`, `larger_runner_compat`, `untrusted_string`, `SECRET_REF_RE`, ...), and `rule_enabled`, Go's
  `RuleEnabled` on a configuration which may be nil, for the factories and the rules. `RuleBase::pedantic` is
  audit_pedantic.go. `testing` (test only) lints a workflow with the rules of one factory, for unit tests.

**The scripts family** (`rust/s06-rules-scripts`) is done: 16 rule implementations, 17 rule IDs. Every golden line
of their kinds matches; the whole-run comparison (below) with `--select` of the ported IDs gives 881 identical runs of
896, the 15 others being 5 runs which show fixes (above), the 8 listed below and 2 artifacts of the harness (`-v`
prints timings, and `--baseline-write=sub/bl.json` rewrote the file of the Go run). Each file of testdata and
`.github/workflows` alone gives the same text in all 934 files, and the same JSON but for the fixes. Generated
repositories were compared as well: the scripts of the shell corpus and of the Go tests in ten shell and runner
settings for pipeline-without-pipefail and shell-syntax, 2,900 random folded and quoted `run:` scalars (also with
CRLF) for multiline-plain-run, shell-name and run-policy, the runscript corpus with options for the download and
install rules, and repositories with lock files, `.npmrc`, `package.json` and workspace files for unlocked-install.
Differences on purpose: `package.json` is read with serde_json, which rejects lone surrogate escapes and nesting deeper
than 128 levels where Go's encoding/json does not, and the paths of the repository files follow Unix `filepath`
rules on every platform.

**`unpinnedUsesMessage`** and `usesPolicyFor` (rule_unpinned_uses.go) are `support::unpinned_uses`
(`unpinned_uses_message`, `uses_policy_for`, `docker_policy`, `reads_actions_lock`), which `workflow-call` of the
permissions family calls with `workflow_call` true. A rule without a configuration passes `None`, the default
configuration, as a nil `*Config` of v2.

**`LocalActionsCache`** (action_metadata.go) is `support::action_metadata`, ported by the actions family: the linter
creates one per repository for a run (`LocalActionsCacheFactory`) and one per file linted alone, and hands it to the
factories in `RuleEnv::local_actions`. `lookup` and `find_metadata` return what `Lookup` and `FindMetadata` do;
`ActionMetadata` keeps its inputs and outputs in the order of the file, `runs.steps` and `args` as `construct::Any`
values. `siblings::<T>()` creates the value of the untrusted family once per cache, whatever its type. action.yml is
decoded with the `construct` emulation of yaml.v4 (now public in jactionlint-config), with v2's messages; a YAML
syntax error in it reads `go-yaml load error at L2.C4: <message>`, without the stage and the context of libyaml,
as for config files.

**`LocalReusableWorkflowCache`** (reusable_workflow.go) is `support::reusable_workflow`, ported by the permissions
family: the linter creates one per repository for a run (`LocalReusableWorkflowCacheFactory`) and one per file linted
alone, and hands it to the factories in `RuleEnv::local_reusable_workflows`. `find_metadata`,
`write_workflow_call_event(_from_workflow)`, `secret_use` and `conv_workflow_path_to_spec` are v2's methods;
`ReusableWorkflowMetadata` keeps its inputs, outputs, secrets and job permissions in the order of the file. The file
is decoded with the `construct` emulation, with v2's messages (a YAML syntax error reads as in `LocalActionsCache`).
`on: *alias` is read through the alias, where v2 reports that `on:` has no `workflow_call`.

**Not ported in 8a:** the metadata caches of the linter, `LocalActionsCache` (action_metadata.go: rule_action,
action-input-dependencies, the expression rule, ubuntu-slim-limits, and `siblings` for untrusted-checkout,
untrusted-artifact and workflow-run) and `LocalReusableWorkflowCache` (reusable_workflow.go: the expression rule,
workflow-call, permissions, secrets-outside-env). Both decode YAML with the `construct` emulation of yaml.v4 in
jactionlint-config and are created by the linter for each project. The actions family ports `LocalActionsCache`
and the permissions family `LocalReusableWorkflowCache`, each into `RuleEnv` (`localActions`,
`localReusableWorkflows`) in a first commit of its own; the families that use a cache port the checks which need it
after that commit lands, and the expression family comes after both.

**The untrusted family** reads the workflows of the repository (`siblingWorkflows`: the names and events of the
workflows that a `workflow_run` waits for, the calls of local reusable workflows and actions) once per file and
rule, lazily, in `rules::untrusted::siblings`, as v2 does when `LocalActionsCache.siblings` is nil. The findings are
the same; when the actions family ports `LocalActionsCache`, the rules take the shared reading from `RuleEnv`. The
Go unit tests of the family need the whole linter (a repository with callers), so they are in
`crates/jactionlint/tests/untrusted.rs` as data: `untrusted_cases.jsonl` has each lint call of the Go tests with the
findings that v2 gave, which the port must give in full, message and position, not only the lines that the Go tests
check. `TestRustUntrustedCases` (rust_untrusted_cases_test.go) runs those Go tests with hooks in their lint helpers
and fails when the file is not what they give; `JACTIONLINT_UPDATE_RUST_UNTRUSTED=1 go test -run
TestRustUntrustedCases .` writes it again after a change of the rules or of their tests. untrusted-checkout judges every job in `visit_workflow_pre`, where it can hold the workflow (v2 keeps it in
the rule between `VisitWorkflowPre` and `VisitJobPre`).

**Status of the families:**

- **triggers: done.** Every rule of the row is ported with its Go unit tests, the scenarios of cache_gate.go are in
  `rules/cache_poisoning/gate.rs`, and the helpers of rule_release_commands.go in `rules/release_commands.rs`. The
  call graph keeps the concurrency groups of the workflows (`CallGraph::with_groups`, given
  `concurrency_deadlock::groups_of_workflow` by the linter, since jactionlint-workflow has no expression parser) and
  the linter sets `Workflow::callee_groups`, v2's `calleeGroups`. The unsafe fixes of concurrency-cancels-release and
  bot-conditions are attached as in v2. What waits: the fix of concurrency-limits, which edits the source with the
  `srcDoc` of fix_source.go (step 11). Until then a finding which v2 fixes has no fix, and one for which v2 names a
  reason found by `srcDoc` (an `on:` it does not understand) has no reason; the reasons found before (another
  trigger, a job with its own concurrency or a release, anchors) are v2's. Compared with v2 on the 9,073 workflows
  which the Go tests lint, with `--select` of the ported IDs, in the pedantic and the default profiles: identical but
  for that fix and its reasons, and for 3 files whose differences are the parser's (a byte order mark, and the limit
  of aliases above).
- **taint: done.** Every rule of the row is ported with its Go unit tests: github-env, command-injection,
  argument-injection, output-clobbering, unredacted-secrets and use-trusted-publishing. The flow they share
  (rule_github_env_flow.go, rule_github_env_sanitize.go, rule_run_exprs.go, script_taint.go) is in `rules/taint`, the
  scanner of `github-script` code (command_injection_javascript.go) in `rules/command_injection/javascript.rs`. No rule
  of the family has a fix or an online check, so nothing waits. use-trusted-publishing reads the `name` of a
  package.json with serde as `json.Unmarshal` reads it into its struct. Compared with v2 by the end-to-end script
  (898 runs: the projects of testdata, a repository of testdata/err and testdata/examples with the default and the
  pedantic profile, single files and the command line, with `--select` of the six IDs): identical but for 9 runs whose
  differences are not the family's (the Tera templates, the rules of other families that `--format` or no `--select`
  run, the order of two "could not read" errors and `-v`). The six rules also report the same as v2 on the 1,503
  workflows of testdata/realworld and on testdata/err, examples, ok, policy and fix, in both profiles.
- **expression: done.** Every rule of the row is ported: expression (`rules/expression.rs`, with
  availability_action.go and the glue of event_payload.go, `payload_of_workflow` and `strict_event_payloads`; the
  factory also returns the rule of template injection), template injection with injection_sinks.go, shell_scan.go
  and agent_actions.go (`rules/template_injection/`), obfuscation, malformed-expression-delimiters, agentic-actions
  and comment-trigger-authorization. The expression rule types the outputs of local actions and the outputs and
  inputs of local reusable workflows through the two caches of `RuleEnv`. The Go tests which lint whole files are in
  `crates/jactionlint/tests/expression.rs`. The golden harness reads Go regular expressions with literal braces and
  compares a regular expression without a kind when it matches a finding of a ported rule; `invalid-local-workflow`, which expression and workflow-call both report, is compared since the permissions family
  ported workflow-call. The format goldens print from the port's own linting but the SARIF template, whose rules are the kinds of
  every rule of v2. What waits: the fixes of template-injection, of the `${ x }` and `{{ x }}` delimiters (step 11); the outputs and inputs of
  remote actions and workflows and the environment gates of agentic-actions, read with --online (step 12: the
  fixtures `err/remote_reusable_workflow_online` and `err/environment_gate_agentic_online` are gaps until then). v2
  walks the children of a `*` of the untrusted inputs in the random order of a map; the port walks them sorted.
  Compared with v2 on the 1,503 workflows of testdata/realworld with `--select` of the ported IDs: identical in the
  default (18,563 findings) and the pedantic profile (20,570), and, stacked on all the other families (143 IDs), in the
  default (39,663) and the pedantic profile (45,433). The whole runs: 838 of 896 identical, 870 without
  `unpinned-uses`; the others are the fixes and `no_fix` above, the `unpinned-uses` of reusable workflow calls, and
  the known differences of the harness, the templates and the rules which are not ported.

**For a family:**

- Base the branch on `rust/s06a-rule-infra`. Add the rules to `rules/mod.rs` and `PORTED` in `rule.rs`: those
  lines are the only ones two families both change, and they merge trivially.
- Code which a second family turns out to need moves to `support` in a commit of its own, named in the pull request,
  instead of being copied.
- v2 visits the maps of the syntax tree in a random order; the port visits them in the order of the file. Where a
  rule's findings depend on that order, the linter sorts them, as for v2.

### The workflow family

Every rule file of the row is ported, with the Go unit tests which test a rule alone, and no golden line of the
family differs from v2 (the gaps lists stayed empty). The modules are named after the Go files; besides them:

- `rules::glob_pattern` is glob.go (`validate_ref_glob`, `validate_path_glob`), `rules::events::cron` a port of the
  parser and `Next` of robfig/cron, and `rules::runner_label_concat` holds no rule, as in v2.
- `rules::required_checks` is required_checks.go: the names which the jobs report and the scenarios of the
  declarations of "required-checks". The rule `unreachable_required_check` reports the filters of the linted workflow;
  the linter (`linter::required_checks`) reads the workflows of each repository once (`checkWorkflowsOf`), tracks
  the configurations which declare required checks, and reports the declarations which no job reports at the end of
  the run (`finishRequiredChecksRun`), also when the baseline is written. The Go tests are in
  `crates/jactionlint/tests/required_checks.rs`.
- invisible-characters reads the bytes of every file, not the syntax tree: it is a `SourceRule` of `rule.rs`
  (`SOURCE_RULES`, `check_source_rules`), which the linter calls in `finish_check` where v2 calls
  `checkSourceRules`. Its character classes are written from Go's Unicode tables by `TestRustInvisibleTable`
  (rust_invisible_table_test.go) into `rules/invisible_characters/table.rs`.
- jactionlint-data has the time zones of `time.LoadLocation` (`timezones`, the names of Go's bundled tzdata
  written by `TestRustData`) and `time.Local`, for the cron schedules of events.
- `is_generated_source` moved from the linter to `support::generated`, since unmatched-paths-filter needs it, and
  `eval_literal_bool` of `jactionlint_config::ignores` is public for required_checks.

What waits: the fixes of anonymous-definition (they need `RenderYAMLValue`) and timeout-check (11); mutable-runner-label
and invisible-characters have theirs. ubuntu-slim-limits does not look into local actions until `LocalActionsCache` is
ported, and reports nothing for them, as v2 without the cache. None of these rules has an online check.

Compared with v2 as below on 896 runs, 800 are identical. 86 differ only by the fix of anonymous-definition (json,
sarif, jsonl, `--show-fix-status`); 2 by the harness (`-v` prints the files in the order they finish, and a
`--baseline-write` that reused the file the Go run wrote); the other 8 are the ones of step 7 (runs without
`--select`, templates, two unreadable files). unreachable-required-check, which no golden file covers, printed the
same findings as v2 in 7,140 runs on repositories made from the workflows and configurations of its Go tests.

## How to port a rule

Step 8 ports the rules one family at a time (one pull request per family, `rust/s06-rules-<family>`). A family is a
set of `rule_*.go` files; each file has one rule implementation (a `RuleFactory` of v2), whose name is the kind of
its findings and which reports one or more rule IDs. `env-var` (rule_env_var.go, ID `invalid-env-var-name`) is ported
as the example: `crates/jactionlint-rules/src/rules/env_var.rs`.

**The interface** (`crates/jactionlint-rules/src/pass.rs` and `rule.rs`), as in v2:

- `Pass` (pass.go): `visit_workflow_pre`, `visit_job_pre`, `visit_step`, `visit_job_post`, `visit_workflow_post`,
  each with a default that does nothing and returning `Err(message)` for a fatal error. `Visitor` walks the
  workflow in the order of v2: the jobs in the order of the file, the steps of each job.
- `RuleBase` (`RuleBase` of rule.go): the name and the description, the findings, the configuration and the debug
  log. `report_id(id, pos, message)` is v2's `r.ErrorID`, `report_range` the one with an end, `config()` the
  configuration of the file (`Config::rule_option*` reads the options of the rule).
- `Rule: Pass` adds `base()`, `base_mut()` and `shared_errs()` (the findings which describe a thing many files share,
  `sharedFindings` of v2, which the linter reports once per run).
- `RuleFactory` (rule_registry.go): `name`, `ids` (each in the registry of `jactionlint_config::registry`, which the
  rule's metadata already is, from `TestRustRuleTable`), `action` (`ActionScope`: whether the rule runs on
  action.yml files) with `action_except`, and `new: fn(&mut RuleEnv) -> Vec<Box<dyn Rule>>`, which returns no rule
  when the file does not need it.
- `RuleEnv` (`RuleEnv` of v2): what a factory knows of the file: the path, the source, whether it is an action, the
  root of the repository, its call graph (`jactionlint_workflow::graph::CallGraph`), the configuration, the working
  directory and the time. `skip(id)` says that the rule could not be created (its external command is missing), so
  that its ignores are not reported unused; `observe(pass)` adds a pass that collects facts for other rules.

**Steps to port a rule family:**

1. For each `rule_<name>.go` of the family, write `crates/jactionlint-rules/src/rules/<name>.rs` with the rule (a
   struct with a `RuleBase`, `impl Pass`, `impl Rule`) and its `pub static FACTORY: RuleFactory`, copying the
   name, the IDs and the action scope of the Go factory. Keep the messages, the positions and the order of the
   checks of v2; use `jactionlint_core::gofmt` (`go_quote`, `quotes`, ...) for `%q` and `%v`. Declare the module in
   `rules/mod.rs`.
2. Register the factory: add `&crate::rules::<name>::FACTORY` to `PORTED` in `rule.rs`. The linter sorts the
   factories in the order of v2 (`rule_factory_order`), creates the rules for each file, runs them, and drops,
   levels, ignores and baselines their findings by rule ID; nothing else is needed for a rule to run. The test of
   `rule.rs` checks that the IDs are in the registry.
3. Use the shared support of `jactionlint_rules::support` (see [The families of rules](#the-families-of-rules)) and
   port the support files the family owns next to its rules (`rules/<family>/` or one module per Go file). Port
   what the rule needs which is not ported yet into the crate below it that owns it (a table into
   `jactionlint-data`), and the linter parts which v2 keeps in linter.go for the family (`checkSourceRules` for
   `invisible-characters`, `finishRequiredChecksRun` for `unreachable-required-check`, the shared findings of
   reusable workflows): the `TODO(step 8)` comments in `crates/jactionlint/src/linter` mark them.
4. Port the unit tests of `rule_<name>_test.go` that test the rule alone into a `#[cfg(test)] mod tests` of the
   module.
5. Run `UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint`. The kind of the rule is now compared in every golden file
   of testdata/examples, testdata/err, testdata/projects and testdata/format, so its findings must match v2's
   exactly. Fix the port until no fixture is added to a gaps list; commit the gaps lists, which shrink when the
   last rule a fixture needed is ported.
6. Compare whole runs with v2 on the repositories of testdata (see "Comparing with v2" below), with `--select` of
   the ported IDs.

## Comparing with v2

Build v2 with `go build -o <scratch>/jal-go ./cmd/jactionlint` and the port with `cargo build`, and run both in
the same directory with the same arguments, comparing stdout, stderr and the exit status. Run them with
`XDG_CONFIG_HOME` pointing at an empty directory and without `JACTIONLINT_ONLINE`, restrict the rules to the ported
ones with `--select` (the IDs of `jactionlint::ported_rule_ids()`), and mask the version in the SARIF and the facts.
The directories of `testdata/projects` become repositories with their `workflows` moved to `.github/workflows`, their
config file to `.github/` and a `.git` directory.

At the end of step 7, 888 of 896 runs were identical: the 40 projects of testdata/projects in 5 formats, with
`--baseline-write`, `--baseline`, `--baseline-check`, a single file and `--export-facts`; every file of testdata/examples,
testdata/err and testdata/format; a repository of all of them with ignore comments, config ignores and a baseline
(the formats, `--no-ignores`, `--ignore`, `--min-severity`, `--profile`, `--finding-context`, writing, applying and
checking the baseline, `--migrate-ignores`, `--init-config`, `--migrate-config`, stdin); and 90 command lines of
options and their errors. The 8 others: 3 runs without `--select` (findings of rules which are not ported), 4
about templates (decision 2: a Go template, and the wording of an invalid format) and 1 run with two unreadable files
(see above).
