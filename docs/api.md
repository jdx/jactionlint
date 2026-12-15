# Go API

jactionlint v3 is written in Rust and has no library API. The Go library `github.com/jdx/jactionlint/v2` is the API of v2: it stays at the releases of v2 and has no v3 successor. This page says what to use from a program instead: the command and its documented output, or, for a Go program that cannot move yet, the library of v2.

## Use the command from a program

The command is the interface of jactionlint: its options, its configuration file and its output formats are what each release keeps compatible. Run it as a process and read what it prints:

| You want | Run | Read |
| --- | --- | --- |
| The findings, with their rule IDs, positions, levels and fixes | `jactionlint --format json` (or `jsonl` for one finding per line) | [The fields of a finding](./output.md#fields-of-a-finding), checked by the [JSON Schema of the output](./output.md#json-schema-of-the-output) |
| Findings for code scanning or an editor | `jactionlint --format sarif` | [SARIF](./output.md#sarif) |
| Whether the run passed | The exit status | [Exit status](./cli.md#exit-status) |
| What the workflows declare: events, permissions, calls, inputs | `jactionlint --export-facts` | [Export the facts of the repository](./output.md#export-the-facts-of-the-repository) |
| Fixed files, or the diff of the fixes | `jactionlint --fix`, `jactionlint --diff` | [Fix findings automatically](./fix.md) |
| The rules and their metadata | `jactionlint --list-rules`, `jactionlint --explain ID` | [Rules](./rules.md) |
| The schema of the configuration file | `jactionlint --print-config-schema` | [Configuration](./config.md) |

Pass `-` and `--stdin-filename` to lint text that is not in a file. Every option is in [the command line reference](./cli.md#command-line-options).

## The Rust crates

jactionlint is published to [crates.io](https://crates.io/crates/jactionlint) as the crate `jactionlint` and the internal crates it depends on (`jactionlint-core`, `jactionlint-workflow`, `jactionlint-rules` and the others), because `cargo install jactionlint` needs them there. They are internals with no stability promise: they share one `0.x` version, and any release may change or remove what they export. Do not build on them; run the command instead. A Rust library API, if there is one, is a later decision.

## The Go library of v2

A Go program that imports `github.com/jdx/jactionlint/v2` keeps working with the last release of v2, which gets no further changes:

```sh
go get github.com/jdx/jactionlint/v2@v2.7.2
```

[pkg.go.dev](https://pkg.go.dev/github.com/jdx/jactionlint/v2) has its reference, and [this page as of v2.7.2](https://github.com/jdx/jactionlint/blob/v2.7.2/docs/api.md) shows how to lint, fix, run the online checks and add a rule of your own with it. The rule IDs, the configuration file and the output of v2 and v3 are the same, so a Go program that reads the JSON output of the v2 command can run the v3 command without a change. [Migrating to v3](./v3-migration.md) lists what differs.

## Library versioning

v3 versions the command, not a library. Its major version changes when the command line, the configuration file or the output change in a way that breaks a user; the internal crates are versioned apart from it and promise nothing.

The Go library of v2 followed semantic import versioning: the module path ends in `/v2`, and every v2 release kept its exported API compatible. It stays at v2.

## Go version compatibility

The Go library of v2 needs the Go version that the `go` line of [its go.mod](https://github.com/jdx/jactionlint/blob/v2.7.2/go.mod) names, or a newer one. The command of v3 needs no Go at all.

## Next steps

- [Output formats](./output.md) for the JSON, JSON Lines and SARIF output that a program reads.
- [Migrating to v3](./v3-migration.md) for what changed between v2 and v3.
- [The Go programs of v2](./v2-migration.md#go-api) for what changed between the v1 and v2 libraries.
