package jactionlint

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"
)

// RuleUnmatchedBranchFilter reports an entry of `branches` which names a branch that the repository does not have.
//
// GitHub starts a workflow for a push or a pull request only when the branch matches the `branches` filter. A workflow
// copied from a repository whose default branch is `master` into one whose default branch is `main` (or the other way
// round), or a repository whose default branch was renamed, keeps `branches: [master]`: the workflow never runs for
// the default branch, and nothing turns red. The rule reports that case. With the option pedantic it reports every
// entry that is a plain branch name and names no branch, in `branches` and `branches-ignore`.
//
// The branches are the ones of the git clone: the local branches and the remote-tracking branches of every remote. The
// rule is careful about what it calls a branch that does not exist, because the clone may not know every branch:
//
//   - it runs only for a workflow in .github/workflows of the root of a git repository;
//   - the remote origin must fetch every branch (`+refs/heads/*:refs/remotes/origin/*`, which a single-branch or
//     shallow clone does not) with no negative refspec, and refs/remotes/origin/HEAD must name its default branch (git clone sets it, the
//     checkout of a CI job usually does not);
//   - an entry with a wildcard, a negation or an expression is skipped, and without the option pedantic so is a
//     filter in which another entry matches the default branch.
type RuleUnmatchedBranchFilter struct {
	RuleBase
	branches *repoBranches
}

// NewRuleUnmatchedBranchFilter creates a new RuleUnmatchedBranchFilter instance for the branches of a repository.
func NewRuleUnmatchedBranchFilter(branches *repoBranches) *RuleUnmatchedBranchFilter {
	return &RuleUnmatchedBranchFilter{
		RuleBase: RuleBase{
			name: "unmatched-branch-filter",
			desc: "Checks that the plain branch names of \"branches:\" are branches of the repository",
		},
		branches: branches,
	}
}

// branchFilterEvents are the events whose branch filters match a branch of the repository: the pushed branch, or the
// base branch of a pull request or a merge queue. The branches of workflow_run are the head branches of other runs,
// which can be the branch of a fork, so they are not looked at.
var branchFilterEvents = map[string]bool{"push": true, "pull_request": true, "pull_request_target": true, "merge_group": true}

// swappedDefaultBranches are the names that a default branch is renamed from and to.
var swappedDefaultBranches = map[string]bool{"main": true, "master": true}

// VisitWorkflowPre is callback when visiting Workflow node before visiting its children.
func (rule *RuleUnmatchedBranchFilter) VisitWorkflowPre(n *Workflow) error {
	pedantic := rule.pedantic("unmatched-branch-filter")
	branches := rule.branches
	for _, e := range n.On {
		hook, ok := e.(*WebhookEvent)
		if !ok || hook.Hook == nil || !branchFilterEvents[hook.Hook.Value] {
			continue
		}
		for _, f := range []struct {
			filter *WebhookEventFilter
			where  string
			ignore bool
		}{
			{hook.Branches, "branches", false},
			{hook.BranchesIgnore, "branches-ignore", true},
		} {
			if f.filter == nil || (f.ignore && !pedantic) {
				continue
			}
			for _, v := range f.filter.Values {
				if !isPlainBranchName(v.Value) {
					continue
				}
				if branches.has(v.Value) {
					continue
				}
				def := branches.defaultBranch
				if !f.ignore && swappedDefaultBranches[v.Value] && swappedDefaultBranches[def] && !branchFilterMayMatch(f.filter, def) {
					rule.ReportIDf("unmatched-branch-filter", v.Pos, "the entry %q of %q names no branch of the repository, whose default branch is %q, so %q never starts the workflow for %q. replace %q with %q", v.Value, f.where, def, hook.Hook.Value, def, v.Value, def)
					continue
				}
				if !pedantic {
					continue
				}
				effect := "matches nothing"
				if f.ignore {
					effect = "ignores nothing"
				}
				rule.ReportIDf("unmatched-branch-filter", v.Pos, "the entry %q of %q names no branch of the repository, so it %s. the branch may have been renamed or deleted, or the entry has a typo. the branches are the ones of the clone, which \"git fetch\" updates", v.Value, f.where, effect)
			}
		}
	}
	return nil
}

// isPlainBranchName reports whether a filter entry is one branch name, without a wildcard, a negation or an
// expression.
func isPlainBranchName(s string) bool {
	return s != "" && !strings.ContainsAny(s, `*?+[]\!`) && !strings.Contains(s, "${{") && len(ValidateRefGlob(s)) == 0
}

// branchFilterMayMatch reports whether an entry of the filter can match the branch. An entry that cannot be evaluated
// (a negation, an expression, a form that filterGlobRegexp does not translate) may match.
func branchFilterMayMatch(f *WebhookEventFilter, branch string) bool {
	for _, v := range f.Values {
		if v.Value == branch {
			return true
		}
		if strings.HasPrefix(v.Value, "!") || strings.Contains(v.Value, "${{") || len(ValidateRefGlob(v.Value)) > 0 {
			return true
		}
		src, _, _, ok := filterGlobRegexp(v.Value)
		if !ok {
			return true
		}
		re, err := regexp.Compile(src)
		if err != nil || re.MatchString(branch) {
			return true
		}
	}
	return false
}

// repoBranches are the branches that a git clone knows, and the default branch of its remote origin.
type repoBranches struct {
	names         map[string]struct{}
	defaultBranch string
}

func (b *repoBranches) has(name string) bool {
	_, ok := b.names[name]
	return ok
}

type repoBranchesEntry struct {
	at       time.Time
	branches *repoBranches
}

var (
	repoBranchesMu    sync.Mutex
	repoBranchesCache = map[string]repoBranchesEntry{}
)

// readRepoBranches returns the branches of the git repository at root, or nil when the clone cannot say which
// branches the repository has. The answer is kept for repoPathsTTL, because the workflows of a run are linted one after
// another.
func readRepoBranches(root string) *repoBranches {
	repoBranchesMu.Lock()
	defer repoBranchesMu.Unlock()
	if e, ok := repoBranchesCache[root]; ok && time.Since(e.at) < repoPathsTTL {
		return e.branches
	}
	b := gitRepoBranches(root)
	repoBranchesCache[root] = repoBranchesEntry{time.Now(), b}
	return b
}

func gitRepoBranches(root string) *repoBranches {
	if _, err := os.Stat(filepath.Join(root, ".git")); err != nil {
		return nil // not the root of a git repository (or a jj workspace that is not colocated)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	git := func(args ...string) (string, bool) {
		out, err := gitReadCommand(ctx, root, args...).Output()
		return string(out), err == nil
	}

	// A single-branch clone, a shallow clone and the checkout of a CI job do not have every branch
	fetch, ok := git("config", "--get-all", "remote.origin.fetch")
	if !ok {
		return nil
	}
	all := false
	for _, l := range strings.Split(fetch, "\n") {
		l = strings.TrimSpace(l)
		if strings.HasPrefix(l, "^") {
			return nil // a negative refspec leaves out branches that the repository may have
		}
		if strings.TrimPrefix(l, "+") == "refs/heads/*:refs/remotes/origin/*" {
			all = true
		}
	}
	if !all {
		return nil
	}
	head, ok := git("symbolic-ref", "-q", "refs/remotes/origin/HEAD")
	if !ok {
		return nil
	}
	def, ok := strings.CutPrefix(strings.TrimSpace(head), "refs/remotes/origin/")
	if !ok || def == "" {
		return nil
	}

	out, ok := git("remote")
	if !ok {
		return nil
	}
	var remotes []string
	for _, r := range strings.Split(out, "\n") {
		if r = strings.TrimSpace(r); r != "" {
			remotes = append(remotes, "refs/remotes/"+r+"/")
		}
	}
	out, ok = git("for-each-ref", "--format=%(refname)", "refs/heads/", "refs/remotes/")
	if !ok {
		return nil
	}
	names := map[string]struct{}{}
	hasDefault := false
	for _, ref := range strings.Split(out, "\n") {
		ref = strings.TrimSpace(ref)
		if ref == "refs/remotes/origin/"+def {
			hasDefault = true
		}
		if name, ok := strings.CutPrefix(ref, "refs/heads/"); ok {
			names[name] = struct{}{}
			continue
		}
		for _, r := range remotes {
			if name, ok := strings.CutPrefix(ref, r); ok && name != "HEAD" {
				names[name] = struct{}{}
				break
			}
		}
	}
	if !hasDefault {
		// origin/HEAD names a branch that was pruned (git fetch does not update origin/HEAD): the clone is out of date,
		// even when a local branch has the old name
		return nil
	}
	return &repoBranches{names: names, defaultBranch: def}
}

func init() {
	registerRules(
		RuleInfo{ID: "unmatched-branch-filter", Group: RuleGroupCorrectness, Summary: "The branches filter names master in a repository whose default branch is main, or the other way round, so the workflow never runs for the default branch. With the option pedantic, every plain branch name of branches or branches-ignore that names no branch is reported.", DefaultLevel: SeverityError, Profile: ProfileDefault, DocsAnchor: "check-unmatched-branch-filter", Options: []RuleOption{pedanticOption}},
	)
	registerRuleFactory("unmatched-branch-filter", func(env *RuleEnv) []Rule {
		if !env.config.RuleEnabled("unmatched-branch-filter") {
			return nil
		}
		if env.project == nil {
			env.Skip("the workflow does not belong to a project, so there are no branches to match")
			return nil
		}
		root := env.project.RootDir()
		p := env.path
		if !filepath.IsAbs(p) {
			p = filepath.Join(env.cwd, p)
		}
		if _, ok := checkWorkflowRel(root, absPath(p)); !ok {
			env.Skip("the file is not a workflow in .github/workflows of the repository, so its branch filters are not the ones of the repository")
			return nil
		}
		if isGeneratedSource(env.src) && (env.config == nil || env.config.GeneratedFiles == nil || *env.config.GeneratedFiles != GeneratedFilesReport) {
			env.Skip("the file is generated, its filters come from another file")
			return nil
		}
		if !bytes.Contains(env.src, []byte("branches")) {
			return nil // no branch filter, so there is nothing to look at and no need to ask git
		}
		// The branches are read here and not in the visit, so that the rule is marked as skipped when the clone does
		// not know them: an ignore comment for a finding of a full clone then is not unused in a CI checkout
		branches := readRepoBranches(root)
		if branches == nil {
			env.Skip("the clone may not know every branch of the repository: origin does not fetch every branch, or refs/remotes/origin/HEAD is not set")
			return nil
		}
		return []Rule{NewRuleUnmatchedBranchFilter(branches)}
	})
}
