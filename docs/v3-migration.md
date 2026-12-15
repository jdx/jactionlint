# Migrating to v3

Upgrade from jactionlint v2 to v3: what changes, how to install it, and how to rewrite a `--format` template.

jactionlint v3 is a rewrite of v2 in Rust. It checks the same files with the same rules, and prints the same findings: the rule IDs, the messages, the positions, the profiles, the config file, the ignore comments, the baseline and the command line options are those of v2, and the output formats print the same bytes. The tests of v3 are the golden files that v2 wrote. Most repositories upgrade by changing the version and nothing else. Three things need work: a `--format` template, a `go install` of jactionlint, and a Go program that imports the library.

## What changes

Each row is a change that a user of v2 can notice. The last column links to the section that covers it.

| Change | What you see | What to do | Details |
| --- | --- | --- | --- |
| `--format` templates are Tera | A Go template such as `{{range $err := .}}...{{end}}` exits with status 2 and a message that shows the Tera version of a template. | Rewrite the template in Tera, or use a built-in format. | [Templates](#format-templates-use-tera) |
| `go install` installs v2 | `go install github.com/jdx/jactionlint/v2/cmd/jactionlint@latest` keeps installing the last v2 release. | Install v3 with another method, such as mise, Homebrew or `cargo install`. | [Installation](#installation) |
| No Go library | `github.com/jdx/jactionlint/v2` gets no v3. | Run the command and read its JSON output, or stay on the v2 library. | [The Go library](#the-go-library) |
| `--version` | The third line reads `built with rustc compiler for linux/amd64`, where v2 named its Go version. | Update a script that parses that line. | [Check the installation](./install.md#check-the-installation) |
| A few edge cases | Input that crashed v2 or that v2 handled in a random order now gets a fixed answer. Some error texts are shorter. | Nothing, in most repositories. | [Other differences](#other-differences) |

## Upgrade in four steps

1. Install v3 with the method you use for v2. The archives, the image, the cask, the PyPI project and the action keep their names, so a version bump is enough ([Installation](#installation)).
2. Look for `--format` values with `{{` in your scripts, CI workflows, hk steps and mise tasks, and rewrite them in Tera ([Templates](#format-templates-use-tera)).
3. Run jactionlint as before. A repository that passed v2 passes v3.

   ```sh
   jactionlint
   ```

4. If a Go program imports `github.com/jdx/jactionlint/v2`, make it run the command instead, or keep it on v2 ([The Go library](#the-go-library)).

## Installation

v3 is released under the same names as v2, so each method of [Installation](./install.md) takes v3 by its version:

| Method | What to change |
| --- | --- |
| mise | Nothing for `mise use jactionlint@latest` or `mise upgrade jactionlint`. A pin such as `jactionlint = "2"` in `mise.toml` stays on v2 until you change it to `3`. |
| Homebrew cask | Nothing: `brew upgrade --cask jactionlint` installs v3. |
| PyPI | Nothing: `pip install --upgrade jactionlint`, `pipx upgrade jactionlint` or `uv tool upgrade jactionlint` installs v3. A pin such as `jactionlint<3` stays on v2. |
| Release archives | The archives keep their names (`jactionlint_VERSION_OS_ARCH.tar.gz`, `.zip` for Windows), their platforms and their checksums file. |
| Download script | Pass a v3 version, or none for the newest release. |
| The action `jdx/jactionlint` | Move the ref of `uses:` to a v3 release: its `version` input defaults to the release of the action. A `version` input that you set yourself takes a v3 version as `X.Y.Z`. |
| Docker | `ghcr.io/jdx/jactionlint:3.x.y` and `latest`. The image has the same contents: shellcheck, pyflakes, the user `guest` and the entrypoint `jactionlint`. |
| pre-commit | The repository publishes no pre-commit hooks in v3: an entry with `repo: https://github.com/jdx/jactionlint` fails once its `rev` names v3. Replace it with a repository-local hook that runs a jactionlint you install, or move to hk, as [pre-commit](./hooks.md#pre-commit) describes. A `rev` of v2 keeps working. |
| `go install` | Use `cargo install --locked jactionlint` instead, or another method. `go install` keeps installing the last v2 release. |

Building from source needs Rust instead of Go: [Build from source](./install.md#build-from-source) has the commands.

<a id="templates"></a>
## `--format` templates use Tera

v2 read a `--format` value with `{{ }}` as a Go `text/template`. v3 reads it as a [Tera](https://keats.github.io/tera/docs/) template, the template language of mise and hk. A Go template does not work in v3: jactionlint recognizes one before it parses it, and exits with status 2 and this message (shortened):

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

What stays the same: the template runs once on the list of all findings, jactionlint turns `\n`, `\t`, `\\` and the other escapes of the format string into their characters before it parses the template, a template that does not parse exits with status 2, and one that fails while it runs exits with status 3. A finding without a fix has `fix` set to none, and reading `f.fix.description` of such a finding fails the run, so test `{% if f.fix %}` first, as the templates below do.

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
jactionlint --format '{% for f in findings %}{{ f.filepath }}:{{ f.line }} {{ f.id }}{% if f.fix %} (fixable){% endif %}\n{% endfor %}'
```

[Custom templates](./output.md#custom-templates) describes the syntax, the filters and the functions.

<a id="go-api"></a>
## The Go library

v3 has no Go library. The module `github.com/jdx/jactionlint/v2` stays at the last v2 release and gets no v3. A program that imports it has two ways forward:

- Run the `jactionlint` command and read `--format json`, `--format jsonl` or `--format sarif`, whose fields are the same in v2 and v3 and are described by a [JSON Schema](./output.md#json-schema-of-the-output). `--export-facts` gives the model of the repository. The exit status says whether the run passed.
- Keep the library of v2 (`go get github.com/jdx/jactionlint/v2@v2.7.2`). It works, but it gets none of the fixes and rules of v3.

The Rust crates that v3 is built from are published to crates.io for `cargo install`, but they are internals with no stability promise. [Go API](./api.md) has the details.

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
- `git` runs without a timeout for `--changed-since` and `unmatched-paths-filter`, where v2 stopped it after 60 and 30 seconds.
- On Windows, a program is looked up on `PATH` with the extensions of `PATHEXT` only, and the `^~~~` indicator under a character of ambiguous width can be shorter than in v2 on a CJK console.
- `jactionlint run`: where v2 printed or wrote the keys of a map in a random order (the inputs of a dispatch, the outputs of a job, the env file of a container), v3 uses the order of the file or sorts them. The cache shim stores its archives without compressing them, so the sizes in its messages differ; an archive saved by either version restores with the other. A step name cut at 77 bytes shows a split letter as `�`.

## What does not change

- The rule IDs, their groups, levels and profiles, and the default profile.
- The config file `.github/jactionlint.yaml`, its keys and its JSON Schema.
- Ignore comments, the ignores of the config file and the baseline file.
- Every command line option, environment variable and exit status.
- The output of `text`, `oneline`, `gcc`, `github`, `summary`, `json`, `jsonl` and `sarif`, byte for byte, and the fingerprints of SARIF, so code scanning keeps its alerts.
- The fixes of `--fix` and `--diff`, `jactionlint update`, the online checks and their cache, and `jactionlint run`.

## Next steps

- [Installation](./install.md) for every method and how to check the installed version.
- [Custom templates](./output.md#custom-templates) for the Tera syntax of `--format`.
- [Go API](./api.md) for programs that use jactionlint.
- [Migrating to v2](./v2-migration.md) if you come from jactionlint 1.x: upgrade to v2 first.
