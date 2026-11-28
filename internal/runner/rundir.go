package runner

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/jdx/jactionlint/v2/internal/runner/cache"
)

// RunDir is the scratch area of one run, under <repo>/.jactionlint/run/<id>: the copy of the workspace the steps work
// in, the fake home, the temp directories and the files the steps use to talk to the runner.
type RunDir struct {
	Root string // .jactionlint/run/<id>
	Work string // copy of the repository (GITHUB_WORKSPACE)
	Home string // HOME of the steps
	Temp string // RUNNER_TEMP, also TMPDIR
	// Files holds GITHUB_ENV, GITHUB_PATH, GITHUB_OUTPUT, GITHUB_STATE and GITHUB_STEP_SUMMARY of each step.
	Files string
	// ToolCache is persistent and shared between runs (RUNNER_TOOL_CACHE).
	ToolCache string
	// HomeBase is the persistent place of the fake home of this repository. The home is emptied before each job, but its
	// path stays the same from run to run, because the version of a cache entry is computed from the paths that it holds
	// (~/.cargo, ~/.local/share/mise): a home somewhere new every time would never hit.
	HomeBase string
}

// StateDir returns the persistent directory of jactionlint (the cache service, the tool cache, action checkouts):
// $XDG_CACHE_HOME/jactionlint, or ~/.cache/jactionlint, or the platform's cache directory.
func StateDir() (string, error) {
	if d := os.Getenv("JACTIONLINT_CACHE_DIR"); d != "" {
		return d, nil
	}
	base, err := os.UserCacheDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(base, "jactionlint"), nil
}

// NewRunDir creates the scratch area for a run of the repository at repoRoot.
func NewRunDir(repoRoot string) (*RunDir, error) {
	state, err := StateDir()
	if err != nil {
		return nil, err
	}
	base := filepath.Join(repoRoot, ".jactionlint")
	if err := os.MkdirAll(filepath.Join(base, "run"), 0o755); err != nil {
		return nil, err
	}
	// Keep the area out of git without touching the repository's own ignore files.
	if err := os.WriteFile(filepath.Join(base, ".gitignore"), []byte("*\n"), 0o644); err != nil && !errors.Is(err, fs.ErrExist) {
		return nil, err
	}
	root, err := os.MkdirTemp(filepath.Join(base, "run"), time.Now().Format("20060102-150405-"))
	if err != nil {
		return nil, err
	}
	rd := &RunDir{
		HomeBase: filepath.Join(state, "home", sanitizeName(filepath.Base(repoRoot))+"-"+shortHash(repoRoot)),
		Root:     root, Work: filepath.Join(root, "work"), Home: filepath.Join(root, "home"),
		Temp: filepath.Join(root, "temp"), Files: filepath.Join(root, "files"),
		ToolCache: filepath.Join(state, "toolcache", runtime.GOOS+"-"+runtime.GOARCH),
	}
	for _, d := range []string{rd.Work, rd.Home, rd.Temp, rd.Files, rd.ToolCache,
		filepath.Join(rd.Home, ".config"), filepath.Join(rd.Home, ".cache"), filepath.Join(rd.Home, ".local", "share"), filepath.Join(rd.Home, ".local", "state")} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return nil, err
		}
	}
	return rd, nil
}

// Remove deletes the scratch area (not the tool cache).
func (r *RunDir) Remove() error { return os.RemoveAll(r.Root) }

// BaseEnv is the environment every step starts from, before the GITHUB_* variables and the step's own env.
func (r *RunDir) BaseEnv() map[string]string {
	env := map[string]string{
		"HOME":                 r.Home,
		"XDG_CONFIG_HOME":      filepath.Join(r.Home, ".config"),
		"XDG_CACHE_HOME":       filepath.Join(r.Home, ".cache"),
		"XDG_DATA_HOME":        filepath.Join(r.Home, ".local", "share"),
		"XDG_STATE_HOME":       filepath.Join(r.Home, ".local", "state"),
		"TMPDIR":               r.Temp,
		"RUNNER_TEMP":          r.Temp,
		"RUNNER_TOOL_CACHE":    r.ToolCache,
		"AGENT_TOOLSDIRECTORY": r.ToolCache,
		"CI":                   "true",
		"GITHUB_ACTIONS":       "true",
	}
	// The workspace copy lies inside the checkout it was copied from (.jactionlint/run/<id>), and mise reads the config
	// files of every parent directory. It would load the checkout's mise.toml on top of the copy's, or fail on it, since
	// the sandbox refuses it. On GitHub the parents of the workspace hold no such files, so mise (2025.10.7 and later)
	// stops at the directory above the copy here. mise splits the variable at the path list separator and has no way
	// to quote one, so a checkout whose path contains it gets no ceiling rather than one that names other directories.
	// A step that sets MISE_CEILING_PATHS itself overrides this.
	if ceiling := filepath.Dir(r.Work); !strings.ContainsRune(ceiling, os.PathListSeparator) {
		env["MISE_CEILING_PATHS"] = ceiling
	}
	return env
}

// CopyWorkspace fills dst with what a fresh checkout of the repository at src plus its working changes would hold:
// the tracked files and the untracked files that git does not ignore, and the .git directory. Without git it copies
// everything. The .jactionlint directory is never copied. Files are cloned where the file system can (btrfs, xfs,
// APFS) and copied otherwise; they are never hard-linked, because a step that writes to a link would change the original.
func CopyWorkspace(src, dst string) error {
	files, err := listWorkspaceFiles(src)
	if err != nil {
		return err
	}
	for _, rel := range files {
		if err := copyEntry(filepath.Join(src, rel), filepath.Join(dst, rel)); err != nil && !errors.Is(err, fs.ErrNotExist) {
			return err
		}
	}
	if st, err := os.Stat(filepath.Join(src, ".git")); err == nil && st.IsDir() {
		return copyTree(filepath.Join(src, ".git"), filepath.Join(dst, ".git"))
	} else if err == nil {
		// A .git file (a linked work tree or a submodule) points outside the repository; the copy is a plain directory.
		return nil
	}
	return nil
}

func listWorkspaceFiles(src string) ([]string, error) {
	if _, err := os.Stat(filepath.Join(src, ".git")); err == nil {
		cmd := exec.Command("git", "-C", src, "ls-files", "-z", "--cached", "--others", "--exclude-standard")
		out, err := cmd.Output()
		if err == nil {
			seen := map[string]bool{}
			var files []string
			for _, f := range strings.Split(string(out), "\x00") {
				if f == "" || seen[f] || f == ".jactionlint" || strings.HasPrefix(f, ".jactionlint/") {
					continue
				}
				seen[f] = true
				files = append(files, filepath.FromSlash(f))
			}
			return files, nil
		}
	}
	var files []string
	err := filepath.WalkDir(src, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, p)
		if rel == "." {
			return nil
		}
		if rel == ".jactionlint" || rel == ".git" {
			return fs.SkipDir
		}
		if !d.IsDir() {
			files = append(files, rel)
		}
		return nil
	})
	return files, err
}

func copyTree(src, dst string) error {
	return filepath.WalkDir(src, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(src, p)
		target := filepath.Join(dst, rel)
		if d.IsDir() {
			return os.MkdirAll(target, 0o755)
		}
		return copyEntry(p, target)
	})
}

// copyEntry copies a file, a symlink (as a link) or skips anything else (sockets, devices).
func copyEntry(src, dst string) error {
	st, err := os.Lstat(src)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	switch {
	case st.Mode()&fs.ModeSymlink != 0:
		target, err := os.Readlink(src)
		if err != nil {
			return err
		}
		os.Remove(dst)
		return os.Symlink(target, dst)
	case st.Mode().IsRegular():
		if cloneFile(src, dst) == nil {
			return os.Chmod(dst, st.Mode().Perm())
		}
		in, err := os.Open(src)
		if err != nil {
			return err
		}
		defer in.Close()
		out, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, st.Mode().Perm())
		if err != nil {
			return err
		}
		if _, err := io.Copy(out, in); err != nil {
			out.Close()
			return fmt.Errorf("copy %s: %w", src, err)
		}
		return out.Close()
	}
	return nil
}

// Job returns the scratch area of one job: its own workspace and temp directories and an empty home, like a fresh
// machine. The home is shared with the other jobs of this repository, one at a time: release gives it back.
func (r *RunDir) Job(n, slot int) (j *RunDir, release func(), err error) {
	root := filepath.Join(r.Root, "jobs", fmt.Sprintf("%d", n))
	// Cells that run at once each have a home of their own; the first slot keeps the path that caches were saved with.
	base := r.HomeBase
	if slot > 0 {
		base = fmt.Sprintf("%s-%d", r.HomeBase, slot)
	}
	unlock, err := cache.LockDir(base)
	if err != nil {
		if mkErr := os.MkdirAll(base, 0o755); mkErr != nil {
			return nil, nil, mkErr
		}
		if unlock, err = cache.LockDir(base); err != nil {
			return nil, nil, err
		}
	}
	home := filepath.Join(base, "home")
	if err := os.RemoveAll(home); err != nil {
		unlock()
		return nil, nil, fmt.Errorf("cannot empty %s: %w", home, err)
	}
	j = &RunDir{
		Root: root, Work: filepath.Join(root, "work"), Home: home,
		Temp: filepath.Join(root, "temp"), Files: filepath.Join(root, "files"), ToolCache: r.ToolCache, HomeBase: r.HomeBase,
	}
	for _, d := range []string{j.Work, j.Home, j.Temp, j.Files,
		filepath.Join(j.Home, ".config"), filepath.Join(j.Home, ".cache"), filepath.Join(j.Home, ".local", "share"), filepath.Join(j.Home, ".local", "state")} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			unlock()
			return nil, nil, err
		}
	}
	return j, unlock, nil
}

func shortHash(s string) string {
	h := sha256.Sum256([]byte(s))
	return hex.EncodeToString(h[:4])
}
