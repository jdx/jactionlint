<div align="center">

<a href="https://jactionlint.jdx.dev"><img src="https://jactionlint.jdx.dev/logo.svg" alt="" width="88" height="88"></a>

# jactionlint

**Lint, fix and run GitHub Actions workflows before you push.**

[![CI status](https://github.com/jdx/jactionlint/actions/workflows/ci.yaml/badge.svg)](https://github.com/jdx/jactionlint/actions/workflows/ci.yaml)
[![Latest release](https://img.shields.io/github/v/release/jdx/jactionlint?label=release&color=0f766e)](https://github.com/jdx/jactionlint/releases/latest)
[![crates.io](https://img.shields.io/crates/v/jactionlint?color=0f766e)](https://crates.io/crates/jactionlint)

[Documentation](https://jactionlint.jdx.dev) · [Playground](https://jactionlint.jdx.dev/playground) · [Rules](https://jactionlint.jdx.dev/rules) · [Changelog](https://github.com/jdx/jactionlint/blob/main/CHANGELOG.md)

</div>

jactionlint is a linter and a local runner for GitHub Actions. It finds the bugs and the security holes in your workflows, composite actions and `dependabot.yml` and fixes what it can. It also runs the jobs of a workflow on your machine, actions included, with every step in a sandbox, and it updates the actions that your workflows use. One binary does the four things:

| Command | What it does |
| --- | --- |
| `jactionlint` | **Check.** Reports the mistakes that make a run fail or misbehave, the patterns that let an outsider run code in your repository or steal its token, and the conventions that you want to enforce. |
| `jactionlint --fix` | **Fix.** Repairs the findings that have a mechanical fix. `--diff` shows the change first. |
| `jactionlint run` | **Run.** Runs the jobs of a workflow here, with the actions that the steps use. The operating system isolates every step, and no container engine runs unless the workflow asks for a container. |
| `jactionlint update` | **Update.** Moves each action to the latest release that your cooldown and your tag filters allow, pinned to a commit if you like. |

jactionlint started as a fork of [actionlint](https://github.com/rhysd/actionlint) and covers its checks, and its security rules follow the audits of [zizmor](https://github.com/zizmorcore/zizmor). Try the checks without installing anything in the [playground](https://jactionlint.jdx.dev/playground), which runs jactionlint in your browser.

<a id="quick-start"></a>
## Quick start

Install jactionlint with [mise](https://mise.jdx.dev) and run it at the root of a repository:

```sh
mise use -g jactionlint
jactionlint              # check the workflows
jactionlint --diff       # preview the fixes
jactionlint run --list   # the jobs that a local run would start
```

With no arguments, jactionlint checks the workflows, composite actions, `dependabot.yml` and Actions lock file of the repository. Pass file names to check only those, or `-` to read standard input. It exits with status 1 when a finding of level `error` is left.

Other ways to install it:

- **Homebrew:** `brew tap jdx/jactionlint https://github.com/jdx/jactionlint`, then `brew install --cask jdx/jactionlint/jactionlint`.
- **PyPI:** `uvx jactionlint` runs it without installing it, and `pipx install jactionlint` or `uv tool install jactionlint` installs it.
- **Docker:** the image `ghcr.io/jdx/jactionlint` also holds shellcheck and pyflakes. [Run the image](https://jactionlint.jdx.dev/ci#run-the-image) shows the command.
- **Cargo:** `cargo install jactionlint` builds it from [crates.io](https://crates.io/crates/jactionlint).
- **Release archives:** download the archive for your platform from the [releases](https://github.com/jdx/jactionlint/releases) and [verify it](https://jactionlint.jdx.dev/install#verify-the-download).

Packages named `actionlint`, as in Homebrew core, install the original project, not this fork. [Installation](https://jactionlint.jdx.dev/install) covers every method.

<a id="example"></a>
## Check and fix workflows

The rules are in three groups:

- **Correctness.** Unknown keys and events, type errors in `${{ }}` expressions, wrong inputs of actions and reusable workflows, and broken `needs:`, cron and glob patterns. [shellcheck](https://github.com/koalaman/shellcheck) and [pyflakes](https://github.com/PyCQA/pyflakes) check the scripts of `run:` steps.
- **Security.** Script injection, excessive token permissions, dangerous triggers such as `pull_request_target`, cache poisoning, credentials left in the checkout and AI agent actions that outsiders can steer.
- **Policy.** Actions used by a tag instead of a commit, and workflows without `permissions:`, a job timeout or a concurrency group.

The checks use no network unless you ask. The [online checks](https://jactionlint.jdx.dev/online), which ask GitHub about archived repositories, impostor commits and published advisories, run only with `--online`.

This workflow has a typo in a trigger, untrusted input in a script and an undefined matrix property. It also uses an action by tag and sets no permissions, timeout or concurrency group. Save it as `test.yaml`:

<!-- demo:input -->
```yaml
on:
  push:
    branch: main
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: echo "${{ github.event.head_commit.message }}"
      - run: echo "${{ matrix.os }}"
```

`jactionlint test.yaml` prints each finding with its position, a message, the line it points at and, in brackets, the ID of its rule:

<!-- demo:output -->
```
test.yaml:1:1: workflow has no "concurrency:", so every run of it executes at the same time even when a newer run supersedes the older ones. add a top-level "concurrency:" with a "group:" and "cancel-in-progress: true" [concurrency-limits]
  |
1 | on:
  | ^~~
test.yaml:3:5: unexpected key "branch" for "push" section. expected one of "branches", "branches-ignore", "paths", "paths-ignore", "tags", "tags-ignore", "types", "workflows" [workflow-syntax]
  |
3 |     branch: main
  |     ^~~~~~~
test.yaml:5:3: "timeout-minutes" is not set at this job. Set it to avoid wasting runner minutes when the job hangs. Set "default-minutes" in the "missing-timeout" rule options of the configuration to turn on the --fix fix [missing-timeout]
  |
5 |   test:
  |   ^~~~~
test.yaml:5:3: neither the workflow nor this job sets "permissions:" so the GITHUB_TOKEN gets the default permissions of the repository. set "permissions:" at workflow-level or job-level (use "permissions: {}" for no permissions) because the "missing-permissions" rule is enabled [missing-permissions]
  |
5 |   test:
  |   ^~~~~
test.yaml:8:15: action "actions/checkout@v4" must be pinned to a full-length commit SHA like "{owner}/{repo}@{sha}" because the "unpinned-uses" rule is enabled [unpinned-uses]
  |
8 |       - uses: actions/checkout@v4
  |               ^~~~~~~~~~~~~~~~~~~
test.yaml:8:15: actions/checkout leaves the GITHUB_TOKEN in the git config of the workspace, where a later step such as an artifact upload can publish it. set "persist-credentials: false" under "with:" unless a later step needs to push [artipacked]
  |
8 |       - uses: actions/checkout@v4
  |               ^~~~~~~~~~~~~~~~~~~
test.yaml:9:24: "github.event.head_commit.message" is potentially untrusted. avoid using it directly in inline scripts. instead, pass it through an environment variable. see https://docs.github.com/en/actions/reference/security/secure-use#good-practices-for-mitigating-script-injection-attacks for more details [template-injection]
  |
9 |       - run: echo "${{ github.event.head_commit.message }}"
  |                        ^~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
test.yaml:10:24: property "os" is not defined in object type {} [undefined-property]
   |
10 |       - run: echo "${{ matrix.os }}"
   |                        ^~~~~~~~~
```

`jactionlint --explain template-injection` prints what a rule checks, why it matters and how to fix it. With `--profile correctness`, jactionlint reports only `workflow-syntax`, `template-injection` and `undefined-property`. The other five findings come from the security and policy rules of the default profile, which applies when you configure nothing.

`jactionlint --diff test.yaml` previews the safe fixes, and `jactionlint --fix test.yaml` applies them. Here they stop `actions/checkout` from persisting the token, give the token read-only permissions and pass the untrusted message through an environment variable:

<!-- demo:diff -->
```diff
--- a/test.yaml
+++ b/test.yaml
@@ -1,10 +1,17 @@
 on:
   push:
     branch: main
+
+permissions:
+  contents: read
 jobs:
   test:
     runs-on: ubuntu-latest
     steps:
       - uses: actions/checkout@v4
-      - run: echo "${{ github.event.head_commit.message }}"
+        with:
+          persist-credentials: false
+      - run: echo "${HEAD_COMMIT_MESSAGE}"
+        env:
+          HEAD_COMMIT_MESSAGE: ${{ github.event.head_commit.message }}
       - run: echo "${{ matrix.os }}"
```

## Run a workflow locally

`jactionlint run` runs the jobs of a workflow on your machine, so that you can debug a script, an expression, a matrix or the `needs:` wiring without a push. Take this workflow, `.github/workflows/ci.yml`, in a Node.js project:

```yaml
name: CI
on:
  push:
    branches: [main]
  pull_request:
permissions:
  contents: read
jobs:
  test:
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest]
    runs-on: ${{ matrix.os }}
    timeout-minutes: 10
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with:
          persist-credentials: false
      - uses: actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38 # v6.5.0
        with:
          node-version: 24
      - run: npm test
```

`jactionlint run ci` runs it. On Linux, the job for `ubuntu-latest` runs and the job for `macos-latest` is skipped, with the reason:

```text
[job] test (ubuntu-latest)
  [step 1] Run actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803
    actions/checkout is replaced by the workspace copy of your checkout (758275c0ee34); use --no-shim actions/checkout to run the real action
  [step 1] success
  [step 2] Run actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38
    Found in cache @ ~/.cache/jactionlint/toolcache/linux-amd64/node/24.22.3/x64
    node: v24.22.3
    npm: 11.19.1
  [step 2] success
  [step 3] Run npm test
    ✔ adds an item (0.559036ms)
    ✔ applies a coupon (0.114266ms)
    ℹ pass 2
    ℹ fail 0
  [step 3] success
  [post step 2] Post actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38
  [post step 2] success
[job] test (ubuntu-latest): success
[job] test (macos-latest): skipped (runs-on macos-latest needs macOS, this machine is Linux (jactionlint run --explain runs-on-other-os))

Summary
  success   test (ubuntu-latest)
  skipped   test (macos-latest)  (runs-on macos-latest needs macOS, this machine is Linux (jactionlint run --explain runs-on-other-os))
```

The output of the steps is shortened here. What happens in a run:

- **Every step runs in a sandbox** that the operating system enforces: Landlock and seccomp on Linux, Seatbelt on macOS. A step works in a copy of your checkout with a throwaway home directory. It cannot read your real home directory, and your environment variables, such as your tokens, do not reach it. `jactionlint run --check-sandbox` tests what your machine can enforce.
- **The actions are the real ones.** JavaScript, composite and Docker actions and reusable workflows run as they are. An action must be pinned to a commit SHA, because to run it is to run the code of someone else. `--trust-actions` lifts that rule.
- **No container engine runs** unless the workflow asks for a container or you pass `--container`. There is no runner image to pull. The tools of a hosted runner are there only if your machine has them or a step installs them.
- **A local cache service** answers `actions/cache` and the `setup-*` actions unmodified, so the second run restores what the first one saved.
- **Secrets are yours to give.** No token is injected: `secrets.*` and `github.token` are empty until you pass `--secret`, and the output masks them.
- **You can see the plan first.** `jactionlint run --list` prints the jobs and the matrix cells that would run, and `--dry-run` prints the commands with their expressions replaced.

A run answers the question "what does this do here", not "will this pass on GitHub". It lists everything that it skipped and why, and [Differences from GitHub](https://jactionlint.jdx.dev/run#differences-from-github) lists the rest. It runs on Linux and macOS. On Windows, use WSL2. See [Run workflows locally](https://jactionlint.jdx.dev/run).

## Update actions

`jactionlint update` reads the actions and reusable workflows that your workflows use and asks GitHub for the latest release of each that your policy allows. It lists the updates, `--diff` previews them and `--apply` writes them. For the workflow above, `jactionlint update --diff .github/workflows/ci.yml` prints:

```diff
--- a/.github/workflows/ci.yml
+++ b/.github/workflows/ci.yml
@@ -13,10 +13,10 @@
     runs-on: ${{ matrix.os }}
     timeout-minutes: 10
     steps:
-      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
+      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
         with:
           persist-credentials: false
-      - uses: actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38 # v6.5.0
+      - uses: actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1 # v7.1.0
         with:
           node-version: 24
       - run: npm test
```

- **A cooldown** (`--min-age DAYS`, or `update.cooldown-days` in the config file) holds a release back until it is that old, and tag filters leave releases out.
- **`--freeze`** pins each reference to the commit SHA of its release, with the version in a comment. A reference that is a commit SHA stays one.
- **`--check`** exits with status 1 when a reference has an update, for a hook or a CI job.
- **A reference never moves to an older version**, whatever the policy says.

`update` is separate from `--fix`, so a lint run never moves a version. See [Update actions](https://jactionlint.jdx.dev/update).

<a id="in-ci-with-mise"></a>
## Run it in CI

The jactionlint action installs jactionlint, checks the repository and annotates the pull request with the findings. This workflow passes the default profile itself:

```yaml
name: jactionlint
on:
  push:
    branches: [main]
  pull_request:
permissions: {}
concurrency:
  group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}
  cancel-in-progress: true
jobs:
  jactionlint:
    runs-on: ubuntu-latest
    timeout-minutes: 10
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803 # v6.1.0
        with:
          persist-credentials: false
      - uses: jdx/jactionlint@a802612e0846e690cda57bfdd3113b53cf4683a2 # v2.7.2
```

Set `advanced-security: true` under `with:` to upload the findings to code scanning instead, which needs `security-events: write`. [Run jactionlint in CI](https://jactionlint.jdx.dev/ci) also covers mise, which verifies the download, the Docker image and problem matchers. [Git hooks and editors](https://jactionlint.jdx.dev/hooks) covers hk and pre-commit.

<a id="choose-how-much-is-checked"></a>
## Adopt it on an existing repository

The default profile can fail the first run on a repository that never followed it. Choose how much is checked with `--profile`, or with `profile:` in `.github/jactionlint.yaml`:

| Profile | What it checks |
| --- | --- |
| `correctness` | The checks of actionlint and the bug detectors of jactionlint. |
| `default` | `correctness`, plus the security and policy rules worth failing a build on. It applies when you configure nothing. |
| `pedantic` | `default`, plus the noisier and opinionated rules. |

Fix what the `correctness` profile reports first, because those findings are mistakes, not debt. Then record what the default profile still finds, and let the build fail only on new findings:

```sh
jactionlint --profile correctness   # fix these first
jactionlint --baseline-write        # record the findings that are left
jactionlint --baseline              # fail only on new findings
```

Silence a finding that you accept with a comment such as `# jactionlint ignore=unpinned-uses` on the line above it. `jactionlint --init-config` writes a config file to start from. See [Profiles](https://jactionlint.jdx.dev/config#profiles), [Adopt new checks with a baseline](https://jactionlint.jdx.dev/baseline) and [Ignore findings](https://jactionlint.jdx.dev/ignore).

## Coming from actionlint or zizmor

- **From actionlint.** jactionlint reads the config file of actionlint. `--profile correctness` keeps the checks that you have, and the default profile adds the security and policy rules when you are ready for them. [Coming from actionlint](https://jactionlint.jdx.dev/actionlint) lists the renamed options and the differences.
- **From zizmor.** Each audit of zizmor 1.33.1 has a rule, under the same ID in every case but two, and `# zizmor: ignore[...]` comments keep working. [jactionlint and zizmor](https://jactionlint.jdx.dev/zizmor-parity) maps the audits, the personas and the settings of `zizmor.yml`.

<a id="documents"></a>
## Documentation

[jactionlint.jdx.dev](https://jactionlint.jdx.dev) has the full documentation, and the release archives hold the same pages. These are the ones to start with:

- [Installation](https://jactionlint.jdx.dev/install) and [Run jactionlint](https://jactionlint.jdx.dev/usage): install it, run it and read a finding.
- [Checks](https://jactionlint.jdx.dev/checks) and [Rules](https://jactionlint.jdx.dev/rules): what each rule finds, with an example and the fix.
- [Fix findings automatically](https://jactionlint.jdx.dev/fix): safe and unsafe fixes, and why a finding has none.
- [Run workflows locally](https://jactionlint.jdx.dev/run): the sandbox, actions, containers, the cache and the differences from GitHub.
- [Update actions](https://jactionlint.jdx.dev/update): how a release is chosen, pinning and the policy options.
- [Configuration](https://jactionlint.jdx.dev/config): `.github/jactionlint.yaml`, profiles and rule levels.
- [Migrate from v2 to v3](https://jactionlint.jdx.dev/v3-migration): v3 is a rewrite in Rust. What changes when you upgrade, and the `--format` templates in Tera.

The site documents the `main` branch. `jactionlint --help` lists what your installed version supports.

<a id="bug-reporting"></a>
## Contributing

To report a bug, a false positive or an idea for a check, [open an issue](https://github.com/jdx/jactionlint/issues/new) with a minimal workflow that shows it. [CONTRIBUTING.md](https://github.com/jdx/jactionlint/blob/main/CONTRIBUTING.md) explains how to build and test jactionlint and how to propose a change.

<a id="license"></a>
## License and acknowledgments

jactionlint is distributed under the [MIT license](https://github.com/jdx/jactionlint/blob/main/LICENSE.txt). It is a fork of [actionlint](https://github.com/rhysd/actionlint) by [rhysd](https://github.com/rhysd), and its security rules follow the audits of [zizmor](https://github.com/zizmorcore/zizmor). [NOTICE.md](https://github.com/jdx/jactionlint/blob/main/NOTICE.md) names every project that it builds on.

## Entire checkpoints

This repository records [Entire](https://entire.io) checkpoints, which include
agent session transcripts, and pushes them to the private
`jdx/jactionlint-checkpoints` repository. Entire ignores that setting in a fork
owned by another account and pushes checkpoints to the fork instead, which is
public. If you work from a fork with Entire enabled, turn off session pushing
before you push:

```sh
entire configure --local --skip-push-sessions
```

or send checkpoints to a private repository you own:

```sh
entire configure --local --checkpoint-remote github:<you>/<private-repo>
```

Both write `.entire/settings.local.json`, which is not committed.
