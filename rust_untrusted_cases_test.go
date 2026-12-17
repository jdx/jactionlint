package jactionlint

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// rustUntrustedCasesPath is the data of the Go unit tests of the untrusted family for the Rust port
// (crates/jactionlint/tests/untrusted.rs, docs/rust-port.md): one line for each lint call of those tests, with what
// the call wrote and the findings of the family's rules. TestRustUntrustedCases runs the tests with the hooks of the
// lint helpers on, writes the file with JACTIONLINT_UPDATE_RUST_UNTRUSTED=1, and fails when it differs, so that a
// change of v2's rules shows up in the port.
var rustUntrustedCasesPath = filepath.Join("crates", "jactionlint", "tests", "untrusted_cases.jsonl")

// rustUntrustedTests are the tests whose lint calls are recorded.
var rustUntrustedTests = []struct {
	name string
	fn   func(*testing.T)
}{
	{"TestDangerousTriggersPrivileges", TestDangerousTriggersPrivileges},
	{"TestDangerousTriggersPedanticProfile", TestDangerousTriggersPedanticProfile},
	{"TestDangerousTriggersExpressionAndMixedPermissions", TestDangerousTriggersExpressionAndMixedPermissions},
	{"TestDangerousTriggers", TestDangerousTriggers},
	{"TestRuleUntrustedArtifactMoreDownloaders", TestRuleUntrustedArtifactMoreDownloaders},
	{"TestRuleUntrustedArtifactBlanketDownload", TestRuleUntrustedArtifactBlanketDownload},
	{"TestRuleUntrustedArtifact", TestRuleUntrustedArtifact},
	{"TestRuleUntrustedCheckoutWorkspaceActions", TestRuleUntrustedCheckoutWorkspaceActions},
	{"TestRuleUntrustedCheckoutWorkspaceActionInDirectory", TestRuleUntrustedCheckoutWorkspaceActionInDirectory},
	{"TestRuleUntrustedCheckoutCalleeOptOut", TestRuleUntrustedCheckoutCalleeOptOut},
	{"TestRuleUntrustedCheckoutCalleeOptOutPedantic", TestRuleUntrustedCheckoutCalleeOptOutPedantic},
	{"TestZizmorIgnoreUnsafeCheckout", TestZizmorIgnoreUnsafeCheckout},
	{"TestUntrustedCheckoutCallers", TestUntrustedCheckoutCallers},
	{"TestUntrustedCheckoutLocalActionCheckout", TestUntrustedCheckoutLocalActionCheckout},
	{"TestUntrustedCheckoutCallersGuard", TestUntrustedCheckoutCallersGuard},
	{"TestUntrustedCheckoutCallersToctou", TestUntrustedCheckoutCallersToctou},
	{"TestUntrustedCheckoutCallersToctouCommand", TestUntrustedCheckoutCallersToctouCommand},
	{"TestRuleUntrustedCheckoutComment", TestRuleUntrustedCheckoutComment},
	{"TestRuleUntrustedCheckoutReadOnlyTokenMessage", TestRuleUntrustedCheckoutReadOnlyTokenMessage},
	{"TestUntrustedCheckoutGateModel", TestUntrustedCheckoutGateModel},
	{"TestRuleUntrustedCheckoutGuard", TestRuleUntrustedCheckoutGuard},
	{"TestRuleUntrustedCheckout", TestRuleUntrustedCheckout},
	{"TestRuleUntrustedCheckoutNoTokenMessage", TestRuleUntrustedCheckoutNoTokenMessage},
	{"TestRuleUntrustedCheckoutToctou", TestRuleUntrustedCheckoutToctou},
	{"TestRuleUntrustedCheckoutAnyCheckout", TestRuleUntrustedCheckoutAnyCheckout},
	{"TestRuleWorkflowRunNames", TestRuleWorkflowRunNames},
}

// rustUntrustedIDs are the rule IDs of the family, the findings which the cases keep.
var rustUntrustedIDs = []string{"dangerous-triggers", "untrusted-artifact", "untrusted-checkout", "workflow-run-names"}

// untrustedRecorder collects the cases while TestRustUntrustedCases runs, and is nil otherwise: the hooks of the lint
// helpers do nothing then.
var untrustedRecorder *untrustedRecords

type untrustedRecords struct {
	lines []string
	// configs are the sources of the configurations that the tests made, for lintFileWithConfig, which gets one
	// already parsed.
	configs map[*Config]string
}

func TestRustUntrustedCases(t *testing.T) {
	untrustedRecorder = &untrustedRecords{configs: map[*Config]string{}}
	defer func() { untrustedRecorder = nil }()
	for _, tc := range rustUntrustedTests {
		t.Run(tc.name, tc.fn)
	}
	if t.Failed() {
		return
	}
	// The order of the lines does not matter to the port; sorted, it does not depend on the order of Go's maps
	lines := untrustedRecorder.lines
	slices.Sort(lines)
	want := strings.Join(lines, "\n") + "\n"
	if os.Getenv("JACTIONLINT_UPDATE_RUST_UNTRUSTED") == "1" {
		if err := os.WriteFile(rustUntrustedCasesPath, []byte(want), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	have, err := os.ReadFile(rustUntrustedCasesPath)
	if err != nil {
		t.Fatal(err)
	}
	if strings.ReplaceAll(string(have), "\r\n", "\n") != want {
		t.Fatalf("%s is not the cases of the Go tests of the untrusted family; run JACTIONLINT_UPDATE_RUST_UNTRUSTED=1 go test -run TestRustUntrustedCases .", rustUntrustedCasesPath)
	}
}

// recordUntrustedConfig remembers the source of a configuration that a test made.
func recordUntrustedConfig(c *Config, src string) {
	if untrustedRecorder != nil {
		untrustedRecorder.configs[c] = src
	}
}

// recordUntrustedCase adds a case with the findings of the family. root is replaced by "<ROOT>" in the messages.
func recordUntrustedCase(t *testing.T, c map[string]any, root string, errs []*Error) {
	t.Helper()
	found := []string{}
	for _, e := range errs {
		if !slices.Contains(rustUntrustedIDs, e.ID) {
			continue
		}
		msg := fmt.Sprintf("%d:%d: %s [%s]", e.Line, e.Column, e.Message, e.ID)
		if root != "" {
			msg = strings.ReplaceAll(msg, root, "<ROOT>")
		}
		found = append(found, msg)
	}
	c["test"] = strings.TrimPrefix(t.Name(), "TestRustUntrustedCases/")
	c["findings"] = found
	var b strings.Builder
	enc := json.NewEncoder(&b)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(c); err != nil {
		t.Fatal(err)
	}
	untrustedRecorder.lines = append(untrustedRecorder.lines, strings.TrimSuffix(b.String(), "\n"))
}

// recordUntrustedInProject is the hook of lintInProject and lintFileInProjectWith: the file at path (relative to the
// root) with the files next to it, in a project with the configuration cfg ("" for the default one). The names of
// others are relative to the workflows directory when inWorkflows is true, else to the root.
func recordUntrustedInProject(t *testing.T, root, cfg, path, src string, others map[string]string, inWorkflows bool, errs []*Error) {
	t.Helper()
	if untrustedRecorder == nil {
		return
	}
	rel, err := filepath.Rel(root, path)
	if err != nil {
		t.Fatal(err)
	}
	o := map[string]string{}
	for n, c := range others {
		if inWorkflows {
			n = ".github/workflows/" + n
		}
		o[n] = c
	}
	recordUntrustedCase(t, map[string]any{"config": cfg, "path": filepath.ToSlash(rel), "src": src, "others": o}, root, errs)
}

// recordUntrustedFiles is the hook of the tests that write a project and lint a file of it with LintFiles and the
// configuration cfg of the linter.
func recordUntrustedFiles(t *testing.T, root, cfg, path string, errs []*Error) {
	t.Helper()
	if untrustedRecorder == nil {
		return
	}
	files := map[string]string{}
	err := filepath.WalkDir(root, func(p string, d os.DirEntry, err error) error {
		if err != nil || d.IsDir() {
			return err
		}
		rel, err := filepath.Rel(root, p)
		if err != nil {
			return err
		}
		b, err := os.ReadFile(p)
		files[filepath.ToSlash(rel)] = string(b)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	rel, err := filepath.Rel(root, path)
	if err != nil {
		t.Fatal(err)
	}
	recordUntrustedCase(t, map[string]any{"config": cfg, "path": filepath.ToSlash(rel), "files": files}, root, errs)
}

// recordUntrustedNoProject is the hook of lintFileWithConfig: the file without a project.
func recordUntrustedNoProject(t *testing.T, cfg *Config, path, src string, errs []*Error) {
	t.Helper()
	if untrustedRecorder == nil {
		return
	}
	s, ok := untrustedRecorder.configs[cfg]
	if !ok {
		t.Fatal("the configuration of the case was not made by mustParseConfig or ruleConfig")
	}
	recordUntrustedCase(t, map[string]any{"config": s, "path": path, "src": src, "noproject": true}, "", errs)
}
