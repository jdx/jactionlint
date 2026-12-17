package jactionlint

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// rustSARIFFixesDir has a golden of the native SARIF printer for the Rust port (docs/rust-port.md): the findings of
// fixes.json on fixes.yaml (a safe, an unsafe, a conflicting and an invalid fix, a fix without a description, a
// reason without a fix, a rule which is not jactionlint's and a baselined finding) printed by sarifPrinter.
// TestRustSARIFFixes writes fixes.sarif with JACTIONLINT_UPDATE_RUST_SARIF=1 and fails when it differs, and
// crates/jactionlint/tests/format_golden.rs prints the same findings with the port.
var rustSARIFFixesDir = filepath.Join("testdata", "format")

func TestRustSARIFFixes(t *testing.T) {
	src, err := os.ReadFile(filepath.Join(rustSARIFFixesDir, "fixes.yaml"))
	if err != nil {
		t.Fatal(err)
	}
	in, err := os.ReadFile(filepath.Join(rustSARIFFixesDir, "fixes.json"))
	if err != nil {
		t.Fatal(err)
	}
	var findings struct {
		Errs      []*Error `json:"errs"`
		Baselined []*Error `json:"baselined"`
	}
	if err := json.Unmarshal(in, &findings); err != nil {
		t.Fatal(err)
	}
	for _, e := range findings.Baselined {
		e.Baselined = true
	}
	var b bytes.Buffer
	r := fileResult{path: "testdata/format/fixes.yaml", src: src, errs: findings.Errs, baselined: findings.Baselined}
	if err := (sarifPrinter{}).print(&b, []fileResult{r}, runInfo{}); err != nil {
		t.Fatal(err)
	}
	want := b.String()

	path := filepath.Join(rustSARIFFixesDir, "fixes.sarif")
	if os.Getenv("JACTIONLINT_UPDATE_RUST_SARIF") == "1" {
		if err := os.WriteFile(path, []byte(want), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	have, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if strings.ReplaceAll(string(have), "\r\n", "\n") != want {
		t.Fatalf("%s is not what the SARIF printer prints; run JACTIONLINT_UPDATE_RUST_SARIF=1 go test -run TestRustSARIFFixes", path)
	}
}
