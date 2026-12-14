package jactionlint

import (
	"bytes"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func lintDependabot(t *testing.T, src string, cfg *Config, project *Project) []*Error {
	t.Helper()
	l, err := NewLinter(io.Discard, &LinterOptions{})
	if err != nil {
		t.Fatal(err)
	}
	l.defaultConfig = cfg
	errs, err := l.Lint(dependabotFixturePath, []byte(src), project)
	if err != nil {
		t.Fatal(err)
	}
	return errs
}

func cooldownConfig(opts map[string]any) *Config {
	return &Config{Rules: map[string]RuleConfig{"dependabot-cooldown": {Level: SeverityWarning, Options: opts}}}
}

func TestDependabotCooldownFix(t *testing.T) {
	const head = "version: 2\nupdates:\n"
	tests := []struct {
		name string
		src  string
		opts map[string]any
		want string // expected source after the safe fixes; "" means the finding has no fix
	}{
		{
			"missing cooldown",
			head + "  - package-ecosystem: npm\n    directory: \"/\"\n    schedule:\n      interval: weekly\n",
			map[string]any{"default-days": 14},
			head + "  - package-ecosystem: npm\n    cooldown:\n      default-days: 14\n    directory: \"/\"\n    schedule:\n      interval: weekly\n",
		},
		{
			"missing cooldown, quoted ecosystem with a comment and 4 spaces indent",
			"version: 2\nupdates:\n    -   package-ecosystem: 'npm' # js\n        directory: /\n        schedule: {interval: weekly}\n",
			map[string]any{"default-days": 7},
			"version: 2\nupdates:\n    -   package-ecosystem: 'npm' # js\n        cooldown:\n          default-days: 7\n        directory: /\n        schedule: {interval: weekly}\n",
		},
		{
			"missing cooldown when the ecosystem is not the first key",
			head + "  - directory: /\n    package-ecosystem: pip\n    schedule:\n      interval: weekly\n",
			map[string]any{"default-days": 7},
			head + "  - directory: /\n    package-ecosystem: pip\n    cooldown:\n      default-days: 7\n    schedule:\n      interval: weekly\n",
		},
		{
			"CRLF",
			"version: 2\r\nupdates:\r\n  - package-ecosystem: npm\r\n    directory: /\r\n    schedule:\r\n      interval: weekly\r\n",
			map[string]any{"default-days": 7},
			"version: 2\r\nupdates:\r\n  - package-ecosystem: npm\r\n    cooldown:\r\n      default-days: 7\r\n    directory: /\r\n    schedule:\r\n      interval: weekly\r\n",
		},
		{
			"ecosystem on the last line without a newline",
			head + "  - directory: /\n    schedule:\n      interval: weekly\n    package-ecosystem: npm",
			map[string]any{"default-days": 7},
			head + "  - directory: /\n    schedule:\n      interval: weekly\n    package-ecosystem: npm\n    cooldown:\n      default-days: 7",
		},
		{
			"cooldown without default-days",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: # note\n      # comment\n      semver-major-days: 30\n",
			map[string]any{"default-days": 7},
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: # note\n      default-days: 7\n      # comment\n      semver-major-days: 30\n",
		},
		{
			"cooldown as the first key of the item",
			head + "  - cooldown:\n      semver-major-days: 30\n    package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n",
			map[string]any{"default-days": 7},
			head + "  - cooldown:\n      default-days: 7\n      semver-major-days: 30\n    package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n",
		},
		{
			"too small default-days",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 2 # short\n",
			map[string]any{"default-days": 10},
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10 # short\n",
		},
		{
			"too small default-days in flow style",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {default-days: 2}\n",
			map[string]any{"default-days": 10},
			"",
		},
		{
			"cooldown in flow style without default-days",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {semver-major-days: 30}\n",
			map[string]any{"default-days": 10},
			"",
		},
		{
			"ecosystem in flow style",
			head + "  - {package-ecosystem: npm, directory: /, schedule: {interval: weekly}}\n",
			map[string]any{"default-days": 10},
			"",
		},
		{
			"no default-days option, no fix",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n",
			nil,
			"",
		},
		{
			"the fix value would not satisfy the rule",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n",
			map[string]any{"default-days": 5},
			"",
		},
		{
			"the fix value above the limit of Dependabot",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n",
			map[string]any{"days": 14, "default-days": 100},
			"",
		},
		{
			"the fix value must satisfy a raised minimum",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10\n",
			map[string]any{"days": 14, "default-days": 10},
			"",
		},
		{
			"too small semver-patch-days",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-patch-days: 1 # fast\n",
			map[string]any{"default-days": 10},
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-patch-days: 10 # fast\n",
		},
		{
			"too small semver-major-days when every kind of update has its own period",
			head + "  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-major-days: 3\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
			map[string]any{"default-days": 7},
			head + "  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
		},
		{
			// the kind of update without a period waits for default-days
			"too small default-days beside two periods",
			head + "  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 2\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
			map[string]any{"default-days": 7},
			head + "  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n",
		},
		{
			"too small semver-minor-days in flow style",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown: {default-days: 7, semver-minor-days: 2}\n",
			map[string]any{"default-days": 10},
			"",
		},
		{
			"too small semver-minor-days without the option of the fix",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n      semver-minor-days: 2\n",
			nil,
			"",
		},
		{
			"raised minimum",
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 10\n",
			map[string]any{"days": 14, "default-days": 21},
			head + "  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 21\n",
		},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			cfg := cooldownConfig(tc.opts)
			errs := lintDependabot(t, tc.src, cfg, nil)
			if len(errs) != 1 || errs[0].ID != "dependabot-cooldown" {
				t.Fatalf("one dependabot-cooldown error is expected: %v", errs)
			}
			if tc.want == "" {
				if errs[0].Fix != nil {
					t.Fatalf("no fix is expected but got %+v", errs[0].Fix)
				}
				return
			}
			if errs[0].Fix == nil || errs[0].Fix.Unsafe {
				t.Fatalf("a safe fix is expected: %+v", errs[0].Fix)
			}
			got, n := applyFixes([]byte(tc.src), errs, FixModeSafe)
			if n != 1 || string(got) != tc.want {
				t.Fatalf("applied %d fixes. want:\n%q\ngot:\n%q", n, tc.want, got)
			}
			if again := lintDependabot(t, string(got), cfg, nil); len(again) != 0 {
				t.Fatalf("the fixed source still has errors: %v", again)
			}
		})
	}
}

func TestDependabotCooldownSemverDays(t *testing.T) {
	const tail = "    directory: /\n    schedule:\n      interval: weekly\n"
	update := func(ecosystem, cooldown string) string {
		return "version: 2\nupdates:\n  - package-ecosystem: " + ecosystem + "\n" + tail + cooldown
	}
	tests := []struct {
		name string
		src  string
		opts map[string]any
		want []string // a part of the message of each expected finding, in the order of the file
	}{
		// default-days is still the period of an update that is none of the three kinds (1.0.0-rc.1 to 1.0.0)
		{"every kind has a period of the minimum and default-days is missing", update("npm", "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n"), nil,
			[]string{`"cooldown" does not set "default-days", so Dependabot applies its implicit cooldown of 3 days. the three "semver-*-days" periods do not cover every update`}},
		{"every kind has a period and default-days is long enough", update("npm", "    cooldown:\n      default-days: 7\n      semver-major-days: 30\n      semver-minor-days: 14\n      semver-patch-days: 7\n"), nil, nil},
		{"a short period is reported at its key", update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"), nil,
			[]string{`"cooldown.semver-patch-days" is 1`}},
		{"each short period is reported", update("uv", "    cooldown:\n      default-days: 30\n      semver-major-days: 3\n      semver-minor-days: 3\n      semver-patch-days: 30\n"), nil,
			[]string{`"cooldown.semver-major-days" is 3`, `"cooldown.semver-minor-days" is 3`}},
		// Dependabot reads a period of 0 as not set, so the kind of update waits for default-days
		{"a period of 0 waits for a default-days that is long enough", update("uv", "    cooldown:\n      default-days: 30\n      semver-major-days: 30\n      semver-minor-days: 3\n      semver-patch-days: 0\n"), nil,
			[]string{`"cooldown.semver-minor-days" is 3`}},
		{"a period of 0 and nothing else to report", update("uv", "    cooldown:\n      default-days: 30\n      semver-patch-days: 0\n"), nil, nil},
		{"a period of 0 is reported when default-days is short", update("uv", "    cooldown:\n      default-days: 2\n      semver-patch-days: 0\n"), nil,
			[]string{`"cooldown.default-days" is 2`, `"cooldown.semver-patch-days" is 0`}},
		{"a period of 0 is reported when default-days is missing", update("uv", "    cooldown:\n      semver-patch-days: 0\n"), nil,
			[]string{`"cooldown" does not set "default-days"`, `"cooldown.semver-patch-days" is 0`}},
		// the implicit default-days of 3 is long enough for a minimum of 3, with or without the key that is read as not set
		{"a period of 0 waits for an implicit default-days that is long enough", update("npm", "    cooldown:\n      semver-patch-days: 0\n"), map[string]any{"days": 3}, nil},
		{"a period of 0 is reported when the implicit default-days is short", update("npm", "    cooldown:\n      semver-patch-days: 0\n"), map[string]any{"days": 4},
			[]string{`"cooldown" does not set "default-days"`, `"cooldown.semver-patch-days" is 0`}},
		{"a period of 0 beside a default-days that is not a number is reported", update("npm", "    cooldown:\n      default-days: soon\n      semver-patch-days: 0\n"), map[string]any{"days": 3},
			[]string{"default-days must be an integer", `"cooldown.semver-patch-days" is 0`}},
		{"every kind has a period, one is short and default-days is missing", update("cargo", "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 6\n"), nil,
			[]string{`"cooldown" does not set "default-days"`, `"cooldown.semver-patch-days" is 6`}},
		{"two kinds have a period: the third falls back to the implicit default-days", update("pip", "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n"), nil,
			[]string{`"cooldown" does not set "default-days"`}},
		{"a short period and no default-days", update("gomod", "    cooldown:\n      semver-major-days: 2\n"), nil,
			[]string{`"cooldown" does not set "default-days"`, `"cooldown.semver-major-days" is 2`}},
		{"default-days is compared when every kind has a period", update("bundler", "    cooldown:\n      default-days: 0\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n"), nil,
			[]string{`"cooldown.default-days" is 0, which is less than the minimum 7 days. the three "semver-*-days" periods do not cover every update`}},
		{"a short default-days and two kinds with a period", update("bundler", "    cooldown:\n      default-days: 2\n      semver-major-days: 7\n      semver-minor-days: 7\n"), nil,
			[]string{`"cooldown.default-days" is 2`}},
		{"the advice to remove a period needs a default-days that is long enough", update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"), nil,
			[]string{`set it to at least 7, or remove it so that "default-days" applies`}},
		{"no advice to remove a period when default-days is short", update("npm", "    cooldown:\n      default-days: 2\n      semver-patch-days: 1\n"), nil,
			[]string{`"cooldown.default-days" is 2`, `"cooldown.semver-patch-days" is 1, which is less than the minimum 7 days. set it to at least 7. set`}},
		{"no advice to remove a period when default-days is missing", update("npm", "    cooldown:\n      semver-major-days: 3\n      semver-minor-days: 7\n      semver-patch-days: 7\n"), nil,
			[]string{`"cooldown" does not set "default-days"`, `"cooldown.semver-major-days" is 3, which is less than the minimum 7 days. set it to at least 7. set`}},
		{"a default-days that is not a number does not hide a short period", update("npm", "    cooldown:\n      default-days: soon\n      semver-patch-days: 1\n"), nil,
			[]string{"default-days must be an integer", `"cooldown.semver-patch-days" is 1`}},
		{"the periods are compared with the days option", update("npm", "    cooldown:\n      default-days: 14\n      semver-major-days: 10\n"), map[string]any{"days": 14},
			[]string{`"cooldown.semver-major-days" is 10, which is less than the minimum 14 days`}},
		{"an ecosystem without SemVer periods ignores a short one", update("docker", "    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"), nil, nil},
		{"an ecosystem without SemVer periods needs default-days", update("github-actions", "    cooldown:\n      semver-major-days: 7\n      semver-minor-days: 7\n      semver-patch-days: 7\n"), nil,
			[]string{`"cooldown" does not set "default-days"`}},
		{"an update that proposes nothing", update("npm", "    open-pull-requests-limit: 0\n    cooldown:\n      default-days: 7\n      semver-patch-days: 1\n"), nil, nil},
		{"a period that is not a number is a syntax error only", update("npm", "    cooldown:\n      default-days: 7\n      semver-patch-days: soon\n"), nil,
			[]string{"semver-patch-days must be an integer"}},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			errs := lintDependabot(t, tc.src, cooldownConfig(tc.opts), nil)
			if len(errs) != len(tc.want) {
				t.Fatalf("want %d findings but got %v", len(tc.want), errs)
			}
			for i, w := range tc.want {
				if !strings.Contains(errs[i].Message, w) {
					t.Errorf("finding %d: want %q in %q", i, w, errs[i].Message)
				}
			}
		})
	}
}

func TestDependabotCooldownMinimum(t *testing.T) {
	src := "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"
	// The implicit cooldown of Dependabot is 3 days, so a lower minimum is satisfied without the section.
	if errs := lintDependabot(t, src, cooldownConfig(map[string]any{"days": 3}), nil); len(errs) != 0 {
		t.Fatal(errs)
	}
	if errs := lintDependabot(t, src, cooldownConfig(map[string]any{"days": 4}), nil); len(errs) != 1 {
		t.Fatal(errs)
	}
	// Every update is checked independently
	two := src + "  - package-ecosystem: pip\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 30\n  - package-ecosystem: cargo\n    directory: /\n    schedule:\n      interval: weekly\n"
	errs := lintDependabot(t, two, cooldownConfig(nil), nil)
	if len(errs) != 2 || errs[0].Line != 3 || errs[1].Line != 13 {
		t.Fatal(errs)
	}
	// The profile "default" enables the rule at error level
	errs = lintDependabot(t, src, defaultProfileConfig(), nil)
	if len(errs) != 1 || errs[0].Severity != SeverityError {
		t.Fatal(errs)
	}
	// And the rule can be turned off
	if errs := lintDependabot(t, src, &Config{Rules: map[string]RuleConfig{"dependabot-cooldown": {Level: SeverityOff}}}, nil); len(errs) != 0 {
		t.Fatal(errs)
	}
}

func TestDependabotExecutionFix(t *testing.T) {
	for _, value := range []string{"allow", `"allow"`, `'allow'`} {
		src := "version: 2\nupdates:\n  - package-ecosystem: pip\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: 7\n    insecure-external-code-execution: " + value + " # needed\n"
		cfg := defaultProfileConfig()
		errs := lintDependabot(t, src, cfg, nil)
		if len(errs) != 1 || errs[0].ID != "dependabot-execution" || errs[0].Severity != SeverityError {
			t.Fatalf("%s: %v", value, errs)
		}
		if errs[0].Fix == nil || !errs[0].Fix.Unsafe {
			t.Fatalf("%s: an unsafe fix is expected: %+v", value, errs[0].Fix)
		}
		if got, n := applyFixes([]byte(src), errs, FixModeSafe); n != 0 || string(got) != src {
			t.Fatalf("%s: an unsafe fix must not be applied by default: %q", value, got)
		}
		got, n := applyFixes([]byte(src), errs, FixModeUnsafe)
		want := strings.Replace(src, value, strings.Replace(value, "allow", "deny", 1), 1)
		if n != 1 || string(got) != want {
			t.Fatalf("%s: want %q got %q", value, want, got)
		}
		if again := lintDependabot(t, string(got), cfg, nil); len(again) != 0 {
			t.Fatalf("%s: the fixed source still has errors: %v", value, again)
		}
	}
}

func TestDependabotMissingActionsUpdate(t *testing.T) {
	const withoutActions = "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n"
	const withActions = withoutActions + "  - package-ecosystem: github-actions\n    directory: /\n    schedule:\n      interval: weekly\n"
	cfg := &Config{Profile: ProfilePedantic, Rules: map[string]RuleConfig{"dependabot-cooldown": {Level: SeverityOff}}}

	newProject := func(t *testing.T, files map[string]string) *Project {
		t.Helper()
		root := t.TempDir()
		for name, content := range files {
			p := filepath.Join(root, filepath.FromSlash(name))
			if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
				t.Fatal(err)
			}
		}
		return &Project{root: root}
	}
	const usesAction = "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n"

	tests := []struct {
		name  string
		src   string
		files map[string]string
		want  bool
	}{
		{"actions without update", withoutActions, map[string]string{".github/workflows/ci.yml": usesAction}, true},
		{"reusable workflow", withoutActions, map[string]string{".github/workflows/ci.yaml": "on: push\njobs:\n  call:\n    uses: org/repo/.github/workflows/x.yml@v1\n"}, true},
		{"quoted uses", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses: 'actions/checkout@v4' # c\n"}, true},
		{"update exists", withActions, map[string]string{".github/workflows/ci.yml": usesAction}, false},
		{"no workflows", withoutActions, map[string]string{"README.md": "x"}, false},
		{"workflows without uses", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - run: echo uses actions/checkout\n"}, false},
		{"only local actions and docker", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses: ./.github/actions/foo\n      - uses: docker://alpine:3\n"}, false},
		{"commented uses", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      # - uses: actions/checkout@v4\n      - run: echo\n"}, false},
		{"renovate", withoutActions, map[string]string{".github/workflows/ci.yml": usesAction, "renovate.json": "{}"}, false},
		{"uses in the text of a script", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - run: |\n          echo hello\n          uses: actions/checkout@v4\n"}, false},
		{"uses on the next line", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - uses:\n          actions/checkout@v4\n"}, true},
		{"uses in a flow mapping", withoutActions, map[string]string{".github/workflows/ci.yml": "on: push\njobs:\n  test:\n    runs-on: x\n    steps:\n      - {uses: actions/checkout@v4}\n"}, true},
		{"renovate key of package.json", withoutActions, map[string]string{".github/workflows/ci.yml": usesAction, "package.json": "{\"name\": \"x\", \"renovate\": {\"extends\": [\"config:recommended\"]}}"}, false},
		{"package.json without renovate", withoutActions, map[string]string{".github/workflows/ci.yml": usesAction, "package.json": "{\"name\": \"x\"}"}, true},
		{"renovate in .github", withoutActions, map[string]string{".github/workflows/ci.yml": usesAction, ".github/renovate.json5": "{}"}, false},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			errs := lintDependabot(t, tc.src, cfg, newProject(t, tc.files))
			if !tc.want {
				if len(errs) != 0 {
					t.Fatal(errs)
				}
				return
			}
			if len(errs) != 1 || errs[0].ID != "dependabot-missing-actions-update" || errs[0].Line != 1 || errs[0].Fix != nil {
				t.Fatal(errs)
			}
		})
	}

	t.Run("not enabled by default", func(t *testing.T) {
		p := newProject(t, map[string]string{".github/workflows/ci.yml": usesAction})
		if errs := lintDependabot(t, withoutActions, &Config{Rules: cfg.Rules}, p); len(errs) != 0 {
			t.Fatal(errs)
		}
	})
	t.Run("no project", func(t *testing.T) {
		r := NewRuleDependabotMissingActionsUpdate(nil)
		if err := r.VisitDependabotPost(&Dependabot{Pos: &Pos{Line: 1, Col: 1}}); err != nil || len(r.Errs()) != 0 {
			t.Fatal(err, r.Errs())
		}
	})
}

func TestDependabotFixesOfSeveralUpdates(t *testing.T) {
	src := "version: 2\nupdates:\n" +
		"  - package-ecosystem: npm\n    directory: /\n    schedule: {interval: weekly}\n" +
		"  - package-ecosystem: pip\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 1\n    insecure-external-code-execution: allow\n" +
		"  - package-ecosystem: cargo\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      semver-major-days: 30\n"
	want := "version: 2\nupdates:\n" +
		"  - package-ecosystem: npm\n    cooldown:\n      default-days: 9\n    directory: /\n    schedule: {interval: weekly}\n" +
		"  - package-ecosystem: pip\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 9\n    insecure-external-code-execution: deny\n" +
		"  - package-ecosystem: cargo\n    directory: /\n    schedule: {interval: weekly}\n    cooldown:\n      default-days: 9\n      semver-major-days: 30\n"
	cfg := cooldownConfig(map[string]any{"default-days": 9})
	cfg.Rules["dependabot-execution"] = RuleConfig{Level: SeverityError}
	errs := lintDependabot(t, src, cfg, nil)
	if len(errs) != 4 {
		t.Fatal(errs)
	}
	got, n := applyFixes([]byte(src), errs, FixModeUnsafe)
	if n != 4 || string(got) != want {
		t.Fatalf("applied %d fixes. want:\n%s\ngot:\n%s", n, want, got)
	}
	if again := lintDependabot(t, string(got), cfg, nil); len(again) != 0 {
		t.Fatal(again)
	}
	// Without the unsafe fixes only the cooldown is fixed and the allow stays
	got, n = applyFixes([]byte(src), errs, FixModeSafe)
	if n != 3 || !strings.Contains(string(got), "allow") {
		t.Fatalf("%d %s", n, got)
	}
}

func TestFixRepositoryFixesDependabot(t *testing.T) {
	src := "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    insecure-external-code-execution: allow\n"
	root := makeDependabotProject(t, map[string]string{"dependabot.yml": src},
		"rules:\n  dependabot-execution: error\n  dependabot-cooldown:\n    default-days: 7\n")
	l, err := NewLinter(io.Discard, &LinterOptions{WorkingDir: root})
	if err != nil {
		t.Fatal(err)
	}
	res, err := l.FixRepository("", FixModeSafe)
	if err != nil {
		t.Fatal(err)
	}
	b, err := os.ReadFile(filepath.Join(root, ".github", "dependabot.yml"))
	if err != nil {
		t.Fatal(err)
	}
	want := "version: 2\nupdates:\n  - package-ecosystem: npm\n    cooldown:\n      default-days: 7\n    directory: /\n    schedule:\n      interval: weekly\n    insecure-external-code-execution: allow\n"
	if string(b) != want || res.Applied != 1 {
		t.Fatalf("applied %d fixes: %q", res.Applied, b)
	}
	// The unsafe fix remains as a finding
	if len(res.Errors) != 1 || res.Errors[0].ID != "dependabot-execution" {
		t.Fatal(res.Errors)
	}
}

// --fix without files fixes the Dependabot configuration and still reports what it cannot fix, a syntax error
// included, so that the exit status stays 1.
func TestFixRepositoryKeepsSyntaxErrorsOfDependabot(t *testing.T) {
	src := "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    unknown-key: 1\n"
	root := makeDependabotProject(t, map[string]string{"dependabot.yml": src},
		"rules:\n  dependabot-cooldown:\n    default-days: 7\n")
	t.Chdir(root)
	var stdout, stderr bytes.Buffer
	code := (&Command{Stdin: strings.NewReader(""), Stdout: &stdout, Stderr: &stderr}).Main([]string{"jactionlint", "--no-color", "--fix"})
	if code != ExitStatusSuccessProblemFound || !strings.Contains(stdout.String(), "unknown-key") {
		t.Errorf("exit status %d\nstdout: %s\nstderr: %s", code, stdout.String(), stderr.String())
	}
	if b, _ := os.ReadFile(filepath.Join(root, ".github", "dependabot.yml")); !strings.Contains(string(b), "default-days: 7") {
		t.Errorf("the cooldown was not added: %s", b)
	}
}

// A default-days which is not an integer is a syntax error. The rule does not call it a missing key, and the fix does
// not write a second key above it.
func TestDependabotCooldownWithInvalidDefaultDays(t *testing.T) {
	for _, value := range []string{`"7"`, "null", "", "seven", "[7]"} {
		src := "version: 2\nupdates:\n  - package-ecosystem: npm\n    directory: /\n    schedule:\n      interval: weekly\n    cooldown:\n      default-days: " + value + "\n"
		cfg := cooldownConfig(map[string]any{"default-days": 7})
		errs := lintDependabot(t, src, cfg, nil)
		if len(errs) != 1 || errs[0].ID != "dependabot-syntax" {
			t.Errorf("default-days: %s: want the syntax error only, got %v", value, errs)
			continue
		}
		if got, n := applyFixes([]byte(src), errs, FixModeUnsafe); n != 0 || string(got) != src {
			t.Errorf("default-days: %s: the file changed: %q", value, got)
		}
	}
}

func TestDependabotCooldownSkipsDisabledUpdates(t *testing.T) {
	const head = "version: 2\nupdates:\n"
	const tail = "    directory: /\n    schedule:\n      interval: weekly\n"
	tests := []struct {
		name string
		body string
		want int
	}{
		{"enabled", "  - package-ecosystem: npm\n" + tail, 1},
		{"ignore all dependencies", "  - package-ecosystem: npm\n" + tail + "    ignore:\n      - dependency-name: \"*\"\n", 0},
		{"ignore all update types", "  - package-ecosystem: npm\n" + tail + "    ignore:\n      - dependency-name: \"*\"\n        update-types: [\"version-update:semver-major\", \"version-update:semver-minor\", \"version-update:semver-patch\"]\n", 0},
		{"ignore only major", "  - package-ecosystem: npm\n" + tail + "    ignore:\n      - dependency-name: \"*\"\n        update-types: [\"version-update:semver-major\"]\n", 1},
		{"ignore with versions", "  - package-ecosystem: npm\n" + tail + "    ignore:\n      - dependency-name: \"*\"\n        versions: [\"1.x\"]\n", 1},
		{"ignore one dependency", "  - package-ecosystem: npm\n" + tail + "    ignore:\n      - dependency-name: left-pad\n", 1},
		{"zero pull requests", "  - package-ecosystem: pip\n" + tail + "    open-pull-requests-limit: 0\n", 0},
		{"some pull requests", "  - package-ecosystem: pip\n" + tail + "    open-pull-requests-limit: 5\n", 1},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			errs := lintDependabot(t, head+tc.body, cooldownConfig(nil), nil)
			if len(errs) != tc.want {
				t.Fatalf("%d errors are expected: %v", tc.want, errs)
			}
		})
	}
}
