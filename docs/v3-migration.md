# Migrating to v3

Upgrade from jactionlint v2 to arbitre v3: the new name, what else changes, how to install it, and how to rewrite a `--format` template.

## jactionlint is now arbitre

v3 ships under a new name: jactionlint is now **arbitre** (French for referee). Every package, the command, its files and its variables take the new name. v2 keeps the name jactionlint and does not change.

v3 still reads two old names, so that an upgrade does not silently turn back on the rules that a config file or a comment turned off. Each one prints a warning that says what to rename. They are deprecated, and v4 will stop reading them. Everything else under the old name is not read any more.

| What | jactionlint (v2) | arbitre (v3) | In v3 |
| --- | --- | --- | --- |
| Cargo | `go install github.com/jdx/jactionlint/v2/cmd/jactionlint@latest` | `cargo install --locked arbitre` | New package |
| PyPI | `pip install jactionlint`, `pipx install jactionlint`, `uv tool install jactionlint` | `pip install arbitre`, `pipx install arbitre`, `uv tool install arbitre` | New package |
| mise | `mise use jactionlint` | `mise use arbitre` | New tool name |
| Homebrew | `brew tap jdx/jactionlint https://github.com/jdx/jactionlint`, `brew install --cask jdx/jactionlint/jactionlint` | `brew tap jdx/arbitre https://github.com/jdx/arbitre`, `brew install --cask jdx/arbitre/arbitre` | New tap and cask |
| Docker | `ghcr.io/jdx/jactionlint` | `ghcr.io/jdx/arbitre` | New image |
| GitHub Action | `uses: jdx/jactionlint@<commit>` | `uses: jdx/arbitre@<commit>` | New repository name |
| Release archives | `jactionlint_VERSION_OS_ARCH.tar.gz`, `jactionlint_VERSION_checksums.txt` | `arbitre_VERSION_OS_ARCH.tar.gz`, `arbitre_VERSION_checksums.txt` | New names |
| Download script | `scripts/download-jactionlint.bash` | `scripts/download-arbitre.bash` | New name. It still downloads a v2 release under the name jactionlint. |
| Binary | `jactionlint` | `arbitre` | New name |
| Man page | `man jactionlint` | `man arbitre` | New name |
| Config file | `.github/jactionlint.yaml`, `.github/jactionlint.yml` | `.github/arbitre.yaml`, `.github/arbitre.yml` | Still read in v3, deprecated, will be removed in v4. The old file is read when no `arbitre` file exists, with a warning. When both exist, the old one is ignored, with a warning. |
| User-global config file | `~/.config/jactionlint/jactionlint.yaml` | `~/.config/arbitre/arbitre.yaml` | Still read in v3, deprecated, will be removed in v4, as the config file. |
| Schema of the config file | `schema/jactionlint-config.json` | `schema/arbitre-config.json` | New URL: update the `$schema` or `yaml-language-server` comment of the config file. |
| Baseline file | `.github/jactionlint-baseline.json` | `.github/arbitre-baseline.json` | Not read: rename the file. Until then the findings that it hides are reported again. |
| Ignore comment | `# jactionlint ignore=...` | `# arbitre ignore=...` | Still read in v3, deprecated, will be removed in v4. Each comment works as before and prints a warning with its file and line. |
| Environment variables | `JACTIONLINT_ONLINE`, `JACTIONLINT_NO_HINTS`, `JACTIONLINT_CACHE_DIR`, `JACTIONLINT_GITHUB_TOKEN`, and `JACTIONLINT_REPO`, `JACTIONLINT_NAME`, `JACTIONLINT_TOKEN` of the download script | `ARBITRE_ONLINE`, `ARBITRE_NO_HINTS`, `ARBITRE_CACHE_DIR`, `ARBITRE_GITHUB_TOKEN`, `ARBITRE_REPO`, `ARBITRE_NAME`, `ARBITRE_TOKEN` | Not read: rename them. |
| Cache directories | `~/.cache/jactionlint` (online checks), the cache directory of `jactionlint run`, and `.jactionlint/` in the repository | `~/.cache/arbitre`, the same under `arbitre`, and `.arbitre/` | Not read: the caches fill again. Delete the old directories, and update a `.gitignore` that names `.jactionlint/`. |
| SARIF | `tool.driver.name` `jactionlint`, `partialFingerprints` key `jactionlint/contextHash/v1`, action category `jactionlint` | `arbitre`, `arbitre/contextHash/v1`, `arbitre` | New tool for code scanning: see below. |
| Problem matcher | `.github/jactionlint-matcher.json`, owner `jactionlint` | `.github/arbitre-matcher.json`, owner `arbitre` | New name |
| Documentation | `https://jactionlint.jdx.dev` | `https://arbitre.jdx.dev` | New site. The rule URLs of the output point there. |

**Code scanning treats arbitre as a new tool.** GitHub code scanning groups alerts by the name of the tool and by the category of the upload, and both change. The first upload of arbitre does not update the alerts of jactionlint: it opens its findings as new alerts, and the open alerts of jactionlint are not closed by it. After the first upload of arbitre, delete the analyses of jactionlint (on the tool status page of code scanning, or with the [code scanning API](https://docs.github.com/en/rest/code-scanning/code-scanning#delete-a-code-scanning-analysis-from-a-repository)) or dismiss its alerts. Dismissals and comments on the alerts of jactionlint do not carry over.

To rename the files and the comments of a repository in one go:

```sh
git mv .github/jactionlint.yaml .github/arbitre.yaml
git mv .github/jactionlint-baseline.json .github/arbitre-baseline.json
git grep -l 'jactionlint ignore=' | xargs perl -pi -e 's/#(\s*)jactionlint(\s+ignore=)/#$1arbitre$2/'
```

## What else changes

arbitre v3 is a rewrite of v2 in Rust. It checks the same files with the same rules, and prints the same findings: the rule IDs, the messages, the positions, the profiles, the keys of the config file, the ignore comments, the baseline and the command line options are those of v2 but for the name, and the output formats print the same bytes but for the name. The tests of v3 are the golden files that v2 wrote. Besides the new name, three things need work: a `--format` template, a `go install` of jactionlint, and a Go program that imports the library.

### Changes besides the name

Each row is a change other than the name that a user of v2 can notice. The last column links to the section that covers it.

| Change | What you see | What to do | Details |
| --- | --- | --- | --- |
| `--format` templates are Tera | A Go template such as `{{range $err := .}}...{{end}}` exits with status 2 and a message that shows the Tera version of a template. | Rewrite the template in Tera, or use a built-in format. | [Templates](#format-templates-use-tera) |
| `go install` installs v2 | `go install github.com/jdx/jactionlint/v2/cmd/jactionlint@latest` keeps installing the last v2 release. | Install v3 with another method, such as mise, Homebrew or `cargo install`. | [Installation](#installation) |
| No Go library | `github.com/jdx/jactionlint/v2` gets no v3. | Run the command and read its JSON output, or stay on the v2 library. | [The Go library](#the-go-library) |
| The command line parser | The options are the same, but the errors, `--help` and the completion scripts come from [usage](https://usage.jdx.dev): `error: unexpected argument '--form' found` where v2 printed `jactionlint: unknown option --form (try --help)`. A few rare spellings are refused. | Update a script that matches the text of an error or of `--help`. Install the completion script once more. | [The command line](#the-command-line) |
| `--version` | The third line reads `built with rustc compiler for linux/amd64`, where v2 named its Go version. | Update a script that parses that line. | [Check the installation](./install.md#check-the-installation) |
| A few edge cases | Input that crashed v2 or that v2 handled in a random order now gets a fixed answer. Some error texts are shorter. | Nothing, in most repositories. | [Other differences](#other-differences) |

## Upgrade in five steps

1. Install arbitre with the method you use for jactionlint, under its new name, and uninstall jactionlint ([Installation](#installation)).
2. Rename the config file, the baseline file, the ignore comments and the environment variables, and replace `jactionlint` with `arbitre` in your scripts, CI workflows, hk steps and mise tasks ([jactionlint is now arbitre](#jactionlint-is-now-arbitre)).
3. Look for `--format` values with `{{` in the same places, and rewrite them in Tera ([Templates](#format-templates-use-tera)).
4. Run arbitre. A repository that passed v2 passes v3, and prints no warning once nothing has the old name.

   ```sh
   arbitre
   ```

5. If a Go program imports `github.com/jdx/jactionlint/v2`, make it run the command instead, or keep it on v2 ([The Go library](#the-go-library)).

## Installation

v3 is released under the name arbitre, so an upgrade of jactionlint does not install it: each method of [Installation](./install.md) installs it as a new package, and the package of jactionlint stays on v2.

| Method | What to change |
| --- | --- |
| mise | Replace `jactionlint` with `arbitre` in `mise.toml` (`arbitre = "3"`), or run `mise use arbitre` and remove jactionlint. |
| Homebrew cask | Tap the renamed repository and install the cask `arbitre`, then `brew uninstall --cask jactionlint`. |
| PyPI | Install the project `arbitre` (`pip install arbitre`, `pipx install arbitre` or `uv tool install arbitre`), and uninstall `jactionlint`. A requirement on `jactionlint` stays on v2. |
| Release archives | The archives are named `arbitre_VERSION_OS_ARCH.tar.gz` (`.zip` for Windows), and the checksums file `arbitre_VERSION_checksums.txt`. The platforms are those of v2. |
| Download script | Use `scripts/download-arbitre.bash` and pass a v3 version, or none for the newest release. Its variables are `ARBITRE_REPO`, `ARBITRE_NAME` and `ARBITRE_TOKEN`. |
| The action `jdx/arbitre` | Change `uses:` to `jdx/arbitre` at a v3 release: its `version` input defaults to the release of the action. A `version` input that you set yourself takes a v3 version as `X.Y.Z`. |
| Docker | `ghcr.io/jdx/arbitre:3.x.y` and `latest`. The image has the same contents as the one of v2: shellcheck, pyflakes, the user `guest` and the entrypoint `arbitre`. |
| pre-commit | The repository publishes no pre-commit hooks in v3: an entry with `repo: https://github.com/jdx/arbitre` fails once its `rev` names v3. Replace it with a repository-local hook that runs an arbitre you install, or move to hk, as [pre-commit](./hooks.md#pre-commit) describes. A `rev` of v2 keeps working. |
| `go install` | Use `cargo install --locked arbitre` instead, or another method. `go install` keeps installing the last v2 release. |

Building from source needs Rust instead of Go: [Build from source](./install.md#build-from-source) has the commands.

<a id="templates"></a>
## `--format` templates use Tera

v2 read a `--format` value with `{{ }}` as a Go `text/template`. v3 reads it as a [Tera](https://keats.github.io/tera/docs/) template, the template language of mise and hk. A Go template does not work in v3: arbitre recognizes one before it parses it, and exits with status 2 and this message (shortened):

```
template "{{range $err := .}}{{$err.Message}}{{end}}" is a Go template of jactionlint v2, which v3 does not read: a Go template names a variable with $. v3 writes templates in Tera: ...
```

Before you rewrite a template, check whether a built-in format covers it. `--format github` writes annotations for GitHub Actions, `--format sarif` feeds code scanning, and `--format json` or `--format jsonl` with `jq` covers most scripts. [Output formats](./output.md#choose-a-format) lists them.

### What changes in a template

| v2 (Go template) | v3 (Tera) |
| --- | --- |
| The list of findings is `.` | The list of findings is `findings` |
| `{{range $err := .}}...{{end}}` | `{% for f in findings %}...{% endfor %}` |
| `{{if $err.Fix}}...{{end}}` | `{% if f.fix %}...{% endif %}` |
| `$err.Filepath`, `$err.EndLine`, `$err.DocURL` | `f.filepath`, `f.end_line`, `f.doc_url`: the keys of `--format json` |
| `{{json $err}}` | `{{ f \| json }}` |
| `{{toPascalCase $err.ID}}` | `{{ f.id \| toPascalCase }}` |
| `{{replace $err.Filepath "/" "-" "." "_"}}` | `{{ f.filepath \| replace(from="/", to="-") \| replace(from=".", to="_") }}`: Tera's `replace` takes one pair, so chain it |
| `allRules`, `allKinds`, `getVersion` | `allRules()`, `allKinds()`, `getVersion()` |
| `(index . 0).Line` | `findings[0].line` |
| `{{printf "%q" $err.Message}}` | `{{ f.message \| json }}`, a JSON string |

The fields keep their meaning, and take the names of the JSON keys:

| v2 | v3 |
| --- | --- |
| `Message`, `Filepath`, `Line`, `Column`, `Kind`, `Severity`, `Snippet`, `Events`, `Permissions` | `message`, `filepath`, `line`, `column`, `kind`, `severity`, `snippet`, `events`, `permissions` |
| `ID`, `EndLine`, `EndColumn`, `DocURL` | `id`, `end_line`, `end_column`, `doc_url` |
| `Fix` with `Description`, `Unsafe` and `Edits` (`Start`, `End`, `NewText`) | `fix` with `description`, `unsafe` and `edits` (`start`, `end`, `new_text`) |
| `NoFix` with `Code`, `Reason` and `Option` | `no_fix` with `code`, `reason` and `option` |
| A rule of `allRules`: `ID`, `Name`, `Description`, `Group`, `DefaultLevel`, `Profile`, `URL` | A rule of `allRules()`: `id`, `name`, `description`, `group`, `default_level`, `profile`, `url` |
| A kind of `allKinds`: `Name`, `Description` | A kind of `allKinds()`: `name`, `description` |

What stays the same: the template runs once on the list of all findings, arbitre turns `\n`, `\t`, `\\` and the other escapes of the format string into their characters before it parses the template, a template that does not parse exits with status 2, and one that fails while it runs exits with status 3. A finding without a fix has `fix` set to none, and reading `f.fix.description` of such a finding fails the run, so test `{% if f.fix %}` first, as the templates below do.

### The templates of the v2 documentation

Each template of the v2 documentation is shown with its Tera version. On the same findings, the Tera version prints the same bytes as the v2 template did in v2.

The same output as `--format json`:

```
v2: {{json .}}
v3: {{ findings | json }}
```

The same output as `--format jsonl`:

```
v2: {{range $err := .}}{{json $err}}{{end}}
v3: {% for f in findings %}{{ f | json }}{% endfor %}
```

The paths with backslashes:

```
v2: {{range $err := .}}{{replace $err.Filepath "/" "\\\\"}}|{{end}}\n
v3: {% for f in findings %}{{ f.filepath | replace(from="/", to="\\\\") }}|{% endfor %}\n
```

A Markdown report:

````
v2: {{range $err := .}}### Finding at line {{$err.Line}}, column {{$err.Column}} of `{{$err.Filepath}}`\n\n{{$err.Message}}\n\n```\n{{$err.Snippet}}\n```\n\n{{end}}
v3: {% for f in findings %}### Finding at line {{ f.line }}, column {{ f.column }} of `{{ f.filepath }}`\n\n{{ f.message }}\n\n```\n{{ f.snippet }}\n```\n\n{% endfor %}
````

One line per finding, with the fixable ones marked:

```
v2: {{range $err := .}}{{$err.Filepath}}:{{$err.Line}} {{$err.ID}}{{if $err.Fix}} (fixable){{end}}\n{{end}}
v3: {% for f in findings %}{{ f.filepath }}:{{ f.line }} {{ f.id }}{% if f.fix %} (fixable){% endif %}\n{% endfor %}
```

The rule ID, the level, the end of the region, the kind and the documentation of each finding:

```
v2: {{range .}}{{.ID}}:{{.Severity}}:{{.EndLine}}:{{.EndColumn}}:{{.Kind}}:{{.DocURL}}:{{toPascalCase .ID}} {{end}}
v3: {% for f in findings %}{{ f.id }}:{{ f.severity }}:{{ f.end_line }}:{{ f.end_column }}:{{ f.kind }}:{{ f.doc_url }}:{{ f.id | toPascalCase }} {% endfor %}
```

Every rule:

```
v2: {{range $r := allRules}}{{$r.ID}} {{$r.Name}} {{$r.Group}} {{$r.DefaultLevel}} {{$r.Profile}} {{$r.URL}} {{$r.Description}}\n{{end}}
v3: {% for r in allRules() %}{{ r.id }} {{ r.name }} {{ r.group }} {{ r.default_level }} {{ r.profile }} {{ r.url }} {{ r.description }}\n{% endfor %}
```

The fix of each finding, or why it has none:

```
v2: {{range $err := .}}{{if $err.NoFix}}{{$err.NoFix.Code}} {{$err.NoFix.Reason}} {{$err.NoFix.Option}}{{end}}{{if $err.Fix}}{{$err.Fix.Description}} {{range $e := $err.Fix.Edits}}{{$e.Start}}-{{$e.End}}{{json $e.NewText}}{{end}}{{end}}|{{end}}
v3: {% for f in findings %}{% if f.no_fix %}{{ f.no_fix.code }} {{ f.no_fix.reason }} {{ f.no_fix.option }}{% endif %}{% if f.fix %}{{ f.fix.description }} {% for e in f.fix.edits %}{{ e.start }}-{{ e.end }}{{ e.new_text | json }}{% endfor %}{% endif %}|{% endfor %}
```

The first finding, with its message quoted:

```
v2: line is {{(index . 0).Line}}, message is {{(index . 0).Message | printf "%q"}}\n
v3: line is {{ findings[0].line }}, message is {{ findings[0].message | json }}
```

The `json` filter ends its output with a line feed, as `json` did in v2, so the v3 version needs no `\n`. Pass a template in single quotes in a shell, as in v2:

```sh
arbitre --format '{% for f in findings %}{{ f.filepath }}:{{ f.line }} {{ f.id }}{% if f.fix %} (fixable){% endif %}\n{% endfor %}'
```

[Custom templates](./output.md#custom-templates) describes the syntax, the filters and the functions.

<a id="go-api"></a>
## The Go library

v3 has no Go library. The module `github.com/jdx/jactionlint/v2` stays at the last v2 release and gets no v3. A program that imports it has two ways forward:

- Run the `arbitre` command and read `--format json`, `--format jsonl` or `--format sarif`, whose fields are the same in v2 and v3 and are described by a [JSON Schema](./output.md#json-schema-of-the-output). `--export-facts` gives the model of the repository. The exit status says whether the run passed.
- Keep the library of v2 (`go get github.com/jdx/jactionlint/v2@v2.7.2`). It works, but it gets none of the fixes and rules of v3.

The Rust crates that v3 is built from are published to crates.io for `cargo install`, but they are internals with no stability promise. [Go API](./api.md) has the details.

## The command line

v3 parses its command line with [usage](https://usage.jdx.dev), the framework of mise and hk, where v2 used Go's pflag. The commands, the options, their short letters, their defaults and the exit statuses do not change, and neither do `--long=value`, `--long value`, bundled short options (`-vfjson`), `--`, a lone `-` for stdin, options after the files, the values that only follow `=` (`--fix=unsafe`, `--baseline=FILE`) and the refusal of the single-dash options of actionlint. What you can notice:

- **Error messages.** An error of the command line spans several lines, quotes the argument and suggests a similar option. It still exits with status 2. The errors that are not about parsing, such as an invalid `--format` template or `--online` with `--no-online`, keep their text.

  ```text
  $ arbitre --form json
  error: unexpected argument '--form' found

    tip: a similar argument exists: '--format'

  Usage: arbitre [FLAGS] [FILES]… [SUBCOMMAND]

  For more information, try '--help'.
  ```

  <!-- legacy-options:start -->
  v2 printed `jactionlint: unknown option --form (try --help)`. `arbitre -format json` now says `tip: arbitre spells long options with two dashes: '--format'`, and `arbitre run`, `arbitre cache` and `arbitre update` print the same kind of error.
  <!-- legacy-options:end -->
- **Help.** `--help` starts with the description, lists the subcommands and wraps to 80 columns, and the groups of options keep their names and order. `-h` prints a shorter page than `--help`. `--help` is read in order, so `arbitre --help --nope` prints the help where v2 reported `--nope`. A bare `arbitre cache` prints its help to stderr. [The command reference](./cli-reference.md) has every page.
- **Switches** accept `=true` and `=false` only: `--oneline=1`, `--oneline=t` and `-v=false`, which pflag read as booleans, are invalid. `--online-github-com-fallback` and `update --freeze` keep their optional value, `[=BOOL]`, which also accepts `1`, `0`, `t` and `f`.
- **Subcommands come first.** `arbitre -v update` is an invalid command line; write `arbitre update -v`. v2 checked a file named `update`. `arbitre ci.yaml update` still checks two files.
- **Options that a command does not use are unknown to it.** `arbitre update --fix` is an unknown option, where v2 said that `--fix` belongs to the linter, and `arbitre cache ls extra` is an error where v2 ignored `extra`.
- **Completion.** `--completion` also writes scripts for `elvish` and `nu`. A script asks `arbitre` for the candidates on each Tab, so it no longer goes stale after an upgrade, but the script of v2 must be replaced once: see [Shell completion](./usage.md#shell-completion).
- **Words the parser answers.** `arbitre __usage_spec__` prints the [usage spec](https://usage.jdx.dev) of the command line, and `arbitre __complete_word__` answers the completion scripts. To check a file with one of these names, write it as `./__usage_spec__`.

## Other differences

v3 behaves like v2 on every workflow of the tests and on a corpus of 1,503 real workflows. It differs on purpose where v2 crashed, ran out of memory or picked an answer at random, and in a few texts that came from Go's libraries. None of them showed on that corpus.

**Limits on hostile input.** Each limit is far above real workflows:

- An expression nested deeper than 128 levels is an `expression-syntax` error. GitHub itself rejects expressions deeper than 50.
- A `run:` script nested deeper than 100 levels (subshells, blocks, `if`, substitutions) is a parse error, "the script is nested too deeply".
- A YAML document whose aliases expand to more than a million nodes is a YAML syntax error, `document contains excessive aliasing`. v2 expanded it until it ran out of memory.

**A fixed answer where v2 picked one at random.** v2 sometimes took the first of several equal answers from a Go map, whose order is random. v3 takes the first one in the order of the file:

- of several invalid entries of `rules`, `paths` or an option of the config file, the one that is reported;
- of several cycles of `needs:`, the one that `job-needs` reports;
- the other label that `conflicting-runner-labels` names;
- the variable that the fix of `template-injection` reuses when several are set from the same expression, and the job that a reason of `missing-permissions` names;
- of several files that cannot be read, the one whose error is reported (the first in the order of the arguments).

**Texts that came from Go.**

- A YAML syntax error in the config file or in `actions.lock` reads `go-yaml load error at L1.C4: <message>`. v2 also named the stage and the context of the YAML parser, as in `go-yaml load error in scanner (while scanning a quoted scalar) at L1.C4-L2.C1: <message>`.
- When shellcheck prints something that is not its JSON, the error quotes the message of the Rust JSON parser (`expected value at line 1 column 1`) where v2 quoted Go's (`invalid character 'x' looking for beginning of value`).
- On a file that is not valid UTF-8, `invisible-characters` shows the bytes that do not decode as `U+FFFD` in a quoted key, where v2 wrote `\x` escapes.

**Other changes.**

- `--migrate-config` edits the text of the config file: it removes the deprecated keys with the comments right above them and writes their entries into `rules`, and keeps the blank lines, the quotes and the indentation of the other keys. v2 wrote the whole document again. A config file whose top-level mapping is in flow style (`{...}`) is an error.
- An alias (`*a`) in `actions.lock` is read as the node it names. v2 reported that the entry had the wrong shape. `gh actions-lock` writes no aliases.
- The cron schedules of `on.schedule` are computed in the local time zone, as in v2, from the zone files of the system. A zone that only Go's bundled database has is accepted but computed in UTC.
- On Windows, a program is looked up on `PATH` with the extensions of `PATHEXT` only, and the `^~~~` indicator under a character of ambiguous width can be shorter than in v2 on a CJK console.
- `arbitre run`: where v2 printed or wrote the keys of a map in a random order (the inputs of a dispatch, the outputs of a job, the env file of a container), v3 uses the order of the file or sorts them. The cache shim stores its archives without compressing them, so the sizes in its messages differ; an archive saved by either version restores with the other. A step name cut at 77 bytes shows a split letter as `�`.

## What does not change

Apart from the name ([jactionlint is now arbitre](#jactionlint-is-now-arbitre)):

- The rule IDs, their groups, levels and profiles, and the default profile.
- The keys of the config file and their JSON Schema.
- The syntax of the ignore comments, the ignores of the config file and the content of the baseline file.
- Every command line option and its short letter, the meaning of each environment variable, and the exit statuses. [The command line](#the-command-line) lists what changes in the parsing around them.
- The output of `text`, `oneline`, `gcc`, `github`, `summary`, `json`, `jsonl` and `sarif`, byte for byte once `jactionlint` reads `arbitre`. The context hashes of SARIF are the same, under the key `arbitre/contextHash/v1`.
- The fixes of `--fix` and `--diff`, `arbitre update`, the online checks, and `arbitre run`.

## Next steps

- [Installation](./install.md) for every method and how to check the installed version.
- [Custom templates](./output.md#custom-templates) for the Tera syntax of `--format`.
- [Go API](./api.md) for programs that use arbitre.
- [Migrating to v2](./v2-migration.md) if you come from jactionlint 1.x: upgrade to v2 first.
