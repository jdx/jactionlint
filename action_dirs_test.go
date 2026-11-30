package jactionlint

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"github.com/google/go-cmp/cmp"
)

// writeActionTree writes an action.yml in each directory, relative to root.
func writeActionTree(t *testing.T, root string, dirs ...string) {
	t.Helper()
	for _, d := range dirs {
		p := filepath.Join(root, filepath.FromSlash(d), "action.yml")
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte("name: a\nruns:\n  using: composite\n  steps: []\n"), 0o644); err != nil {
			t.Fatal(err)
		}
	}
}

func TestStandardActionDirsUsesGitListing(t *testing.T) {
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git is not installed")
	}
	root := t.TempDir()
	if out, err := runGit(root, "init", "-q"); err != nil {
		t.Fatal(out)
	}
	writeActionTree(t, root,
		".", ".github/actions/tracked", "untracked", "ignored/deep", "clone/sub", "node_modules/pkg", ".github/workflows")
	if err := os.WriteFile(filepath.Join(root, ".gitignore"), []byte("ignored/\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	// A repository cloned inside the root, which is not part of it
	if out, err := runGit(filepath.Join(root, "clone"), "init", "-q"); err != nil {
		t.Fatal(out)
	}
	if out, err := runGit(root, "add", "action.yml", ".github", ".gitignore"); err != nil {
		t.Fatal(out)
	}
	// The global config of the developer could hide untracked files
	if out, err := runGit(root, "config", "status.showUntrackedFiles", "normal"); err != nil {
		t.Fatal(out)
	}

	want := []string{".github/actions/tracked", ".", "untracked"}
	if diff := cmp.Diff(want, standardActionDirs(root)); diff != "" {
		t.Error(diff)
	}

	// A home directory kept as a repository of dotfiles hides its untracked files
	if out, err := runGit(root, "config", "status.showUntrackedFiles", "no"); err != nil {
		t.Fatal(out)
	}
	want = []string{".github/actions/tracked", "."}
	if diff := cmp.Diff(want, standardActionDirs(root)); diff != "" {
		t.Error(diff)
	}
}

func TestStandardActionDirsWalkSkipsNestedRepositories(t *testing.T) {
	root := t.TempDir() // no .git, so the tree is walked
	writeActionTree(t, root, ".", "a", "clone/sub", "jj/sub", "testdata/x", ".github/workflows")
	for _, m := range []string{"clone/.git", "jj/.jj"} {
		if err := os.MkdirAll(filepath.Join(root, filepath.FromSlash(m)), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	want := []string{"a", "."}
	if diff := cmp.Diff(want, standardActionDirs(root)); diff != "" {
		t.Error(diff)
	}
}
