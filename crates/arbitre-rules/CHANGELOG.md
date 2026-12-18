# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.0.2](https://github.com/jdx/arbitre/compare/arbitre-rules-v0.0.1...arbitre-rules-v0.0.2) - 2026-12-18

### Added

- *(skipped-required-check)* report required checks skipped by a job condition ([#436](https://github.com/jdx/arbitre/pull/436))

### Fixed

- *(concurrency)* count the values of case() in a concurrency group ([#448](https://github.com/jdx/arbitre/pull/448))
- *(concurrency-limits)* skip callers of reusable workflows that declare concurrency ([#444](https://github.com/jdx/arbitre/pull/444))

### Other

- *(release)* update the version to 3.0.0 in the download script, action.yml and the docs

## [0.0.1](https://github.com/jdx/arbitre/compare/arbitre-rules-v0.0.0...arbitre-rules-v0.0.1) - 2026-12-17

### Added

- *(rust)* port the scripts family of rules ([#416](https://github.com/jdx/arbitre/pull/416))
- *(untrusted-checkout)* cover the unsafe-checkout audit of zizmor ([#395](https://github.com/jdx/arbitre/pull/395))
- *(update)* add `jactionlint update` for action updates and SHA pinning ([#335](https://github.com/jdx/arbitre/pull/335))
- [**breaking**] use POSIX/GNU command line options only ([#85](https://github.com/jdx/arbitre/pull/85))
- [**breaking**] add the correctness, default and pedantic profiles and consolidate rule IDs ([#79](https://github.com/jdx/arbitre/pull/79))
- [**breaking**] add stable rule IDs, severities, profiles and native output formats (v2) ([#47](https://github.com/jdx/arbitre/pull/47))
- import upstream actionlint PRs and fix upstream issues #747-#750 ([#11](https://github.com/jdx/arbitre/pull/11))
- support windows-11-vs2026-arm runner

### Fixed

- apply zizmor ignores like zizmor, show rule IDs, lint every action, skip policy rules in generated files ([#91](https://github.com/jdx/arbitre/pull/91))
- fix CI badge and link in readme
- fix README.md update is not added on version bump
- fix error message when invalid escape is found in glob
- fix descriptions in readme following the changes in documents
- fix typos and add missing usage in man/actionlint.1
- fix number after 0 did not cause an error in exponent part and hex number
- fix position of lex error is off-by-one
- fix articles in documents
- fix typo in test data and README
- fix link to filter pattern official document in README
- fix error position on invalid backslash in ref name glob patterns
- fix column of error position when it occurs in quoted string
- fix validating format() arguments
- fix build from source section
- fix typo in 'Why?' section
- fix pyflakes integration rule document
- fix typo and explain what download script does
- fix unit test failure on Windows

### Other

- update version to 2.7.2 in download-jactionlint.bash and the action examples
- update version to 2.7.1 in download-jactionlint.bash and the action examples
- lead the landing page and the README with check, fix, run and update ([#371](https://github.com/jdx/arbitre/pull/371))
- update version to 2.7.0 in download-jactionlint.bash and the action examples
- enable Entire checkpoints, graph, brain and search ([#362](https://github.com/jdx/arbitre/pull/362))
- update version to 2.6.0 in download-jactionlint.bash and the action examples
- update version to 2.5.0 in download-jactionlint.bash and the action examples
- *(run)* document running workflows locally and add run --explain ([#324](https://github.com/jdx/arbitre/pull/324))
- update version to 2.4.0 in download-jactionlint.bash and the action examples
- update version to 2.3.0 in download-jactionlint.bash and the action examples
- rewrite the README and redesign the home page ([#293](https://github.com/jdx/arbitre/pull/293))
- rewrite the documentation and split the usage guide ([#281](https://github.com/jdx/arbitre/pull/281))
- link to jactionlint.jdx.dev instead of GitHub blob pages ([#259](https://github.com/jdx/arbitre/pull/259))
- credit actionlint, zizmor, ghlint and other projects in NOTICE.md ([#258](https://github.com/jdx/arbitre/pull/258))
- rewrite the v2 migration guide, contributing policy and zizmor comparison for the shipped behavior ([#80](https://github.com/jdx/arbitre/pull/80))
- describe the correctness, security and policy tiers and plan v2 ([#45](https://github.com/jdx/arbitre/pull/45))
- recommend mise for installing jactionlint ([#43](https://github.com/jdx/arbitre/pull/43))
- rename the binary, package and product to jactionlint ([#36](https://github.com/jdx/arbitre/pull/36))
- rename the project to jdx/jactionlint ([#34](https://github.com/jdx/arbitre/pull/34))
- Merge origin/main into merge-clean-prs
- rebrand README as jdx's actionlint, add jdx to LICENSE ([#2](https://github.com/jdx/arbitre/pull/2))
- bump up version to v1.7.12
- Add macos-26-intel
- bump up version to v1.7.11
- Add macos-26-large and windows-2025-vs2026 to other files
- bump up version to v1.7.10
- remove macOS 13 runner labels
- remove macOS runner labels with "xl" suffixes
- bump up version to v1.7.9
- update README example & include `ubuntu-slim` in `defaultRunnerOSCompats` with `compatUbuntu2404`
- bump up version to v1.7.8
- follow the URL change in the official security document
- add `macos-15-intel` runner label support
- remove `windows-2019` runner label support which was dropped in Jun 2025
- add `macos-26` and `macos-26-xlarge` runner label support
- ubuntu-20.04 is no longer supported
- update example errors in README
- bump up version to v1.7.7
- bump up version to v1.7.6
- bump up version to v1.7.5
- Merge pull request #491 from ericcornelissen/runner-windows-2025
- update URL to the security guide in error messages
- Add support for `windows-2025` runner
- remove macOS 12 runner labels (closes #465)
- remove outdated section from readme and small fixes
- update readme document to link to the latest stable version of docs
- use link to the latest version of 'Checks' document instead of HEAD
- remove runner labels which are no longer available (fix #452)
- add `macos-15` runner label support
- remove `macos-11.0` runner label
- update list of supported runner labels in an error msg in README
- remove `macos-11` runner label support which was dropped in Jun 2024
- fix typos and style
- update outdated description in README.md and api.md
- update outdated versions in example inputs
- tweak readme for local reusable workflow checks
- update link to filter pattern cheat sheet
- ubuntu-22.04 is now public beta
- Merge pull request #135 from shogo82148/bump-actions-runs-on-node16
- bump actions that support node16
- macos-12 is now available
- hello windows-2022 runner
- goodbye ubuntu-16.04 worker
- update docs with new official security doc
- link to the new official security document instead of securitylab blog post
- describe what tools are integrated to actionlint in summary
- describe how to use official Docker image
- check conflicts with "windows", "macos", "linux" self-hosted runner labels
- small doc fixes
- add link to documents in help message and manual
- add quick start to README.md
- separate long README.md into docs/*.md
- use short gif for main screenshot
- update main example workflow
- describe untrusted inputs check in documents
- refactor lexing number literals
- typo
- omit contiguous characters in long lex error message
- describe automatic generation of the webhooks table
- deploy manual as https://rhysd.github.com/actionlint/usage.html
- report error on scheduled job more frequently than once per every 5 minutes ([#14](https://github.com/jdx/arbitre/pull/14))
- add note that only major version ref is supported for popular actions
- Fix README.md ([#13](https://github.com/jdx/arbitre/pull/13))
- move permission checks from syntax check to permissions rule
- describe permissions rule and add example test for it
- tweak features description and describe more APIs in README
- describe action inputs/outputs check as feature
- describe strictly typing local action outputs and add example tests for it
- cache local action metadata not to repeat reading/parsing metadata files
- describe strictly typing properties of outputs object from popular action in document
- describe popular action input check in document
- check popular action inputs in 'action' rule
- define exit statuses for each command results
- use new hash permalink for playground links
- add link to reviewdog supporting actionlint officially
- build darwin/arm64 binary on release ([#1](https://github.com/jdx/arbitre/pull/1))
- add reference links to README.md
- tweak introduction and checks documents
- improve messages on glob syntax errors
- update size of screenshot
- describe glob rule in document and add examples as tests
- remove playground links from shellcheck/pyflakes rule document
- add usage on CI services to man manual
- reword 'provided' -> 'given'
- add playground links to rule document
- describe only playground in README.md
- describe content of screenshot as comment
- describe how to install shellcheck in installation instruction
- update size of main screenshot image
- add right margin to code snippets in example output
- update example outputs after adding top margin in code snippet
- separate command implementation from cmd/actionlint/main.go to command.go for testability
- use screenshot for example output
- add -color option to force colorful output
- describe pyflakes integration in document
- describe simpler steps to run actionlint on CI
- describe 'executable' output set by download script
- prefer `go install` to `go get` and introduce shell script syntax highlights in doc
- tweak introduction
- clarify version is for tool, not for library
- add tests for checking if: condition without ${{ }} includes any operators
- sanitize ${{ }} in script with underscores rather than spaces
- describe bug reporting and tweak explanations
- move download script in scripts/ directory
- add download script for easily using action on CI
- add API document badge to readme
- add installation instruction for pre-built binaries and Homebrew
- add 'Testing' section
- add list of links to each checks
- describe env var name check and add example test for it
- describe hardcoded credentials check and add example test for it
- describe IDs uniqueness check and add example test for it
- describe shell name check and add example test for it
- describe checks for action spec and add example tests for them
- increment section header levels
- describe runner labels check and add example tests for it
- describe schedule event validation and add example test for it
- describe matrix values check and webhook validation, add example tests for them
- describe job dependencies checks and add example tests for them
- describe shellcheck integration and add example tests for it
- desribe matrix check and add example test for it
- describe type checks and add example tests for them
- describe syntax check for expression and add example test for it
- add examples for unexpected/missing/empty keys
- add first example test case
- improve error message on unknown runner label
- describe README document except for 'Checks' section
- add first CI workflow
- change directories structure
