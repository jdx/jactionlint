package jactionlint

import (
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// lintFileInProject lints the source as the file at the path, which is relative to the root of a project that has the
// other files.
func lintFileInProject(t *testing.T, path, src string, others map[string]string) []*Error {
	t.Helper()
	return lintFileInProjectWith(t, "rules:\n  untrusted-checkout: error\n", path, src, others)
}

// lintFileInProjectWith is lintFileInProject with the configuration given.
func lintFileInProjectWith(t *testing.T, cfg, path, src string, others map[string]string) []*Error {
	t.Helper()
	root := t.TempDir()
	for n, c := range others {
		p := filepath.Join(root, filepath.FromSlash(n))
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(c), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	file := filepath.Join(root, filepath.FromSlash(path))
	if err := os.MkdirAll(filepath.Dir(file), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(file, []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	l, err := NewLinter(io.Discard, &LinterOptions{})
	if err != nil {
		t.Fatal(err)
	}
	errs, err := l.Lint(file, []byte(src), &Project{root: root, config: mustParseConfig(t, cfg)})
	if err != nil {
		t.Fatal(err)
	}
	recordUntrustedInProject(t, root, cfg, file, src, others, false, errs)
	return onlyID(errs, "untrusted-checkout")
}

// The input that turns off the protection of actions/checkout does something only in a workflow that the protection
// covers. A reusable workflow or a composite action that sets it is written for such a caller, so it is reported when
// the repository has no caller that tells which events reach it.
func TestRuleUntrustedCheckoutCalleeOptOut(t *testing.T) {
	const reusable = "on:\n  workflow_call:\n    inputs:\n      ref:\n        type: string\n        required: true\njobs:\n  j:\n    runs-on: ubuntu-latest\n"
	const checkout = "      - uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n"
	const optOut = "          allow-unsafe-pr-checkout: true # want\n"
	const action = "name: co\ndescription: check out a ref\ninputs:\n  ref:\n    description: the ref\n    required: true\nruns:\n  using: composite\n  steps:\n"
	const actionCheckout = "    - uses: actions/checkout@v7\n      with:\n        ref: ${{ inputs.ref }}\n"
	const workflow, actionFile = ".github/workflows/main.yml", ".github/actions/co/action.yml"
	caller := func(on, with string) string {
		return "on: " + on + "\njobs:\n  call:\n    uses: ./.github/workflows/main.yml\n    with:\n      ref: " + with + "\n"
	}
	user := func(on, with string) string {
		return "on: " + on + "\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: ./.github/actions/co\n        with:\n          ref: " + with + "\n"
	}
	tests := []struct {
		what   string
		path   string
		src    string
		others map[string]string
		// want is a text of the message of the finding at the line marked with "# want"
		want string
	}{
		{"a reusable workflow that nothing calls", workflow, reusable + "    steps:\n" + checkout + optOut + "      - run: make\n", nil, "the events that reach this reusable workflow are not known"},
		{"the input as an expression", workflow, reusable + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: ${{ inputs.unsafe }} # want\n", nil, "reusable workflow"},
		{"a repository that is an expression", workflow, reusable + "    steps:\n      - uses: actions/checkout@v7\n        with:\n          repository: ${{ inputs.ref }}\n" + optOut, nil, "reusable workflow"},
		{"a reusable workflow that a push starts too", workflow, strings.Replace(reusable, "on:\n", "on:\n  push:\n", 1) + "    steps:\n" + checkout + optOut, nil, "reusable workflow"},
		{"a checkout that follows another step", workflow, reusable + "    steps:\n      - run: echo\n" + checkout + optOut, nil, "reusable workflow"},
		{"the input set to false", workflow, reusable + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: false\n", nil, ""},
		{"no ref and no repository", workflow, reusable + "    steps:\n      - uses: actions/checkout@v7\n        with:\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a ref that is a constant", workflow, reusable + "    steps:\n      - uses: actions/checkout@v7\n        with:\n          ref: main\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"another action", workflow, reusable + "    steps:\n      - uses: example/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a step that never runs", workflow, reusable + "    steps:\n      - if: false\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job behind an environment", workflow, reusable + "    environment: review\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a workflow that is not reusable", workflow, "on: push\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a caller of the repository that no pull request reaches", workflow, reusable + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n",
			map[string]string{".github/workflows/caller.yml": caller("push", "main")}, ""},
		// what holds the job of a pull_request_target workflow back holds it back here
		{"a job that only runs for a push", workflow, reusable + "    if: github.event_name == 'push'\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job that only runs for a merged pull request", workflow, reusable + "    if: github.event.pull_request.merged == true\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job that only runs for a pull request of the repository", workflow, reusable + "    if: github.event.pull_request.head.repo.full_name == github.repository\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job behind a label", workflow, reusable + "    if: contains(github.event.pull_request.labels.*.name, 'safe to test')\n    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job that needs a job behind an environment", workflow, strings.Replace(reusable, "  j:\n", "  gate:\n    runs-on: ubuntu-latest\n    environment: review\n    steps:\n      - run: echo\n  j:\n    needs: gate\n", 1) + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a step for an event that a needed job does not let through", workflow, strings.Replace(reusable, "  j:\n", "  prepare:\n    if: github.event_name == 'pull_request_target'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  j:\n    needs: prepare\n", 1) +
			"    steps:\n      - if: github.event_name == 'workflow_run'\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a step for the event that a needed job lets through", workflow, strings.Replace(reusable, "  j:\n", "  prepare:\n    if: github.event_name == 'pull_request_target'\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n  j:\n    needs: prepare\n", 1) +
			"    steps:\n      - if: github.event_name == 'pull_request_target'\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n" + optOut, nil, "reusable workflow"},
		{"a step that only runs for a push", workflow, reusable + "    steps:\n      - if: github.event_name == 'push'\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a step behind a permission check", workflow, reusable + "    steps:\n      - uses: prince-chrismc/check-actor-permissions-action@v3\n        with:\n          permission: write\n" + checkout + "          allow-unsafe-pr-checkout: true\n", nil, ""},
		{"a job with a condition that holds nothing back", workflow, reusable + "    if: github.event_name != 'push'\n    steps:\n" + checkout + optOut, nil, "reusable workflow"},
		{"a reusable workflow that only a reusable workflow without a caller calls", workflow, reusable + "    steps:\n" + checkout + optOut,
			map[string]string{".github/workflows/mid.yml": caller("workflow_call", "main")}, "reusable workflow"},
		{"a composite action with a caller that is known and one that is not", actionFile, action + actionCheckout + "        allow-unsafe-pr-checkout: true # want\n",
			map[string]string{".github/workflows/ci.yml": user("push", "main"), ".github/workflows/mid.yml": user("workflow_call", "main")}, "composite action"},
		{"a reusable workflow with a caller that is known and one that is not", workflow, reusable + "    steps:\n" + checkout + optOut,
			map[string]string{".github/workflows/ci.yml": caller("push", "main"), ".github/workflows/mid.yml": caller("workflow_call", "main")}, "reusable workflow"},
		// the input does nothing for a comment, so a caller that a comment starts says nothing about the one that is not known
		{"a composite action with an issue_comment caller and one that is not known", actionFile, action + actionCheckout + "        allow-unsafe-pr-checkout: true # want\n",
			map[string]string{".github/workflows/c.yml": user("issue_comment", "main"), ".github/workflows/mid.yml": user("workflow_call", "main")}, "composite action"},
		{"a reusable workflow with an issue_comment caller and one that is not known", workflow, reusable + "    steps:\n" + checkout + optOut,
			map[string]string{".github/workflows/c.yml": caller("issue_comment", "main"), ".github/workflows/mid.yml": caller("workflow_call", "main")}, "reusable workflow"},
		{"a reusable workflow that a comment also starts, without a caller", workflow, strings.Replace(reusable, "on:\n", "on:\n  issue_comment:\n", 1) + "    steps:\n" + checkout + optOut, nil, "reusable workflow"},
		{"a constant ref beside a repository that is an expression", workflow, reusable + "    steps:\n      - uses: actions/checkout@v7\n        with:\n          ref: main\n          repository: ${{ inputs.ref }}\n" + optOut, nil, "reusable workflow"},
		{"a composite action that only a reusable workflow without a caller uses", actionFile, action + actionCheckout + "        allow-unsafe-pr-checkout: true # want\n",
			map[string]string{".github/workflows/mid.yml": user("workflow_call", "main")}, "composite action"},
		{"a composite action that nothing uses", actionFile, action + actionCheckout + "        allow-unsafe-pr-checkout: true # want\n", nil, "the events that reach this composite action are not known"},
		{"a composite action without the input", actionFile, action + actionCheckout, nil, ""},
		{"a composite action that a push workflow uses", actionFile, action + actionCheckout + "        allow-unsafe-pr-checkout: true\n",
			map[string]string{".github/workflows/user.yml": user("push", "main")}, ""},
	}
	for _, tc := range tests {
		t.Run(tc.what, func(t *testing.T) {
			errs := lintFileInProject(t, tc.path, tc.src, tc.others)
			checkLines(t, errs, markedWantLines(tc.src)...)
			if tc.want != "" && (len(errs) != 1 || !strings.Contains(errs[0].Message, tc.want)) {
				t.Fatalf("want %q in the message, got %v", tc.want, errs)
			}
		})
	}

	// A caller that a pull request reaches is what the rule follows: the finding is the one of a workflow whose events are known.
	t.Run("a caller of the repository that a pull request reaches", func(t *testing.T) {
		src := reusable + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n      - run: make\n"
		errs := lintFileInProject(t, workflow, src, map[string]string{".github/workflows/caller.yml": caller("pull_request_target", "${{ github.event.pull_request.head.sha }}")})
		if len(errs) == 0 {
			t.Fatal("want a finding for the checkout that the caller passes the head of the pull request to")
		}
		for _, e := range errs {
			if strings.Contains(e.Message, "are not known") {
				t.Errorf("the caller is known: %v", e)
			}
		}
	})
	// A caller that the protection covers beside one that is not known: the input is reported once, as the one of a workflow.
	t.Run("a pull_request_target caller beside a caller that is not known", func(t *testing.T) {
		src := reusable + "    steps:\n" + checkout + "          allow-unsafe-pr-checkout: true\n"
		errs := lintFileInProject(t, workflow, src, map[string]string{
			".github/workflows/caller.yml": caller("pull_request_target", "${{ github.event.pull_request.head.sha }}"),
			".github/workflows/mid.yml":    caller("workflow_call", "main"),
		})
		n := 0
		for _, e := range errs {
			if strings.Contains(e.Message, "are not known") {
				t.Errorf("a caller that the protection covers is known: %v", e)
			}
			if strings.HasPrefix(e.Message, `this step sets "allow-unsafe-pr-checkout"`) {
				n++
			}
		}
		if n != 1 {
			t.Errorf("want the input reported once, got %d: %v", n, errs)
		}
	})
	// A known caller reports only the checkouts that its event reaches. The others are still there for the unknown one.
	t.Run("a checkout that the event of the known caller does not reach", func(t *testing.T) {
		step := func(cond string) string {
			return "      - if: github.event_name == '" + cond + "'\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true # want\n"
		}
		jobIf := reusable + "    if: github.event_name == 'workflow_run'\n    steps:\n" + checkout + optOut
		stepIf := reusable + "    steps:\n" + step("workflow_run")
		both := reusable + "    steps:\n" + step("pull_request_target") + step("workflow_run")
		others := map[string]string{
			".github/workflows/caller.yml": caller("pull_request_target", "main"),
			".github/workflows/mid.yml":    caller("workflow_call", "main"),
		}
		for what, src := range map[string]string{"a job condition": jobIf, "a step condition": stepIf, "one step for each event": both} {
			var got []*Error
			for _, e := range lintFileInProject(t, workflow, src, others) {
				if strings.HasPrefix(e.Message, `this step sets "allow-unsafe-pr-checkout"`) {
					got = append(got, e)
				}
			}
			t.Run(what, func(t *testing.T) { checkLines(t, got, markedWantLines(src)...) })
		}
	})
	t.Run("a composite action that a pull_request_target workflow uses", func(t *testing.T) {
		src := action + actionCheckout + "        allow-unsafe-pr-checkout: true\n    - run: make\n      shell: bash\n"
		errs := lintFileInProject(t, actionFile, src, map[string]string{".github/workflows/user.yml": user("pull_request_target", "${{ github.event.pull_request.head.sha }}")})
		for _, e := range errs {
			if strings.Contains(e.Message, "are not known") {
				t.Errorf("the caller is known: %v", e)
			}
		}
	})
}

// With the option pedantic a workflow_dispatch with the number of a pull request counts as an event of the file. The
// finding about the input does not depend on it.
func TestRuleUntrustedCheckoutCalleeOptOutPedantic(t *testing.T) {
	src := "on:\n  workflow_call:\n    inputs:\n      ref:\n        type: string\n  workflow_dispatch:\n    inputs:\n      pr-number:\n        required: true\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n" +
		"      - uses: actions/checkout@v7\n        with:\n          ref: ${{ inputs.ref }}\n          allow-unsafe-pr-checkout: true # want\n"
	for _, cfg := range []string{"rules:\n  untrusted-checkout: error\n", pedanticCheckout} {
		errs := onlyID(lintFileInProjectWith(t, cfg, ".github/workflows/main.yml", src, nil), "untrusted-checkout")
		checkLines(t, errs, markedWantLines(src)...)
	}
}

// zizmor reports the input as unsafe-checkout. A comment for that audit applies to the finding about the input, on any
// line of the step, and not to the finding about the code that the step checks out.
func TestZizmorIgnoreUnsafeCheckout(t *testing.T) {
	const prt = "on: pull_request_target\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n"
	step := func(usesComment, refComment, optComment string) string {
		return prt + "      - uses: actions/checkout@v7" + usesComment + "\n        with:\n          ref: ${{ github.event.pull_request.head.sha }}" + refComment +
			"\n          allow-unsafe-pr-checkout: true" + optComment + "\n      - run: make\n"
	}
	const ignore = " # zizmor: ignore[unsafe-checkout]"
	optOuts := func(src string) (optOut, other int) {
		for _, e := range lintFileInProject(t, ".github/workflows/main.yml", src, nil) {
			if strings.Contains(e.Message, `sets "allow-unsafe-pr-checkout"`) {
				optOut++
			} else {
				other++
			}
		}
		return
	}
	if o, other := optOuts(step("", "", "")); o != 1 || other != 1 {
		t.Fatalf("want the finding about the input and the one about the checkout, got %d and %d", o, other)
	}
	for what, src := range map[string]string{
		"on the line of the input":    step("", "", ignore),
		"on the uses: of the step":    step(ignore, "", ""),
		"on another line of the step": step("", ignore, ""),
	} {
		if o, other := optOuts(src); o != 0 || other != 1 {
			t.Errorf("%s: want only the finding about the checkout, got %d about the input and %d others", what, o, other)
		}
	}
	// a comment that names the rule keeps the scope it had: the line of the comment, and not the step
	named := " # zizmor: ignore[untrusted-checkout]"
	if o, other := optOuts(step(named, "", "")); o != 1 || other != 1 {
		t.Errorf("a comment for untrusted-checkout on uses: must ignore nothing, got %d about the input and %d others", o, other)
	}
	if o, other := optOuts(step("", "", named)); o != 0 || other != 1 {
		t.Errorf("a comment for untrusted-checkout on the line of the input must ignore that finding only, got %d and %d", o, other)
	}
	// the finding about the checkout names the action that runs the code, and a path can hold the name of the input
	collide := strings.Replace(step(ignore, "", ""), "      - run: make\n", "      - uses: ./.github/actions/allow-unsafe-pr-checkout\n", 1)
	if o, other := optOuts(collide); o != 0 || other != 1 {
		t.Errorf("an action path with the name of the input: want only the finding about the checkout, got %d about the input and %d others", o, other)
	}
	e := &inlineIgnoreEntry{zizmor: "unsafe-checkout", targets: zizmorTargets("unsafe-checkout")}
	if e.match(&Error{ID: "untrusted-checkout", Message: "this step checks out code from a pull request"}) {
		t.Error("the finding about the checkout must not match unsafe-checkout")
	}
}
