# The Rust port (v3)

jactionlint v3 is a rewrite of the Go implementation in Rust, so that the project uses the same language, crates and
tooling as the maintainer's other projects (mise, hk, pitchfork, fnox). This document was the plan of the port and is
now its record. It is for contributors; users read [Migrating to v3](./v3-migration.md).

**Status: done.** Every part of v2 is ported and matches it: the linter, every rule, the fixes, `update`, the online
checks and `jactionlint run`. Every gaps list is empty. `rust/s13-switch` made v3 the release (see [The switch to
Rust](#the-switch-to-rust)) and deleted the Go code. The Go files that this document names are those of v2; read them
at the tag `v2.7.2`, the last release from Go. The Go tests that wrote data or dumps for the Rust tests
(`TestRust*`, with their `JACTIONLINT_UPDATE_RUST_*` variables) went with the Go code: the files they wrote are now
edited with the Rust code. What was not ported is in [What v3 drops](#what-v3-drops).

## How the port works

- **Next to the Go code, on main.** The Cargo workspace was built at the root of the repository (`Cargo.toml`,
  `crates/`), beside the Go package, while Go stayed the shipped implementation. A long-lived v3 branch was not
  chosen, because several pull requests a week changed the Go rules, and a branch would have conflicted with every
  one of them.
- **The Go golden files were the specification, and are now the tests.** `crates/jactionlint/tests/golden.rs` lints
  every workflow fixture of `testdata/examples` and `testdata/err` with the linter, as `TestLinterLintError` did, and
  compares the findings with the `.out` files. `tests/projects.rs` does the same for `testdata/projects` (and the
  repository tests of `testdata/find_project` and `testdata/config`), and `tests/format_golden.rs` for
  `testdata/format`. The `.out` files were written by v2; since the switch they specify the Rust code, and a change of
  behavior updates them with `JACTIONLINT_UPDATE_GOLDEN=1`.
- **The gaps lists were the progress bar.** `crates/jactionlint/tests/golden_gaps.txt` (and `projects_gaps.txt`,
  `format_golden_gaps.txt`) list the fixtures whose findings differ from the `.out` files. They are empty, and a test
  fails when a fixture differs. They stay, so that a fixture that cannot match yet can be listed with a reason
  (`UPDATE_GOLDEN_GAPS=1 cargo test -p jactionlint` rewrites them).
- **New behavior landed in Go first while v2 was released.** A change to a Go rule updated its golden files, and the
  Rust test failed until the port followed, so the two implementations could not drift apart unnoticed. Since the
  switch, changes are written in Rust only.
- **Output stays the same.** The messages, positions, rule IDs, configuration file and command line options of v3
  are the ones of v2, byte for byte, but for the differences below. Intentional changes for v3 are listed in
  [v3.md](../v3.md) and are made after the port, not during it.

## Where the port differs from v2 on purpose

v3 differs from v2 in three kinds of places: input where v2 crashes, runs out of memory or takes minutes (each limit is far above real workflows); bugs that v2 shares, mostly security issues in `jactionlint run` and findings that missed `parallel:` groups, fixed in v3 only; and changes that v3 makes as a major version, such as Tera templates:

- **Expression nesting.** An expression nested deeper than 128 levels (parentheses, `!`, arguments, indexes, chains
  of operators or of `.a` and `[0]`) is an `expression-syntax` error. Go's stacks grow, Rust's do not, and GitHub
  itself rejects expressions deeper than 50.
- **Deep JSON in `fromJSON`.** The JSON is read up to 10,000 levels, as in v2, with the same error past that, but
  what is nested inside more than 128 arrays or objects has the type `any`. A type thousands of levels deep would
  exhaust the stack when a message prints it.
- **Shell nesting.** A `run:` script nested deeper than 100 levels (statements in statements, such as subshells,
  blocks, `if`, `time`, `coproc` and substitutions, words in words, arithmetic and `[[ ]]` expressions) is a parse
  error, "the script is nested too deeply"; a chain of `&&`, `||`, `|`, `elif` or arithmetic operators counts a
  level for every 8 links. A link of `&&`, `||`, `|` or a left-associative arithmetic operator also makes everything
  before it in the chain deeper, so chains wrapped in chains (`{ a && a; } && a`, `1*1+1`) add up. The body of a
  here-document nests from its `<<` operator, with the links read after the operator on its line. mvdan.cc/sh has
  no limit, and in a debug build about 130 levels, or a pipeline of 2,000 commands, overflowed the 2 MiB stack of a
  thread. `runscript::syntax_error` does not report it, since bash has no limit either.
- **Braces in update tag patterns.** A group of braces in `update.include-tags` or `update.exclude-tags` nested
  inside more than 100 others (`{{{...}}}`) is a config error, "the braces nest more than 100 deep". v2 expands
  braces by recursion with no limit, which in Rust would overflow the stack; a long chain of groups (`{a}{a}...`)
  is expanded in a loop and has no limit, as in v2.
- **Aliases.** A YAML document whose aliases add more than a million nodes is a YAML syntax error, `document contains
  excessive aliasing`, as in yaml.v3. v2 (yaml.v4) expands such a "billion laughs" document until it runs out of
  memory. A document whose aliases nest its nodes more than 20,000 levels deep (400 in the playground), as anchors
  that each hold the alias of the one before do, is a YAML syntax error too, `aliases nest the document more than
  20000 levels deep`: the text alone nests at most that deep, and the walkers of the nodes recurse once per level,
  so about 100,000 levels overflowed even the big stack of the command, and a few thousand trapped the playground.
  v2 has no such limit; Go grows its stacks.
- **Constant `format()` results.** `obfuscation` computes the result of `format()` with literal arguments up to
  64 KiB. Past that, a call which is the whole expression is reported as a constant expression, without its value,
  and a call inside an expression is not reported. v2 builds the whole result, so a format which repeats a long
  argument (`format('{0}{0}...', '<60 KB>')`) can take gigabytes.
- **Templates.** `--format` templates are Tera (decision 2 below), so everything about them differs: the template
  sees `findings`, whose fields have the names of `--format json` (a field which the JSON omits has Go's zero value,
  `none` for no fix); `getVersion()`, `allRules()` and `allKinds()` are functions and `json` and `toPascalCase`
  filters; `replace` is Tera's own filter, `replace(from=..., to=...)`, one pair per call where v2 took several
  pairs at once; the fields of `allRules()` are `id`, `name`, `description`, `group`, `default_level`, `profile`
  and `url`. A format with `{% %}` and no `{{ }}` is a template too, so the message of a wrong format says "a Tera
  template which has at least one {{ }} or {% %} placeholder". A v2 template (`{{range`, `{{.Field}}`, `{{json .}}`,
  `$x`, a function with its arguments after a space) which Tera does not parse is refused with a message that shows
  the Tera version of a v2 template; a valid Tera template is never refused for looking like one (`{{ block.name }}`),
  and when one which Tera parses fails while it runs because of such a tag (`{{ end }}`, where `end` is not
  defined), its error carries the same message and the command exits with status 2. Any other failure of a template
  while it runs exits with status 3, as in v2, even when another tag looks like v2. The unit
  tests of `jactionlint::format` list the templates of docs/output.md with their Tera versions, which print the same
  bytes as v2.
- **Overlapping fixes in SARIF.** v2 leaves out of the log a fix whose edit overlaps the fix of another finding
  (`edit-conflict`), but it misses one when the earlier fix both inserts and replaces at one offset: with a fix of
  `[0,0)` and `[0,10)`, it writes a later fix of `[2,3)` too, and a tool which applies all the fixes of the log
  fails. The port leaves that fix out with `edit-conflict`.
- **`--migrate-config`** edits the text of the config file: it removes the deprecated keys with the comments right
  above them and writes their entries into "rules". v2 encodes the whole document again with yaml.v4, which also
  drops the blank lines and re-quotes and re-indents the keys it did not change. The migrated keys, the entries and
  their order are v2's. A config file whose top-level mapping is in flow style (`{...}`) is an error. "rules" is
  edited only when it gets new entries, where v2 also rewrites `rules: {}` and `rules: *r` with nothing to add. v2
  replaces `rules: *r` with a mapping of the new entries alone, dropping the rules of the anchor; the port does that
  for an alias of an empty mapping, the only one a valid config can have there, and refuses an alias of a mapping
  with entries or a rule ID written as an alias in a block "rules" rather than write the entries in the wrong place.
  It also refuses a top-level key written as an alias (`*k : true`), whose lines it cannot tell, and a file whose
  bytes after the first document do not decode, which it would keep as they are; v2 writes the first document alone.
  A line of a scalar which looks like a comment (`# text` in a block or quoted scalar) stays in its scalar. After
  editing, the port reads the result back, and refuses to migrate when anything but the deprecated keys, "profile"
  and the new entries of "rules" would differ, as in v2 nothing else changes.
- **The rules which were not ported did not run** (during the port only). An ignore comment, an entry of "ignores"
  or a baseline entry for a rule which the port did not have yet was never reported as unused, as for a rule whose
  external command is missing in v2, and `--baseline-write` kept the baseline entries of such rules.
- **Fixes** (step 11, see [Fixes and `update`](#fixes-and-update)): where v2 picks among equal choices in the
  random order of a Go map, the port takes the first in the order of the file: the variable of the step's `env:`
  which template-injection reuses when several are set from the same expression, the job which a missing-permissions
  reason names among flow-style jobs on one line, the reason kept for a finding which a step shared through an alias
  gets twice, and the order of the failures of several rules refused in one pass (sorted by rule ID). A fix refused
  because its result is not valid YAML reads `go-yaml load error at L20.C1: <problem>`, without the stage and the
  context of libyaml, as for config files. The findings of actions.lock which a prune fix belongs to are matched after
  the ignores by rule, position and message, where v2 compares pointers.
- **The template-injection fix and the variables of the script.** v2 chooses the shell variable which replaces an
  expression from the `env:` blocks only, so with `ISSUE_TITLE=local` in the script, its safe fix of
  `echo "${{ github.event.issue.title }}"` reads `${ISSUE_TITLE}`, which by then holds `local`. The port takes none of
  the names in the script for a new variable, and does not read a variable which the script may assign (a word
  followed by `=`, `+=`, `[` or `:=`, or written without `$`, as after `read` or `export`) in place of the expression:
  not a variable of the step's `env:` set from it, not the variable of `${{ env.NAME }}`, and not a default variable
  such as `GITHUB_HEAD_REF`. It defines a new variable instead (`ISSUE_TITLE_2`, `ENV_NAME`, `HEAD_REF`). For
  `${{ env.NAME }}` it does so only when the step's `env:` does not set `NAME`: a value of an `env:` cannot read the
  other variables of it, so the new variable would read the `NAME` of the job or the workflow. Then it makes no fix and
  says why (`needs-judgment`).
- **The template-injection fix and an `env:` from an expression.** The expression reads `${{ env.NAME }}` without
  case, the shell reads the variable as the runner exports it, so the fix reads the variable spelled as the `env:` key
  that defines it. v2 looks only at the keys written in the `env:` of the step, the job and the workflow, so with
  `Foo: ...` in the `env:` of the job and `env: ${{ fromJSON(vars.E) }}` on the step, its safe fix of
  `X=${{ env.FOO }}` reads `${Foo}`, though the step's `env:` may define `FOO` and the expression reads that one. The
  port makes no fix for `${{ env.NAME }}` when an `env:` of the step, the job or the workflow is an expression or
  inserts keys with one, and says why (`needs-judgment`).
- **The template-injection fix and the env context of the step.** A variable that the fix adds to the step's `env:`
  is also in the env context of the step. v2 takes only the keys of the `env:` blocks into account, so for
  `echo "${{ github.event.issue.title }} / ${{ env.ISSUE_TITLE }}"` its safe fix adds `ISSUE_TITLE`, and the second
  expression, which it leaves alone, then reads the issue title instead of the value of a job's
  `env: ${{ fromJSON(vars.E) }}` or the empty string. The port takes none of the names that an expression of the step
  reads through the env context (`env.NAME`, `env['NAME']`, also in `if:`) for a new variable. It adds no variable,
  and says why (`needs-judgment`), when an expression of the step reads the context as a whole or by a computed name
  (`toJSON(env)`, `env[matrix.name]`), or when the `env:` of the job or the workflow is an expression or inserts keys
  with one, which may define any name and which the new variable would hide from the script.
- **The template-injection fix and aliases.** v2 edits a step's `env:` and script where they are written, also when
  an alias repeats them elsewhere: for a step with `env: &shared`, its safe fix adds `ISSUE_TITLE` to the mapping,
  and a later step with `env: *shared` and `echo "${ISSUE_TITLE:-keep}"` then prints the issue title. The same
  happens when the step's `env:` is the alias, or when the step or its job has the anchor. The port makes no fix when
  an edit falls inside a node with an anchor that an alias names, and says why (`unsupported-shape`); an anchor
  elsewhere in the file does not matter.
- **The fixes that add an input under `with:` and aliases.** v2 adds `persist-credentials: false` (artipacked) or the
  input of fail-fast-action-inputs to the `with:` of a step where it is written, also when an alias repeats that
  mapping elsewhere: for a checkout with `with: &shared`, its safe fix also turned off the credential of a checkout
  with `with: *shared` in a job that pushes. The same happens when the step, or the steps of its job, have the
  anchor. The port makes no fix then, and says why (`unsupported-shape`); an anchor elsewhere in the file does not
  matter.
- **The missing-permissions fix and `parallel:`.** v2 decides whether "contents: read" is enough from the actions of
  a job's direct steps only, so an unknown action inside a `parallel:` group still gets a safe fix; the port looks at
  the steps of the groups too, and such an action makes the fix unsafe.
- **`update` and `parallel:`.** v2 reads the `uses:` of a job's direct steps only, so `update --check` and
  `--apply` miss an action used inside a `parallel:` group; the port walks the steps of the groups too.
- **`update` and aliases.** v2 reads the `uses:` values as written, so `update --check` passes over a step, a list
  of steps or a `uses:` value written as an alias (`- *step`, `steps: *steps`, `uses: *ref`). The port resolves the
  aliases: a value reached again through an alias is checked (and edited) once, where it is written, and a `uses:`
  which is an alias of a value that is not a `uses:` (such as an `env:` entry) is reported as `update-unverified`,
  since editing the anchor would change the other users of the value too.
- **Several files which cannot be read.** v2 reads the files in parallel and reports the error of the one that fails
  first, at random. The port reports the first one in the order of the arguments.
- **Unused and expired entries of "ignores".** Each run of a `Linter` starts with no state about the entries: v2
  keeps what a run which failed (a file it could not read) or which does not report them (`--baseline-write`)
  recorded, and the next run reports those entries too. A configuration which several repositories share (one given
  with `--config-file`, or the user-global one) judges an entry unused only when every one of them was linted
  completely; v2 looks at the repository which was linted last. The Actions lock file is one of the files of a
  repository there, so an entry for it is not unused when a library call lints only the workflows, which v2
  reports.
- **The workflows behind "required-checks".** Each run of a `Linter` reads the workflows of a repository again for
  `unreachable-required-check`, once in the run. v2 reads them once for the life of the linter, so a library which lints
  again after a workflow it does not lint changed (its only job that reports a required check renamed) still saw the old
  jobs. Each run also starts with no declarations of "required-checks": v2 keeps the ones a run which failed (a file it
  could not read) recorded, and the next run reports them, also when it lints another repository.
- **What `--changed-since` knows.** Each run of a `Linter` asks git again which lines changed, and counts the
  findings it left out in that run only. v2 asks once for the life of the linter, so a library which lints again
  after a file was edited hides the findings of the newly changed lines, keeps a git error of the first run, and adds
  the hidden findings of every run to the count.
- **The paths of the facts.** `Linter::export_facts` resolves a relative path against the working directory of
  the process, where the file is read; v2 resolves it against the working directory of the linter, so a library
  call which sets another one gets the path of a file it did not read. The command line sets them to the same
  directory.
- **The output of git after it exits.** The deadline of the git commands which read a repository also bounds the
  reading of their output: a process which git starts (a hook, an fsmonitor) and which keeps the pipes open makes
  the command time out at the deadline, and the port falls back as for a git that did not finish. v2 reads the pipes
  until they close, without a deadline (`exec.Cmd` without `WaitDelay`), and waits as long as that process lives.
- **Paths which are not UTF-8.** Paths are text in the port. When the walk of a directory, or the run of a
  repository in its workflows directory, finds a YAML file whose path is not valid UTF-8 (on Unix), it stops with
  `could not read files in "<dir>": "<path>": the path is not valid UTF-8`, where v2 lints the file under its bytes;
  other files and directories with such names are skipped or walked as in v2. The call graph leaves such a workflow
  out. Likewise the run of a repository stops at an action file in the usual places (as git lists them, or the walk
  finds them, by their real names) whose path is not valid UTF-8, with `could not read actions in "<root>": "<path>":
  the path is not valid UTF-8`, where v2 lints the action; the path is shown with U+FFFD in place of the bytes which
  are not UTF-8, and no file of that changed name is read in its place. An argument of the command which is not valid UTF-8 is a usage error (status 2), `jactionlint: the argument
  "bad\xFF.yml" is not valid UTF-8 (try --help)`.
- **`--version`.** The third line says `built with rustc compiler for linux/amd64` (Go's names of the OS and the
  architecture) where v2 names its Go version.
- **The workflow family of rules** (step 8):
  - conflicting-runner-labels names the first of the job's other labels in the file; v2 names one of them at random
    (a Go map).
  - conflicting-runner-labels does not compare labels made of different values of the same matrix key, which are in
    different jobs: `runs-on: ['${{ matrix.os }}', '${{ matrix.OS }}']` with `os: [windows-latest, macos-latest]` has
    no conflict. v2 compares every value of the first label with every value of the second.
  - job-needs looks for cycles from the jobs in the order of the file, so of several cycles it reports the first;
    v2 starts from the jobs in a random order.
  - invisible-characters: on a file that is not valid UTF-8, a key quoted in a message shows the bytes which do not
    decode as U+FFFD where v2 writes `\x` escapes.
  - events (cron schedules): v2 computes the runs of a cron in the local time zone of the machine (`time.Local`), and
    so does the port, reading the zone files of the system (on Windows, its time zone settings). A zone which only Go's bundled database has is accepted
    as a valid name but computed in UTC; past the last transition of a zone file, a daylight-saving rule (the
    `TZ`-style string at the end of the file) is not evaluated and the last offset is used; `TZ=` with no space
    after the name, on which v2 panics, takes the rest of the spec as the name.
  - runner-label, mutable-runner-label and ubuntu-slim-limits leave out a matrix value from `include` which later
    `include` entries replace in every job it is added to: with `os: [ubuntu]` and the entries `{version: wrong}`
    and `{version: latest}`, the one job has `version: latest`, as GitHub documents, and `ubuntu-wrong` is not
    checked. v2 checks every value of `include`. Only a key which is not a row is replaced, and a matrix with an
    `exclude` or an expression keeps every value. An entry is added to a combination for sure only when its row
    values have the text and the type of the combination's: with `n: [1]`, an entry with `n: '1'` (a string) may be
    a job of its own, so its values are checked.
  - glob reports the first NUL character of a pattern, "error while scanning glob pattern", and not the others. v2
    reports each one, with the whole pattern quoted in every message: 10,000 escaped NULs (`"\0"`, 20 KB of YAML)
    made 400 MB of messages.
  - invisible-characters quotes the first 40 characters of a longer key in a message, followed by `...`, where it
    names the key of a finding or the key whose value it is in. v2 quotes the whole key in each message: 10,000
    zero width spaces in a 30 KB key (60 KB of YAML) made about 1 GB of messages.
- **The external tools** (step 9):
  - `--changed-since` runs git without the 60 second timeout of v2, as `git_read_command` does.
  - When shellcheck prints something which is not its JSON, the error quotes the parser's message, which is serde's
    (`expected value at line 1 column 1`) where v2 has the text of `encoding/json`
    (`invalid character 'x' looking for beginning of value`); the rest of the message and its `stdout=` are v2's.
  - The runner of the commands starts a thread only once a slot is free (as many as CPUs, like v2's semaphore), and
    the findings of a command join those of its rule when the file is done, so the order does not depend on which
    process ends first; v2 sorts them the same way.
  - On Windows, `exec.LookPath` accepts a command found in the current directory when `PATH` has the same file at an
    absolute path, which it checks with `os.SameFile`; the port compares the canonical paths of the two files.
  - git is looked up as `exec.Command` looks it up in v2, so one found relative to the current directory is not run
    and counts as missing. On Unix the lookup of git checks the permission bits of the file, where Go asks the system
    (`eaccess`), which can differ for an ACL or a file system mounted `noexec`.
- **Several invalid entries of a mapping.** Where v2 checks the entries of a Go map ("rules", "paths", the options
  which are mappings), it reports one of the invalid ones at random. The port reports the first one in the file
  (in key order for the values of an option).
- **`find -exec` and inline `awk` and `sed` run code.** For `untrusted-checkout` and `untrusted-artifact`, `find`
  with `-exec`, `-execdir`, `-ok` or `-okdir` and a program that may run code (`find pr -name '*.sh' -exec sh {} \;`,
  `-exec env sh {} \;`, `-exec sed -f script.sed {} \;`) runs the code it finds. The program is read like a command
  of the script, wrappers and options included. With a checkout or a download in a subdirectory, `find` also counts
  when it looks above it (`find . -exec sh {} \;` reaches the scripts of `pr/`, unless `-maxdepth` stops it), and not
  when the files it finds are only data of a script from elsewhere (`-exec python3 base/check.py {} \;`). Where it
  looks from follows the `cd`, `pushd` and `popd` before it (`cd base && find . -exec sh {} \;` does not reach `pr/`)
  and `$GITHUB_WORKSPACE` in braces. A move that may not happen keeps the directory before it as a place the later
  commands may run in: one in a branch, a subshell or after `&&`, and one whose failure the script handles (`cd base
  || true`, `cd base && make`, `if cd base; then`), unless the handler leaves the script (`cd base || exit 1`); the
  handler after `||` runs in the directory before the move (`cd base || find . -exec sh {} \;` reaches `pr/`). Past
  64 directories that a command may run in, it may run in any directory of the workspace. After
  a `pushd` or `popd` that may not happen, a later `popd` may return to any place the stack may hold. The rule does
  not follow the branches of the script, so a `pushd` and a `popd` in the same branch count as two moves that may not
  happen. An inline `awk` program that starts commands (`system(...)`, `cmd | getline`, `print | cmd`, `|&`) runs
  code too, and so does an inline `sed` program with GNU sed's `e` command or the `e` flag of `s` (`sed -n '1e sh
  ./run.sh' input.txt`, not with `--sandbox`). With a checkout or a download in a subdirectory, the command that such
  a program starts, as far as the program writes it (on several lines too, where awk goes on with the next line), is
  read like a script of its own that starts where the command runs (`system("sh pr/run.sh")`, `system("cd pr &&
  ./run.sh")`). v2 counts neither `find` nor an inline `awk` or `sed` program as running code, so it missed the
  checkout or the artifact that such a step runs.
- **A `cd` out of a checkout.** For `untrusted-checkout` and `untrusted-artifact`, the commands after a `cd` or
  `pushd` into the directory of a checkout or a download run in it while it is one of the places they may run in (see
  the previous item): a `cd ..` or a `popd` out of it ends that, and `cd pr` from `base/` goes to `base/pr`. After a
  move to a directory that is not known (`cd "$DIR"`), the commands run in it once a move named it, as in v2. This
  holds for the commands whose output `untrusted-artifact` sees written to `$GITHUB_ENV`, `$GITHUB_PATH` or
  `$GITHUB_OUTPUT` too (`cat README` after `cd ..` reads no file of the artifact). A path is also read from the
  directories the command may run in, besides the root of the workspace: after `cd base` or with `working-directory:
  base`, `bash ../pr/run.sh` runs a file of `pr/`. v2 keeps every command after a `cd` that names the directory in
  it, so it reported a command that ran elsewhere after the script had left the directory, and reads a path from the
  root of the workspace only, so it missed `../pr/run.sh` run from `base/`.
- **The default working directory.** For `untrusted-checkout` and `untrusted-artifact`, a run step without
  `working-directory` runs in the one of `defaults.run` of its job, or else of the workflow: `make` under `defaults:
  run: working-directory: pr` runs the code of a checkout in `pr/`, and so does a `git checkout` there put the code.
  v2 reads the `working-directory` of the step only, so it missed the code that such a step runs.
- **An action that runs the directory of a checkout.** For `untrusted-checkout`, an action that runs what is in the
  workspace (a build, a linter, an installer) runs the code of a checkout in a subdirectory when the input that says
  where it works names that directory: `context` or `file` of docker/build-push-action (`context: ./pr`),
  `working-directory`, `workdir`, `path`, `package-dir` or `build-root-directory` of the others that have one. A
  `file` of docker/build-push-action below `${{ github.workspace }}` runs a Dockerfile of the workspace with the
  default git context too, as buildx reads a Dockerfile given by an absolute path from the runner. v2 counts such an
  action only after a checkout at the root of the workspace, and docker/build-push-action only with a `context`, so it
  missed `context: ./pr` and `file: ${{ github.workspace }}/pr/Dockerfile`.
- **A guard on the event of the triggering run reads the whole condition.** For `untrusted-checkout` and
  `untrusted-artifact`, a condition that reads `github.event.workflow_run.event` is a guard when the whole condition
  keeps out the events of pull requests: `!(event == 'push')` and `event == 'push' || other` let them through, `event
  == 'push' && other` does not. A comparison with a value that is not a literal, another use of the event and `event
  != 'pull_request'` are guards, as in v2. v2 reads only the comparison the event is in, so a negation or an `||`
  around it hid the use of the artifact.
- **An artifact in the root of the workspace.** For `untrusted-artifact`, one artifact downloaded by name without a
  directory (`actions/download-artifact` with `name:` and no `path:`, the same for dawidd6's unless `name_is_regexp`,
  aochmann's and blablacar's, `gh run download <id> -n <name>` without `-D`), and the artifacts that
  `actions/download-artifact` merges with `merge-multiple: true` without `path:`, land in the root of the workspace, over
  the files there, so a later command anywhere in the workspace that runs code, extracts an archive or reads a file
  into `$GITHUB_ENV` uses it (`bash run.sh`, `npm ci`, a local action, `cat pr_number.txt`), until a checkout at the
  root without `clean: false` cleans the workspace. That checkout may fail before it cleans, so it does not count with
  `continue-on-error`, and a later step that runs after a failure (`if: always()`) may still use the artifact. v2 takes the name of the artifact for its directory, so it missed
  `cat pr_number.txt` after a download of `pr` and reported only `pr/...`.
- **Printed text is no check.** For `untrusted-artifact`, a step validates the data only where its script makes the
  check: the text of a check in a comment (`# grep -E ...`) or in the words of `echo`, `printf`, `:` or `true`
  (`echo 'grep -E'`) is none. v2 takes any match in the text of the script, so such a step hid the use of the
  artifact after it.
- **A use in the step of the download or of a check.** For `untrusted-artifact`, the commands after `gh run download` in
  the same script use the artifact as a later step would (`gh run download ... -D payload; bash payload/run.sh`), unless
  a check of that script before them holds them back; and a step that validates uses the artifact in the commands that
  none of its checks holds back (`bash payload/run.sh; test "$VALUE" -eq 123`), which still makes it a check for the
  steps after it. A check holds a later command back when one of its outcomes ends the script or skips the command
  (`grep -Eq ... || exit 1`, `grep -Eq ... && cmd`, `if grep -Eq ...; then cmd; fi`), or when the command is in the same
  statement after it (`echo "ID=$(grep -E '^[0-9]+$' f)" >> "$GITHUB_ENV"`), or after the call of the function the check
  is in (`check && cmd`, not `cmd; check`, nor a command of the function after a check that lets it go on; a command of
  the function only when the check holds it back at every call of the function, not `check || true; check`), and only a
  command that does not run either when a part of the script that holds the check does not (`if [ -f pr/sums ]; then
  sha256sum -c pr/sums; cmd; fi`, not a `cmd` after the `fi`), not when the script goes on after either outcome (`grep
  -Eq ... || true; cmd`, a check in a pipeline stage before the last without `pipefail`), and not for a command in a
  later stage of the pipeline of the check, which runs beside it whatever its outcome (`grep -Eq ... f | bash
  payload/run.sh`; the output of that pipeline is still what the check lets through, `grep -E ... f | head -n 1 >>
  "$GITHUB_ENV"`, but not what such a stage reads on its own, `grep -qE ... f | cat f >> "$GITHUB_OUTPUT"` or `cat <
  f`). v2 looks only at the steps after the download, and skips a step that validates, so it missed both.
- **A check of an artifact must run.** For `untrusted-artifact`, a step that validates the data holds back a later use
  only when it runs whenever that use runs (no `if:`, only `success()`, `always()` or `!cancelled()`, or the `if:` of
  the download or of the use: the same expression, string literals included, that reads only what stays the same for the
  whole job, not `env`, `steps`, `job`, `hashFiles()` or the properties of `github` that belong to the step:
  `github.action*` and the paths of the files the runner creates for each step, `github.env`, `github.path`,
  `github.output`, `github.state` and `github.step_summary`) and stops the job when it fails (no `continue-on-error`),
  and the use is not one that may run after a failure (`always()`, `failure()` or `cancelled()` in its `if:`, or
  `success()` that is negated, compared or beside `||`, like `!success()`). A check in a `parallel:` group runs beside
  the other steps of the group, so it holds back only the steps after the group, and it is no check of a download in the
  same group, which it may finish before. A check stops the job only when its failure reaches the end of its step: one
  that is not tested under `set -e` (which GitHub's `bash` and `sh` set, and a shell of the step's own like `bash {0}`
  or `bash -l {0}` does not, unless it or the script sets it), not in a stage of a pipeline before the last without
  `pipefail` (which `shell: bash` sets, and a step without `shell:`, which GitHub runs as `bash -e {0}`, does not), and
  not in a substitution whose status is lost (`echo "$(grep ...)"`); `set -e` and `pipefail` are taken with every state
  that the `set` commands before the check may leave (up to `--` or their first operand: `set -- -e` sets the positional
  parameters), so a `set +e` in a branch that may run (`if [ -f x ]; then set +e; fi`) or in a function counts, and so
  does one that the function of the check runs at its call before the check (`audit() { set +e; sha256sum -c pr/sums; :;
  }`); one that nothing runs after; one on the left of `&&` when nothing runs after the list (`grep ... && echo ok`, not
  `grep ... && :; :`); and one whose failure the script handles (`sha256sum -c pr/sums || true`, `if grep -qE ... ; then
  ...; fi`) only when the commands that run after one of its outcomes leave with a failure (`|| exit 1`, `if ! ...; then
  exit 1; fi`, and `if grep -qE '[^0-9]' id; then exit 1; fi`, as the rule cannot tell which outcome of a pattern is the
  bad data), not because an `exit 1` is elsewhere in the script; an `exit` without a status leaves with the status of
  the command before it, so `grep -qE ... || exit` fails and `grep -qE ... && exit` does not. A check in a function runs
  at each call of the function after its declaration, and the call ends as the body does (`check || exit 1`, a `return
  1` in the body is the status of the call); a check in a function that is not called is none; one in a function with
  more ways to be called than the rule follows (64, or 8 functions deep) does not stop the step, and holds back no
  command of a function. A check, or the call of its function, in a part of the script that may not run (a branch of an
  `if` or a `case`, the right of `&&` or `||`, the body of a loop) stops the step only when the step also fails when
  that part does not run (`if [ -f sums ]; then sha256sum -c sums; else exit 1; fi`, or `cd pr && sha256sum -c sums` at
  the end of the script, not `if false; then check; fi`). A download step that validates (`gh run download ...` and a
  check after it in the same script) is such a check for the steps after it; a check before the download looked at what
  was there before, and is none. v2 takes any step that validates for a check, and skips a download step that validates,
  so a skipped check (`if: false`), one beside the use or the download, or one that swallows its failure hid the use of
  the artifact after it.
- **Workflows with the same name.** For `untrusted-checkout` and `untrusted-artifact`, a `workflow_run` that waits
  for a name waits for every workflow of the project with that name, so the name counts as started only by trusted
  events (or only by pull requests) when each of them is. v2 keeps the facts of the last file
  in the order of the directory, so a workflow named like a `pull_request` workflow and sorted after it hid the
  `workflow_run` workflows that wait for that name.
- **A permission check that exits with success is no gate.** For `untrusted-checkout`, an `actions/github-script`
  step that checks the permission of the user is a gate when it throws, calls `setFailed` or calls `process.exit`
  with a status that may not be 0. v2 takes any `process.exit` for a failure, so `process.exit(0)`, which lets the
  job go on, hid the checkout after it.
- **A permission check in a comment is no gate.** For `untrusted-checkout`, the script of an `actions/github-script`
  step is read without its JavaScript comments for the call that checks the permission and for the failure, so a
  check that was commented out (`// const { data } = await github.rest.repos.getCollaboratorPermissionLevel(...)`)
  does not make the step a gate. v2 reads the comments too, so such a script hid the checkout after it.
- **A failed check in a local action does not stop a caller that continues on error.** For `untrusted-checkout`, a
  permission check that fails in a local composite action stops the job, so what the action checked out before or
  beside the check runs only in the steps of the caller that run after a failure. When the step that calls the
  action has `continue-on-error` that is true, or an expression that may be, the later steps of the caller run
  whoever started the job, and the checkout is reported as one that no check holds back. v2 does not look at the
  calling step, so `continue-on-error: true` on it hid the checkout of the action.
- **A check in the background must be waited for.** For `untrusted-artifact` and `untrusted-checkout`, a check with
  `background: true` (or a `background:` expression) runs while the job goes on with the next steps, so it holds
  back only the steps after a `wait-all`, or a `wait` that names its ID, that comes after it, and not when a `cancel`
  that may stop it comes before that wait. A wait that may be skipped waits for nothing: one with an `if:` other than
  `success()`, `always()`, `!cancelled()` or `true` (`if: ${{ false }}`) does not count. This holds for a check of an artifact, a permission check in the job, one
  in a job that the job needs (where a check that is never waited for may still run when that job ends), and one in a
  local composite action (which fails the step that calls it only when the action waits for it). A download of an
  artifact in the background may still write its files while the next steps run: a check counts only when it starts
  after a wait for the download, and a checkout at the root cleans the files of the artifact away only when it does.
  v2 does not look at `background:`, so a background check hid the use of the artifact or the checkout after it.
- **`lookup-only` does not stop a cache of credentials from being saved.** For `cache-poisoning` with the option
  pedantic, a step of `actions/cache` or `actions/cache/save` whose `path` holds credentials is reported when it has
  `lookup-only: true` too. The input only skips the download: after a miss of the key, the post step of
  `actions/cache` still saves the path, and `actions/cache/save` does not read it. v2 skipped such a step.
- **The group that `concurrency-limits` suggests differs from the groups of the jobs in any case.** GitHub compares
  the names of concurrency groups ignoring case, so the group that the advice for a scheduled or manual workflow
  names skips a group of a job that differs from it only in case (`${{ github.workflow }}-WORKFLOW`). v2 compared
  them with case, and suggested a group in which a job would wait for its own workflow run. The group suggested for
  a workflow of pull requests, or for one that calls reusable workflows, skips the groups of the jobs too, with
  `-workflow` at its end; v2 suggested it even when a job already used it. The expressions in the groups are
  compared by their syntax trees, so a job group written with other spacing
  (`${{github.event.pull_request.number||github.ref}}`) or with an index for a property (`${{ github['workflow'] }}`)
  is skipped too; v2 only evened out the spaces next to `${{` and `}}`. `${{ github.workflow }}` is compared as the
  `name:` of the workflow when it has one, so in a workflow named `Deploy` a job with the literal group `deploy` gets
  `${{ github.workflow }}-workflow`; v2 suggested `${{ github.workflow }}`, the group of that job.
- **`concurrency-limits` knows the branch of a push.** It decides whether a workflow releases something in the
  scenarios of `concurrency-cancels-release`, which know the ref of each branch of the `branches:` filter of a push.
  A workflow of `push: branches: [main]` whose `docker/build-push-action` has `push: ${{ github.ref ==
  'refs/heads/main' }}` gets the advice of a release, `cancel-in-progress: false`. v2 did not know the ref in
  `concurrency-limits`, so it advised `cancel-in-progress: true`, which `concurrency-cancels-release` then reported.
- **A ref that a group only tests does not make the group one per ref.** `concurrency-cancels-release` lets a tag push,
  a release or a manual run replace a run for the same ref when the group has the ref, the ref name or the commit (or,
  for a release or a manual run, the release or an input). Only a reference whose value is in the group counts now: one
  written in it, in an operand of `||` or `&&` that can be its value, or in an argument of `format()`, `join()` or
  `toJSON()`. The left operand of `&&` is only a test, as its value is falsy when it is the result, and an operand
  behind a literal that decides the result (`false && github.ref`, `'all' || github.ref`) is never the value.
  `release-${{ startsWith(github.ref, 'refs/tags/') }}` is `release-true` and `release-${{ github.ref && 'publish' }}`
  is `release-publish` for every tag, so with `cancel-in-progress: true` they are reported. v2 counted any reference in
  the group. `concurrency-cancels-prs` and `duplicate-triggers` count the same references: `ci-${{
  github.event.pull_request.number && 'pr' }}` is `ci-pr` for every pull request, so it is reported, and `${{
  github.head_ref && 'pr' || github.ref_name }}` is `pr` for a pull request and the branch for the push, so it does not
  keep the two runs of a commit to one. v2 took any pull request value in the group, or a group that read both
  `github.head_ref` and `github.ref_name`, for one that does.
- **A push without filters runs for branches and for tags.** `concurrency-cancels-release` and `concurrency-limits`
  look at such a push once for a branch and once for a tag (a push with only `branches-ignore` or only
  `tags-ignore` for one kind), so the ref type is known: a `docker/build-push-action` with `push: ${{
  github.ref_type == 'tag' }}` in an `on: push` workflow is a release, and `cancel-in-progress: true` with a group
  shared by all refs is reported. v2 looked at one push of an unknown ref, in which the condition was unknown, so it
  did not see the release and `concurrency-limits` advised `cancel-in-progress: true`. With filters of both kinds,
  each kind follows its own filter, as on GitHub: `branches: [main]` with `tags-ignore: [wip]` runs for the tags
  other than `wip` too, and `branches-ignore: [wip]` with `tags: ['v*']` for the branches other than `wip`. v2 looked
  only at the branches of the first and only at the tags of the second.
- **An export to a registry in `outputs` is a release.** `concurrency-cancels-release` and `concurrency-limits` take a
  `docker/build-push-action` whose `outputs` has a line with `type=registry`, or with `type=image` and `push=true`, for
  a publish, as they take `push: true`, the shorthand for `type=registry`. An expression in `push=` is evaluated as the
  `push` input is, and a comma in it does not end the option (`push=${{ startsWith(github.ref, 'refs/heads/') }}`). One
  that picks the type is not known, so it does not count. A local export (`type=docker`, `type=local`, `type=tar`,
  `type=image` without `push=true`, a path) is not a publish. v2 only looked at `push`, so `concurrency-limits` advised
  `cancel-in-progress: true` for a workflow that pushes an image through `outputs` and `concurrency-cancels-release` did
  not report the release that setting cancels.
- **An export to a registry in `outputs` is a release.** `concurrency-cancels-release` and `concurrency-limits`
  take a `docker/build-push-action` whose `outputs` has a line with `type=registry`, or with `type=image` and
  `push=true`, for a publish, as they take `push: true`, the shorthand for `type=registry`. An expression in `push=`
  is evaluated as the `push` input is, and one that picks the type is not known, so it does not count. A local
  export (`type=docker`, `type=local`, `type=tar`, `type=image` without `push=true`, a path) is not a publish. v2
  only looked at `push`, so `concurrency-limits` advised `cancel-in-progress: true` for a workflow that pushes an
  image through `outputs` and `concurrency-cancels-release` did not report the release that setting cancels.
- **A check of a value in JavaScript must come before the call.** For `command-injection` in `actions/github-script`, a
  test of the value with an anchored regular expression (`/^[a-z0-9-]+$/.test(x)`, `x.match(/^...$/)`) holds back only
  the calls that run only when it passes: the calls after an `if` whose statement leaves when it fails
  (`if (!re.test(x)) throw ...`, or a block with `return` or `process.exit(...)` at its top, also when `||` joins other
  terms to it, or through a constant that holds its result: `const ok = re.test(x); if (!ok) return`), the statement of
  an `if` whose condition needs it (`if (re.test(x) && y) {...}`), the right of `re.test(x) && ...`, and the calls after
  `re.test(x) || process.exit(1)`. Such a check holds back only the rest of the block it is in (the script, a function
  body, the block of a `try`), so one in a function that is not called, in an `if` or a loop that may be skipped, in a
  `case` of a `switch`, or one whose `throw` a `try` catches, does not count for a call after that block. A test that is
  a statement of its own, one in a comment, one whose result a constant holds that nothing checks, or one whose failure
  only warns does not count. v2 took any such test anywhere in the script, so a check after the call, or one whose
  result was thrown away or not acted on, hid the call. The pattern must also allow only harmless characters, as a
  validating pattern of bash must: every alternative at its top is anchored at both ends, and its classes, read with the
  escapes of JavaScript (`\d`, `\w`, `\-`), allow no character outside letters, digits and `_-./:+@,=`, so `/^[0-z]+$/`
  (which allows `;`), `/^.+$/` and `/^a|b$/` do not count. Nor does a pattern with the flag `m`, whose `^` and `$` match
  at each line, or `v`. v2 took any pattern that started with `^` and ended with `$`.
- **Variables of the environment in pwsh and cmd.** For `github-env`, a line of `pwsh`, `powershell` or `cmd` that
  writes `$env:NAME`, `${env:NAME}` or `%NAME%` to `$GITHUB_ENV` or `$GITHUB_PATH` is judged by the `env:` value of
  the variable, so one that holds an outsider's input (`${{ github.event.comment.body }}`) is reported whatever the
  trigger, as for bash. A variable the script sets or checks with a pattern before the write, or one in single quotes
  or escaped, stays a value that is not a literal. v2 took every variable of these shells for a value that is not a
  literal, which only `pull_request_target` and `workflow_run` report.
- **errexit at a bare test.** For the rules that follow a value through a bash script (`github-env`,
  `command-injection`, `argument-injection`, `output-clobbering`), a bare test such as `[[ "$V" =~ ^[a-z]+$ ]]`
  stops the script only when errexit is on where it runs: the last `set` before it that names the option decides
  (`set +xe` and `set -x +e` turn it off, as do `set +e` and `set +o errexit`; one in a branch only turns it off),
  and the default of the shell when there is none. v2 took the default of the shell when it was on and missed
  combined flags such as `set +xe`, so the test still validated the value.
- **A range in a set of characters allows what lies between its ends.** For the rules that follow a value
  through a bash script, a set that cuts a value down (`tr -cd SET`, `sed 's/[^SET]//g'`, `${v//[^SET]/}`) or a
  bracket of a validating pattern (`[[ "$v" =~ ^[SET]+$ ]]`) is safe only when every character its ranges allow is
  harmless, so `0-z` (which allows `;`, `<` and `` ` ``) or `+-=` does not make the value safe. v2 checked only the
  characters that spell the set, so such a range hid the injection.
- **The replacement of a set that cuts a value down.** For the same rules, `sed 's/[^SET]/REPL/g'`, `tr -c SET
  REPL` and `${v//[^SET]/REPL}` make a value safe only when the replacement is as harmless as the kept characters:
  `sed 's/[^a-z]/;/g'` keeps every `;` of a comment for `eval`, `tr -c 'a-z' '.'` writes dots to `$GITHUB_PATH`,
  and `sed 's/[^a-z]/=/g'` leaves a second line `NAME=value` in `$GITHUB_ENV`. Deleting the rest, or replacing it
  with `-`, stays safe. v2 checked the replacement for a newline (and sed's for `&`) only.
- **The whole script of sed.** For the same rules, a sed script that cuts a value down to a set is judged as a
  whole, with all its `-e` and `--expression` parts in order: after `s/[^SET]/REPL/g` (on every line, with no number
  before `g`) only `d`, `p`, `q` and substitutions or `y` that write characters of the set may follow, and before it
  nothing may print the line. `sed 's/[^a-z]/-/g;s/x/;/g'` turns a comment `truexid` into `true;id` for `eval`, and
  so do `-e 's/[^a-z]/-/g' -e 's/x/;/g'`, `N`, `1s/[^a-z]//g` and a script read with `-f`. v2 trusted the script when
  any part of it was such a whitelist, and read only the first `-e` part.
- **A sed script that takes the newlines out.** For the same rules, sed removes the newlines of a value only when it
  sees all of them, with `-z` or after `:a;N;$!ba` (also as `-e` parts), and the rest of the script replaces every one
  of them (`s/\n/ /g`, or `\s` or `[[:space:]]` for `\n`) with nothing after it that writes one back and a replacement
  that does not copy the match. `sed -z 's/\n/&/g'` writes every newline back, as does `\0`. `sed -z 's/\n/ /'` replaces
  only the first, `s/\n/ /2g` all but the first, `sed 'N;s/\n/ /'` joins pairs of lines, and `s/\r\n//g` leaves a
  newline that has no return before it. v2 trusted a script when any of its parts held such a substitution and the
  script had `-z` or an `N` anywhere, and refused `s/[[:space:]]\+/ /g`.
- **A parameter expansion that takes the newlines out.** For the same rules, `${v//PATTERN/}` removes the newlines of a
  value only when the pattern matches each of them on its own: `$'\n'`, or a bracket expression that holds it
  (`[$'\n\r']`, `[[:space:]]`). `${v//$'\r'/}` removes only the returns, `${v//$'\r\n'/}` leaves a newline that has no
  return before it, and `${v/$'\n'/}` replaces only the first. v2 trusted any pattern that held `$'\n'`, `$'\r'`,
  `[[:space:]]` or `[[:cntrl:]]`, and refused `[$'\n\r']`.
- **The anchors of a validating pattern with alternatives.** For the same rules, `^` and `$` bind to the alternatives
  at the top of a pattern, so `[[ "$v" =~ ^abc|xyz$ ]]` lets `abc;id` through. Such a pattern validates the value
  only when every alternative is anchored at both ends (`^abc$|^xyz$`) or the alternatives are in one anchored group
  (`^(abc|xyz)$`). v2 took the first `^` and the last `$` for the anchors of the whole pattern, and refused
  `^abc$|^xyz$`.
- **A stage after the one that cuts a value down for a shell.** For `command-injection`, a `sed` or `tr` after the stage
  that cuts a value down to a set keeps it safe only when it writes nothing outside the set: `tr -cd a-z | sed
  's/x/;/g'` and `tr -cd a-z | tr x ';'` turn a comment `truexid` into `true;id`, whether the result goes to `eval` or
  is piped into `bash`. v2 let such a stage write any character but a newline, and did not look at a `sed` or `tr`
  between the cut and a shell at all.
- **sed cuts down each line, not the newlines between them.** For `command-injection`, `sed 's/[^SET]//g'` makes a value
  safe only with `-z` (`--null-data`), which reads the whole input as one line: without it each line is cut down but the
  newlines stay, and a newline ends a command, so a comment of `ok` and `id` on two lines runs `id` in `eval "echo $V"`.
  `tr -cd SET` and `${v//[^SET]/}` remove the newlines with the rest. v2 trusted the sed of each line.
- **A gate of `output-clobbering` must keep the user out.** A step is skipped only when its `if:` or the job's lets
  through only trusted users: a trusted `author_association`, an actor or a login compared with a constant (with
  `==`, or found in a `fromJSON` array), a label, or a pull request from the repository itself, following the
  polarity of the expression (`!=`, `!` and a side of `||` that does not hold let everyone through). In the script,
  only the writes after a check that leaves unless the permission, the association or the login of the user is a
  trusted value (`[[ "$PERM" == admin ]] || exit 1`, an `if` or a `case` that exits) are skipped. v2 skipped the
  whole step when a condition named such a field at all (`github.actor != 'dependabot[bot]'`) or the script named
  the permission API, even when it only printed the permission.
- **A direct read next to a substitution that makes the same variable safe.** For the rules that follow a value
  through a bash script, a word that reads a variable itself and also through a substitution that makes it safe
  (`eval "echo $BODY $(printf '%q' "$BODY")"`, `$(echo "$BODY" | tr -cd 'a-z')`) is judged by the direct read. v2
  took the variables of the substitution away from those the word reads by name, so the direct read went unreported.
- **An expression next to a nested substitution that makes it safe.** For `github-env` and `output-clobbering`, a `${{
  }}` expression inside a substitution that makes it safe is set aside once, by its place in the script. In `"X=${{ x
  }}$(echo "$(echo '${{ x }}')" | tr -d '\n')"` the words of both the outer and the inner `echo` hold the nested one,
  and v2, which set expressions aside by their text, once for each word, also set aside the one read directly, so the
  write went unreported.
- **A one-line input written as a whole line of `$GITHUB_OUTPUT`.** For `output-clobbering`, a title, a branch
  name or another input without line breaks that is written with nothing constant in front of it (`echo "$TITLE" >>
  "$GITHUB_OUTPUT"`) is reported: one line is a record already, so an issue titled `approved=true` sets the output
  `approved`. v2 dropped every input that cannot hold a line break, even there.
- **A delimiter closed by the command that opened it.** For `output-clobbering`, a `printf` (or `echo -e`) that
  writes the opener of a multi-line record, its value and the closer (`printf 'x<<%s\n%s\n%s\n' "$d" "$BODY"
  "$d"`) closes the record, so a later record with an outsider's value is reported, as are the records the same
  command writes after the closer. v2 kept the record open after such a command, so with a random delimiter it
  reported nothing written after it.
- **A stage that writes the newlines back.** For `output-clobbering`, a stage of a pipeline that removes the newlines of
  a record (`tr -d '\n'`, `head -n 1`) keeps it from adding records only when every stage after it keeps them out, as
  for the rules that follow a value into a shell or `$GITHUB_ENV`: `echo "body=$BODY" | tr -d '\n' | sed 's/X/\n/g'`
  turns a comment `helloXapproved=true` into a record that sets `approved`. Only `head`, `tail`, `sort`, `uniq`, `wc`,
  `rev`, `tee`, `cut` and a `tr` or a plain `s/old/new/` of `sed` that cannot write a newline keep them out; another
  command that passes its input on (`cat`, `awk`, `jq`, ...) after the cut makes the record count again. v2 stopped
  following the value at the first stage that removes the newlines.
- **A mask that may not run.** For the pedantic finding of `unredacted-secrets`, `echo "::add-mask::$KEY"` in a branch
  of `if` or `case`, a loop, a function or after `&&` makes `$KEY` safe only for the commands after it in the same
  branch: `if false; then echo "::add-mask::$KEY"; fi; echo "$KEY"` prints the value in clear text. v2 took every mask
  for one that ran, wherever it was.
- **A quoted `shell` key in the options of `child_process`.** For `command-injection` in `actions/github-script`,
  `{ "shell": true }` and `{ 'shell': '/bin/bash' }` turn on the shell of `spawn`, `execFile` and their sync forms,
  as the bare key does. v2 read only the bare key, so a quoted one hid the call.
- **A download or an extraction in a `parallel` group.** `local-action-checkout` takes an artifact download or an
  archive extraction in a `parallel:` group as filling the workspace for the steps after the group, so a later
  `uses: ./path` outside `.github/` is not reported. v2 looks at the group step only, not at the steps in it, and
  reports such a use as one before any checkout.
- **A `#` in a plain value which a fix edits.** The fixes which edit a `uses:` or image value in place (the pin fixes
  of `unpinned-uses` and `unpinned-images`, and `missing-version-comment`) read a plain value up to white space, as
  YAML does: `uses: o/r@v1#v1` names the tag `v1#v1`. v2 stops at the first `#`, so its safe pin fix resolved `v1`
  and wrote `o/r@<sha>#v1`, which names no commit and breaks the workflow. The `immutable-release` policy of
  `unpinned-uses` reads the value of a finding the same way; v2 looked up the release `v1` for
  `o/r@v1#v1` and dropped the finding when that release was immutable, though the tag `v1#v1` can still move.
- **A quote written twice in a single-quoted `uses:` value.** The `immutable-release` policy of `unpinned-uses`
  reads `uses: 'o/r@v1.2.3''x'` as YAML does, the tag `v1.2.3'x`. v2 stopped at the first quote, looked up the
  release `v1.2.3` and dropped the finding when that release was immutable, though the tag `v1.2.3'x` can still move.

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
- **A second byte order mark.** yaml.v4's scanner skips a U+FEFF at the start of a line, but it checks the first
  three bytes of its buffer instead of the ones at its position. After the mark which the reader drops, a file which
  starts with a second one has that mark skipped (moving the columns of the first line by one) and then loses the
  first character of the lines after it while the buffer still starts with the mark: `\ufeff\ufeff\nab: 1` has the key
  `b`. The port drops a second mark at the start of the text, with the first one, and nothing else.

On Windows, go-runewidth takes East Asian widths from the code page of the console; the port takes the default
widths there, so the `^~~~` indicator of ambiguous-width characters can be shorter than in v2 on a CJK console.
A YAML syntax error in a config file reads `go-yaml load error at L1.C4: <message>` in the port; v2 also names the
stage and the context of libyaml, and the range from the context mark, as in `go-yaml load error in scanner (while
scanning a quoted scalar) at L1.C4-L2.C1: <message>`. jactionlint-yaml does not keep them. The same goes for an
`actions.lock` which is not valid YAML (`the lock file is not valid YAML: go-yaml load error at L3.C1: ...`), but
for the error of the reader (bytes which are not UTF-8), which has no position and reads as in v2.

An alias (`*a`) in `actions.lock` is read as the node it names: the YAML tree of the port resolves aliases. v2 sees
the alias node and reports that the entry has the wrong shape (for the list of a workflow, `the actions of the
workflow "..." must be a list of "owner/repo@ref"`); the port reads the list. `gh actions-lock` writes no aliases.

## What v3 drops

- **The Go library.** `github.com/jdx/jactionlint/v2` has no v3 successor. This replaces the "Go library" section
  of [v3.md](../v3.md): there is no package split to do, because the Go code is gone. A Rust library API, if
  any, is a later decision; until then everything in the crates is internal and may change.
- **Developer tools that nothing runs automatically**, deleted with the Go code and not ported yet:

  | v2 | Why it is not ported yet | Until it is |
  | --- | --- | --- |
  | `scripts/zizmor-diff` (`mise run zizmor-diff`) | A harness that compares jactionlint with zizmor on a corpus of local clones; the figures of [the measurements](./zizmor-measurements.md) come from it, and no CI job runs it | Its inputs (`mapping.json`, `corpus.txt`, `pedantic.yaml`) stay; run the harness from a v2 checkout with a v3 binary as `--jactionlint` |
  | `scripts/fix-corpus` | Applies the fixes to a corpus of real workflows and checks that the result is valid and stable; run by hand only | `tests/fix_golden.rs` and the fix tests of every rule; run it from a v2 checkout |
  | `fuzz/` and its corpus | Go native fuzzing of the parsers; to be redone with cargo-fuzz, whose corpus format differs | The differential tests of the parsers (`syntax_differential.rs`, `runscript_differential.rs`) and the 115,000 broken YAML files they were checked on |
  | `mise run cov`, `mise run bench`, `TestScalingBudget` | Go coverage, Go benchmarks and a timing budget of the Go linter | `cargo llvm-cov` and criterion when they are needed |
  | `internal/toolcmd` | Only `fix-corpus` and `zizmor-diff` used it | Goes with them |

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
| GoReleaser, release-please `go` | a release workflow like the one of mr-boxington, called by release-plz | done: release-v3.yaml, see [The release of v3](#the-release-of-v3) |
| `go generate` and the generators in `scripts/` | `crates/xtask` (`cargo xtask`, `publish = false`) | done, see [Generated data](#generated-data) |

## Crates

The port is a Cargo workspace with one crate per step of the port, so that a change to a rule does not rebuild the
parsers, and so that the dependency order of the port is the dependency order of the code.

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
| `jactionlint-dependabot` | Dependabot configuration and `actions.lock` (the metadata of actions is read by `jactionlint_workflow::parse_action` and `jactionlint_rules::support::action_metadata`) | 10 |
| `jactionlint-fix` | the helpers of fixes (diff, YAML scalars, `srcDoc`, verify, plan and apply); the passes of `--fix` and `update` need the linter and live in `jactionlint::linter::{fix, update}` | 11 |
| `jactionlint-github` | online checks and their clients | 12 |
| `jactionlint-runner` | `jactionlint run` | 13 |
| `jactionlint-wasm` | the playground in WebAssembly (`publish = false`) | 14 |
| `xtask` | the tools of the repository: the generators of the data tables, the rules page, the schemas and `check-checks` (`publish = false`; `cargo xtask help` lists them) | 6, the switch |

Builds go through [mbx](https://github.com/jdx/mr-boxington), the `cargo` wrapper that mise.toml configures, as in
the other Rust projects of the maintainer. Rust itself comes from rustup.

## Publishing

Every crate is published to crates.io, because `cargo install jactionlint` needs its dependencies there. Publishing
uses trusted publishing only: `.github/workflows/release-plz.yaml` exchanges the OIDC token of the run for a
short-lived crates.io token, and each crate has a Trusted Publisher on crates.io naming this repository and that
file. No registry token is stored anywhere.

Versions come in two tiers (see release-plz.toml). `jactionlint` continues the version of the Go releases: v3 starts
at 3.0.0, after the 3.0.0-alpha.N pre-releases of the port. The other crates are internals with no stability promise
and share one 0.x version.

Releases work as in mr-boxington. On every push to main, release-plz opens or updates a release pull request that
bumps the versions and writes `crates/*/CHANGELOG.md`; auto-merge-release.yaml merges it. Merging it publishes the
new versions, tags `jactionlint` as `vX.Y.Z` and the internal crates as `<crate>-vX.Y.Z`, and drafts the GitHub
release of `jactionlint`, which becomes "Latest". communique rewrites the notes of the draft from the commits since the
previous `v*` tag, a sponsor section is appended, and release-v3.yaml attaches the binaries, the packslip, the
wheels and the cask before the workflow publishes it. A communique failure keeps the release-plz notes and does not
stop the release. [The release of v3](#the-release-of-v3) lists what is built.

Until the switch, v2 was released from Go by release-please, which owned the `v*` tags, "Latest" and CHANGELOG.md,
while the port released `jactionlint-v3.0.0-alpha.N` pre-releases. release-please excluded `crates/` from v2, and a
commit of the port that also changed a root file of the workspace counted for v2 too. Both are gone with
release-please: the root CHANGELOG.md keeps the history of v1 and v2, and release-plz writes the changelog of v3.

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

Secrets of the repository used by release-plz.yaml:

- `RELEASE_PLZ_TOKEN`: a token with `contents: write` and `pull-requests: write`. Release pull requests made with the
  token of the run would not run CI, and communique cannot find a draft release by its tag with that token.
- `ANTHROPIC_API_KEY`: for communique.

No crates.io token is stored: the token comes from OIDC.

## Order of work

The Go code was about 139,000 lines without tests. The port followed the dependency order, from the leaves up:

| Step | Go files | Go lines | Status |
| --- | --- | ---: | --- |
| 1. YAML node tree | (yaml.v4) | | done |
| 2. AST and workflow parser | `ast.go`, `parse.go`, `scalar_map.go`, `source_offsets.go`, `comments.go` | 4,000 | parser done (`jactionlint-workflow`, all syntax-check goldens but the one of inline ignores match); the comment index and the caches of `String` are left |
| 3. Expressions: lexer, parser, types, type checker | `expr*.go` | 4,000 | done (`jactionlint-expr`, every case of the Go tests); `expr_literal.go`, `expr_scan.go`, `expr_cache.go` and the availability tables wait for step 7 |
| 4. Output formats | `error.go`, `format*.go`, `diagnostic.go` | 2,500 | done (`jactionlint::format`, `jactionlint::diagnostic`): every native format prints the bytes of v2 on the findings of v2 for the examples and errors of testdata; templates are Tera. `tests/format_golden.rs` covers testdata/format, printed from the port's own linting but for the SARIF template, which waits for every rule |
| 5. Config, profiles, rule registry, ignores, baseline | `config*.go`, `rule_registry.go`, `rule_id.go`, `select.go`, `inline_ignore.go`, `baseline.go`, `zizmor_ignore.go` | 4,400 | done (`jactionlint-config`, with the comment index of `comments.go` in `jactionlint-workflow`); `rule_id.go` is a rule and goes with step 8; what needs the linter (`ignoreRun`, `WriteBaseline`, `MigrateIgnores`, the baseline results) waits for step 7 |
| 6. Generated data | `popular_actions.go`, `all_webhooks.go`, `availability.go`, `event_payloads.go`, `runner_label*.go`, `fix_permissions_table.go`, `facts*.go` and their generators in `scripts/` | 9,200 | done (`jactionlint-data`, with the types and the schema of the facts; `fix_permissions_table.go` came with step 11). The generators are ported to `crates/xtask` and write the same bytes as the Go ones, see [Generated data](#generated-data) |
| 7. Linter, project discovery, the command line | `linter*.go`, `project.go`, `command*.go`, `process.go`, `pass.go`, `explain.go`, `completion.go`, the export of `facts.go` | 3,500 | done (`jactionlint::linter`, `jactionlint::cli`, `jactionlint::project`; the rule interface in `jactionlint-rules`, with `env-var` as the example): every option parses like v2 (`--fix`, `--diff` and `update` came with step 11). `process.go` (the external commands) is done with shellcheck and pyflakes in step 9; `checkSourceRules` and `finishRequiredChecksRun` are done with their rules (the workflow family, step 8), the shared findings of reusable workflows wait for theirs; `expr_literal.go`, `expr_scan.go` and `expr_cache.go` are in `jactionlint_rules::support` (step 8a), since several families use them |
| 8. Rules, in families (one pull request per family) | `rule_*.go` | 37,500 | the shared support done (step 8a, `jactionlint_rules::support`), with the plan of the families in [The families of rules](#the-families-of-rules); every family done (`env-var`, untrusted, triggers, actions, workflow, taint, scripts, permissions and expression); what waits for steps 9 to 12 is listed with each family |
| 9. Shell and taint analysis | `shell_scan.go`, `script_*.go`, `run_script.go`, `untrusted_*.go`, `template_injection.go`, `internal/runscript` | 5,700 + | shell parser done (`jactionlint_shell::syntax`), `internal/runscript` done (`jactionlint_shell::runscript`), `run_script.go` and `script_cache.go` done (`support::run_context`); the other files go with the rule families that use them; **done** with `process.go` and `external_tools.go` (`jactionlint_rules::external`: the runner of the commands, go-shellwords, the statuses and notes of the tools), the rules shellcheck, pyflakes (with `--ruff`) and github-script-syntax, the options `--shellcheck`, `--pyflakes`, `--ruff` and `--shellcheck-rcfile`, and `changed_since.go` with `--changed-since` (`jactionlint::linter::changed_since`; `git_command.go` is `jactionlint_workflow::git`). Their tests run when the tool is installed and are skipped otherwise, as in Go. `TestToolScriptsAreCountedOncePerFile`, which needs `--fix` (it lints a file again; `ExternalTools::record` counts the scripts of a path once), came with step 11 |
| 10. Dependabot, action metadata, actions.lock | `dependabot*.go`, `action_*.go`, `actions_lock*.go` | 4,800 | done, see [Dependabot and actions.lock](#dependabot-and-actionslock): `jactionlint-dependabot` (the parser, its tree and the lock file), the five Dependabot rules and `actions-lock` in `jactionlint-rules`, the checks of the linter; the metadata of actions was ported with the actions family. `dependabot_fix.go` and `actions_lock_fix.go` came with step 11; the drift of the lock file (`actions-lock-drift`) is done with step 12 |
| 11. Fixes and `update` | `fix*.go`, `update*.go` | 4,000 | done, see [Fixes and `update`](#fixes-and-update): the helpers in `jactionlint-fix`, the fix of every rule, `--fix`, `--diff` and `jactionlint update` in `jactionlint` |
| 12. Online checks | `github_*.go`, `registry_*.go`, `online*.go` | 7,400 | done (`jactionlint-github`, the nine online rules, the online parts of the families, the pin fixes, `--online`, `JACTIONLINT_ONLINE`, `--online-report` and `--suggest-timeouts`, and the online part of unmatched-branch-filter), see [The online checks](#the-online-checks) |
| 13. `jactionlint run` | `internal/runner` | 10,700 | ported in `jactionlint-runner` on `rust/s11-run`: the engine, the actions, the containers, the shims, `jactionlint run` and `jactionlint cache`, see [`jactionlint run`](#jactionlint-run) |
| 14. Playground (wasm), release, Docker, Homebrew, action.yml | `playground/`, `.goreleaser.yaml`, `Dockerfile` | | done: built beside v2 on `rust/s12-release`, and the release since `rust/s13-switch`, see [The release of v3](#the-release-of-v3) and [The switch to Rust](#the-switch-to-rust) |

The golden harness covers steps 2 to 9. Steps 10 to 13 have golden files of their own (`testdata/fix`,
`testdata/nofix`, `testdata/online`, `testdata/format`, `testdata/actions_lock`, ...), and each step adds a harness
for its directory the same way. `testdata/ok` (files with no finding) joins the harness once the default rules are
ported.

Every step is done and every gaps list is empty, so v3 switched the release to Rust and deleted the Go code.

## The release of v3

Step 14 built what GoReleaser built for v2, from the Rust crates, first for the `jactionlint-v*` pre-releases beside
v2, and since [the switch](#the-switch-to-rust) for the `v*` releases. A user of v2 gets the same assets under the same
names:

| v2 (Go) | v3 (Rust) |
| --- | --- |
| release.yaml ran GoReleaser on a `v*.*.*` tag: archives for 11 platforms, `jactionlint_VERSION_checksums.txt` | release-v3.yaml, which the `upload-assets` job of release-plz.yaml calls with the tag of `jactionlint` before it publishes the draft, as mr-boxington does. The same 11 archives, by the same names (`jactionlint_VERSION_OS_ARCH.tar.gz`, `.zip` for Windows), with the same files (README.md, LICENSE.txt, NOTICE.md, CONTRIBUTING.md, `docs/*.md`, the man page) and the same checksums file. Linux is static (musl) and built by cross, as FreeBSD is; macOS and Windows build natively, Windows with the C runtime linked in (`+crt-static` in .cargo/config.toml); the macOS binaries are signed and notarized |
| a packslip of the archives | the same action, with the tag and the commit, which attests the archives |
| `installedFrom` by `-ldflags -X` | `JACTIONLINT_INSTALLED_FROM` at build time (`option_env!`): "installed by downloading from release page", or "installed from PyPI" for the binary of a wheel, which the build job builds a second time |
| wheels by go-to-wheel, published to PyPI by the `pypi` job of release.yaml | `scripts/binary-to-wheel.py` puts those binaries into wheels of the same layout and platforms (macOS is tagged 10.12 and 11.0, Rust's minimums), the `wheels` job installs one, and the `pypi` job of release-plz.yaml publishes them with trusted publishing, in the environment `pypi`. It never publishes a pre-release |
| Dockerfile (Go), `ghcr.io/jdx/jactionlint:X.Y.Z` and `:latest` | Dockerfile: the same image (alpine, shellcheck, pyflakes, user guest) with the binary built from the crates, or with `--build-arg BINARY=prebuilt` taken from the context (`linux_amd64/jactionlint`, `linux_arm64/jactionlint`), which the release does. It pushes `X.Y.Z` and `latest`, but `latest` never for a pre-release |
| the cask Casks/jactionlint.rb, which GoReleaser committed | `scripts/homebrew-cask.bash VERSION TAG_PREFIX CHECKSUMS` writes the same cask, byte for byte but its first line, and the release commits it to main with `RELEASE_PLZ_TOKEN` |
| action.yml downloads `jactionlint_VERSION_OS_ARCH` from the tag `vVERSION` (scripts/download-jactionlint.bash) | unchanged: the archives keep those names. The release bumps the `version` default of action.yml, the download script and the pinned examples of the docs in one commit, and checks that the script downloads the new release |
| the playground: playground/main.go for `GOOS=js`, with `wasm_exec.js` | `crates/jactionlint-wasm` (`publish = false`) for `wasm32-unknown-unknown`, with the glue of wasm-bindgen (`--target web`). `mise run docs:wasm` writes docs/public/playground-rust, which the site loads through the same `window.runActionlint` (docs/.vitepress/theme/playground/wasm.ts). `mise run docs:test` runs docs/tests/wasm.test.ts on it, with every permalink of docs/checks.md |
| release.yaml commented on the issues and pull requests that a release fixed, and added a sponsor section to the notes | the same jobs, in release-plz.yaml after the release is published |

What the wasm build needed from the crates:

- The `jactionlint` crate has two default features, `run` (`jactionlint run` and `cache`, the runner) and `http`
  (the HTTP clients of jactionlint-github); the binary requires both. jactionlint-wasm turns them off. Without
  `http`, `online: true` in a configuration is the error of v2's wasm build.
- `std::time::Instant::now` panics on `wasm32-unknown-unknown`, so the linter times its stages with
  `jactionlint_core::time::Instant`, which is web-time's there and std's everywhere else. `SystemTime::now` is not
  called: the playground always gives the linter `now` (the day of a permalink test, or `Date.now()`).
- The configuration of the examples, `exampleconfig.yaml` in the crate, was kept equal to
  internal/exampleconfig by `TestRustExampleConfig`. With the Go code gone, the file in the crate is the only copy.

The release builds found two bugs of `jactionlint-runner` outside x86_64: the libc crate has no
`SYS_kexec_file_load` for musl on aarch64, and `libc::syscall` returns 32 bits on 32-bit targets.

To try it without a release:

- `cross build --release --locked -p jactionlint --target <target>` (cross 0.2.5, `mise x
  github:cross-rs/cross@0.2.5 --`), with a `--target-dir` per target: the build scripts of one image do not run in
  another;
- `docker build .`;
- `mise run docs:wasm`, `mise run docs:test` and `mise run docs:build` for the site.

## The switch to Rust

The pull request `rust/s13-switch` made v3 the release and deleted the Go code. Its packaging items, all done:

1. **Tags and versions.** release-plz.toml gives `jactionlint` the tags `v{{ version }}` and "Latest", and its
   version is 3.0.0. release-v3.yaml accepts `v` tags, and passes `v` as the tag prefix of `homebrew-cask.bash`. The
   `jactionlint` package of communique.toml (it was `rust`) compares with the previous `v*` tag.
2. **Retire the Go release.** release.yaml, .goreleaser.yaml, release-please.yaml, release-please-config.json and
   its manifest are deleted, and auto-merge-release.yaml merges the release-plz branch. What release.yaml did after
   the release is in release-plz.yaml: the sponsor section of the notes, `comment-release-fixes`, the download check
   (`scripts/download-jactionlint.bash VERSION`), and the commit that bumps the version of the download script and
   the pinned examples of README.md, docs/index.md, docs/ci.md and docs/online.md (the `bump-version` job). The release-please `generate` job became the weekly workflow generate.yaml, which opens a pull
   request.
3. **action.yml.** Its `version` default and the other lines marked `x-release-version` (docs/.vitepress/version.ts,
   docs/ci.md) are set in the release pull request by the `release-pr` job, as release-please did, so that the
   tagged commit carries its own version: `uses: jdx/jactionlint@v3.0.0`, or the commit of that tag, downloads 3.0.0.
   `bump-version` sets them again on main in case the release pull request was merged before that step. The download
   script needed no change.
4. **Homebrew.** The cask that the `package` job writes is committed to Casks/jactionlint.rb on main by the
   `bump-version` job, with `RELEASE_PLZ_TOKEN` (main is protected), once the release is published.
5. **PyPI.** The `pypi` job of release-plz.yaml publishes the wheels of every release that is not a pre-release,
   with trusted publishing in the environment `pypi`. The condition on the variable `JACTIONLINT_V3_PYPI` is gone.
6. **Docker.** Dockerfile.v3 is now Dockerfile (with its `.dockerignore`), the release pushes `latest` too, and the
   `docker` job of ci.yaml builds it without the `GOLANG_VER` build argument.
7. **Playground.** The site is built with the Rust playground: `docs:wasm` runs scripts/build-wasm.bash (which was
   build-wasm-rust.bash; the Go one is deleted) into docs/public/playground, with the wasm32 target and wasm-bindgen.
   The `wasm` job of ci.yaml tests it. playground/, the `lint:wasm` task and the Go wasm build of codeql.yaml are
   deleted.

What a maintainer must do by hand, because it is a setting of a service and not a file of the repository:

- **PyPI:** on pypi.org, add a trusted publisher to the project `jactionlint` for the repository `jdx/jactionlint`,
  the workflow `release-plz.yaml` and the environment `pypi`, and remove the publisher of `release.yaml`, which no
  longer exists. Until then the `pypi` job of the first v3 release fails, and the other assets are not affected.
- **The environment `pypi`** of the repository, which release.yaml used, is used by release-plz.yaml now: keep it.
- **Branch protection** requires only the check `final` of ci.yaml, which stays: nothing to change. The CI jobs
  keep their IDs; "Rust port" is now named "Rust".
- **The variable `JACTIONLINT_V3_PYPI`**, if it was set, can be deleted.

## Generated data

The tables of `jactionlint-data` were copies of the Go tables of v2, which `TestRustData` (rust_data_test.go) wrote
from the Go values and checked. Since the switch they are generated in Rust or edited by hand:

| Table (`crates/jactionlint-data/src`) | Source | Written by |
| --- | --- | --- |
| `popular_actions_data.rs` (the actions, their inputs and outputs, outdated versions, runtimes) | the `action.yml` of each action, fetched from GitHub; the list is `scripts/generate-popular-actions/popular_actions.json` | `cargo xtask popular-actions` |
| `webhooks_data.rs` | the documentation of GitHub on the events that trigger workflows | `cargo xtask webhook-events` |
| `availability_data.rs` (the contexts and special functions available at each workflow key) | the "Context availability" table of the GitHub documentation | `cargo xtask availability` |
| `payload_data.rs` of `jactionlint-expr` (the payload shapes of the events) | the webhook schemas of `octokit/webhooks` and the OpenAPI description of GitHub | `cargo xtask event-payloads` |
| `runner_labels_data.rs` (the label tables of the runner label rules) | the runner documentation of GitHub and of the providers | hand-edited; it has no "Generated" header |
| `timezones_data.rs` (the time zone names that `on.schedule` accepts) | the names of Go's bundled tzdata, as v2 accepted them | hand-edited, when the IANA database adds or removes a zone |
| `facts_schema.json` (the schema of `--export-facts`) | itself | hand-edited; `schema/jactionlint-facts.json` is checked to be the same document, and the types of `facts` to match it |

`mise run generate` (`cargo xtask generate`) runs the four generators. They are the Go generators of `scripts/`
written again in Rust, and before the Go code was deleted they were run on the same inputs as the Go ones and wrote
the same bytes; popular-actions, which fetches from GitHub, was compared on a recorded set of `action.yml` files. The
READMEs in `scripts/generate-*` describe their options.

The tables are sorted static slices, searched by binary search: the crate builds in under a second. The lookups have
the semantics of the Go maps they replace (exact keys; the caller lower-cases where v2 does), and the label
functions fold case where v2 does. The payload shapes stay in `jactionlint-expr`, because the type checker is their
only reader; `special_function_names` of `jactionlint-expr` is compared with the one of `jactionlint-data` by a test,
so that the type checker does not wait for the data to build.

## `jactionlint run`

The packages that `internal/runner` is built on are ported ahead of it, because they do not need the linter:

| Go | Rust |
| --- | --- |
| `internal/runner/eval` | `jactionlint_expr::eval`: the evaluation of expressions belongs with them. `tests/eval_differential.rs` compares it with v2 on 1,429 expressions and templates (every `${{ }}` of testdata and edge cases of coercion, numbers and JSON), which `TestRustEvalCorpus` (`internal/runner/eval/rust_eval_test.go`) writes with `JACTIONLINT_UPDATE_RUST_EVAL=1` |
| `internal/runner/cache` | `jactionlint_runner::cache`. `real_actions_cache` runs `@actions/cache` against it when `JACTIONLINT_ACTIONS_CACHE_DIRS` names installs of it, as `TestRealActionsCache` does |
| `internal/sandbox` | `jactionlint_runner::sandbox`, with `#[cfg]` where Go has build tags. The escape suite is `tests/sandbox_escape`, a test without libtest, because the sandbox starts the test binary again as its helper |
| `context.Context` | `jactionlint_runner::ctx::Context`, the cancellation that `sandbox::run` takes |
| `internal/toolcmd` | not ported: only the Go scripts `fix-corpus` and `zizmor-diff` used it, and it went with them |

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
- cache: the index writes its times in UTC (v2 writes the local zone; both read both). On Windows a time keeps 100 ns
  precision, the precision of a `SystemTime` there, so the last two digits of a time v2 wrote are dropped. The
  service runs on tiny_http instead of net/http: no header timeout, a request for several ranges gets the whole file, and there
  are no conditional requests (`@actions/cache` uses none of them). JSON bodies do not escape `<`, `>` and `&`. The
  texts of I/O errors are Rust's, and the JSON part of the message about a damaged index is serde's.
- cache: the URLs of blobs are signed with a key of their own, which no step sees. v2 signs them with the runtime
  token that every step has, so a step can sign the download of any entry, also of a branch that a lookup skips.
- cache: the store deletes the archives of the entries that a save, a removal or a prune drops only once the index
  without them is written, makes an upload pending only once the index with its ID is written, and puts a
  committed upload back when its index cannot be written. v2 does these first, so an index that cannot be written
  (a full disk) loses archives that it still names, blocks the key of the failed reservation until the run ends,
  and loses the upload that the client would commit again.
- cache: the archive of an entry is named by a hash of its scope, key and version, each with its length, and of its
  ID. v2 hashes the three joined by NUL, so two keys and versions that contain NUL (`a`, `b\0c` and `a\0b`, `c`)
  share an archive, and a restore of the first gets the second. An archive that two entries of an index of v2 name
  is deleted only with the last of them.
- cache: an archive larger than the whole cache (`max_bytes`) is refused before anything is evicted. v2 saves it,
  evicts every entry with it, and reports the save as a success.
- cache: a v1 upload commits only when its chunks wrote every byte of it, through `POST` of `caches/<id>` or
  through `FinalizeCacheEntryUpload`, and a chunk does not create again the file of an upload that `cache prune`
  removed after an earlier chunk. v2 checks only the length of the file, so a missing chunk, one whose body was
  shorter than its `Content-Range`, or a file pruned between two chunks, saves an archive with zeros in it.
- cache: Put Block List assembles the blocks in a file of its own, which replaces the upload only when every block is
  in it, as a block list that Azure refuses leaves the blob as it was. v2 assembles in the upload itself, so a list
  with a missing block leaves a part of the archive, or truncates a complete one, for the commit to save.
- cache: the file of a block (Put Block) is named by the SHA-256 of its ID. v2 names it with `url.PathEscape` of the
  ID, which keeps `:`, so on Windows an ID such as `C:Cargo.toml` writes outside the cache, and Put Block List reads
  such a file into the archive.
- cache: on Windows, the store locks its directory with `LockFileEx`, as it does with `flock` on Unix. v2 takes no
  lock there, so two runs that share a store can rewrite its index at once and hand out the same upload ID.
- cache: a v1 chunk or commit (`PATCH` and `POST` of `caches/<id>`) is refused, as an unknown upload, when the
  upload is of another scope than the one the service saves to. v2 finds the upload by its ID alone, so with two
  services that share a store, the token of one could change or commit what the other is saving.
- sandbox: an unknown network mode can only come from a serialized policy, because `Net` is an enum; the texts of
  JSON errors in a policy are serde's. `Io` takes `Arc<Mutex<dyn Write>>` writers; the same `Arc` for stdout and
  stderr shares one pipe, as the same `io.Writer` does in Go.
- sandbox: when the command exits, what it left in its process group is killed before the copying of its output ends.
  v2 kills it after `exec.Cmd.Wait`, which waits for that copying, so a background process that keeps the output
  open holds up the step until it exits or the context ends.
- sandbox: once the command has exited, the copying of its input (`Io.stdin`) is not waited for; an error of the
  input that came before is reported, one that comes later is not. `exec.Cmd.Wait` waits for it when the input is
  not an `*os.File`, so an input that never ends (a pipe whose writer stays open) holds up the step for good, past
  any deadline. `Io.stdin` is a reader, never passed to the command as a file, so this covers pipes too.
- sandbox: with `--net=proxy`, the seccomp filter of Linux allows only TCP sockets on IPv4 and IPv6: a stream
  socket with the protocol 0 or `IPPROTO_TCP`. v2 refuses datagram and raw sockets only, so a step could open an
  SCTP, MPTCP or DCCP socket, whose connections Landlock does not restrict, and reach any host past the proxy.

The runner itself, `internal/runner`, is ported module by module into `jactionlint-runner`: `engine` (`engine.go`),
`job`, `step`, `contexts`, `plan` and `matrix`, `action` (JavaScript and composite actions), `workflowcall`,
`containers` (`containers.go`, `jobcontainer.go`, `dockeraction.go`), `shims` (the actions that run in-process:
cache, checkout and the others of `shim*.go`), `fetch`, `node`, `netproxy`, `wfcmd` (`filecmd*.go` and the workflow
commands), `hashfiles`, `rundir`, `bg`, `dryrun`, `explain`, `list`, `cli` (`cli.go`, with a clone of pflag in
`flags`) and `cachecmd`. `jactionlint run` and `jactionlint cache` dispatch from `crates/jactionlint/src/cli/run.rs`,
which also lints the workflow before a run, as v2 does. The tests:

- the unit tests of `internal/runner/*_test.go`, next to their modules;
- `crates/jactionlint/tests/run_*.rs`: the tests that run steps, through the binary, because the sandbox starts it
  again as its helper. `run_golden.rs` is `TestGoldenTranscripts` on `internal/runner/testdata/run`, against v2's
  transcripts. They skip where v2 skips: on Windows and where the sandbox is not available;
- `crates/jactionlint-runner/tests/containers`, without libtest, which needs Docker or Podman for most of its cases
  (it uses a fake engine for the others), and `remote_actions.rs`, which needs the network and skips without it.

Differences from v2 in the runner, on purpose or unavoidable:

- Go's maps have no order; where v2 prints or writes the keys of one in that random order (the inputs of a
  dispatch, the outputs of a job, the env file of a container), the port uses the order of the file or sorts.
- A step's name is cut to 77 bytes as v2 does, and a letter that the cut splits is printed as `�`.
- `github.workspace` is the workspace of the job (its copy of the checkout, or the checkout with `--in-place`), the
  directory GITHUB_WORKSPACE names. v2 leaves it at the checkout, so `${{ github.workspace }}/file` missed the files
  of earlier steps.
- The post step of an action runs with a fresh context where v2 uses `context.WithoutCancel`; both ignore the
  cancellation of the job.
- The `timeout-minutes` of a step that uses a composite action bounds the steps of the action together, and the step
  fails with "timed out after N minutes" when they take longer. v2 ignores it for a composite action, which ran until
  the job timed out.
- A `timeout-minutes` too large for a duration (`1e300`, which `--no-lint` lets through) is the longest
  duration, so the job or step runs without a deadline in practice. v2 converts it with `time.Duration`, whose
  result depends on the CPU: on amd64 it is negative, so the job timed out before its first step.
- The `timeout-minutes` of a step that uses a JavaScript action bounds the step as a whole: the check of the version
  of `node`, the `pre` script and the `main` script together. v2 gives `pre` and `main` a timeout each, so the step
  could take twice as long, and checks the version of `node` with no timeout but the job's.
- The container of a Docker action has a name of its own (`jactionlint-<pid>-<n>-action`) and is removed with
  `rm -f` once its step is over, as the job container is when its job is. v2 leaves it unnamed, so when the step
  timed out or the run was cancelled only the `docker run` client was killed, and an action that ignored SIGTERM
  went on running, with the workspace mounted and the network, while the later steps ran.
- The container of a Docker action is made with `docker create`, by a client that neither the timeout of the step
  nor a cancellation stops, and the step is `docker start -a` of it, so the container exists before anything can
  stop the step and its removal always finds it. The timeout of the step starts with `start`. v2 runs `docker run`
  as the step: a step that timed out or was cancelled before the engine had created the container killed the client
  while the engine went on to create it, and the container stayed, never started, in the state "Created". The
  output and the exit status of the action are those of `docker start -a`, which are the container's, as with
  `docker run`; an error of the engine in making the container fails the step with its message.
- A panic in a matrix cell run with `--parallel` makes that cell fail, with a note and a line in the summary, and
  gives back its permit of `max-parallel` and its slot, so the other cells and jobs go on. Before, the permit and
  the slot were kept, so the cells waiting for them waited for ever, and a lone cell vanished from the result of
  its job. In v2 a panic in a goroutine ends the program.
- The `strategy` context holds the `fail-fast` and `max-parallel` of the job, the settings its cells run with (true
  and the number of cells when the job sets none). v2 gives every job `true` and the number of cells.
- A `fail-fast` or `max-parallel` written as an expression (`fail-fast: ${{ false }}`) is evaluated with the
  contexts of the job, and a value of the wrong type (not a boolean, not a whole number above zero) fails the job,
  as on GitHub. v2 ignores such a value and uses `true` and the number of cells, so a failed cell stopped the cells
  that were meant to go on, and with `--parallel` cells meant to run one at a time ran together.
- A `timeout-minutes` written as an expression (`${{ fromJSON(env.LIMIT) }}`) is evaluated before the step or job
  starts, the one of a step with the contexts of the step, the one of a job with github, needs, strategy, matrix, vars
  and inputs, and a value that is not a number above zero (a string such as `"5"` too) fails the step or the job, as on
  GitHub. v2 ignores such a value, so the step ran with no deadline and the job with six hours.
- The gzip of the cache shim stores its data without compressing it, because the workspace has no deflate crate;
  the sizes that its messages print differ, and an archive saved by either binary restores with the other.
- `hashFiles()` hashes regular files only. v2 also opens named pipes and devices under the workspace, so a pipe that
  a step made with `mkfifo` blocked the run for ever, outside the timeout of the job.
- Fetching actions and the network proxy check for cancellation between requests and reads, not during one. The
  status texts of HTTP errors are the standard reason phrases, and the texts of the errors of reqwest and serde are
  their own. The proxy passes on the bytes a client sends right after `CONNECT`, closes the connection after a
  request with a body, and adds no gzip. Names in a tar that are not UTF-8 are decoded lossily.
- A downloaded action that another job or run installed first is kept: the second download is dropped, and only an
  unfinished directory is replaced, under a lock on the `actions` directory of the cache (on Unix). v2 removes the
  directory before it moves its own download there, so it could delete the files of an action that a parallel job
  was running.
- The same goes for a Node.js release that the runner downloads into the tool cache, under a lock on the directory
  of the release: one that another job or run installed meanwhile is kept, and the second download is dropped.
- The links of a downloaded action must stay inside its directory on disk, not only as text: a link whose path or
  target goes through another link that leads out (`x/up -> ..`, then `y -> x/up/..`) is dropped. The marker of a
  finished download, of an action or of a Node.js release, is created as a new file, after whatever the archive put
  at its name is removed. v2 checks the text of a link only and writes the marker through a link, so a repository
  could make the runner truncate a file outside the download, such as a file of another cached commit.
- The tag of an image built from a Dockerfile hashes the absolute path of the action, as v2 does, so it differs
  between two checkouts.
- The `node` on the PATH of a step, which a step can put there with GITHUB_PATH, is asked for its version in the
  sandbox of the step and with its environment. v2 runs it directly, with the rights and the variables of the runner.
- That `node` is looked for on every JavaScript action, on the PATH of its step; only a Node.js of the tool cache is
  remembered for later jobs. v2 remembers the one on PATH too, so a later job could get a node that an earlier job
  had put under its own workspace or home, which the later job's sandbox cannot run.
- The `action.yml` of a local action and a reusable workflow of the repository are opened one name at a time from
  the workspace (the checkout for the workflow), and a link on the way is followed only while it stays inside; the
  engine is not given the `Dockerfile` of a local action behind a link that leads out. v2 reads through any link, so a
  step could link the `action.yml` of a later local action to a private key of the user, and the decode error
  printed its start. The decode errors of an `action.yml` name the type of the value and not the value, where
  yaml.v4 quotes up to ten characters of it.
- A `Dockerfile` of a local action that cannot be opened as above, such as a named pipe that a step put in its place
  or a missing file, fails the step before the build. v2 starts the build, whose client then waits on the pipe
  outside the step's timeout.
- The image of a local action is built from copies that the runner makes in the job's own directory, outside what steps
  can write: the `Dockerfile` from the file it checked, under its own file name and with its own ignore files beside it
  (`<name>.dockerignore`, `<name>.containerignore`, copied as `.dockerignore` is below), and the action's directory one
  name at a time without following a link (links are copied as links; named pipes, sockets and devices are left out).
  The engine's client, which runs as the user outside the sandbox, is given the copies. v2 gives it the paths in the
  workspace, so a `background: true` step could swap the `Dockerfile` or the action's directory for a link to a file or
  a directory of this machine between the check and the build, and have it sent to the builder. The copy costs a copy of
  the whole workspace for a Docker action at the root of the repository (`uses: ./`).
- The client reads `.dockerignore` (the classic builder, podman) and `.containerignore` (podman) at the root of the
  context itself, following a link, where the links of the rest are sent as links and resolved inside the context.
  In the copy such a link becomes the file it leads to inside the action, and one that leads out of the action is
  left out (BuildKit resolves it inside the context, so it does not read the file it leads to either). v2 has the
  client read through it, so the classic builder applied the rules of a file of this machine that a step linked as
  `.dockerignore`.
- The run directory is set up from the checkout one name at a time without following a link: a `.jactionlint` or
  `.jactionlint/run` that is a link fails the run before any step starts, `.jactionlint/.gitignore` is written as a
  new file renamed over the old one, and the artifacts kept after the run are not moved through a link at
  `.jactionlint/artifacts`. v2 follows these links, so a checkout whose `.jactionlint/.gitignore` was a link had the
  file it led to overwritten with `*` before any step ran, even with the sandbox.
- The cache shim reads a file to save without following a link in its path: a file behind a link to a directory
  fails the save. v2 follows such a link, so a step could have it archive a file that the sandbox keeps from the step.
- The download-artifact shim and the restore of the cache shim write in the workspace one name at a time from the
  workspace's directory, without following a link (`openat` with `O_NOFOLLOW` on Unix): a link that a step, such as
  a `background: true` one, puts in the place of a directory or of a file of the download after the path was
  checked makes the step fail. v2 checks the path, then opens it by name, so such a link could make the runner
  overwrite a file of this machine that the sandbox keeps from the step.
- The upload-artifact shim reads the files of an artifact the same way, one name at a time from the resolved
  workspace without following a link: a link that a step put in the place of a file or of one of its directories
  after the check makes the step fail. v2 opens the checked path by name, so a `background: true` step could swap a
  directory for a link to, say, `~/.ssh` and have the runner copy a private file of this machine into the artifact.
- The upload-artifact shim also looks for, removes (`overwrite: true`), makes and writes the artifact one name at a
  time from the checkout without following a link, so a link in the run directory makes the step fail. With
  `--in-place` a step can write the run directory, which lies in the checkout, and v2 works there by name, so a step
  that made the directory of the artifacts a link to the user's home had the runner write files there, or delete a
  directory of it named like the artifact.
- With `--in-place` the scratch areas of the jobs (`RUNNER_TEMP`, the step files, the `sudo` shim of a job
  container) are made in a directory of their own under `run` of the state directory, not in
  `.jactionlint/run/<id>/jobs` of the checkout, which the steps can write; `--keep` names both directories. v2 makes them in the checkout and uses them by name, so
  a step could replace `RUNNER_TEMP` with a link to the user's home: the runner wrote the script of the next step
  there, and the sandbox of that step, which resolves the links of the paths it grants, let it read and write the
  home. On macOS the Seatbelt profile also denies `file-write-unlink` on each directory it lets a step write: a
  `subpath` rule holds the directory itself, so a step could remove or rename `RUNNER_TEMP` and put the link in its
  place, while Landlock on Linux grants only what is beneath it. v2's profile has the same `subpath` rules.
- A cache saved with `path: .` or `path: ~` restores. Its first entry is the workspace or the home itself, which v2
  checks through its parent, outside them, so the restore failed the step.
- The restore of the cache shim keeps the links that stay inside the workspace or the home when that directory is
  reached through a link (a repository under a linked directory, `/var` on macOS). v2 checks the target of a link,
  in the resolved directory, against the unresolved root, so every link looked outside it and was silently dropped.
- The subpath of a remote action (`owner/repo/sub@sha`) must stay inside the commit fetched. v2 checks it against its
  own parent, so `owner/repo/../<other sha>@<sha>` loads another commit of the cache, or a directory elsewhere.
- A reusable workflow of another repository that calls `./.github/workflows/<file>` calls the file of its own
  repository at the same commit, as on GitHub. v2 reads the file of the checkout, so the call failed or ran another
  workflow.
- `-e NAME` and `--env NAME` without `=VALUE` in the `options:` of a container or service are refused (unless
  `--unsafe-container-options`). v2 passes them through, and the engine then copies `NAME` from the environment of
  jactionlint, so a workflow could read a token of the user that it was never given.
- The sandbox lets a step read and run from the directories of its PATH only when they are on the PATH of the user
  who started the run too. v2 opens every directory of the step's PATH, which the workflow sets, so `env: PATH:
  /:/usr/bin:/bin` let a step read the whole home of the user. A directory of the user's that a workflow puts on its
  PATH needs `--allow-read`.
- The upload-artifact shim refuses the artifact names `.` and `..`. In v2 they name the directory of the artifacts
  or the run directory itself, which `overwrite: true` deletes.
- The upload-artifact shim makes the directory of the artifact in the same step as its check of the name, so of two
  parallel jobs that upload the same name, the second is refused (or replaces the first with `overwrite: true`).
  v2 makes it when it copies the first file, so both could pass the check and merge their files.
- The script of a `run:` step and the files of a step (`GITHUB_ENV` and the others, the event file) are written
  without following a link: whatever an earlier step left at that path in `RUNNER_TEMP`, or in the directory of the
  step files that a job container mounts, is removed and the file is created anew. v2 writes through such a link,
  so a step could have the runner overwrite a file of this machine that the sandbox keeps from it.
  The same goes for the env files of containers and the file that checks that a job container sees its mounts.
  The event file, which the steps of a job share, is kept only while it is a regular file: v2 keeps whatever is at
  its path, so a link that a step in a job container left there exposed the file it leads to, to the sandbox of the
  next step and to the mounts of a Docker action.
- Each step run in a job container gets an env file with a name of its own, from the clock and a counter. v2 names
  it from the clock only, so two steps of a job that start in the same tick (`parallel`, a background step) shared
  one file, and a step could start with the environment, and the secrets, of the other.
- The env files that the engine's client is given for a container (`--env-file` of the job container, its services, each
  step in it and each Docker action) are written in a directory of the job's own, `client` with the mode 0o700, which no
  container mounts and no step can write. v2 writes them in the directory of the step files, which a job container
  mounts writable, so a step running meanwhile (`background: true`) could add a bare `GITHUB_TOKEN` line to the file of
  a later step before the client read it, and the client, which runs on this machine with its environment, would copy
  that variable into the container past `--secret` and `--pass-env`.
- The `package.json` files in the parents of the workspace, of the working directory and of a JavaScript action,
  which a step may read because Node.js looks for them, leave out a file that is, or lies behind, a link in a
  directory the step can write. The sandbox grants a path where its links lead, and v2 follows such a link, so a
  step could replace `package.json` of the workspace with a link and have the next step read any file of this
  machine.
- `--net=none` and `--net=proxy` restrict containers too: the network of a job is created `--internal` and a Docker
  action outside a job container runs with `--network none`; with `--net=proxy` a note says that containers have no
  network, since they cannot reach the proxy. v2 gives containers the network whatever `--net` says.
- The `chown` that gives the files root wrote in the mounts of a Docker action back to the user runs the action's
  image, so it gets `--network none` whatever `--net` says, the hardening of the action's container, a name, and a
  deadline of ten minutes, after which its container is removed by that name. v2 runs it with the network and no
  deadline, so an image with a `chown` of its own could send the workspace anywhere under `--net=none`, or hang
  the run.
- Every line of the transcript is masked, the headers and notes of the runner too, not only the output of the steps:
  a step named `Deploy ${{ secrets.TOKEN }}` prints `Deploy ***`, also with `--dry-run`. v2 prints the secret.
- A job whose containers fail to start removes everything it started: a service that starts but does not become
  healthy, and the network and services when the setup of the job container fails (an env value with a line break,
  an expression that does not evaluate). v2 leaves those running, with their published ports.
- The files a step writes for the runner (`GITHUB_ENV`, `GITHUB_OUTPUT`, `GITHUB_STATE`, `GITHUB_PATH`,
  `GITHUB_STEP_SUMMARY`) are read without following a link in the place of their directory either, and without
  blocking on a named pipe, and a link left at the directory of a later step is removed before that step's files
  are made. A step in a job container can write to that directory; v2 only refuses a link in the place of the file
  itself, so such a step could have it read files of this machine as its environment or outputs, create the step
  files in a directory of this machine, or hang on a pipe.
- The directory of a step's files is opened once, by name and without following a link, and the files are removed
  and created in that handle (`openat` with `O_NOFOLLOW` and `O_EXCL` on Unix). Checking the path and then writing
  `<dir>/env` by path, as v2 does, follows a link that a step in a job container (a `background: true` one) puts in
  the place of the directory between the two, so the runner removed and wrote files of a directory of this machine.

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
| External tools and `--changed-since` | `rust/s07-shell` | the rest of 9 |
| Dependabot, action metadata, actions.lock | `rust/s08-dependabot` | 10 |
| Online checks | `rust/s10-online` | 12 |
| `jactionlint run` | `rust/s11-run` | 13 |
| Fixes and `update` | `rust/s09-fix` | 11, last of the ports: the pin fixes need actions.lock (10) and the online lookups (12) |
| Release, playground, Docker | `rust/s12-release` | 14 |
| Switch to Rust | `rust/s13-switch` | v3 releases from Rust; the Go code is deleted |

While v2 was released from Go, a change to the Go code landed on main first and the stack was rebased on it.
`TestRustRuleTable` failed when a Go change added or changed a rule without the Rust table. Since the switch the
registry in `jactionlint-config/src/rule_table.rs` is edited by hand.

## Working on the port

- Build and test: `cargo build`, `cargo test --workspace` (`mise run test`). Formatting and lints: `cargo fmt`,
  `cargo clippy --workspace --all-targets` (`mise run lint`, through hk). [CONTRIBUTING.md](../CONTRIBUTING.md) has
  the rest.
- Code ported from v2 kept the messages, the positions and the order of checks of the Go code, and names the Go
  function in a comment where the Rust code is not an obvious translation. Keep those comments: they lead to the Go
  code at `v2.7.2`.
- Go's `%q` and `%v` formatting appear in many messages. Use the shared helpers of `jactionlint_core::gofmt` instead
  of `{:?}`, which escapes differently.
- A change of behavior updates the golden files of `testdata` with the code, in the same pull request.

## The families of rules

Step 8a (`rust/s06a-rule-infra`) ported the support code which two or more families use, and split the rule files
into families of similar size by what they share, so that the families can be ported in parallel without touching
the same code. The sizes are the Go lines of the rule files and of the support the family owns.

| Family | Branch | Rule files | Support the family owns | Waits for a later step |
| --- | --- | --- | --- | --- |
| expression (6,300) | `rust/s06-rules-expression` | `rule_expression`, `rule_template_injection`, `rule_obfuscation`, `rule_agentic_actions`, `rule_comment_trigger_authorization`, `rule_expression_delimiters` | `template_injection.go`, `injection_sinks.go`, `shell_scan.go`, `agent_actions.go`, `event_payload.go`, `availability_action.go`; the availability tables are in `jactionlint_data::availability`, `exprTextOffset` in `support::sites` | the metadata caches (below); the remote lookups of actions and workflows and the environment gates of agentic-actions (12, done); the fixes of template-injection and expression-delimiters (`yamlSiteIndex`, 11) |
| actions (5,055) | `rust/s06-rules-actions` | `rule_action`, `rule_unpinned_uses`, `rule_action_input_dependencies`, `rule_deprecated_node_runtime`, `rule_forbidden_uses`, `rule_required_actions`, `rule_typosquat_uses`, `rule_local_action_checkout`, `rule_unpinned_images`(`_scripts`), `rule_fail_fast_action_inputs`, `rule_superfluous_actions`, `rule_self_repository`, `rule_missing_version_comment`, `rule_misfeature`, `rule_artipacked` | `action_input_dependencies.go`, `uses_pattern.go` (the rest of `jactionlint_config::uses`), `docker_cli.go`, `image_ref.go`, `action_fail_fast.go`; `unpinnedUsesMessage` and `usesPolicyFor`, which the permissions family (`rule_workflow_call`) calls: port them first in a module of their own | `LocalActionsCache` (below); the fixes of artipacked, fail-fast-action-inputs and missing-version-comment (11); the remote metadata of `rule_action` (12, done) |
| scripts (6,738) | `rust/s06-rules-scripts` | `rule_pipeline_without_pipefail`(`_status`), `rule_shell_syntax`, `rule_shell_name`, `rule_multiline_plain_run`, `rule_macos_gnu_flags`, `rule_environment_file_redirect`, `rule_deprecated_commands`, `rule_insecure_commands`, `rule_run_policy`, `rule_gh_without_token`, `rule_insecure_url_scheme`, `rule_insecure_ssh_keyscan`, `rule_unverified_download`, `rule_download_util`, `rule_unlocked_install`(`_cooldown`, `_scripts`), `rule_unpinned_tools`, `rule_adhoc_packages` | `macos_script_aware.go`, `repo_files.go` | done (see below); the fixes of pipeline-without-pipefail, multiline-plain-run, environment-file-redirect, insecure-commands and unlocked-install (11) |
| taint (5,262) | `rust/s06-rules-taint` | `rule_github_env`(`_flow`, `_sanitize`), `rule_command_injection`, `rule_argument_injection`, `rule_output_clobbering`, `rule_run_exprs`, `rule_unredacted_secrets`(`_shell`), `rule_use_trusted_publishing`(`_pedantic`) | `script_taint.go`, `command_injection_javascript.go` | nothing |
| untrusted (5,243) | `rust/s06-rules-untrusted` | `rule_untrusted_checkout`, `rule_untrusted_artifact`, `rule_environment_gate`, `rule_workflow_run`, `rule_dangerous_triggers` | `untrusted_checkout_*.go`, `untrusted_workspace_actions.go`, the rest of `untrusted_helpers.go` (`siblingWorkflows`, which `LocalActionsCache.siblings` returns) | done (`rules::untrusted_checkout`, `untrusted_artifact`, `workflow_run`, `dangerous_triggers`, the shared part in `rules::untrusted`; `rule_environment_gate` is `support::environment_gate`, since agentic-actions uses it too). The lookup of the environment gates is done (12: `EnvironmentGates::new` asks the online session about the repository of `RuleEnv::repository`). Waits: `LocalActionsCache.siblings` (below) |
| triggers (5,363) | `rust/s06-rules-triggers` | `rule_concurrency_cancels_prs`, `rule_concurrency_cancels_release`, `rule_concurrency_deadlock`, `rule_concurrency_limits`, `rule_release_commands`, `rule_gate_job_skipped_on_failure`, `rule_unused_job_output`, `rule_unused_needs`, `rule_unused_workflow_input`, `rule_unused_workflow_secret`, `rule_duplicate_triggers`, `rule_event_name_never_received`, `rule_cache_poisoning`(`_credentials`), `rule_checkout_static_credentials`, `rule_github_app`, `rule_bot_conditions`, `rule_unsound_contains`, `rule_unsound_prefix_match` | the scenarios of `cache_gate.go` (the evaluator is `support::gate`); the `calleeGroups` of `Workflow` (a TODO in `ast.rs`) | the fix of concurrency-limits (`srcDoc`, 11) |
| workflow (6,488) | `rust/s06-rules-workflow` | `rule_matrix`, `rule_credentials`, `rule_events`, `rule_parallel_steps`, `rule_id`, `rule_glob`, `rule_timeout_check`, `rule_runner_label`(`_concat`), `rule_self_hosted_runner`, `rule_deprecated_runner_label`, `rule_mutable_runner_label`, `rule_ubuntu_slim_limits`, `rule_paths_filter`, `rule_branch_filter`, `rule_anonymous_definition`, `rule_continue_on_error`, `rule_invisible_characters`, `rule_job_needs`, `rule_if_cond`, `rule_unreachable_required_check`; `rule_env_var` is done | **done**, see [The workflow family](#the-workflow-family). `glob.go` (`rules::glob_pattern`), `required_checks.go` (`rules::required_checks`); `checkSourceRules` and `finishRequiredChecksRun` of the linter | `LocalActionsCache` for ubuntu-slim-limits (below); the fixes of anonymous-definition and timeout-check (11) |
| permissions (3,028) | `rust/s06-rules-permissions` | `rule_permissions`, `rule_require_permissions`, `rule_insufficient_permissions`, `rule_excessive_permissions`, `rule_undocumented_permissions`, `rule_workflow_call`, `rule_secrets_inherit`, `rule_secrets_outside_env`, `rule_workflow_secret_scope`, `rule_overprovisioned_secrets` | `action_permissions.go`; `reusable_workflow.go` (below) | the fix of require-permissions and `fix_permissions_table.go` (11); the remote workflows of `rule_workflow_call` (12, done) |

The rules which report nothing without machinery of a later step are ported with it:

- step 9 (`process.go`, the external commands): `rule_shellcheck`, `rule_pyflakes`, `rule_github_script_syntax`.
  **Done** (`jactionlint_rules::external`, `rules::shellcheck`, `rules::pyflakes`, `rules::github_script_syntax`);
  `shell-syntax` is silent when shellcheck runs, as in v2.
- step 10 (done): `rule_actions_lock` and `rule_dependabot_*` (cooldown, execution, local actions, missing actions
  update, registry credentials).
- step 12 (done, see [The online checks](#the-online-checks)), online only: `rule_archived_uses`, `rule_impostor_commit`, `rule_known_vulnerable_actions`,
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

- step 10 (done): `lockPins` of the rule action (`RuleEnv.actions_lock`, the Actions lock file): a `uses:` which the
  lock file pins is not reported as unpinned.
- step 11 (done): the fixes of artipacked and fail-fast-action-inputs.
- step 12 (done): the fix of missing-version-comment with the online checks (`fixFor`), and the fixes and `no_fix`
  of `unpinned-uses` and `unpinned-images` which the linter attaches (`attachPinFixes` in `linter::pin`,
  `attachImageFixes` in `linter::image_pin`, after the ignores in `finish_check`), with their lookups, warnings and
  debug lines; offline they carry v2's "online-required" reasons. The scanning of the value and the reasons are
  `support::scan` and `support::pin_fix`, which the update command will use too. `lockListsWorkflow` (a workflow
  which the Actions lock file lists gets no pin fix) reads the lock file of step 10.
- step 12 (done): `checkRemoteAction` (the inputs of an action read from GitHub with --online), and
  `acceptImmutableReleases` of the linter (`linter::immutable`).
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

- step 11 (done): the fix of missing-permissions with its `no_fix` reasons, `jobCommandNeeds` of
  rule_insufficient_permissions.go (which only that fix reads) and `fix_permissions_table.go`
  (`rules::require_permissions::fix`); the `no_fix` of the `unpinned-uses` findings of calls.
- step 12 (done): `checkWorkflowCallUsesRemote` (a workflow of another repository read from GitHub with --online).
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
  bot-conditions are attached as in v2. The fix of concurrency-limits, which edits the source with the
  `srcDoc` of fix_source.go, is done (step 11). Compared with v2 on the 9,073 workflows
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
  every rule of v2. The fixes of template-injection and of the `${ x }` and `{{ x }}` delimiters are done (step 11); the outputs and inputs of
  remote actions and workflows and the environment gates of agentic-actions, read with --online, are done (step 12). v2
  walks the children of a `*` of the untrusted inputs in the random order of a map; the port walks them sorted.
  Compared with v2 on the 1,503 workflows of testdata/realworld with `--select` of the ported IDs: identical in the
  default (18,563 findings) and the pedantic profile (20,570), and, stacked on all the other families (143 IDs), in the
  default (39,663) and the pedantic profile (45,433). The whole runs: 838 of 896 identical, 870 without
  `unpinned-uses`; the others are the fixes and `no_fix` above, the `unpinned-uses` of reusable workflow calls, and
  the known differences of the harness, the templates and the rules which are not ported.

**The online parts of the families** (step 12) are ported on the session of `jactionlint-github`: the environment
gates of untrusted-checkout, untrusted-artifact and agentic-actions (`support::environment_gate`), the inputs of
remote actions (action), their outputs and the inputs and outputs of remote reusable workflows (expression), the
calls of remote reusable workflows (workflow-call), and the tags of immutable releases (`linter::immutable`). The
factories get the debug log of the linter in `RuleEnv::debug` (`RuleEnv::rule_debug`), for what logs before the rule
has its own. Their Go tests are in `crates/jactionlint/tests/online_families.rs`, with a fake `GitHubClient` in place
of v2's fake HTTP server; what only the HTTP client does (a 403 asked again without the token, the cache of the answers
across runs) is left to the tests of the client.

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
- jactionlint-data has the time zones of `time.LoadLocation` (`timezones`, the names of Go's bundled tzdata, which
  `TestRustData` wrote until the switch and which are edited by hand since) and `time.Local`, for the cron schedules
  of events.
- `is_generated_source` moved from the linter to `support::generated`, since unmatched-paths-filter needs it, and
  `eval_literal_bool` of `jactionlint_config::ignores` is public for required_checks.
- unmatched-branch-filter (`rules::branch_filter`, rule_branch_filter.go) came to main after the family was ported. It
  reads the branches of the clone with git, bounded by 30 seconds as in v2, and keeps them for a run as
  unmatched-paths-filter keeps the files. Its Go tests, which lint in real clones of new repositories, are in
  `crates/jactionlint/tests/branch_filter.rs`. Its online part is done (step 12).

The fixes of anonymous-definition and timeout-check are done (step 11); mutable-runner-label and invisible-characters
had theirs. ubuntu-slim-limits does not look into local actions until `LocalActionsCache` is
ported, and reports nothing for them, as v2 without the cache. Of these rules only unmatched-branch-filter has an
online check (12, done).

Compared with v2 as below on 896 runs, 800 are identical. 86 differ only by the fix of anonymous-definition (json,
sarif, jsonl, `--show-fix-status`); 2 by the harness (`-v` prints the files in the order they finish, and a
`--baseline-write` that reused the file the Go run wrote); the other 8 are the ones of step 7 (runs without
`--select`, templates, two unreadable files). unreachable-required-check, which no golden file covers, printed the
same findings as v2 in 7,140 runs on repositories made from the workflows and configurations of its Go tests.

## The online checks

Step 12 (`rust/s10-online`) ported the online checks:

- **`jactionlint-github`** has every GitHub call of the port:
  - `client.rs`: Go's `GitHubClient` and its optional interfaces, as one trait. Its optional methods default to v2's
    sentinel errors, and `supports(Capability)` replaces the type assertions.
  - `error.rs`: `GhError`, the text of a Go error with the causes along its `%w` chain, for `errors.Is` and `As`.
  - `session.rs`: the `onlineSession` of v2, with its memo, failure accounting, blocking, allow and deny lists,
    and the coverage. `OnlineSession::ext::<T>()` keeps the caches of callers, such as the remote metadata and pins.
  - `fixture.rs`: the fixture client.
  - `version.rs`: github_version.go.
  - `names.rs`: github_names.go.
  - `http/`: the HTTP clients of GitHub and the registries (behind the default feature `http`, the only user of
    reqwest). The rules crate depends on `jactionlint-github` without it, so the playground can build without HTTP.
- **The rules:** the nine online rules, `support::online` (`RemoteAction` and `RemoteWorkflow`),
  `support::online_uses` (rule_online.go), `support::online_pins`, `support::pin_version` and the online parts of the
  families (above).
- **unmatched-branch-filter** asks the session for the default branch and the branches of the repository of
  `RuleEnv::repository` once it meets an entry it may report, and falls back to the clone when GitHub cannot answer.
  `RuleEnv::skip_later` is v2's `skipLater`: the rule marks itself skipped during the visit when neither can say which
  branches exist, so that an ignore comment for it is not unused. The linter adds those rules to the skipped ones
  after the visit, and gives the rules the verbose log as a value (`RuleEnv::verbose_log`) for the lines of
  `skip_later`. Its Go tests are in `tests/branch_filter.rs`.
- **The linter:** `linter::online` (the settings, the session, the coverage and `--online-report`),
  `linter::immutable`, `linter::pin` and `linter::image_pin`, and `linter::timeouts` (`--suggest-timeouts`, with a
  port of Go's text/tabwriter for its text).
- **Tests:** the `_online` goldens run with the fixture client of `testdata/online/github.json`, the clock of v2's
  `releaseNow` and `GITHUB_REPOSITORY=example/environments`, as TestLinterLintError. The Go tests are in
  `tests/online.rs`, `tests/online_families.rs`, `tests/online_pin.rs` and `tests/suggest_timeouts.rs`, and next to
  the HTTP client (fake servers on 127.0.0.1). No test reaches the network.

On purpose:

- The disk cache keeps v2's format and keys, so a cache written by v2 serves `--online=cache` in v3.
- An answer fetched with a token serves only that token. v2 copies it for every other token and for runs without a
  token while the repository is known to be public, which needs a check of the repository after each answer and
  cannot tell whether the repository was public when GitHub gave the answer. v3 makes no such copy, and does not serve
  the copies of v2 (the entries with `shared`, and v2's `|shared` slot). An answer fetched without a token still
  serves a token, as in v2.
- The messages of a failed connection are reqwest's, not Go's.
- `Ctx` is a cancel flag with no deadline.
- The command does not catch Ctrl-C: v2 cancels the lookups so as not to stop in the middle of a cache write, and
  the port has no signal handling without a new crate.
- `RecordingGitHubClient` (which writes fixtures from real answers) is not ported.
- v2 runs some lookups in parallel, so when several "was not found" warnings are due it prints the first that
  finishes. The port prints the one that v2 prints most of the time.

**Used by step 11** (`--fix`, `--diff` and `update`):

- The pin fixes are already attached to the findings: `linter::pin::pin_fix`, `linter::image_pin::image_fix` and the
  fix of missing-version-comment.
- `support::scan::{scan_uses_value, scan_value, line_starts}` and `support::pin_fix::no_fix_of` are what the update
  command needs too.
- The lookups are on the session: `tag_commit`, `branch_commit`, `tags` (a `TagIndex` by name and by SHA),
  `image_digest` and `parse_registry_image`.
- The pick of a version comment is `support::pin_version::{pick_version_tag, specific_version_tag}`.

On the 16 `testdata/err/*_online.yaml`, both binaries were run against a fake GitHub REST API built from
`testdata/online/github.json`, in 6 modes (plain, json, sarif, `--online=strict`, `--online-report` and `-v`), with
their configs, and with `--suggest-timeouts`. With the `fix` fields of step 11 and the notes of step 9 set aside,
96 of the 108 runs print the same bytes. The remaining runs differ only in:

- the order of v2's racy warnings;
- reqwest's text for a refused proxy;
- one cache answer that v2 counts as network or cache, depending on timing.

A live run with `--online`, read-only, on five projects of testdata/projects gave the same findings, the same pin
fixes, the same stderr apart from step 9's notes, and the same `--online-report`.

## Fixes and `update`

Step 11 (`rust/s09-fix`). `jactionlint-fix` holds what needs no linter: `unified_diff` (fix_diff.go),
`render_yaml_value` and the insertion sites (fix_scalar.go), `SrcDoc` (fix_source.go), `verify_fix` (fix_verify.go,
on `jactionlint_yaml::load_all_raw`, which keeps aliases as nodes as yaml.v4 does), `plan_fixes`, `apply_fixes` and
`apply_verified` (fix.go) and the writes which keep a file's mode. `EditSet` moved to `jactionlint_core::error`. The
pass loop of `--fix` and `--diff` (`fixOne`, ten passes at most, a state seen before stops it, a refused rule is
banned) is `jactionlint::linter::fix`; `jactionlint update` is `jactionlint::linter::update` and `cli::update`, on
`OnlineSession`. The fix of each rule sits with the rule (`rules/<rule>/fix.rs` where it is large), the fixes of
Dependabot in `dependabot::source`, the prunes of actions.lock in `rules/actions_lock/fix.rs`, and the permissions
table of fix_permissions_table.go in `rules::require_permissions::fix`. The Go tests are ported: `tests/fix.rs`
(the command, the passes, `TestToolScriptsAreCountedOncePerFile`, the write invariants), `fix_rules.rs` (the goldens of
testdata/fix), `no_fix.rs` (testdata/nofix), `rule_fixes.rs`, `format_fixes.rs`, `fix_source.rs` and `update.rs`, and
the unit tests of the helpers in `jactionlint-fix`.

Compared with v2, fix output included, each binary run in a fresh copy of the same directory:

- the 1,503 workflows of testdata/realworld, one at a time, with `--fix`, `--fix=unsafe`, `--diff`,
  `--diff --fix=unsafe`, and with a pedantic config (`--fix=unsafe`, `--diff` and `--format=json`): 10,521 of 10,521
  runs give the same stdout, stderr, exit status and rewritten file;
- the e2e script of step 7 with about 880 more runs of `--fix` and `--diff` (the projects of testdata, the files of
  testdata/err, examples and format, ignores and `--fix-rules`): 1,723 of 1,760 identical and every rewritten tree
  identical; the 37 others are v2's random kind of `invalid-local-workflow` (30), the interleaved `-v` lines of v2's
  goroutines (2), which of two missing files v2 names (1) and Go templates (4);
- `--online` against the fake GitHub API of step 12, on the 16 `testdata/err/*_online.yaml` in 8 fix modes with and
  without their configs, `--online=strict`, and the projects of testdata: 304 runs, every rewritten file identical,
  289 identical once reqwest's text for a refused proxy, timings and the order of stderr are masked; the 15 others
  are `oldestFetched` seconds, a cache count which depends on timing, and the one warning v2 picks at random;
- `update` against an extended fake API: 457 of 468 identical; the others are Go templates (6), the wording of an
  invalid format (2), a second of `oldestFetched` (2) and the context of a YAML error (1).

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

### Dependabot and actions.lock

Step 10 (`rust/s08-dependabot`). `jactionlint-dependabot` holds dependabot_ast.go and dependabot_parse.go (`parse`,
with the messages of `dependabot-syntax`; the iterators `parseMapping` and `parseSectionMapping` of the workflow
parser, whose `Parser` is public for it, are collected into lists) and actions_lock.go (`ActionsLock`). The rules
are in `jactionlint-rules`: `dependabot` holds the visitor and the factories of dependabot.go, `rules::dependabot_*`
the five rules (cooldown, execution, missing-actions-update with rule_dependabot_local_actions.go, and
hardcoded-registry-credentials), `rules::actions_lock` the rule of the workflows, `lockPins`, and the checks of the
lock file itself (`check_lock_file`). The linter checks `.github/dependabot.y{a,}ml` and the lock file
(`linter/dependabot.rs`, with `workflowsRunning` of action_graph.go), and gives the workflow rules the lock file and
the workflows which run an action (`RuleEnv::actions_lock`, `lock_workflows`). The Go tests are in
`crates/jactionlint/tests/dependabot.rs` and `actions_lock.rs` and next to the code; the goldens of testdata/actions_lock
(but check_online) and every `dependabot_*` fixture of testdata/ok, err and examples match.

What waits:

- step 11 (done): the fixes of dependabot_fix.go (cooldown, execution, missing-actions-update and its local actions,
  in `dependabot::source`) and actions_lock_fix.go (the prunes of stale entries, `rules/actions_lock/fix.rs`, which the
  linter attaches after the ignores). v2 writes no lock entries for a pin fix: a workflow which the lock file lists
  gets the reason to run `gh actions-lock` instead, which step 12 ported.
- step 12 (done): `actions-lock-drift`, `checkOnline` in `rules::actions_lock` on the online session (the identity
  of the repository, a moved version tag and an impostor commit; a `sha256` commit is checked for the identity
  only, as v2's client looks commits up by SHA-1), with testdata/actions_lock/check_online, and `lockListsWorkflow`
  of the pin fixes. Compared with v2 against the fake GitHub API on check_online (with its config and with the
  defaults) and on generated lock files with drifted, replaced, renamed, `sha256` and other-host entries and a listed
  workflow without a pin fix, in 7 modes: 35 of 35 runs identical.

Compared with v2 by a script like the one below on 1,862 runs of generated repositories (every `dependabot_*`
fixture of testdata as `.github/dependabot.yml`, 16 generated configurations with every key, wrong types and values,
anchors, duplicates, YAML and UTF-8 errors, the repositories of testdata/actions_lock and 18 generated lock files,
each in 9 formats and profiles, with and without `--select` of the ported IDs, plus single files and stdin): 1,246
identical, 467 more identical but for the fixes and their reasons (step 11), and the others the YAML error text and
the alias above (70 runs) and, without `--select`, the SARIF properties of shellcheck (step 9).

## Comparing with v2

The Go code is gone from main, so build v2 from a tag: `go install github.com/jdx/jactionlint/v2/cmd/jactionlint@v2.7.2`
(it lands in `$(go env GOPATH)/bin`), or `go build -o <scratch>/jal-go ./cmd/jactionlint` in a checkout of the tag.
Build v3 with `cargo build`, and run both in the same directory with the same arguments, comparing stdout, stderr
and the exit status. Run them with `XDG_CONFIG_HOME` pointing at an empty directory and without
`JACTIONLINT_ONLINE`, and mask the version in the SARIF and the facts. During the port, `--select` restricted the
rules to the ported ones (`jactionlint::ported_rule_ids()`). The directories of `testdata/projects` become
repositories with their `workflows` moved to `.github/workflows`, their config file to `.github/` and a `.git`
directory. The results below are the record of the port.

At the end of step 7, 888 of 896 runs were identical: the 40 projects of testdata/projects in 5 formats, with
`--baseline-write`, `--baseline`, `--baseline-check`, a single file and `--export-facts`; every file of testdata/examples,
testdata/err and testdata/format; a repository of all of them with ignore comments, config ignores and a baseline
(the formats, `--no-ignores`, `--ignore`, `--min-severity`, `--profile`, `--finding-context`, writing, applying and
checking the baseline, `--migrate-ignores`, `--init-config`, `--migrate-config`, stdin); and 90 command lines of
options and their errors. The 8 others: 3 runs without `--select` (findings of rules which are not ported), 4
about templates (decision 2: a Go template, and the wording of an invalid format) and 1 run with two unreadable files
(see above).

At the end of step 9 (the external tools and `--changed-since`) the same runs, with `--select` of the 146 ported
IDs and the fixes left out of the comparison (step 11), were 783 of 807 identical both with shellcheck 0.11.0,
pyflakes 4.0.3 and node 26 on `PATH` and with none of them; the 24 others are the same with the port before step 9
(the `kind` of a finding of a reusable workflow, which v2 picks at random, an empty `properties` of SARIF, the order
of `-v`, `--show-fix-status` and two unreadable files). The 1,503 workflows of `testdata/realworld/dataset.zip`, one
by one, were all identical with the tools (42,379 findings of v2, 2,716 of them from the tools) and without them
(39,663 and the notes). `--changed-since` was compared on a repository of testdata/examples with committed,
uncommitted and new files, a deleted line and a renamed file: 28 of 28 runs identical (four revisions, the scopes and
the formats, `--baseline-write`, an unknown revision).
