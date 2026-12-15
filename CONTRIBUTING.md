# Contributing to jactionlint

This guide shows how to report a bug, propose a check and send a pull request to jactionlint. It also holds the procedures of the maintainers: adding a rule, writing the checks page, editing the site, releasing and refreshing generated files.

To change something, start with [Set up](#set-up) and [Find the command for your change](#find-the-command-for-your-change). To propose a new check, read the [policy](#policy-for-jactionlints-features) first.

**Contents**

- [Report a bug or propose a check](#report-a-bug-or-propose-a-check)
- [Set up](#set-up)
- [Find the command for your change](#find-the-command-for-your-change)
- [Build, test and lint](#build-test-and-lint)
- [Open a pull request](#open-a-pull-request)
- [Policy for jactionlint's features](#policy-for-jactionlints-features)
- [Add a rule](#add-a-rule)
- [Write the checks page](#write-the-checks-page)
- [Edit the site and the playground](#edit-the-site-and-the-playground)
- [Cut a release](#cut-a-release)
- [Generated files](#generated-files)

<a id="reporting-an-issue"></a>
## Report a bug or propose a check

Open an [issue](https://github.com/jdx/jactionlint/issues/new) for a bug, a false positive or an idea for a check. Search the existing issues first, closed ones included.

Bug reports, in Issues or Discussions, are only for problems you ran into while using jactionlint. Say what you were trying to do, what you ran, the relevant workflow and config, and what happened. Reports found by reading the source or by having an agent search the code will be closed.

A report that can be acted on holds:

- the smallest workflow file (or `dependabot.yml` or `action.yml`) that shows the problem, pasted as text
- the command line you ran, the config file if one applies, and the profile
- the output you got and the output you expected
- the output of `jactionlint --version`
- for an online rule, the mode of `--online` that you used (never paste a token)

A report without input that reproduces the problem gets a lower priority, because it takes time to investigate.

To propose a check, describe the construct, show a workflow that the check reports and one that it leaves alone, and name the group and the profile you expect. The [policy](#policy-for-jactionlints-features) decides whether a check is accepted.

<a id="development"></a>
## Set up

You need git and [mise](https://mise.jdx.dev/). mise installs the tools pinned in `mise.toml` and runs the repository's tasks.

```sh
git clone https://github.com/jdx/jactionlint.git
cd jactionlint
mise install
mise run build
./target/release/jactionlint --version
```

jactionlint is written in Rust (v2 was written in Go: see [The Rust port](docs/rust-port.md)). Install Rust with [rustup](https://rustup.rs): the toolchain comes from rustup, and `rust-version` in `Cargo.toml` is the minimum. `mise install` provides hk, pkl, ShellCheck, Zizmor, uv, Pyflakes and [mbx](https://github.com/jdx/mr-boxington), the `cargo` wrapper that `mise.toml` configures, which caches build outputs. The `man` task installs Ruby when needed. Node-backed tasks use Node.js 22.12 or later from `PATH`, or a task-scoped LTS version from mise.

The updater tracks sparse, pinned source references for Actionlint, Zizmor, ShellCheck and Pyflakes. Their detection patterns,
scans and tests help identify behavior jactionlint should cover; the pins do not promise API compatibility or runtime
interoperability.

Check accepted pins and review available releases without materializing upstream checkouts:

```sh
mise run upstream:check
mise run upstream:update
```

When you need to inspect a source tree, materialize only that reference:

```sh
mise exec node@lts -- node ./scripts/upstream/main.mjs <source> setup
```

`mise run upstream:setup` explicitly materializes all four sparse references.

`upstream:update` checks every source in the manifest. It applies candidates that pass checks and need no source review; it reports the others with their tag and SHA. Adding a source does not require another task.

After reviewing a candidate, apply its reported tag and SHA:

```sh
mise exec node@lts -- node ./scripts/upstream/main.mjs <source> update --apply <tag> <sha> --accept-reviewed
```

Applying a pin materializes that source's sparse checkout if needed. Pin checks and ordinary test runs leave missing
upstream checkouts untouched.

Use the [upstream feature review guide](docs/upstream-feature-review.md) to review and port relevant behavior. Updating a pin alone does not implement it.

- **Rust.** The workspace is the root `Cargo.toml` with one crate per part in `crates/` (the "Crates" section of [docs/rust-port.md](docs/rust-port.md) lists them). `cargo` runs through mbx when mise is active; plain `cargo` from rustup works too.
- **Missing tools.** Tests skip ShellCheck and Pyflakes checks when those tools are missing. The `github-script` test also skips without Node.js on `PATH`. `mise install` provides ShellCheck and Pyflakes.
- **Windows.** CI runs the tests of the action and of the download script on Windows. The tool that maintains `docs/checks.md` runs on Linux and macOS only.

`mise tasks` lists every task. These are the ones you use while you develop:

| Task | What it does |
| --- | --- |
| `mise run build` | Builds `target/release/jactionlint` (`cargo build --release -p jactionlint`). |
| `mise run test` | Runs `cargo test --workspace`. |
| `mise run lint` | Runs `hk check --all`: the checks that CI runs. |
| `mise run lint-fix` | Runs `hk fix --all`: the same checks, fixing what can be fixed. |
| `mise run docs:wasm`, `docs:dev`, `docs:build`, `docs:preview`, `docs:test` | Build the playground and run, build, preview and test the site. |
| `mise run clean` | Removes build outputs. |

`cargo xtask help` lists the tools of the repository (`crates/xtask`), which write and check the generated files. The tasks that run them or write snapshots (`generate`, `rules-doc`, `schema`, `rule-ids`, `profiles`, `schema-pin`, `matcher`, `man`) are in [the tool index](scripts/README.md#the-tools) and in [what to run after a change](scripts/README.md#what-to-run-after-a-change).

## Find the command for your change

[What to run after a change](scripts/README.md#what-to-run-after-a-change) lists the commands for each kind of change, from a Rust file to the man page. Find the row of your change, run its commands and commit the files that they rewrite.

Whatever you change, run `mise run test` and `mise run lint` before you open a pull request, because CI runs both. `hk fix --all` rewrites `docs/rules.md`, the JSON Schemas and the outputs of `docs/checks.md` in one command. It leaves the changes unstaged unless you add `--stage`.

## Build, test and lint

These three steps are the development loop: build the binary, run the tests and lint the repository.

<a id="building"></a>
### Build

```sh
mise run build              # target/release/jactionlint
cargo build -p jactionlint  # target/debug/jactionlint
cargo run -q -p jactionlint -- --version
```

The binary needs the default features of the `jactionlint` crate, `run` (`jactionlint run`) and `http` (the online checks). The build does not regenerate the data tables: see [Generated files](#generated-files).

<a id="testing"></a>
### Test

```sh
mise run test   # cargo test --workspace
```

Run the tests of one crate with `cargo test -p jactionlint-rules`, one test binary with `cargo test -p jactionlint --test golden`, and one test by name with `cargo test -p jactionlint-rules duplicate_triggers`. CI runs `cargo test --workspace`, `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings`.

| Where | What it tests |
| --- | --- |
| `#[cfg(test)]` modules next to the code | The unit tests of each crate. The tests of a rule are in its module in `crates/jactionlint-rules/src/rules/`. |
| `crates/jactionlint/tests/golden.rs` | The fixtures of `testdata/err/` and `testdata/examples/`: it lints each workflow and compares the findings with the `.out` file. |
| `crates/jactionlint/tests/projects.rs` | `testdata/projects/`, one directory per repository, for cases where several files relate: reusable workflows, local actions, config files. An empty `.out` file means no finding. |
| `crates/jactionlint/tests/format_golden.rs` | The output formats on `testdata/format/`. |
| `fix_rules.rs`, `no_fix.rs`, `online*.rs`, `actions_lock.rs`, `dependabot.rs`, `update.rs`, `run_*.rs` | The goldens of one area each: `testdata/fix/`, `nofix/`, `online/`, `actions_lock/`, the Dependabot fixtures, `jactionlint update` and `jactionlint run`. |
| `repo_guards.rs` | The invariants of the repository: the rule registry, `testdata/rule_ids.d/`, `testdata/profiles.txt`, the anchors and the index of `docs/checks.md`, the options in `docs/cli.md` and the man page, the demo of `README.md` and `docs/index.md`. |
| `schema_conformance.rs` | The tables of the parser and the rules against `workflow-v1.0.json` and `action_yaml.json` of actions/runner. |
| `crates/xtask` | The generators and their testdata in `scripts/generate-*/testdata`, and that `docs/rules.md`, `schema/*.json` and `docs/checks.md` are current. |

`crates/jactionlint/tests/golden_gaps.txt`, `projects_gaps.txt` and `format_golden_gaps.txt` list the fixtures whose findings may differ from their golden file. They are empty, and must stay empty: a new rule matches its goldens. `UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint` rewrites them, and `JACTIONLINT_UPDATE_GOLDEN=1` rewrites the transcripts of `run_golden.rs` and the runscript goldens.

The conformance test runs offline: the schemas are vendored in `testdata/schema/runner` at the commit that `COMMIT` names. A difference fails the test unless its allow list names it with a reason, and an entry that is no longer needed fails the test too. The `schema-pin.yaml` workflow runs only on demand and opens a pull request when the pin or schemas change. To refresh the fixtures locally instead, install and authenticate `gh` (`gh auth login`) and install `jq`, because the script calls both, then run `mise run schema-pin [COMMIT]` and `cargo test -p jactionlint --test schema_conformance`. Follow the new syntax in the parser, or add the entry with the reason.

<a id="linting"></a>
### Lint

```sh
mise run lint       # hk check --all
mise run lint-fix   # hk fix --all
```

`hk check --all` runs these steps, which are defined in `hk.pkl`:

| Step | What it checks |
| --- | --- |
| `cargo_fmt`, `cargo_clippy` | Formatting and clippy. |
| `shellcheck` | The scripts `scripts/*.bash`. |
| `jactionlint` | The workflows and `dependabot.yml` of this repository, with the default profile and the binary of this tree. |
| `rules_doc`, `config_schema`, `checks_doc` | That `docs/rules.md`, the JSON Schemas and the outputs of `docs/checks.md` are up to date (`cargo xtask rules-doc --check`, `cargo xtask schema --check` and `cargo xtask check-checks -quiet ./docs/checks.md`). |

`hk fix --all` fixes what can be fixed: formatting, the fixable findings of the workflows, and the generated files of the last row. Run one step with `hk check --all -S rules_doc`.

To run the fast steps before every commit, and every step plus the tests before every push, install the git hooks once:

```sh
hk install
```

The pre-commit hook stashes your unstaged changes and runs the fast steps (formatting, `shellcheck` and `jactionlint`) with fixes on, so it can rewrite files. The pre-push hook runs every step and the tests.

<a id="fuzzing"></a>
### Fuzz

v2 had Go fuzz tests (the `Fuzz...` functions and the go-fuzz targets of `fuzz/`). They went with the Go code and are not ported yet: fuzzing the parsers again with [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) is planned. Until then, `crates/jactionlint/tests` and the crates of the parsers test pathological inputs (deep nesting, aliases that expand, odd encodings), and the YAML, shell and expression parsers were compared with v2 on large generated corpora ([The Rust port](docs/rust-port.md)).

<a id="sending-a-patch"></a>
## Open a pull request

Open a [pull request](https://github.com/jdx/jactionlint/pulls) against `main`. The title follows [Conventional Commits](https://www.conventionalcommits.org/), because squash-merged titles become the release notes:

```text
<type>[(scope)][!]: <description>
```

- The types are `chore`, `ci`, `docs`, `feat`, `fix`, `perf`, `refactor`, `revert`, `security`, `style` and `test`.
- The scope is optional and holds letters, digits, `.`, `/`, `_` and `-`. A `!` marks a breaking change.
- The description starts with a lowercase letter or with an acronym of two or more capitals, such as `CLI`. A title such as `feat: Add a check` is rejected.
- `feat`, `fix`, `perf`, `security` and `revert` get a section in `CHANGELOG.md`. The other types stay out of it.

An example of a title: `feat(actions-lock): lint GitHub's Actions lock file against the workflows`. The `conventional-commits` check runs again when you edit the title.

Before you open the pull request:

1. Run `mise run test` and `mise run lint`. They pass on your branch.
2. Add tests for new behavior: a fixture under `testdata/` for a rule or an output, a unit test next to the code.
3. Describe a user-visible change on the page of `docs/` that owns the behavior. [`docs/README.md`](docs/README.md) lists the pages.
4. For a new or changed rule, put the table of the changes of `testdata/profiles.txt` in the description: the rule, its group, its profile and its level before and after. Reviewers check the profile and the level there.
5. If a new rule is on in the example configuration of the checks page, it can change the outputs of other examples. `mise run lint` then fails with the diff: see [Write the checks page](#write-the-checks-page).

CI runs these workflows on a pull request:

| Workflow | Runs for | What it checks |
| --- | --- | --- |
| `ci.yaml` | Every pull request | Formatting, clippy and the tests of the Rust workspace, and a lint of this repository with the built binary and the problem matcher. The jobs are listed after the table. |
| `docs-build.yaml` | Changes under `docs/**`, `crates/**`, `man/**`, `scripts/**/README.md`, `README.md`, `CONTRIBUTING.md`, `NOTICE.md`, `Cargo.toml`, `Cargo.lock`, `mise.toml`, `scripts/build-wasm.bash` and the workflow itself | `mise run docs:build` and `mise run docs:test`. |
| `action.yaml` | Changes to `action.yml` and `scripts/action.bash` | The action on three operating systems, with a build of the commit. |
| `download.yaml` | Changes to the download scripts | `scripts/test-download-jactionlint.bash` on three operating systems. |
| `matcher.yaml` | Changes to the problem matcher generator and to `testdata/err/*.out` and `testdata/examples/*.out` | The matcher test, and that `.github/jactionlint-matcher.json` is up to date. |
| `conventional-commits.yaml` | Every pull request | The format of the title. |
| `codeql.yaml` | Pull requests to `main` | The CodeQL analysis of the Rust code and of the TypeScript of the site. |

The jobs of `ci.yaml`:

- `Unit tests` runs `cargo test --workspace` on Linux, macOS and Windows, the tests of the upstream manager, and lints this repository with the built binary and the problem matcher.
- `Rust` runs `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- `Wasm` builds the playground from `crates/jactionlint-wasm` and runs `mise run docs:test`.
- `Lint` runs `hk check --all`, which also checks that `docs/rules.md`, `schema/*.json` and the examples of `docs/checks.md` are current.
- `Dockerfile` builds the image, runs it on the repository and lints the Dockerfile with hadolint.
- `final` gathers the results of the other jobs for the branch protection.

<a id="policy-for-jactionlints-features"></a>
## Policy for jactionlint's features

Every rule belongs to one group, and its profile decides whether it runs for someone who configured nothing. The two are separate decisions. The group says what the rule is about. [Profiles](docs/config.md#profiles) defines the profiles, and this section says where a new check goes and when it is accepted.

| Group | What its rules find |
| --- | --- |
| `correctness` | Workflows that are broken or do not do what they say: syntax, types, bad inputs. |
| `security` | Workflows that are exploitable or weaken the supply chain: injection, unsafe triggers, unverified downloads. |
| `policy` | Practices that are not mistakes by themselves: explicit `permissions:`, timeouts, pinned actions. |
| `style` | Code style only. |

The group follows what the check detects, not how noisy it is. A noisy security check is still a security rule: it lives in the `pedantic` profile.

### Profiles: what runs without configuration

A repository that configures nothing gets the `default` profile. Each profile includes the one before it: `correctness`, `default`, `pedantic`. Put a check where it belongs:

| It goes in | When the check |
| --- | --- |
| `correctness` | Finds something that is wrong whatever the taste of the project: the workflow fails or misbehaves, or actionlint reports it. It has essentially no false positives. |
| `default` | Finds an exploitable or weakening construct, or breaks a convention that is worth failing a build on, and the [review of false positives](#accepting-a-new-check) shows none. Everything that the regular persona of zizmor reports belongs here unless the review says otherwise. |
| `pedantic` | Is noisy, opinionated or informational: it has a real false-positive rate, reports what many projects do on purpose, or matters only to a security review. The pedantic and auditor personas of zizmor go here. |
| No profile | Needs configuration to mean anything (`forbidden-uses`, `required-actions`, `timeout-too-long`). It runs only when the configuration enables it. |
| No profile, online | Needs the network. It runs only when the online checks are on (`--online` or `online: true` in the config file), whatever the profile. |

The `correctness` profile holds only rules of the `correctness` group, except `template-injection` and `hardcoded-container-credentials`, which actionlint reports too, and `expired-ignore` and `unused-baseline-entry`, which act only on the ignores and the baseline that the user wrote. `testdata/profiles.txt` records the profile and the level of every rule, one line per rule: the ID, the profile (`online` or `configured` for a rule without profile), the group and the level.

These invariants keep the profiles simple:

- **One ID per check.** The noisier findings of a check are the same rule ID with the option `pedantic`, which is true under the `pedantic` profile and false otherwise. Do not add an ID with a suffix such as `-expansion` or `-trusted`.
- **Level `error` only.** Every rule of `correctness` and `default` reports at level `error`, except `unused-baseline-entry`, which is `info` and which only `--baseline-check` produces. A rule that should not fail a build belongs to `pedantic` with its own level. `rule_profiles_invariants` enforces this and the content of `correctness`.
- **A fix never invents a value.** A fixer that needs a number of minutes or days offers the fix only when a rule option supplies the value.

### Accepting a new check

A pull request that adds a check, or a request for one, is accepted when all of the following hold:

- **Stable ID.** The check has a stable, documented rule ID that is never renamed. For a security check, reuse the name of the equivalent [zizmor audit](docs/zizmor-parity.md) when there is one, so users can map the two.
- **Group and profile.** The check states its group and why, and the profile that enables it. `testdata/profiles.txt` records the profile and the level, so a new rule or a changed profile shows in the diff of the pull request and gets reviewed.
- **Docs section.** The [checks page](docs/checks.md) has a section for it with an example, the output and a playground link: see [Write the checks page](#write-the-checks-page). The rule appears in the generated [rules reference](docs/rules.md) through its `RuleInfo`.
- **Golden tests.** Tests under `testdata/` show what the check reports and what it intentionally leaves alone.
- **False-positive review.** The check ran on a corpus of real repositories, a set of well-known open source projects and not only your own, and every finding was reviewed. Put the corpus, the numbers and what you did not measure in the description of the pull request. When a zizmor audit matches, run both tools on the corpus and compare their findings by hand: the comparison program of v2, [`scripts/zizmor-diff`](scripts/zizmor-diff/README.md), is not ported to Rust yet, and its corpus file lists checkouts on the machine of the maintainer. `testdata/realworld/dataset.zip` is a public set of workflow files.
- **Default only with essentially no false positives.** A check is in the `default` profile only when the review shows essentially none. Anything noisier goes to `pedantic`, whatever its group. A rule with no finding on the corpus has no measured false-positive rate, which is not the same as zero: say so, and prefer `pedantic` until a real case exists.
- **Configuration only when it is the point.** A policy check may need options, such as an allow list of actions. A correctness check does not need configuration to be useful.

A check that cannot meet these points, such as a personal style preference with no way to turn it off, is generally not accepted.

### Rules and rule IDs

Every finding has a stable rule ID in kebab-case, such as `unpinned-uses`, which the rule reports with `report_id`. Configuration files, ignore comments and CI annotations name these IDs, so a released ID is never renamed or removed. `rule_ids_are_stable` (in `crates/jactionlint/tests/repo_guards.rs`) fails when an ID that was recorded is no longer registered. [`docs/rules.md`](docs/rules.md) lists every rule with its group, level, profile and options.

<a id="adding-a-rule"></a>
## Add a rule

A rule lives in `crates/jactionlint-rules`, and its metadata in the rule registry of `crates/jactionlint-config`. This section is the procedure from the idea to a green pull request, with the tests that fail when you skip a step. Do the steps in order, and skip the sections on fixes and online rules when your rule has neither.

### Decide the group and the profile

Read the [policy](#policy-for-jactionlints-features) and choose the group and the profile. A rule of the `correctness` or `default` profile also runs on the workflows of this repository, which must pass the default profile.

### Write the rule

Put the rule in `crates/jactionlint-rules/src/rules/<name>.rs` (or a directory `rules/<name>/` when it is large) and declare the module in `rules/mod.rs`. A rule is a struct with a `RuleBase`, an `impl Pass` that visits the syntax tree (`visit_workflow_pre`, `visit_job_pre`, `visit_step`, `visit_job_post`, `visit_workflow_post`) and an `impl Rule` that returns the base. Create the base with `RuleBase::new(name, description)` and report with `report_id(id, pos, message)`. `report_range` also tells where the region ends; without it, the linter fills the end with the end of the token that starts at the position. [`duplicate_triggers.rs`](crates/jactionlint-rules/src/rules/duplicate_triggers.rs) is a small example.

The module ends with the factory of the rule, which the linter calls for every file:

```rust
/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    // The kind of the findings, usually the rule ID
    name: "my-rule",
    // Every ID that the rule reports; each one must be in the registry
    ids: &["my-rule"],
    // Whether the rule runs on the action.yml of composite actions
    action: ActionScope::NotApplicable,
    action_except: &[],
    // Return no rule when the file does not need it. The env has the config, the project, the caches and the
    // shellcheck and pyflakes processes
    new: |env| {
        // support::helpers::rule_enabled
        if !rule_enabled(env.config.as_deref(), "my-rule") {
            return vec![];
        }
        vec![Box::new(RuleMyRule::new())]
    },
};
```

Add `&crate::rules::<name>::FACTORY` to `PORTED` in `crates/jactionlint-rules/src/rule.rs`. Keep the gate on the configuration: a factory without it creates the rule for every file, even when the rule is off, and the instance appears in `testdata/format/test.sarif`, which lists the rules that a run creates. The gate also saves the work of a rule that is off.

Rules run in a fixed order (`rule_factory_order` in `crates/jactionlint-config/src/registry.rs`): the rules of `LEGACY_RULE_ORDER` first, then all others sorted by name. The legacy order decides which of two findings at the same position comes first, so it is frozen. Do not add your rule to it.

### Register the rule

Add a `RuleInfo` for every ID of the rule to `RULES` in `crates/jactionlint-config/src/rule_table.rs`, sorted by ID:

| `RuleInfo` field | Meaning |
| --- | --- |
| `id` | The kebab-case rule ID, unique and never renamed. |
| `group` | `RuleGroup::Correctness`, `Security`, `Policy` or `Style`. |
| `summary` | One line that ends with a period. `--list-rules`, `--explain` and `docs/rules.md` print it. |
| `default_level` | The level when the rule is enabled without an explicit one. |
| `profile` | The first profile that enables the rule (`Some(Profile::Default)`). `None` for a rule that runs only when configured, and for an online rule. |
| `online` | `true` for a rule that needs the GitHub API: it runs only with the online checks. `opt_in` marks an online rule that also needs an entry in `rules`. |
| `fixable` | `true` for a rule that attaches a fix (`Error::fix`). `every_rule_which_sets_a_fix_is_marked_fixable` lints the test data and fails when a finding has a fix but its rule is not marked. |
| `docs_anchor` | The anchor of the section in `docs/checks.md`. `--explain` prints that section. |
| `options` | The options of the rule under `rules:`. The config file validation, the JSON Schema and `docs/rules.md` take them from here. |

### Scope the rule to composite actions

Decide whether the rule applies to the `action.yml` files of composite actions, and set `action` in its factory. Name the IDs of the rule in the composite actions section of `docs/checks.md`:

- `ActionScope::Applies` for a rule that checks steps.
- `ActionScope::CallerDependent` when the result depends on the events that trigger the calling workflows.
- `ActionScope::NotApplicable` for a rule about workflow or job settings. Such a rule does not run for actions.

`action_except` names IDs that the rule does not report for actions.

### Rules with a fix

- A rule that fixes a finding sets `fix` on the finding and `fixable: true` in the registry. A fix is a list of byte-range edits with a description, and the edits of one fix must not overlap. An unsafe fix may change the behavior of the workflow: `--fix` applies the safe fixes, and `--fix=unsafe` also applies the others. Unsafe fixes are not in the SARIF output. The fix of a large rule sits in `rules/<name>/fix.rs`.
- When a finding could be fixed but the fix cannot be offered, set `no_fix` with a code. `option-required` names the rule option that supplies the missing value, and `online-required` says the fix needs the online checks. The [policy](#profiles-what-runs-without-configuration) forbids inventing a value.
- A rule with `fixable: true` gives every finding a fix or a no-fix reason, with one exception: a finding that the rule never fixes is advice only and has neither, which is how a consumer tells advice from a fix that is unavailable. `fixable_rules_explain_missing_fix` (`crates/jactionlint/tests/no_fix.rs`) fails for a finding without both unless `advice_only` there accepts it. Add a case there only when the rule never fixes it, with a comment that says why. A no-fix reason never changes what `--fix` does.
- Never build YAML by concatenating strings. `jactionlint_fix::render_yaml_value` renders a whole new value of a mapping entry: plain when that reads back as the same string, else double quoted. `yaml_site_at` and the insertion of a site insert text into a scalar that exists, escaped for plain, flow, single quoted, double quoted and block scalars, or refuse it.
- `--fix` verifies every pass: the result must be valid YAML that differs only where the edits are. A fixer that breaks a file is refused and reported, but write a test that applies the fix and lints again anyway. The verification compares parsed trees, and it takes a node to end where the next node starts. It therefore accepts a difference next to an edit even when another edit caused it, and it cannot tell that an edit put a wrong value in the right key: assert the fixed text in the test. It compares anchors by the aliases that use them, not by name.
- When the edits of your fix can overlap with those of another rule, add the ID to `fix_rank` in `crates/jactionlint-fix/src/engine.rs`. The rule with the lower number claims the text first, and the other fix is retried in the next pass, when its finding is reported again against the new text or is gone. The order: fixes that remove a security problem first, then fixes that change values, then fixes that add metadata, then every rule that is not listed in alphabetical order, and `unused-ignore` last. A safe fix always goes before an unsafe one. [What fixing guarantees](docs/fix.md#what-fixing-guarantees) describes the passes.
- Run the fixes on real repositories: copy a few checkouts, run `jactionlint --fix` in each, and check that the result is valid YAML, that a second run changes nothing and that no rule reports more findings. v2 had a tool for this, [`scripts/fix-corpus`](scripts/fix-corpus/README.md), which is not ported to Rust yet.

### Online rules

An online rule has `online: true` and no `profile`. Its factory takes the online session from `env.online`, which is `None` unless the online checks are on, and returns nothing when it is `None`. It never talks to the network in tests: fixtures named `*_online` run with the answers of `testdata/online/github.json`, served by `FixtureGitHubClient` of `jactionlint-github`, and a lookup that the file does not hold fails the test, except the lookup of a file, which answers "not found". Add the repositories that your rule needs to the file by hand, in the format of the answers of the GitHub API, and trim the tag lists.

An example in the checks page for an online rule starts with the line `# requires --online`, so that `cargo xtask check-checks` uses the same answers.

### Keep the rule fast and robust

A rule must take time linear in the size of the file. Parse once per file and look positions up through an index. Do not parse the whole source, scan it from the start or walk the whole syntax tree once for each finding or step.

- `SourceIndex` (`jactionlint_rules::support::source`) answers lines, byte offsets and `sites()` for the insertion sites of many offsets.
- `EditSet` (`jactionlint_core`) finds conflicts between edits.
- v2 had a scaling test that linted generated workflows of growing size, and benchmarks. Neither is ported yet: time your rule on a large file, such as the files of `testdata/realworld/dataset.zip`, before and after.

### Test the rule

Put the unit tests of the rule in a `#[cfg(test)] mod tests` of its module. Write the fixtures first and try the rule from the command line:

```sh
cargo run -q -p jactionlint -- --select=my-rule test.yaml
cargo run -q -p jactionlint -- --list-rules
cargo run -q -p jactionlint -- --explain my-rule
```

`--select` runs one rule whatever the profile. `--explain` prints the section of `docs/checks.md`, which is embedded in the binary from the copy `crates/jactionlint/src/checks.md`: copy the page there after you edit it, and rebuild (a test fails while the two differ). `node ./scripts/yaml-to-playground-url.js < test.yaml` prints a playground permalink for a file.

The fixtures of `testdata/err/` and `testdata/examples/` follow these conventions:

- `NAME.out` has one finding per line, in the order of the output: `test.yaml:LINE:COLUMN: message [kind]`. The kind is the name of the rule that reports the finding, which is not always its rule ID (`expression` for `template-injection`, `timeout-check` for `missing-timeout`). A line written as `/regexp/` matches by regular expression.
- A file `NAME.config` next to `NAME.yaml` holds the configuration of the fixture.
- A fixture named `RULE_ID` or `RULE_ID_example`, with dashes written as underscores, runs with that rule on. This is how a rule of the `default` or `pedantic` profile runs, because the golden tests lint with the `correctness` profile unless the configuration of the fixture sets `profile:`.
- A name that ends with `_online` runs the online checks with the answers recorded in `testdata/online/github.json` and `GITHUB_REPOSITORY=example/environments`. `_security` turns on `unpinned-uses`, `_require_permissions` turns on `missing-permissions` and `_checkout` turns on `local-action-checkout`. `_asof_YYYY_MM_DD` lints as of that day, for checks that depend on a date.
- A name that contains `shellcheck`, `pyflakes` or `github_script` runs only when that tool exists.

Other areas keep their goldens elsewhere: `testdata/fix/` (`NAME.yaml` and the fixed result `NAME.fixed.yaml`), `testdata/nofix/` (the JSON and SARIF output for a workflow whose findings have no fix), `testdata/actions/` and `testdata/online/`. Write a golden by running the binary on the input and reviewing the output, then run the test that reads it (see the table of [Test](#test)).

A position is a line and a column counted in code points. Give a rule that sets positions of its own a fixture with non-ASCII text.

### Record the snapshots

1. `mise run rule-ids NAME` runs `JACTIONLINT_UPDATE_RULE_IDS=NAME cargo test -p jactionlint --test repo_guards rule_ids_are_stable`, which writes the IDs that no file of `testdata/rule_ids.d/` lists to `testdata/rule_ids.d/NAME.txt`. Give each batch of rules its own name, so parallel work never touches the same file.
2. `mise run profiles` runs `JACTIONLINT_UPDATE_PROFILES=1 cargo test -p jactionlint --test repo_guards rule_profiles_snapshot`, which writes `testdata/profiles.txt`. The rule appears as a line in the diff, which is where reviewers check its profile and level.
3. `mise run schema` (`cargo xtask schema`) regenerates the JSON Schemas, which list the rule ID and its options.
4. `mise run rules-doc` (`cargo xtask rules-doc`) regenerates `docs/rules.md`, sorted by ID.

`hk fix --all` runs steps 3 and 4 and the outputs of the checks page in one go.

### Document the rule

Add a section to [`docs/checks.md`](docs/checks.md) with the anchor of the `docs_anchor`, and follow [Write the checks page](#write-the-checks-page). Name the IDs of the rule in backticks, and add the IDs to the composite actions section, as [Scope the rule to composite actions](#scope-the-rule-to-composite-actions) says. Copy the page to `crates/jactionlint/src/checks.md`.

### What fails when you skip a step

The guards are in `crates/jactionlint/tests/repo_guards.rs` unless the table names another file.

| Test or check | Fails when | Fix |
| --- | --- | --- |
| `rule_registry_is_well_formed` | The ID is not kebab-case or not unique, the group or the profile is invalid, the summary does not end with a period, an online rule has a profile, or the `docs_anchor` is not in `docs/checks.md`. | Correct the `RuleInfo` or add the section. |
| `every_rule_can_be_explained` (`crates/jactionlint/src/cli/explain.rs`) | `--explain` cannot print the section of the `docs_anchor`. | Add the section with the anchor, and copy the page to `crates/jactionlint/src/checks.md`. |
| `factories_are_unique_and_their_ids_are_registered` (`crates/jactionlint-rules/src/rule.rs`) | A factory reports an ID that is not in the registry. | Add the `RuleInfo`. |
| `rule_ids_are_stable` | A registered ID is in no file of `testdata/rule_ids.d/`, or a recorded ID is no longer registered. | `mise run rule-ids NAME`. Never remove an ID. |
| `rule_ids_in_source_match_registry` | A rule reports an ID that is not registered, or a registered ID is never reported. | Register the ID, or report it. |
| `rule_profiles_snapshot` | `testdata/profiles.txt` differs from the registry. | `mise run profiles` |
| `rule_profiles_invariants` | A rule of `correctness` or `default` does not report `error`, or a rule of `correctness` is not of that group, outside the documented exceptions. | Change the level, the profile or the group. |
| `action_scope_is_documented` | The composite actions section of `docs/checks.md` does not name the ID in backticks. | Add the ID to that section. |
| `schemas_are_up_to_date` (`crates/xtask`) and the `config_schema` step of hk | `schema/*.json` differ from the registry. | `mise run schema` |
| `rules_doc_is_up_to_date` (`crates/xtask`) and the `rules_doc` step of hk | `docs/rules.md` differs from the registry. | `mise run rules-doc` |
| `every_rule_which_sets_a_fix_is_marked_fixable` (`tests/rule_fixes.rs`) | A finding has a fix but `fixable` is false. | Set `fixable: true`. |
| `fixable_rules_explain_missing_fix` (`tests/no_fix.rs`) | A finding of a rule with `fixable: true` has neither a fix nor a no-fix reason and is not advice only. | Set the no-fix reason, or accept the finding as advice only. |
| The `jactionlint` step of hk | A new rule of the default profile reports a finding on a workflow of this repository. | Fix the workflow: pin every action to a commit SHA with a version comment, and set `permissions`, `timeout-minutes` and `concurrency`. |
| The `checks_doc` step of hk | An output or a link of `docs/checks.md` is outdated. | `cargo xtask check-checks -fix ./docs/checks.md` |

A complete pull request for a new rule contains the rule module, its tests and fixtures, the `RuleInfo`, the new line of `testdata/profiles.txt`, a file of `testdata/rule_ids.d/`, the regenerated JSON Schemas and `docs/rules.md`, the section of the checks page with its outputs and its copy in the crate, and a description with the profile table.

<a id="how-to-write-checks-document"></a>
<a id="about-checks-doc"></a>
## Write the checks page

[`docs/checks.md`](docs/checks.md) documents every check with examples, the output of jactionlint for each example and a link that opens the example in the playground. A tool writes the outputs and the links, `jactionlint --explain` prints one section of the page from the binary, and several tests read the page, so some rules of layout are contracts. This section holds the policy for examples and the contracts that tests enforce. [The README of check-checks](scripts/check-checks/README.md) owns the exact format of a section, its error messages and how the tool works.

### The layout of a section

A section is an anchor on its own line, a `##` heading, prose and at least one example. An example is the line `Example input:` with a `yaml` fence, the line `Output:` with a fence and a `[Playground](...)` line:

````markdown
<a id="check-my-rule"></a>
## Heading that names the problem

Prose that says what the check reports.

Example input:

```yaml
THE EXAMPLE, WITH AT LEAST ONE FINDING
```

Output:

```
THE TOOL WRITES THIS BLOCK
```

[Playground](THE TOOL WRITES THIS LINK)
````

[The format of a section](scripts/check-checks/README.md#the-format-of-a-section) specifies each part. These points cause most failures:

- **Anchor.** The id is unique and is the `DocsAnchor` of the rule. Several anchor lines in a row may name one section.
- **Heading.** Its text is unique. The start of the text chooses the kind of file of the example (`Dependabot`, `Composite action`, or a workflow for anything else), so renaming such a heading silently changes how its example is linted.
- **Example.** The input is not empty and makes jactionlint report at least one finding. The lines `Example input:` and `Output:`, the fences and the `[Playground](...)` line are exact: tools and tests find them by their text. Keep the blank lines of the layout.
- **Prose.** The rest of the section is free. Name the rule IDs that the section covers in backticks. Use inline links only, never `[text][ref]`, and never write "above" or "below": `--explain` prints one section alone.

### Examples the tool maintains

`cargo xtask check-checks -fix ./docs/checks.md` lints every example input, replaces the `Output:` block with what jactionlint prints and replaces the `[Playground](...)` line with a permalink. Without `-fix` the tool fails with a diff when the page is outdated. What you write depends on the rule that the example shows:

| The rule that the example shows | What you write |
| --- | --- |
| Runs under the example configuration: a rule of `correctness` or `default` that the configuration does not turn off | The example, then the generated output and link. |
| Does not run under it: a rule of `pedantic`, an opt-in rule, a rule that needs configuration | An `Example config:` block with the `rules:` that enable it, a `# select: id[,id]` first line when other rules would add findings, the generated output and `<!-- Skip playground link -->`. |
| Needs several files, or a message names a file of the repository | `Example file: PATH` blocks with the files, `# file: PATH` to name the example (for a workflow other than `test.yaml`), the generated output and `<!-- Skip playground link -->`. |
| Is an online rule | `# requires --online` at the top of the input, the generated output and `<!-- Skip playground link -->`. The tool uses the recorded answers of `testdata/online/github.json`, and the playground has no network. |

The tool lints each example in a temporary repository that has the `Example file:` blocks and nothing else, with the example configuration and the `Example config:` block merged over it. [The README of check-checks](scripts/check-checks/README.md#examples-that-need-another-configuration-rules-or-files) specifies the markers and the blocks. The playground cannot reproduce such an example, so it keeps `<!-- Skip playground link -->`, and `docs/tests/wasm.test.ts` fails when a link does not reproduce its output.

Never write the output of the checks page by hand. A skipped output is checked by nothing and goes stale when a message changes, so `checks_page_skips_no_output` fails on `<!-- Skip update output -->`. When an example needs something that the tool cannot set up, extend the tool and its README. Do not repeat the config in a second block of the prose: the copy is not checked.

Every example is a minimal workflow, linted with the configuration of [`crates/jactionlint-wasm/src/exampleconfig.yaml`](crates/jactionlint-wasm/src/exampleconfig.yaml), which the playground uses too: the `default` profile with the rules turned off that every minimal example breaks. [The example configuration](scripts/check-checks/README.md#the-example-configuration) says what it turns off and what to do when a new rule fires on most examples. The tool lints as of a fixed day, `example_day` in `crates/xtask/src/check_checks.rs`, so an output does not change when a date passes, for example the retirement of a runner label. The playground uses the current day.

A permalink drops the lines whose first non-blank character is `#`, so the playground can report other line numbers than the `Output:` block: [Playground links](scripts/check-checks/README.md#playground-links) has the details.

### Anchors are public

- `--explain` prints `https://jactionlint.jdx.dev/checks#<DocsAnchor>` as `Details`, [`docs/rules.md`](docs/rules.md) links the anchors and released binaries print them. Never remove or rename an anchor. When you rename a section, put the old anchor above the new one on its own line.
- One section may serve several rules: each rule names it in its `DocsAnchor`.
- `--explain` prints the section from its anchor to the next own-line anchor or to the next `##` heading, whichever comes first, and drops comment lines such as `<!-- Skip update output -->`. An own-line anchor inside a section therefore cuts it. A part that prints with its parent keeps an old id inline in its heading line, for example `### Part <a id="old-id"></a>`.
- `docs/checks.md` is embedded in the binary from its copy `crates/jactionlint/src/checks.md`: copy the page there and rebuild to see an edit in `--explain`. `embedded_checks_doc_is_docs_checks_md` fails while the two differ.
- Every `DocsAnchor` must exist. When you change one, run `mise run rules-doc`, because `docs/rules.md` links it.
- The composite actions section (`check-composite-actions`) must name every rule ID in backticks.
- The list of checks at the top of the page links every section. Add your section to it: `checks_index_lists_every_section` fails otherwise.

### Commands and tests

```sh
cargo xtask check-checks ./docs/checks.md        # fails with a diff when the page is outdated
cargo xtask check-checks -fix ./docs/checks.md   # rewrites the outputs and the links
mise run docs:test                               # builds the wasm and tests the permalinks
hk check --all -S checks_doc                     # the check that CI runs
```

The tool needs `shellcheck` and `pyflakes` and runs on Linux and macOS only. CI runs it in the `Lint` job and the wasm test in the `Wasm` job. These tests read the page:

| Reader | What it needs from the page |
| --- | --- |
| `--explain` and its tests | The own-line anchor, and a section that ends before the next heading. |
| `every_rule_can_be_explained`, `rule_registry_is_well_formed` | An anchor for the `docs_anchor` of every rule. |
| `action_scope_is_documented` | Every rule ID in backticks between the anchor `check-composite-actions` and the next anchor. |
| `checks_index_lists_every_section` | A link in the list at the top of the page for every section and every anchored subsection. |
| The docs example tests | Their literal lines, such as `Example input:` followed by a blank line and a `yaml` fence, found between the anchor and the next anchor. |
| `docs/tests/wasm.test.ts` | A blank line and a `[Playground](https://jactionlint.jdx.dev/#...)` link after every generated `Output:` block. It decodes every permalink, lints it with the real wasm build and compares the prefix (`warning: ` or `info: ` for a finding that is not an error), the message and the rule ID with the `Output:` block, and ignores the positions and the findings about files that do not exist. It also pins the first link of the page to a known example, so a change in the order of the sections can fail it. |

## Edit the site and the playground

The documentation site at https://jactionlint.jdx.dev is a [VitePress](https://vitepress.dev/) site in `docs/`. The playground is a page of the site that runs jactionlint compiled to WebAssembly in the browser. The site describes the development version, `main`.

### Edit a page

```sh
mise run docs:dev      # builds the wasm, then serves the site with live reload
mise run docs:build    # builds into docs/.vitepress/dist and verifies it
mise run docs:preview  # serves the built site
mise run docs:test     # the codec, the real wasm against the checks page, and the playground component
```

`mise run docs:build` builds the wasm too. VitePress fails the build on a dead link between pages but does not check `#fragments`, so the task then runs `docs/scripts/verify-docs.mjs` (`npm run verify` in `docs/`). The verifier fails on:

- an old `page#id` that neither exists nor has a redirect,
- a link between pages to a heading that does not exist,
- an entry of the redirect map whose target does not exist,
- a reference of the form `https://jactionlint.jdx.dev/<page>#<id>` or `docs/<page>.md#<id>` to an id that does not exist, in any file of the repository, this file included. Rust sources may use a redirected location, because released binaries print it.

The `docs-build.yaml` workflow runs the build and the tests on every pull request that changes a path of its row in the [table of workflows](#open-a-pull-request): the site, the crates, the manual and the Markdown files `README.md`, `CONTRIBUTING.md`, `NOTICE.md` and `scripts/**/README.md`. Some tests, most of them in `crates/jactionlint/tests/repo_guards.rs`, tie the pages to the code:

- `cli_options_are_documented`: `docs/cli.md` and `man/jactionlint.1.ronn` name every option of the command line table `CLI_OPTIONS` in `crates/jactionlint/src/cli/options.rs`, as whole words. `docs/v2-migration.md` lists every option that replaces an old one as `` `--option` ``.
- `no_stale_v1_options`: the old single-dash spellings of the long options appear in no Markdown page, script, workflow or message, except in `docs/v2-migration.md` between `<!-- legacy-options:start -->` and `<!-- legacy-options:end -->`, and on lines that name `check-checks` together with its own `-fix` option. Write every option of jactionlint with two dashes.
- The tests of the config schema: the first `yaml` block after `## Configuration file` in `docs/config.md` validates against `schema/jactionlint-config.json`.
- `docs_demo_is_current`: `README.md` and `docs/index.md` show the same demo, a workflow, its output without configuration and its fixes. Each block follows a comment line (`<!-- demo:input -->`, `<!-- demo:output -->` and the optional `<!-- demo:output-correctness -->` and `<!-- demo:diff -->`), and the test runs jactionlint on the input and compares. When it fails after a change of a rule, run `jactionlint --no-color --no-hints test.yaml` on the input in an empty Git repository, add `--profile correctness` for the correctness block and `--diff` for the diff block (its standard output only), and paste the output into both files. The home page marks the findings of the output block in the workflow (`docs/.vitepress/home.data.ts` parses them), so keep the default text format there.
- `docs/rules.md` is generated and `docs/checks.md` is machine-maintained: see [Generated files](#generated-files) and [Write the checks page](#write-the-checks-page).

`docs/.vitepress/llms.ts` builds `llms.txt` from the sidebar and takes the first prose paragraph after the heading of a page as its description, so every page opens with one paragraph that says what it covers. Link other pages with a relative `.md` path and an explicit fragment, such as `./config.md#profiles`.

### Add, move or rename a page

1. Add a new page to `docs/.vitepress/sidebar.ts` and to the index [`docs/README.md`](docs/README.md), which links only pages that exist.
2. Keep every URL that works. Released binaries print `https://jactionlint.jdx.dev/rules#<rule-id>` and `/checks#<anchor>` links, and other sites link to the pages. VitePress derives the id of a heading from its text, lowercase with punctuation turned into `-`, so renaming a heading changes its id.
3. Keep the old id. Keep the heading text, or put `<a id="old-id"></a>` on its own line directly above the new heading. When the heading moved to another page, add an entry `"/old-page#old-id": "/new-page#new-id"` to `docs/.vitepress/redirects.ts`. Never remove an entry.
4. Check the result with `mise run docs:build`. The verifier compares the build with `docs/tests/anchors-baseline.json`, the ids of the site before its pages were split, and reports a `LOST ANCHOR`.

The fragment of a URL never reaches the server, so the redirect happens in the browser. A head script in `docs/.vitepress/config.mts` redirects the first load. A router hook in `docs/.vitepress/theme/index.ts` redirects navigation inside the site.

A line that holds the version of the latest release is rewritten by the release: see [Version markers](#version-markers).

<a id="how-to-deploy-the-site-and-the-playground"></a>
### Deploy the site

The `pages.yaml` workflow builds the site with `mise run docs:build` and deploys it to GitHub Pages. It runs for a push to `main` that changes `docs/**`, `crates/**`, `Cargo.toml`, `Cargo.lock`, `mise.toml`, `scripts/build-wasm.bash` or the workflow itself, and by hand with `workflow_dispatch`. The deploy job runs only in the repository of `jdx`. The custom domain is a setting of the repository on GitHub Pages: `docs/public` holds no `CNAME` file.

To build the same site locally, run `mise run docs:build` and `mise run docs:preview`. The build writes `docs/.vitepress/dist`.

<a id="how-to-develop-playground"></a>
### The playground

The playground page is at https://jactionlint.jdx.dev/playground, and [`docs/playground.md`](docs/playground.md) describes how it behaves.

- [`crates/jactionlint-wasm`](crates/jactionlint-wasm) is the wasm module: the linter without the `run` and `http` features, built for `wasm32-unknown-unknown` with the glue of [wasm-bindgen](https://github.com/wasm-bindgen/wasm-bindgen) and never published. It lints with the configuration of its `exampleconfig.yaml`, the one of the checks page. The `wasm-bindgen` command that the `docs:wasm` task installs must have the version of the `wasm-bindgen` crate in `Cargo.lock`.
- [`docs/.vitepress/theme/playground/`](docs/.vitepress/theme/playground) is the page: the Vue component `Playground.vue`, a [CodeMirror](https://codemirror.net/) editor in `editor.ts`, the glue to the wasm module in `wasm.ts`, the permalink encoding in `codec.ts` and the loading of a file from a URL in `remote.ts`.
- `docs/public/playground/`, the module and its JavaScript glue, is a build output and not committed.

```sh
mise run docs:wasm   # builds crates/jactionlint-wasm into docs/public/playground/
mise run docs:dev    # builds the wasm and serves the site with live reload
mise run docs:test   # the codec, the real wasm against the checks page, and the component
```

Rebuild the wasm with `mise run docs:wasm` after you change Rust code: the dev server does not do it.

A permalink is `https://jactionlint.jdx.dev/#` followed by the source compressed with zlib and encoded in base64. The checks page and external links use this format, so it must stay compatible. A hash that matches `^#e[A-Za-z0-9+/%]{15,}={0,2}$` on the home page moves to `/playground`, because a zlib stream starts with `e`. Any other hash stays, so `/#install` still opens the home page. The old query parameters `?s=<source>` and `?u=<url>` move to `/playground` too. `?u` loads a file from a URL, and a GitHub `blob` or gist URL is converted to the raw file.

## Cut a release

This section is for maintainers. Releases are automated with [release-plz](https://release-plz.dev): see [`release-plz.yaml`](.github/workflows/release-plz.yaml), [`release-v3.yaml`](.github/workflows/release-v3.yaml) and [`release-plz.toml`](release-plz.toml). The workflows that push to `main`, open pull requests or create tags use the secret `RELEASE_PLZ_TOKEN`, a personal access token, because tags and pushes made with `GITHUB_TOKEN` do not trigger workflows and cannot bypass the branch protection. The "Publishing" section of [docs/rust-port.md](docs/rust-port.md) has the details of the crates and of trusted publishing.

<a id="make-a-new-release"></a>
### How a release runs

1. **Merge pull requests into `main`.** The `release-pr` job of `release-plz.yaml` runs for every push to `main`. It opens or updates the release pull request, which bumps the versions of the crates and writes their changelogs (`crates/*/CHANGELOG.md`) from the conventional commits. The command `jactionlint` has a version of its own (`vX.Y.Z`); the internal crates share one `0.x` version.
2. **The release pull request merges.** The `auto-merge-release.yaml` workflow runs every day and sets the pull request to squash-merge when its checks pass. It does nothing when the latest `v*` tag is less than seven days old, when no `fix` or `feat` commit follows that tag, or when the body of the pull request is empty. Run it by hand to skip the first two guards, or merge the pull request yourself to release earlier.
3. **The `release` job publishes the crates and drafts the release.** release-plz publishes the new versions to crates.io with trusted publishing (no token is stored), tags them (`vX.Y.Z` for `jactionlint`, `jactionlint-core-v0.N.M` and so on for the others) and creates the GitHub release of `jactionlint` as a draft. A published release is immutable: its assets and its tag cannot change. So every asset must be on the draft before it is published.
4. **`upload-assets` builds the release** with [`release-v3.yaml`](.github/workflows/release-v3.yaml), at the commit of the tag:
   1. Build the binary for the eleven platforms: Linux (static, musl) and FreeBSD with cross, macOS and Windows natively. Sign and notarize the macOS binaries; the job fails when Apple does not accept them.
   2. Pack the archives `jactionlint_VERSION_OS_ARCH.tar.gz` (`.zip` for Windows) with `README.md`, `LICENSE.txt`, `NOTICE.md`, `CONTRIBUTING.md`, `docs/*.md` and `man/jactionlint.1`, write `jactionlint_VERSION_checksums.txt` and attach them to the draft.
   3. Sign a [packslip](https://packslip.dev) bundle of the archives, `packslip.sigstore.json`, attach it to the draft and attest the archives.
   4. Write the Homebrew cask with `scripts/homebrew-cask.bash`, as an artifact that the `bump-version` job commits to `Casks/jactionlint.rb` on `main` once the release is published.
   5. Build the Python wheels (see [Wheels and PyPI](#wheels-and-pypi)).
   6. Push the Docker image `ghcr.io/jdx/jactionlint` with the tags `X.Y.Z` and `latest` for `linux/amd64` and `linux/arm64`, built from `Dockerfile` with the Linux binaries of the release.
5. **`enhance-release` rewrites the notes** of the draft with [communique](https://github.com/jdx/communique) (`communique.toml` configures it) and appends a sponsor section. A failure keeps the notes of release-plz and does not stop the release.
6. **`publish-release` publishes the release** with `gh release edit --draft=false`, once the assets are on it.
7. **After the release:** `pypi` publishes the wheels; the download check runs `scripts/download-jactionlint.bash` with the new version; a commit to `main` bumps the default version of `scripts/download-jactionlint.bash`, the default `version` of `action.yml`, `docs/.vitepress/version.ts`, and the commit hash and the `# vX.Y.Z` comment of the `jdx/jactionlint` action examples in `README.md`, `docs/index.md`, `docs/ci.md` and `docs/online.md`; and `comment-release-fixes` comments on the issues and pull requests that the release fixes. Release notes stay editable on an immutable release.

### Wheels and PyPI

Each release also goes to [PyPI](https://pypi.org/project/jactionlint/) as wheels for pip, pipx and uv. They are not part of the draft release: the wheels are not in the checksums file or the provenance attestation.

1. **`wheels`** of `release-v3.yaml` puts the binaries of six platforms (Linux, macOS and Windows on amd64 and arm64) into wheels with [`scripts/binary-to-wheel.py`](scripts/binary-to-wheel.py), in the layout of the wheels of v2, and installs one to check it. The binary of a wheel is built a second time with `JACTIONLINT_INSTALLED_FROM="installed from PyPI"`, so `jactionlint --version` says where the executable came from. The wheels are uploaded as the artifact `wheels`.
2. **`pypi`** of `release-plz.yaml` downloads the artifact in the GitHub environment `pypi`. It is the only job with `id-token: write` that touches the wheels, so no build step can reach the credentials. It uploads them with `pypa/gh-action-pypi-publish` and PyPI trusted publishing, and `skip-existing: true` makes a re-run skip the files that PyPI already has. A pre-release is never published to PyPI.

PyPI's trusted publisher of the project `jactionlint` must name the owner `jdx`, the repository `jactionlint`, the workflow `release-plz.yaml` (a trusted publisher cannot name a called workflow) and the environment `pypi`.

To try a wheel before a release, build the binary (`cargo build --release -p jactionlint`) and run `python3 -I scripts/binary-to-wheel.py --version 0.0.1 --platform linux_amd64 --binary target/release/jactionlint --readme README.md --out-dir /tmp/wheels` with your platform, then install the wheel into a virtual environment, or with `pipx install` or `uv tool install`.

### When a step fails

Before `publish-release`, fix the cause and re-run the failed jobs of the run of `release-plz.yaml`: the draft takes the assets again (`--clobber`), and the packslip action uploads its bundle with `--clobber`. The crates are already on crates.io and the tag exists, so do not re-run the `release` job of a merged release pull request expecting a new version.

After `publish-release`, the release refuses new assets. Finish the remaining steps by hand: the download check, the version bump commit, the PyPI upload (`pypi` can run again on its own) and the comments on the issues that the release fixes.

### Version markers

The version of the latest release appears in a few places that users copy:

- `action.yml` (the default `version`), `scripts/download-jactionlint.bash` (its default version) and `docs/.vitepress/version.ts`.
- The `uses: jdx/jactionlint@<commit> # vX.Y.Z` examples of the action in `README.md`, `docs/index.md`, `docs/ci.md` and `docs/online.md`, which pin the release by commit hash, as the default profile asks. They name a commit that exists only after the tag.
- The image tag of `docs/ci.md`.

The commit after each release rewrites them with `sed` (step 7 of [How a release runs](#how-a-release-runs)), because they name a tag that does not exist until the release is published. The pattern of an action example needs a 40-character hash and a `# v` comment with a version, and the job fails when one of the four files holds no such line: keep at least one action example in that form in each file.

Never edit these versions by hand.

<a id="maintain-auto-generated-sources"></a>
<a id="maintain-popular_actionsgo"></a>
<a id="maintain-all_webhooksgo"></a>
<a id="maintain-jactionlint-matcherjson"></a>
<a id="maintain-availabilitygo"></a>
## Generated files

Some files are generated. Do not edit them by hand. [The tool index](scripts/README.md#the-tools) lists each file with the command that writes it and the job or test that keeps it current, and the README of each script has its flags. [What to run after a change](scripts/README.md#what-to-run-after-a-change) says which command your change needs. These are the cases that a contributor meets:

- **You write them.** `testdata/profiles.txt` and `testdata/rule_ids.d/*.txt` record decisions that a reviewer checks, so a test fails until you update them: see [Record the snapshots](#record-the-snapshots). The goldens of the fixtures have flags too: see [Test the rule](#test-the-rule).
- **hk writes them.** `hk fix --all` rewrites `docs/rules.md`, the JSON Schemas and the outputs of `docs/checks.md`. `hk check --all` and the tests of `crates/xtask` fail when one is outdated.
- **You refresh the data tables.** `popular_actions_data.rs`, `webhooks_data.rs` and `availability_data.rs` of `crates/jactionlint-data` and `payload_data.rs` of `crates/jactionlint-expr` come from the generators of `crates/xtask`, which fetch data from GitHub and need the network. The workflow `generate.yaml` runs them every Saturday and opens a pull request with the changes; run `mise run generate` (`cargo xtask generate`) when you need newer data sooner. The runner label tables (`runner_labels_data.rs`) and the time zones (`timezones_data.rs`) are edited by hand.
- **You refresh the runner schemas on demand.** Run `mise run schema-pin [COMMIT]` to refresh `testdata/schema/runner` locally, or, if you are a maintainer with access to `jdx/jactionlint` and its `RELEASE_PLZ_TOKEN` secret, dispatch `schema-pin.yaml` to open a pull request. The job is skipped in forks.
- **A workflow checks them.** `.github/jactionlint-matcher.json` is generated because its regular expression must also match output with ANSI color escape sequences. After a change of the text output, run `mise run matcher:fixtures` and then `mise run matcher`, or `matcher.yaml` fails. [Problem matchers](docs/ci.md#problem-matchers) explains how to use the file.
- **Build outputs that git ignores.** `man/jactionlint.1` (`mise run man`) and `docs/public/playground/` (`mise run docs:wasm`, which the tasks `docs:dev`, `docs:build` and `docs:test` run).

<a id="how-to-generate-the-manual"></a>
### Build the manual

```sh
mise run man
```

The task runs `scripts/build-man.bash`. With the Ruby that mise provides for the task, it installs `ronn-ng`, the maintained fork of ronn, into a temporary gem directory and writes `man/jactionlint.1` from `man/jactionlint.1.ronn`. It writes roff only, because generating HTML fails inside ronn on current Ruby. The script needs a clone in which `.git` is a directory, so it stops in a git worktree. ronn-ng prints a line that starts with `warn:` for markup that it cannot render and builds the page anyway, so read the output. The release workflow builds the page the same way and ships it in the archives and the Homebrew cask. `cli_options_are_documented` requires the ronn source to name every option of the command line.

## Next steps

- [The tools of `scripts/`](scripts/README.md): the tool index and the commands to run after a change.
- [The README of check-checks](scripts/check-checks/README.md): the exact format of a section of the checks page.
- [The Rust port](docs/rust-port.md): how v3 was ported from v2, and where it differs on purpose.
- [Profiles](docs/config.md#profiles): what each profile enables.
- [The page index](docs/README.md): every page of the documentation.
