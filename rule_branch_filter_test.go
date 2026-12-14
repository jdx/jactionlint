package jactionlint

import (
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// branchRepo makes a repository whose default branch is def and which has the other branches too, clones it with the
// arguments of git clone, and returns the root of the clone.
func branchRepo(t *testing.T, def string, branches []string, cloneArgs ...string) string {
	t.Helper()
	if _, err := exec.LookPath("git"); err != nil {
		t.Skip("git is not installed")
	}
	src, dst := t.TempDir(), filepath.Join(t.TempDir(), "clone")
	gitRun(t, src, "init", "-q", "--initial-branch="+def)
	gitRun(t, src, "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-q", "--no-verify", "--allow-empty", "-m", "init")
	for _, b := range branches {
		gitRun(t, src, "branch", b)
	}
	gitRun(t, "", append(append([]string{"-c", "protocol.file.allow=always", "clone", "-q", "--no-local", "--origin", "origin"}, cloneArgs...), src, dst)...)
	return dst
}

func gitRun(t *testing.T, dir string, args ...string) {
	t.Helper()
	if dir != "" {
		args = append([]string{"-C", dir}, args...)
	}
	// A hook of the global configuration (core.hooksPath) must not run in the repositories of the test
	args = append([]string{"-c", "core.hooksPath=" + filepath.Join(t.TempDir(), "no-hooks")}, args...)
	cmd := exec.Command("git", args...)
	cmd.Env = cleanGitEnv(os.Environ())
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("git %v: %v: %s", args, err, out)
	}
}

// lintBranchFilter lints the workflow at rel in the clone at root with the config, and returns the messages of the
// rule.
func lintBranchFilter(t *testing.T, root, rel, cfg, workflow string) []string {
	t.Helper()
	p := filepath.Join(root, filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(p, []byte(workflow), 0o644); err != nil {
		t.Fatal(err)
	}
	l, err := NewLinter(io.Discard, &LinterOptions{WorkingDir: root})
	if err != nil {
		t.Fatal(err)
	}
	l.defaultConfig = mustParseConfig(t, cfg)
	errs, err := l.Lint(p, []byte(workflow), &Project{root: root})
	if err != nil {
		t.Fatal(err)
	}
	var ret []string
	for _, e := range errs {
		if e.ID == "unmatched-branch-filter" {
			ret = append(ret, e.Message)
		}
	}
	return ret
}

const (
	branchFilterDefault  = "profile: default\n"
	branchFilterPedantic = "profile: default\nrules:\n  unmatched-branch-filter:\n    pedantic: true\n"
)

func TestUnmatchedBranchFilter(t *testing.T) {
	const wf = ".github/workflows/ci.yaml"
	jobs := "jobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"

	cases := []struct {
		name     string
		def      string
		branches []string
		on       string
		want     []string // substrings of the messages, in order, without the option pedantic
		pedantic []string // the same with the option pedantic
	}{
		{
			name: "master in a repository whose default branch is main",
			def:  "main",
			on:   "on:\n  push:\n    branches: [master]\n  pull_request:\n    branches: [master]\n",
			want: []string{
				`the entry "master" of "branches" names no branch of the repository, whose default branch is "main", so "push" never starts the workflow for "main". replace "master" with "main"`,
				`so "pull_request" never starts the workflow for "main"`,
			},
			pedantic: []string{`"push" never starts`, `"pull_request" never starts`},
		},
		{
			name: "main in a repository whose default branch is master",
			def:  "master",
			on:   "on:\n  pull_request_target:\n    branches: [main]\n  merge_group:\n    branches: [main]\n",
			want: []string{
				`the entry "main" of "branches" names no branch of the repository, whose default branch is "master", so "pull_request_target" never starts`,
				`so "merge_group" never starts the workflow for "master"`,
			},
			pedantic: []string{`"pull_request_target" never starts`, `"merge_group" never starts`},
		},
		{
			name:     "master next to an entry that matches the default branch",
			def:      "main",
			on:       "on:\n  push:\n    branches: [main, master]\n  pull_request:\n    branches: ['ma*', master]\n",
			pedantic: []string{`the entry "master" of "branches" names no branch of the repository, so it matches nothing`, `"master" of "branches" names no branch`},
		},
		{
			name:     "a negation may match the default branch",
			def:      "main",
			on:       "on:\n  push:\n    branches: ['**', '!release/**', master]\n",
			pedantic: []string{`"master" of "branches" names no branch of the repository, so it matches nothing`},
		},
		{
			name: "master which is a branch too",
			def:  "main", branches: []string{"master"},
			on: "on:\n  push:\n    branches: [master]\n",
		},
		{
			name: "a stale branch other than the default ones",
			def:  "main", branches: []string{"develop"},
			on:       "on:\n  push:\n    branches: [develop, devel]\n",
			pedantic: []string{`the entry "devel" of "branches" names no branch of the repository, so it matches nothing. the branch may have been renamed or deleted`},
		},
		{
			name:     "branches-ignore",
			def:      "main",
			on:       "on:\n  push:\n    branches-ignore: [master, gh-pages]\n",
			pedantic: []string{`the entry "master" of "branches-ignore" names no branch of the repository, so it ignores nothing`, `"gh-pages" of "branches-ignore"`},
		},
		{
			name: "wildcards and expressions are not looked at",
			def:  "main",
			on:   "on:\n  push:\n    branches: ['release/**', 'v[0-9]', 'feature-?', 'mast*']\n",
		},
		{
			name: "workflow_run filters the branches of other runs",
			def:  "main",
			on:   "on:\n  workflow_run:\n    workflows: [CI]\n    branches: [master]\n",
		},
		{
			name: "a nested branch name",
			def:  "main", branches: []string{"release/v1"},
			on:       "on:\n  push:\n    branches: [release/v1, release/v2]\n",
			pedantic: []string{`"release/v2" of "branches"`},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			root := branchRepo(t, tc.def, tc.branches)
			for _, c := range []struct {
				cfg  string
				want []string
			}{{branchFilterDefault, tc.want}, {branchFilterPedantic, tc.pedantic}} {
				got := lintBranchFilter(t, root, wf, c.cfg, tc.on+jobs)
				if len(got) != len(c.want) {
					t.Fatalf("config %q: got %d messages, want %d: %q", c.cfg, len(got), len(c.want), got)
				}
				for i, w := range c.want {
					if !strings.Contains(got[i], w) {
						t.Errorf("config %q: message %d is %q, want it to contain %q", c.cfg, i, got[i], w)
					}
				}
			}
		})
	}
}

// TestUnmatchedBranchFilterNeedsEveryBranch checks that the rule says nothing when the clone may not know every branch
// of the repository, or when the file is not a workflow of the repository.
func TestUnmatchedBranchFilterNeedsEveryBranch(t *testing.T) {
	const on = "on:\n  push:\n    branches: [master]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
	t.Run("single-branch clone", func(t *testing.T) {
		root := branchRepo(t, "main", []string{"master"}, "--single-branch")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
	t.Run("no default branch of origin", func(t *testing.T) {
		root := branchRepo(t, "main", nil)
		gitRun(t, root, "remote", "set-head", "origin", "-d")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
	t.Run("no remote", func(t *testing.T) {
		if _, err := exec.LookPath("git"); err != nil {
			t.Skip("git is not installed")
		}
		root := t.TempDir()
		gitRun(t, root, "init", "-q", "--initial-branch=main")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
	t.Run("not a workflow of the repository", func(t *testing.T) {
		root := branchRepo(t, "main", nil)
		for _, rel := range []string{"testdata/.github/workflows/ci.yaml", ".github/workflows/nested/ci.yaml"} {
			if got := lintBranchFilter(t, root, rel, branchFilterPedantic, on); len(got) != 0 {
				t.Errorf("%s reported: %q", rel, got)
			}
		}
	})
	t.Run("an escaped key", func(t *testing.T) {
		root := branchRepo(t, "main", nil)
		got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterDefault, "on:\n  push:\n    \"br\\u0061nches\": [master]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n")
		if len(got) != 1 {
			t.Errorf("want one finding, got %q", got)
		}
	})
	t.Run("a negative refspec", func(t *testing.T) {
		root := branchRepo(t, "main", []string{"master"})
		gitRun(t, root, "config", "--add", "remote.origin.fetch", "^refs/heads/master")
		gitRun(t, root, "update-ref", "-d", "refs/remotes/origin/master")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
	t.Run("the remote-tracking branch of the default branch was pruned", func(t *testing.T) {
		root := branchRepo(t, "main", nil)
		gitRun(t, root, "update-ref", "-d", "refs/remotes/origin/main")
		gitRun(t, root, "branch", "-q", "-m", "main", "local")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
	t.Run("the default branch was pruned but a local branch has its name", func(t *testing.T) {
		root := branchRepo(t, "main", nil)
		gitRun(t, root, "update-ref", "-d", "refs/remotes/origin/main")
		if got := lintBranchFilter(t, root, ".github/workflows/ci.yaml", branchFilterPedantic, on); len(got) != 0 {
			t.Errorf("reported: %q", got)
		}
	})
}

// TestUnmatchedBranchFilterIgnoreSurvivesAClone checks that an ignore comment which suppresses a finding in a full
// clone is not reported as unused in a clone that cannot say which branches the repository has, such as the checkout
// of a CI job.
func TestUnmatchedBranchFilterIgnoreSurvivesAClone(t *testing.T) {
	const on = "on:\n  push:\n    branches: [master] # jactionlint ignore=unmatched-branch-filter\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo\n"
	const cfg = "profile: default\nrules:\n  unused-ignore: error\n"
	unused := func(root string) []string {
		t.Helper()
		p := filepath.Join(root, ".github", "workflows", "ci.yaml")
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(on), 0o644); err != nil {
			t.Fatal(err)
		}
		l, err := NewLinter(io.Discard, &LinterOptions{WorkingDir: root})
		if err != nil {
			t.Fatal(err)
		}
		l.defaultConfig = mustParseConfig(t, cfg)
		errs, err := l.Lint(p, []byte(on), &Project{root: root})
		if err != nil {
			t.Fatal(err)
		}
		var ret []string
		for _, e := range errs {
			if e.ID == "unused-ignore" || e.ID == "unmatched-branch-filter" {
				ret = append(ret, e.Message)
			}
		}
		return ret
	}
	full := branchRepo(t, "main", nil)
	if got := unused(full); len(got) != 0 {
		t.Errorf("full clone: %q", got)
	}
	ci := branchRepo(t, "main", nil)
	gitRun(t, ci, "remote", "set-head", "origin", "-d")
	if got := unused(ci); len(got) != 0 {
		t.Errorf("clone without origin/HEAD: %q", got)
	}
}
