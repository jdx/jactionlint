# generate-config-schema

generate-config-schema writes the three JSON Schemas of jactionlint into [schema/](../../schema): one for the config file, one for the output of `--format json` and one for the document of `--export-facts`. It is the tool `schema` of `cargo xtask`, in [crates/xtask/src/schema.rs](../../crates/xtask/src/schema.rs); v2 had it in Go in this directory. Run it after you add or change a rule, a rule option or a config key, and commit the result.

| File | Describes | Built from |
| --- | --- | --- |
| `jactionlint-config.json` | The config file `.github/jactionlint.yaml`. | The rule IDs and the options of each rule come from the rule registry ([rule_table.rs](../../crates/jactionlint-config/src/rule_table.rs)). The other keys are written in [schema.rs](../../crates/jactionlint-config/src/schema.rs). |
| `jactionlint-output.json` | The findings of `--format json` and `--format jsonl`. | `output_schema` in [schema.rs](../../crates/jactionlint-config/src/schema.rs). |
| `jactionlint-facts.json` | The document of `--export-facts`. | [facts_schema.json](../../crates/jactionlint-data/src/facts_schema.json) of `jactionlint-data`, the source of the schema, which the types of the facts are checked against. |

`jactionlint --print-config-schema`, `jactionlint --print-output-schema` and `jactionlint --print-facts-schema` print the same three documents.

## When to run it

Run it whenever the registry or the config keys change, because the rule IDs and rule options are part of the schema. The schema is not part of `mise run generate`, so `mise run generate` does not refresh it.

| Command | Use |
| --- | --- |
| `mise run schema` | Writes the three files. |
| `mise run schema:check` | Fails when a file is outdated and writes nothing. |

An outdated file fails in each of these places:

- The hk step `config_schema` of `hk.pkl`. `hk check --all` (`mise run lint`, the `lint` job of CI and the pre-push hook) runs the check, and `hk fix --all` (`mise run lint-fix`) runs the generator.
- The tests `schemas_are_up_to_date` of `cargo xtask` and `config_schema_matches_v2` and `output_schema_matches_v2` of `jactionlint-config`, which `cargo test --workspace` runs.
- The task `mise run schema:check`.

## Prerequisites

Rust (rustup). The tool uses no network and no other program.

## Usage

Run the tool from the repository root, because the default output directory `schema` is relative to the working directory.

```
cargo xtask schema [--check] [dstdir]
```

| Argument | Meaning | Default |
| --- | --- | --- |
| `--check` | Compares the files with what the registry produces, writes nothing and exits with status 1 for an outdated file. It names the file and the command that fixes it. | off |
| `dstdir` | The directory that holds the three files. | `schema` |

`-check` works too. A Windows checkout with CRLF line endings is compared as if it had LF.

```sh
cargo xtask schema
cargo xtask schema --check
```

## How it works

The tool calls `config_schema` and `output_schema` of `jactionlint-config` and takes `FACTS_SCHEMA` of `jactionlint-data`, from the working tree, and writes the three documents as indented JSON in the JSON Schema draft-07 format. The config schema has an entry for every rule ID with the options of that rule, so editors complete and check them.

The published location of the config schema is the constant `CONFIG_SCHEMA_URL`, the raw URL of the file on the `main` branch. `jactionlint --init-config` writes a `# yaml-language-server: $schema=` comment with that URL at the top of the config file, so editors that read the comment use the schema without any registration. A schema change reaches those editors when it reaches `main`.

## Publishing to SchemaStore

This repository does not register the schema in SchemaStore. An entry there gives `.github/jactionlint.yaml` the schema in editors that do not read the comment:

1. Fork [SchemaStore/schemastore](https://github.com/SchemaStore/schemastore) and add an entry to `src/api/json/catalog.json` with `name: "jactionlint"`, a `description`, `fileMatch: [".github/jactionlint.yaml", ".github/jactionlint.yml"]` and `url` set to the raw URL of `schema/jactionlint-config.json`. Use a tag in the URL, such as `.../vX.Y.Z/schema/...`, if you prefer a stable version to `main`.
2. Follow the contribution guide of SchemaStore for the checks that it runs on a catalog entry. They change over time.
3. Open the pull request and wait for the review. Update `url` when the schema moves.

## Pitfalls

- Edit the text of the schemas in Rust, not in schema/. The description of a rule comes from its `RuleInfo` (summary, group, profile, default level and documentation URL), the description of a rule option from its `RuleOption`, and the descriptions of the other keys are strings in `schema.rs`. The facts schema is edited in `facts_schema.json` itself.
- A schema change reaches editors when it reaches `main`, because the published URL is the raw file of that branch. Review the diff of `schema/` like code.

## Tests

`schemas_are_up_to_date` compares the files in `schema/` with the generated documents, and the tests of `schema.rs` in `jactionlint-config` check the content of the schemas, for example that they know every rule, option and key of the parser. The tests of `facts_tests.rs` check that the facts schema names every field of the types:

```sh
cargo test -p xtask schema
cargo test -p jactionlint-config schema
cargo test -p jactionlint-data facts
```

## Next steps

- [Configuration reference](../../docs/config.md): the keys and rule options that the config schema describes.
- [Output formats](../../docs/output.md): the fields that the output schema describes.
- [Scripts and generated files](../README.md): the other tools, and what to run after a change.
