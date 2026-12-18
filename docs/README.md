# Documentation index

This directory holds the pages of the arbitre documentation. The site [arbitre.jdx.dev](https://arbitre.jdx.dev) is the canonical rendering, and the release archives ship the same files in `docs/`.

| Page | Read it when |
| ---- | ------------ |
| [Installation](install.md) | you choose how to install arbitre (mise, Homebrew, a release archive, the download script, Docker or Cargo) and check that it works. |
| [Run arbitre](usage.md) | you run arbitre on a repository, files or stdin, choose a profile, explain a rule or set up shellcheck, pyflakes and completion. |
| [Ignore findings](ignore.md) | you accept a finding and silence it with a comment, an option, the config file or a zizmor comment. |
| [Adopt new checks with a baseline](baseline.md) | you adopt a stricter profile before everything is fixed: record a baseline so that only new findings fail. |
| [Fix findings automatically](fix.md) | you preview and apply the automatic fixes and want to know why a finding is not fixed. |
| [Run workflows locally](run.md) | you run the jobs of a workflow on your machine with `arbitre run` and want to know what the sandbox allows and how a local run differs from GitHub. |
| [Update actions](update.md) | you update the actions that your workflows use with `arbitre update`, with a cooldown, tag filters and pins to a commit. |
| [Run arbitre in CI](ci.md) | you run arbitre on GitHub Actions with the action, mise, Docker or the download script and show findings as annotations or code scanning alerts. |
| [Git hooks and editors](hooks.md) | you run arbitre from hk or pre-commit, or connect an editor or another tool. |
| [Online checks](online.md) | you turn on the checks that ask GitHub about the actions a workflow uses and want to know what they send and what happens when GitHub does not answer. |
| [Configuration](config.md) | you create `.github/arbitre.yaml` or look up a key, a profile or the level of a rule. |
| [Command line](cli.md) | you look up an option, an environment variable, a program, a network host or the exit status. |
| [Output formats](output.md) | you choose an output format for annotations, code scanning or scripts, or look up the fields of a finding. |
| [Checks](checks.md) | you hold a finding or a rule ID and want to know what is checked, with an example and the fix. |
| [Rules](rules.md) | you look up the group, default level, profile, fix and options of a rule. |
| [Go API](api.md) | you use arbitre from a program, or a Go program still imports the library of v2. |
| [References](reference.md) | you look up the GitHub documentation, the specifications and the tools behind the checks. |
| [Coming from actionlint](actionlint.md) | you switch a repository from actionlint and keep the same findings with the `correctness` profile. |
| [Migrating to v3](v3-migration.md) | you upgrade from v2 to v3, the rewrite in Rust: installation, `--format` templates in Tera, and the few differences you can notice. |
| [Migrating to v2](v2-migration.md) | you upgrade a repository from jactionlint 1.x to v2: what breaks and how to fix it. |
| [arbitre and zizmor](zizmor-parity.md) | you run zizmor and want to run arbitre beside it or in its place. |
| [zizmor comparison measurements](zizmor-measurements.md) | you decide whether a rule is ready for the default profile and want the dated measurements. |
| [Playground](https://arbitre.jdx.dev/playground) | you check a workflow in the browser without installing arbitre. |
