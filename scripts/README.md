# Scripts and generated files

The tools in this directory and in [crates/xtask](../crates/xtask) generate files of the repository and check that those files are current. Find your tool in the table, or look up the change you made to see what to run.

Run every command from the root of the repository. `mise install` installs the tools that the commands need, and Rust comes from rustup. `cargo xtask help` lists the tools of `crates/xtask`, an unpublished crate that `cargo xtask` builds and runs (the alias is in `.cargo/config.toml`). v2 had these tools in Go, in the directories of this one; each directory keeps the README, the inputs and the test data of its tool.

## The tools

Each tool has its own directory and README, which has the flags, the prerequisites and the details. The last column says who runs the tool besides you.

| Tool | Writes or checks | Command | Run by |
| --- | --- | --- | --- |
| [check-checks](./check-checks/README.md) | The `Output:` blocks and the playground links of the examples in `docs/checks.md`, and that they are current | `cargo xtask check-checks -fix ./docs/checks.md` writes. `cargo xtask check-checks -quiet ./docs/checks.md` checks. | hk step `checks_doc`, and `checks_page_is_current` of `cargo test -p xtask` |
| [generate-availability](./generate-availability/README.md) | `crates/jactionlint-data/src/availability_data.rs`: the contexts and special functions that each workflow key can use. It fetches the contexts reference of github/docs. | `cargo xtask availability`, or `cargo xtask generate availability` | `mise run generate` |
| [generate-config-schema](./generate-config-schema/README.md) | `schema/jactionlint-config.json` (the config file, with the rule IDs and options of the registry), `schema/jactionlint-output.json` (`--format json` and `jsonl`) and `schema/jactionlint-facts.json` (`--export-facts`) | `mise run schema` (`cargo xtask schema`) writes. `mise run schema:check` (`cargo xtask schema --check`) checks. | hk step `config_schema`, and the tests of `crates/xtask` and `jactionlint-config` |
| [generate-event-payloads](./generate-event-payloads/README.md) | `crates/jactionlint-expr/src/payload_data.rs`: the properties of `github.event` of each webhook event. It fetches the payload schemas of octokit/webhooks and the OpenAPI description of the GitHub REST API. | `cargo xtask event-payloads`, or `cargo xtask generate event-payloads` | `mise run generate` |
| [generate-jactionlint-matcher](./generate-jactionlint-matcher/README.md) | `.github/jactionlint-matcher.json`, the problem matcher for the text output, and the test data of its generator | `mise run matcher` writes the matcher. `mise run matcher:fixtures` updates the test data. `node ./scripts/generate-jactionlint-matcher/test.mjs` runs the test. | `matcher.yaml` |
| [generate-popular-actions](./generate-popular-actions/README.md) | `crates/jactionlint-data/src/popular_actions_data.rs`: the inputs, outputs and runtimes of popular actions, from `scripts/generate-popular-actions/popular_actions.json` and GitHub. With the detection flags it finds new major releases and registers them in the JSON file. | `cargo xtask generate popular-actions` generates. `cargo xtask popular-actions -d -w -r scripts/generate-popular-actions/popular_actions.json` detects. | `mise run generate` |
| [generate-rules-doc](./generate-rules-doc/README.md) | `docs/rules.md`, from the rule registry. The prose of the page is in the generator. | `mise run rules-doc` (`cargo xtask rules-doc`) writes. `mise run rules-doc:check` (`cargo xtask rules-doc --check`) checks. | hk step `rules_doc`, and `rules_doc_is_up_to_date` of `cargo test -p xtask` |
| [generate-webhook-events](./generate-webhook-events/README.md) | `crates/jactionlint-data/src/webhooks_data.rs`: the webhook events and their activity types. It fetches the page about the events that trigger workflows on docs.github.com. | `cargo xtask webhook-events`, or `cargo xtask generate webhook-events` | `mise run generate` |
| [upstream](./upstream) | The pinned sparse references of actionlint, zizmor, ShellCheck and Pyflakes, and the review of their changes against the Rust sources | `mise run upstream:check`, `upstream:update`, `upstream:setup`, `upstream:test` | CI runs `upstream:check` and `upstream:test` |

`cargo xtask generate` runs the four generators of the data tables (`popular-actions`, `event-payloads`, `webhook-events` and `availability`, in this order) and fetches their data from GitHub, so it needs the network. `mise run generate` runs it and then `cargo xtask rules-doc`. It does not run `mise run schema`. The workflow [generate.yaml](../.github/workflows/generate.yaml) runs it every Saturday, after the detection of new releases of popular actions, and opens a pull request with the changes; run it by hand when you need newer data sooner, and commit the result.

These tables are not generated, and are edited by hand: `crates/jactionlint-data/src/runner_labels_data.rs` (the runner labels, their providers and their retirements) and `crates/jactionlint-data/src/timezones_data.rs` (the time zones that v2 embedded from Go's `time/tzdata`). `crates/jactionlint-data/src/facts_schema.json` is the source of `schema/jactionlint-facts.json`.

### Not ported from v2

These tools of v2 were Go programs that nothing ran automatically. They went with the Go code and are not ported to Rust yet:

| Tool | What it did | What to do instead |
| --- | --- | --- |
| [zizmor-diff](./zizmor-diff/README.md) | Compared the findings of jactionlint and zizmor over the repositories of `corpus.txt` | Run both tools on the same checkouts and compare by hand. `mapping.json`, `corpus.txt` and `pedantic.yaml` stay: the upstream manager and [jactionlint and zizmor](../docs/zizmor-parity.md) read the mapping, and a port will read all three. |
| [fix-corpus](./fix-corpus/README.md) | Applied `--fix` to copies of real repositories and checked validity, idempotence and the finding counts | Copy the checkouts and run `jactionlint --fix` twice on each, then compare the findings before and after. |
| `fuzz/` and the native Go fuzz tests | Fuzzed the parsers, scanners and fixers | Not replaced yet: fuzzing with cargo-fuzz is planned. |
| `mise run cov`, `mise run bench`, the scaling test | Coverage, benchmarks and the linear-time budget of the linter | `cargo llvm-cov` gives coverage. The benchmarks and the scaling test are to be ported. |

### Who else runs the tools

- **hk.** `hk check --all` (`mise run lint`) runs the steps `checks_doc`, `config_schema` and `rules_doc` among others, and the CI job `Lint` runs it. `hk fix --all` (`mise run lint-fix`) rewrites the files that these steps find outdated. [Lint](../CONTRIBUTING.md#lint) lists every step and the git hooks.
- **`cargo test`.** `cargo test --workspace`, which CI runs, includes the tests of `crates/xtask`: the generators against their test data in `scripts/generate-*/testdata`, and the tests that fail on an outdated `docs/rules.md`, `schema/*.json` or `docs/checks.md`.

## What to run after a change

Find the row of your change, run its commands and commit the files that they rewrite. [Open a pull request](../CONTRIBUTING.md#open-a-pull-request) has the steps of a whole pull request.

| You changed | Run | It rewrites or checks |
| --- | --- | --- |
| Any Rust code | `mise run test`, then `hk fix --all` and `hk check --all` | The tests that CI runs, formatting, clippy, the workflows of this repository, and the generated files of the next rows |
| A rule: its ID, summary, group, level, profile or options (`crates/jactionlint-config/src/rule_table.rs`) | `hk fix --all`, or `mise run rules-doc` and `mise run schema` | `docs/rules.md` and `schema/*.json` |
| The group, level or profile of a rule | `mise run profiles` | `testdata/profiles.txt` |
| A new rule | `mise run rule-ids NAME`, and the other steps of [Add a rule](../CONTRIBUTING.md#add-a-rule) | `testdata/rule_ids.d/NAME.txt` |
| A section or an example of `docs/checks.md` | `cargo xtask check-checks -fix ./docs/checks.md`, copy the page to `crates/jactionlint/src/checks.md`, then `mise run docs:test` | The `Output:` blocks and the playground links, the copy that `--explain` embeds, then the playground tests that read them |
| The prose of `docs/rules.md` | Edit `crates/xtask/src/rules_doc.rs`, then `mise run rules-doc` | `docs/rules.md`. Edits made to the page itself are lost. |
| Another page of `docs/` | `mise run docs:build` | The build of the site. It fails on a dead link, a lost anchor and a dead `#fragment`. |
| A key of the config file, a rule option or a field of the JSON output | `mise run schema`, then `cargo test -p jactionlint-config schema` | `schema/*.json`, and the check that the example of `docs/config.md` validates |
| A field of the facts document (`crates/jactionlint-data/src/facts.rs`, the option `--export-facts`) | Edit `crates/jactionlint-data/src/facts_schema.json`, run `mise run schema`, then `cargo test -p jactionlint-data facts` | `schema/jactionlint-facts.json`, and the tests that the schema names every field of the types |
| An option of the command line (`CLI_OPTIONS` in `crates/jactionlint/src/cli/options.rs`) | Edit `docs/cli.md` and `man/jactionlint.1.ronn`, then `cargo test -p jactionlint --test repo_guards cli_options_are_documented` | Nothing is generated: both files are written by hand and the test checks that they name the option |
| The text output format | `mise run matcher:fixtures`, then `mise run matcher` | The test data of the generator and `.github/jactionlint-matcher.json` |
| An action of `popular_actions.json` | Edit `scripts/generate-popular-actions/popular_actions.json`, then `cargo xtask generate popular-actions` | `popular_actions_data.rs` |
| A webhook event, a context or the shape of `github.event` | `mise run generate` | `webhooks_data.rs`, `availability_data.rs` and `payload_data.rs`, from the current GitHub documents |
| A runner label, its provider or its retirement | Edit `crates/jactionlint-data/src/runner_labels_data.rs`, then `cargo test -p jactionlint-data` | Nothing is generated |
| Check or refresh the upstream runner schemas | `mise run schema-pin [COMMIT]` followed by `cargo test -p jactionlint --test schema_conformance` | `testdata/schema/runner/`. Dispatch `schema-pin.yaml` manually if you want it to open a pull request. |
| `man/jactionlint.1.ronn` | `mise run man` | `man/jactionlint.1`, which git ignores: see [Build the manual](../CONTRIBUTING.md#build-the-manual) |
| The Rust code of the playground (`crates/jactionlint-wasm`) | `mise run docs:wasm` and `mise run docs:test` | `docs/public/playground-rust/`, which git ignores, and the playground tests |
| `scripts/download-jactionlint.bash` | `./scripts/test-download-jactionlint.bash` | Nothing: the test downloads real releases. The workflow `download.yaml` runs it on three operating systems. |
| A workflow or `.github/dependabot.yml` of this repository | `hk check --all -S jactionlint` | The check that the files pass the default profile |

## Scripts without a README

These files have no README of their own.

| Script | What it does |
| --- | --- |
| `action.bash` | The step of the action `jdx/jactionlint` (`action.yml`) that builds the command line from the `JACTIONLINT_*` environment variables and runs jactionlint. The workflow `action.yaml` tests it. |
| `binary-to-wheel.py` | Puts a release binary into a Python wheel for PyPI, in the layout of the wheels of v2. The `wheels` job of `release-v3.yaml` runs it: see [Wheels and PyPI](../CONTRIBUTING.md#wheels-and-pypi). |
| `build-man.bash` | Builds `man/jactionlint.1` from `man/jactionlint.1.ronn`: `mise run man`. [Build the manual](../CONTRIBUTING.md#build-the-manual) has the details, including why it stops in a git worktree. |
| `build-wasm-rust.bash` | Builds the playground from `crates/jactionlint-wasm` for `wasm32-unknown-unknown` and writes the module and its wasm-bindgen glue into `docs/public/playground-rust/`. `mise run docs:wasm` runs it, and the tasks `docs:dev`, `docs:build` and `docs:test` depend on it. |
| `download-jactionlint.bash` | The download script for users: `bash scripts/download-jactionlint.bash [[VERSION] DIR]` puts the `jactionlint` executable of a release into `DIR` (default: the current directory). The environment variables `JACTIONLINT_REPO` and `JACTIONLINT_NAME` choose another repository and executable name. `JACTIONLINT_TOKEN` sets a GitHub token for the download request. The release updates its default version after each release and runs it as a check. |
| `homebrew-cask.bash` | Writes the Homebrew cask `Casks/jactionlint.rb` of a release from its checksums file: `bash scripts/homebrew-cask.bash VERSION TAG_PREFIX CHECKSUMS`. The release runs it. |
| `test-download-jactionlint.bash` | The test of the download script, which downloads real releases. The workflow `download.yaml` runs it. |
| `touch.ps1` | A PowerShell version of `touch`. Nothing in the repository calls it. |
| `update-schema-pin.bash` | Pins the workflow schemas of actions/runner that `tests/schema_conformance.rs` compares the parser with: `mise run schema-pin [COMMIT]`. It needs `gh` and `jq`. The workflow `schema-pin.yaml` runs it only when dispatched manually. |
| `yaml-to-playground-url.js` | Reads a workflow from stdin and prints its playground link, without the comment lines: `node ./scripts/yaml-to-playground-url.js < workflow.yaml`. |

## Next steps

- [CONTRIBUTING.md](../CONTRIBUTING.md): the whole pull request, from the setup to the release.
- [The README of check-checks](./check-checks/README.md): the format of a section of the checks page.
- [The Rust port](../docs/rust-port.md): how v3 was ported from v2, and the generated data.
