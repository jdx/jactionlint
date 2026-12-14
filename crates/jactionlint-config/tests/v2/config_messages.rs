//! Messages of v2 (`jactionlint -c FILE`) for broken and deprecated config files, recorded with the v2 binary.
//! Each case is the content of a config file and the lines v2 prints about it; `{path}` stands for the path of the file.

pub const CASES: &[(&str, &str)] = &[
    (
        "self-hosted-runner: 42\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `42` into struct { Labels []string \"yaml:\\\"labels\\\"\"; StrictLabels bool \"yaml:\\\"strict-labels\\\"\"; Providers []string \"yaml:\\\"providers\\\"\" }",
    ),
    (
        "online: abc\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `abc` into bool",
    ),
    (
        "online: [1]\nconfig-variables: 3\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into bool; line 2: cannot construct !!int `3` into []string",
    ),
    (
        "profile: [a]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into jactionlint.Profile",
    ),
    (
        "rules: {unpinned-uses: 3}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid severity \"3\". available values are \"off\", \"info\", \"warn\" and \"error\" at line 1, column 24",
    ),
    (
        "rules:\n  unpinned-uses: 3\n",
        "could not parse config file {path}: yaml: construct errors: line 2: invalid severity \"3\". available values are \"off\", \"info\", \"warn\" and \"error\" at line 2, column 18",
    ),
    (
        "rules: 4\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `4` into map[string]jactionlint.RuleConfig",
    ),
    (
        "paths: 4\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `4` into map[string]jactionlint.PathConfig",
    ),
    (
        "paths: {\"*.yml\": 3}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `3` into jactionlint.PathConfig",
    ),
    (
        "max-run-lines: abc\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `abc` into int",
    ),
    (
        "timeout-minutes: {max: x}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into float64",
    ),
    (
        "update: {cooldown-days: x}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into int",
    ),
    (
        "online-options: {cache-ttl: 5}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `5` into time.Duration",
    ),
    (
        "online-options: {cache-ttl: abc}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `abc` into time.Duration",
    ),
    ("online-options: {cache-ttl: 5m}\n", ""),
    (
        "online-options: {cache-ttl: -5m}\n",
        "could not parse config file {path}: \"online-options.cache-ttl\" must not be negative in \"online-options\"",
    ),
    (
        "online-options: {retries: 11}\n",
        "could not parse config file {path}: \"online-options.retries\" must be between 0 and 10 in \"online-options\"",
    ),
    (
        "online-options: {concurrency: 33}\n",
        "could not parse config file {path}: \"online-options.concurrency\" must be 0 (the default) or between 1 and 32 in \"online-options\"",
    ),
    ("online-options: {mode: cache}\n", ""),
    (
        "online-options: {mode: bogus}\n",
        "could not parse config file {path}: invalid online mode \"bogus\". available values are \"true\", \"cache\", \"strict\" and \"cache,strict\" in \"online-options\"",
    ),
    (
        "online-options: {mode: \"true\"}\n",
        "could not parse config file {path}: invalid online mode \"true\". available values are \"cache\", \"strict\" and \"cache,strict\" in \"online-options\"",
    ),
    (
        "online-options: {api-url: \"ftp://x\"}\n",
        "could not parse config file {path}: invalid GitHub API URL: it must be like https://api.github.com in \"online-options\"",
    ),
    (
        "online-options: {api-url: \"https://u:p@x\"}\n",
        "could not parse config file {path}: invalid GitHub API URL: it must not contain credentials in \"online-options\"",
    ),
    (
        "online-options: {allow: [\"a\"]}\n",
        "could not parse config file {path}: invalid pattern \"a\" in \"online-options.allow\": it must be like \"owner/repo\", \"owner/*\" or \"*/repo\" in \"online-options\"",
    ),
    (
        "online-options: {deny: [\"a/b?\"]}\n",
        "could not parse config file {path}: invalid pattern \"a/b?\" in \"online-options.deny\": only \"*\" is a wildcard in \"online-options\"",
    ),
    (
        "online-options: {mood: x}\n",
        "could not parse config file {path}: unknown key \"mood\" in \"online-options\" at line 1, column 18. did you mean \"mode\"?",
    ),
    (
        "required-actions: 3\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `3` into []jactionlint.RequiredActionRule",
    ),
    (
        "required-actions: [{action: \"\"}]\n",
        "could not parse config file {path}: \"action\" is required in \"required-actions\" item at index 0",
    ),
    (
        "required-actions: [{action: \"a/b@v1\"}]\n",
        "could not parse config file {path}: invalid action \"a/b@v1\" in \"required-actions\": it must be like \"owner/repo\" without \"@version\"; put the version in \"version\"",
    ),
    (
        "required-actions: [{action: \"./x\"}]\n",
        "could not parse config file {path}: invalid action \"./x\" in \"required-actions\": it must be like \"owner/repo\" without \"@version\"; put the version in \"version\"",
    ),
    (
        "required-actions: [{action: \"abc\"}]\n",
        "could not parse config file {path}: invalid action \"abc\" in \"required-actions\": it must be like \"owner/repo\" without \"@version\"; put the version in \"version\"",
    ),
    (
        "required-actions: [{action: a/b, version: v1, x: 1}]\n",
        "could not parse config file {path}: unknown key \"x\" in \"required-actions\" at line 1, column 47. available keys are \"action\", \"version\"",
    ),
    (
        "required-checks: [3]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: an item of \"required-checks\" must be a mapping at line 1, column 19",
    ),
    (
        "required-checks: [{events: [push]}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"name\" is required in an item of \"required-checks\" at line 1, column 19",
    ),
    (
        "required-checks: [{name: \"\"}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"name\" in \"required-checks\" must be a non-empty string at line 1, column 26",
    ),
    (
        "required-checks: [{name: x, events: [nope]}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: unknown event \"nope\" in \"required-checks\" at line 1, column 37. available events are \"merge_group\", \"pull_request\", \"pull_request_target\", \"push\"",
    ),
    (
        "required-checks: [{name: x, branches: [\"main*\"]}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: branch \"main*\" in \"required-checks\" must be a literal branch name, not a pattern, at line 1, column 39",
    ),
    (
        "required-checks: [{name: x, branches: []}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"branches\" in \"required-checks\" must be a non-empty list of strings at line 1, column 39",
    ),
    (
        "baseline: [3]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into string",
    ),
    ("baseline: true\n", ""),
    (
        "baseline: 2027-01-01\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!timestamp `2027-01-01` into string",
    ),
    (
        "ignores: 3\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `3` into []jactionlint.ConfigIgnore",
    ),
    (
        "ignores: [3]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: an item of \"ignores\" must be a mapping at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: an item of \"ignores\" for \"unpinned-uses\" needs at least one of \"file\", \"uses\", \"job\" and \"step\". to turn the rule off everywhere, use \"rules\" at line 1, column 11",
    ),
    (
        "ignores: [{rule: nope, file: x}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: unknown rule ID \"nope\" in \"ignores\". see https://jactionlint.jdx.dev/rules for all rule IDs at line 1, column 11",
    ),
    (
        "ignores: [{file: x}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"rule\" is required in an item of \"ignores\" at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses, file: \"[\"}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid glob pattern \"[\" in \"file\" of \"ignores\" at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses, file: x, expires: 2027-13-01}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid date \"2027-13-01\" in \"expires\" of \"ignores\". write it as YYYY-MM-DD at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses, file: x, expires: \"2027-02-29\"}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid date \"2027-02-29\" in \"expires\" of \"ignores\". write it as YYYY-MM-DD at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses, uses: \"/(/\"}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid regular expression \"/(/\" in \"uses\" of \"ignores\": error parsing regexp: missing closing ): `(` at line 1, column 11",
    ),
    (
        "ignores: [{rule: unpinned-uses, job: [x]}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"job\" in \"ignores\" must be a string at line 1, column 38",
    ),
    (
        "ignores: [{rule: [a, [b]], job: x}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"rule\" in \"ignores\" must be a rule ID or a list of rule IDs at line 1, column 22",
    ),
    (
        "ignores: [{rule: unpinned-uses, job: x, allow-unused: yes}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"allow-unused\" in \"ignores\" must be true or false at line 1, column 55",
    ),
    (
        "ignores: [{rule: unpinned-uses, jobb: x}]\n",
        "could not parse config file {path}: unknown key \"jobb\" in \"ignores\" at line 1, column 33. did you mean \"job\"?",
    ),
    (
        "ignores: [{rule: misfeature-custom-shell, job: x}]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: unknown rule ID \"misfeature-custom-shell\" in \"ignores\". the rule ID \"misfeature-custom-shell\" was merged into \"misfeature\" before 2.0: its findings are the ones of \"misfeature\" with the option \"pedantic\", which the pedantic profile turns on. write \"rules: {misfeature: {pedantic: true}}\" to turn them on at line 1, column 11",
    ),
    (
        "online: 1\nprofile: 2\nplatform: [x]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `1` into bool; line 3: cannot construct !!seq into string",
    ),
    (
        "online: true\nonline: false\n",
        "could not parse config file {path}: yaml: construct errors: line 2: mapping key \"online\" already defined at line 1",
    ),
    (
        "foo\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `foo` into jactionlint.Config",
    ),
    (
        "- a\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into jactionlint.Config",
    ),
    ("rules:\n  unpinned-uses:\n", ""),
    ("paths:\n  x:\n", ""),
    ("online: yes\n", ""),
    (
        "online: !!str true\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `true` into bool",
    ),
    (
        "max-run-lines: 3.0\n",
        "warning: config file {path}: \"max-run-lines\" is deprecated and will be removed in a future version. use \"rules: {max-run-lines: {level: error, max: 3}}\" instead. run \"jactionlint --migrate-config\" to rewrite the file",
    ),
    (
        "max-run-lines: 0x10\n",
        "warning: config file {path}: \"max-run-lines\" is deprecated and will be removed in a future version. use \"rules: {max-run-lines: {level: error, max: 16}}\" instead. run \"jactionlint --migrate-config\" to rewrite the file",
    ),
    (
        "max-run-lines: 99999999999999999999\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!float `9999999...` into int",
    ),
    ("max-run-lines: -1\n", "could not parse config file {path}: \"max-run-lines\" must not be negative but got -1"),
    (
        "max-run-lines: 0\n",
        "warning: config file {path}: \"max-run-lines\" is deprecated and will be removed in a future version. use \"rules: {max-run-lines: off}\" instead. run \"jactionlint --migrate-config\" to rewrite the file",
    ),
    (
        "rules: {max-run-lines: {max: 3.5}}\n",
        "could not parse config file {path}: invalid value 3.5 for option \"max\" of rule \"max-run-lines\" in \"rules\": it must be a non-negative integer",
    ),
    (
        "rules: {max-run-lines: {max: -1}}\n",
        "could not parse config file {path}: invalid value -1 for option \"max\" of rule \"max-run-lines\" in \"rules\": it must be a non-negative integer",
    ),
    ("rules: {max-run-lines: {max: 010}}\n", ""),
    (
        "rules: {max-run-lines: {max: 18446744073709551615}}\n",
        "could not parse config file {path}: invalid value 18446744073709551615 for option \"max\" of rule \"max-run-lines\" in \"rules\": it is too large: the greatest value is 9223372036854775807",
    ),
    (
        "rules: {max-run-lines: {level: 3}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"level\" must be one of \"off\", \"info\", \"warn\" and \"error\" at line 1, column 32",
    ),
    (
        "rules: {max-run-lines: {level: [a]}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: \"level\" must be one of \"off\", \"info\", \"warn\" and \"error\" at line 1, column 32",
    ),
    (
        "rules: {max-run-lines: [a]}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: a rule must be configured with a level or a mapping at line 1, column 24",
    ),
    (
        "rules: {foo: off}\n",
        "could not parse config file {path}: unknown rule ID \"foo\" in \"rules\" at line 1, column 9. see https://jactionlint.jdx.dev/rules for all rule IDs",
    ),
    (
        "rules: {unpined-uses: off}\n",
        "could not parse config file {path}: unknown rule ID \"unpined-uses\" in \"rules\" at line 1, column 9. did you mean \"unpinned-uses\"? see https://jactionlint.jdx.dev/rules for all rule IDs",
    ),
    (
        "rules: {misfeature-custom-shell: off}\n",
        "could not parse config file {path}: unknown rule ID \"misfeature-custom-shell\" in \"rules\" at line 1, column 9. the rule ID \"misfeature-custom-shell\" was merged into \"misfeature\" before 2.0: its findings are the ones of \"misfeature\" with the option \"pedantic\", which the pedantic profile turns on. write \"rules: {misfeature: {pedantic: true}}\" to turn them on",
    ),
    (
        "rules: {max-run-lines: {maxx: 3}}\n",
        "could not parse config file {path}: unknown key \"maxx\" in the options of rule \"max-run-lines\" at line 1, column 25. did you mean \"max\"?",
    ),
    (
        "rules: {unpinned-uses: {maxx: 3}}\n",
        "could not parse config file {path}: unknown key \"maxx\" in the options of rule \"unpinned-uses\" at line 1, column 25. available keys are \"actions-lock\", \"level\", \"policies\", \"short-pin-comment\"",
    ),
    (
        "rules: {timeout-too-long: {max: abc}}\n",
        "could not parse config file {path}: invalid value abc for option \"max\" of rule \"timeout-too-long\" in \"rules\": it must be a non-negative number",
    ),
    (
        "rules: {timeout-too-long: {max: .nan}}\n",
        "could not parse config file {path}: invalid value NaN for option \"max\" of rule \"timeout-too-long\" in \"rules\": it must be a non-negative number",
    ),
    ("rules: {timeout-too-long: {max: 2.5}}\n", ""),
    (
        "rules: {unpinned-uses: {policies: {\"actions/*\": nope}}}\n",
        "could not parse config file {path}: invalid value map[actions/*:nope] for option \"policies\" of rule \"unpinned-uses\" in \"rules\": policy \"nope\" of \"actions/*\" is invalid. available policies are \"hash-pin\", \"ref-pin\", \"immutable-release\" and \"any\"",
    ),
    (
        "rules: {unpinned-uses: {policies: {\"a*/b\": any}}}\n",
        "could not parse config file {path}: invalid value map[a*/b:any] for option \"policies\" of rule \"unpinned-uses\" in \"rules\": pattern \"a*/b\" is invalid. \"*\" is only allowed as the whole pattern or as the last part like \"owner/*\"",
    ),
    (
        "rules: {unpinned-uses: {policies: [a]}}\n",
        "could not parse config file {path}: invalid value [a] for option \"policies\" of rule \"unpinned-uses\" in \"rules\": it must be a mapping",
    ),
    (
        "rules: {unpinned-uses: {policies: {a: 1}}}\n",
        "could not parse config file {path}: invalid value map[a:1] for option \"policies\" of rule \"unpinned-uses\" in \"rules\": the value of \"a\" must be a string",
    ),
    (
        "rules: {unpinned-images: {policies: {\"node@x\": any}}}\n",
        "could not parse config file {path}: invalid value map[node@x:any] for option \"policies\" of rule \"unpinned-images\" in \"rules\": pattern \"node@x\" is invalid. it must look like \"*\", \"ghcr.io/owner/*\", \"registry.example.com/team/image\" or \"node:20\"",
    ),
    (
        "rules: {unpinned-images: {policies: {\"node\": tag}}}\n",
        "could not parse config file {path}: invalid value map[node:tag] for option \"policies\" of rule \"unpinned-images\" in \"rules\": policy \"tag\" of \"node\" is invalid. available policies are \"hash-pin\", \"tag-pin\" and \"any\"",
    ),
    (
        "rules: {forbidden-uses: {images-deny: [\"a b\"]}}\n",
        "could not parse config file {path}: invalid value [a b] for option \"images-deny\" of rule \"forbidden-uses\" in \"rules\": pattern \"a b\" is invalid. it must look like \"*\", \"ghcr.io/owner/*\", \"registry.example.com/team/image\" or \"node:20\"",
    ),
    (
        "rules: {forbidden-uses: {images-deny: [1]}}\n",
        "could not parse config file {path}: invalid value [1] for option \"images-deny\" of rule \"forbidden-uses\" in \"rules\": it must be a list of strings",
    ),
    (
        "rules: {mutable-runner-label: {pin: {ubuntu-latest: ubuntu-latest}}}\n",
        "could not parse config file {path}: invalid value map[ubuntu-latest:ubuntu-latest] for option \"pin\" of rule \"mutable-runner-label\" in \"rules\": the label for \"ubuntu-latest\" must be a fixed label, not \"ubuntu-latest\"",
    ),
    (
        "rules: {mutable-runner-label: {pin: {ubuntu-latest: \"  \"}}}\n",
        "could not parse config file {path}: invalid value map[ubuntu-latest:  ] for option \"pin\" of rule \"mutable-runner-label\" in \"rules\": the label for \"ubuntu-latest\" must be a fixed label, not \"  \"",
    ),
    (
        "rules: {misfeature: {pedantic: 1}}\n",
        "could not parse config file {path}: invalid value 1 for option \"pedantic\" of rule \"misfeature\" in \"rules\": it must be true or false",
    ),
    ("rules: {unpinned-uses: true}\n", ""),
    ("rules: {unpinned-uses: false}\n", ""),
    ("rules: {unpinned-uses: Warning}\n", ""),
    ("rules: {unpinned-uses: ~}\n", ""),
    (
        "self-hosted-runner: {labels: [a, [b], c]}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into string",
    ),
    (
        "self-hosted-runner: {providers: [nope]}\n",
        "could not parse config file {path}: unknown provider \"nope\" in \"self-hosted-runner.providers\". available providers are \"blacksmith\", \"depot\", \"namespace\", \"runson\", \"ubicloud\", \"warpbuild\"",
    ),
    ("self-hosted-runner: {providers: [Depot]}\n", ""),
    (
        "self-hosted-runner: {labelz: [a]}\n",
        "could not parse config file {path}: unknown key \"labelz\" in \"self-hosted-runner\" at line 1, column 22. did you mean \"labels\"?",
    ),
    (
        "self-hosted-runner: {strict-labels: maybe}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `maybe` into bool",
    ),
    ("config-variables: [1, true, null, ~]\n", ""),
    ("paths: {\"[\": {ignore: [a]}}\n", "could not parse config file {path}: invalid glob pattern \"[\" in \"paths\""),
    (
        "paths: {\"a\": {ignore: [a, \"(\"]}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: invalid regular expression \"(\" in \"ignore\" at line 1, column 23: error parsing regexp: missing closing ): `(`",
    ),
    (
        "paths: {\"a\": {ignore: a}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: \"ignore\" must be a sequence node at line 1, column 23",
    ),
    (
        "paths: {\"a\": {ignore: [1]}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: \"ignore\" items must be strings at line 1, column 24",
    ),
    (
        "paths: {\"a\": {ignore: [misfeature-custom-shell]}}\n",
        "warning: config file {path}: \"paths\": the rule ID \"misfeature-custom-shell\" was merged into \"misfeature\" before 2.0. the ignore still works and covers only the findings that the old rule reported; \"misfeature\" would ignore every finding of \"misfeature\". to stop reporting them instead, set \"rules: {misfeature: {pedantic: false}}\"",
    ),
    (
        "paths: {\"a\": {ignored: [x]}}\n",
        "could not parse config file {path}: unknown key \"ignored\" in \"paths\" at line 1, column 15. did you mean \"ignore\"?",
    ),
    (
        "extends: [a]\n",
        "could not load \"a\" listed in \"extends\" of config file {path}: could not read config file \"a\": open a: no such file or directory",
    ),
    (
        "extends: a\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `a` into []string",
    ),
    (
        "profile: strict\n",
        "warning: config file {path}: \"profile: strict\" is deprecated and will be removed in a future version. it means \"profile: pedantic\" now. the profiles are now \"correctness\" (what actionlint checks), \"default\" and \"pedantic\"",
    ),
    (
        "profile: all\n",
        "warning: config file {path}: \"profile: all\" is deprecated and will be removed in a future version. it means \"profile: pedantic\" now. the profiles are now \"correctness\" (what actionlint checks), \"default\" and \"pedantic\"",
    ),
    (
        "profile: nope\n",
        "could not parse config file {path}: invalid profile \"nope\". available profiles are \"correctness\", \"default\" and \"pedantic\" in \"profile\"",
    ),
    ("profile: default\n", ""),
    ("profile: \"\"\n", ""),
    ("profile: ~\n", ""),
    (
        "platform: gitlab\n",
        "could not parse config file {path}: invalid value \"gitlab\" for \"platform\". available values are \"github\", \"forgejo\" and \"gitea\"",
    ),
    ("platform: forgejo\n", ""),
    (
        "generated-files: nope\n",
        "could not parse config file {path}: invalid value \"nope\" for \"generated-files\". available values are \"report\", \"skip-policy\" and \"skip\"",
    ),
    (
        "assume-default-permissions: foo\n",
        "could not parse config file {path}: invalid value \"foo\" for \"assume-default-permissions\". available values are \"restricted\" and \"permissive\"",
    ),
    (
        "fix: {rules: [nope]}\n",
        "could not parse config file {path}: unknown rule ID \"nope\" in \"fix.rules\" at line 1, column 15. see https://jactionlint.jdx.dev/rules for all rule IDs",
    ),
    (
        "fix: {rules: [unpined-uses]}\n",
        "could not parse config file {path}: unknown rule ID \"unpined-uses\" in \"fix.rules\" at line 1, column 15. did you mean \"unpinned-uses\"? see https://jactionlint.jdx.dev/rules for all rule IDs",
    ),
    (
        "fix: {rulez: []}\n",
        "could not parse config file {path}: unknown key \"rulez\" in \"fix\" at line 1, column 7. did you mean \"rules\"?",
    ),
    (
        "fix: 3\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `3` into jactionlint.FixConfig",
    ),
    (
        "update: {cooldown-days: -1}\n",
        "could not parse config file {path}: \"update.cooldown-days\" must be between 0 and 36500, got -1",
    ),
    (
        "update: {cooldown-days: 40000}\n",
        "could not parse config file {path}: \"update.cooldown-days\" must be between 0 and 36500, got 40000",
    ),
    (
        "update: {include-tags: \"v{1\"}\n",
        "could not parse config file {path}: invalid pattern \"v{1\" in \"update.include-tags\": unmatched { in the pattern",
    ),
    (
        "update: {include-tags: 1}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: the tag pattern \"1\" at line 1, column 24 is not a string: quote it",
    ),
    (
        "update: {include-tags: [1]}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: the tag patterns must be strings at line 1, column 25",
    ),
    (
        "update: {include-tags: {a: b}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: yaml: the tag patterns must be a string or a list of strings at line 1, column 24",
    ),
    (
        "update: {exclude-tags: \"[a\"}\n",
        "could not parse config file {path}: invalid pattern \"[a\" in \"update.exclude-tags\": missing ] in the pattern",
    ),
    (
        "update: {freeze: maybe}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `maybe` into bool",
    ),
    (
        "update: {nope: 1}\n",
        "could not parse config file {path}: unknown key \"nope\" in \"update\" at line 1, column 10. available keys are \"cooldown-days\", \"exclude-prereleases\", \"exclude-tags\", \"freeze\", \"include-tags\", \"require-immutable-releases\"",
    ),
    (
        "shellcheck: {args: [foo]}\n",
        "could not parse config file {path}: invalid argument \"foo\" in \"shellcheck.args\": write each option as one item with its value attached, \"--exclude=SC2129\" or \"-eSC2129\", and no file names: jactionlint passes the script itself",
    ),
    (
        "shellcheck: {args: [\"-f\", \"json\"]}\n",
        "could not parse config file {path}: invalid argument \"-f\" in \"shellcheck.args\": jactionlint reads the JSON output",
    ),
    (
        "shellcheck: {args: [\"--norc\"]}\n",
        "could not parse config file {path}: invalid argument \"--norc\" in \"shellcheck.args\": use \"rcfile\" to read a shellcheckrc",
    ),
    (
        "shellcheck: {args: [\"-Cauto\"]}\n",
        "could not parse config file {path}: invalid argument \"-Cauto\" in \"shellcheck.args\": jactionlint reads the JSON output",
    ),
    (
        "shellcheck: {enable: [Bad]}\n",
        "could not parse config file {path}: invalid check name \"Bad\" in \"shellcheck.enable\": write the name of an optional check of shellcheck such as \"avoid-nullary-conditions\" or \"all\"",
    ),
    (
        "shellcheck: {reenable: [SC1000]}\n",
        "could not parse config file {path}: invalid code \"SC1000\" in \"shellcheck.reenable\": write one of the codes jactionlint excludes by default, SC1091, SC2194, SC2050, SC2153, SC2154, SC2157, SC2043. to exclude more codes, use \"--exclude=SC....\" in \"shellcheck.args\"",
    ),
    (
        "shellcheck: {rcfile: [x]}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into string",
    ),
    (
        "shellcheck: {nope: 1}\n",
        "could not parse config file {path}: unknown key \"nope\" in \"shellcheck\" at line 1, column 14. available keys are \"args\", \"enable\", \"rcfile\", \"reenable\"",
    ),
    (
        "timeout-minutes: {required: true, max: 10}\n",
        "warning: config file {path}: \"timeout-minutes\" is deprecated and will be removed in a future version. use \"rules: {missing-timeout: error, timeout-too-long: {level: error, max: ...}}\" instead. run \"jactionlint --migrate-config\" to rewrite the file",
    ),
    (
        "timeout-minutes: {required: maybe}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `maybe` into bool",
    ),
    (
        "timeout-minutes: {max: -1}\n",
        "could not parse config file {path}: \"max\" in \"timeout-minutes\" must be a non-negative number, but got -1",
    ),
    (
        "timeout-minutes: {nope: 1}\n",
        "could not parse config file {path}: unknown key \"nope\" in \"timeout-minutes\" at line 1, column 19. available keys are \"max\", \"required\"",
    ),
    (
        "timeout-minutes: 5\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!int `5` into struct { Required *bool \"yaml:\\\"required\\\"\"; Max float64 \"yaml:\\\"max\\\"\" }",
    ),
    (
        "require-commit-hash: true\nrequire-shell: false\n",
        "warning: config file {path}: \"require-commit-hash\" is deprecated and will be removed in a future version. use \"rules: {unpinned-uses: error}\" instead. run \"jactionlint --migrate-config\" to rewrite the file\nwarning: config file {path}: \"require-shell\" is deprecated and will be removed in a future version. use \"rules: {require-shell: off}\" instead. run \"jactionlint --migrate-config\" to rewrite the file",
    ),
    (
        "require-shell: maybe\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `maybe` into bool",
    ),
    (
        "check-falsy-ternary: [x]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into bool",
    ),
    (
        "unknown-key: 1\n",
        "could not parse config file {path}: unknown key \"unknown-key\" in the configuration at line 1, column 1. available keys are \"assume-default-permissions\", \"baseline\", \"check-falsy-ternary\", \"check-workflow-run-names\", \"config-secrets\", \"config-variables\", \"extends\", \"fix\", \"generated-files\", \"ignores\", \"max-run-lines\", \"online\", \"online-options\", \"paths\", \"platform\", \"profile\", \"require-checkout-before-local-action\", \"require-commit-hash\", \"require-expression-wrapping\", \"require-permissions\", \"require-shell\", \"required-actions\", \"required-checks\", \"rules\", \"self-hosted-runner\", \"shellcheck\", \"timeout-minutes\", \"update\"",
    ),
    (
        "selfhosted-runner: {}\n",
        "could not parse config file {path}: unknown key \"selfhosted-runner\" in the configuration at line 1, column 1. did you mean \"self-hosted-runner\"?",
    ),
    (
        "onlin: true\n",
        "could not parse config file {path}: unknown key \"onlin\" in the configuration at line 1, column 1. did you mean \"online\"?",
    ),
    (
        "rules: {unpinned-uses: error}\nrules: {}\n",
        "could not parse config file {path}: yaml: construct errors: line 2: mapping key \"rules\" already defined at line 1",
    ),
    (
        "rules: {unpinned-uses: error, unpinned-uses: off}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: mapping key \"unpinned-uses\" already defined at line 1",
    ),
    (
        "paths: {a: {ignore: [x]}, a: {ignore: [y]}}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: mapping key \"a\" already defined at line 1",
    ),
    (
        "online-options: {cache-ttl: 1.5}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!float `1.5` into time.Duration",
    ),
    ("online-options: {cache-ttl: 0}\n", ""),
    ("online-options: {cache-ttl: 1e9}\n", ""),
    (
        "online-options: {retries: x}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into int",
    ),
    (
        "online-options: {gh-cli: x}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into bool",
    ),
    (
        "rules: {max-run-lines: {max: 1e3}}\n",
        "could not parse config file {path}: invalid value 1000 for option \"max\" of rule \"max-run-lines\" in \"rules\": it must be a non-negative integer",
    ),
    (
        "rules: {max-run-lines: {max: \"3\"}}\n",
        "could not parse config file {path}: invalid value 3 for option \"max\" of rule \"max-run-lines\" in \"rules\": it must be a non-negative integer",
    ),
    ("rules: {max-run-lines: {max: 3, max: 4}}\n", ""),
    ("---\nonline: true\n---\nonline: x\n", ""),
    ("online: true\n...\nonline: x\n", ""),
    ("%YAML 1.1\n---\nonline: true\n", ""),
    ("!!map {online: true}\n", ""),
    ("online: &a true\nconfig-variables: [*a]\n", ""),
    (
        "x: &a [1]\n\n",
        "could not parse config file {path}: unknown key \"x\" in the configuration at line 1, column 1. did you mean \"fix\"?",
    ),
    (
        "rules: &r {unpinned-uses: off}\npaths: *r\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `off` into jactionlint.PathConfig",
    ),
    (
        "config-secrets: {a: b}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!map into []string",
    ),
    (
        "config-secrets: x\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into []string",
    ),
    (
        "online-options: [1]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into jactionlint.OnlineOptions",
    ),
    (
        "update: [1]\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!seq into jactionlint.UpdateConfig",
    ),
    (
        "shellcheck: x\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!str `x` into jactionlint.ShellcheckConfig",
    ),
    (
        "ignores: {a: b}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!map into []jactionlint.ConfigIgnore",
    ),
    (
        "required-checks: {a: b}\n",
        "could not parse config file {path}: yaml: construct errors: line 1: cannot construct !!map into []jactionlint.RequiredCheck",
    ),
];
