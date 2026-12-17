package jactionlint

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/jdx/jactionlint/v2/internal/exampleconfig"
)

// The playground of the Rust port (crates/jactionlint-wasm, docs/rust-port.md) lints with the configuration of the
// examples of docs/checks.md, as playground/main.go does. TestRustExampleConfig keeps its copy equal to
// exampleconfig.YAML, and writes it with JACTIONLINT_UPDATE_RUST_DATA=1, like TestRustData.
func TestRustExampleConfig(t *testing.T) {
	path := filepath.Join("crates", "jactionlint-wasm", "src", "exampleconfig.yaml")
	if os.Getenv("JACTIONLINT_UPDATE_RUST_DATA") == "1" {
		if err := os.WriteFile(path, []byte(exampleconfig.YAML), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	have, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if strings.ReplaceAll(string(have), "\r\n", "\n") != exampleconfig.YAML {
		t.Errorf("%s is not exampleconfig.YAML; run JACTIONLINT_UPDATE_RUST_DATA=1 go test -run TestRustExampleConfig .", path)
	}
}
