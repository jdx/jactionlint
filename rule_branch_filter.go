package jactionlint

import (
	"context"
	"errors"
	"fmt"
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
// With the online checks the branches are the ones of the repository on GitHub (GITHUB_REPOSITORY, or else the
// remote origin), with its default branch, and the local branches of the clone, which may not be pushed yet. When
// GitHub cannot be asked, and without the online checks, the branches are the ones of the git clone: the local
// branches and the remote-tracking branches of every remote. The rule is careful about what it calls a branch that
// does not exist, because the clone may not know every branch:
//
//   - it runs only for a workflow in .github/workflows of the root of a git repository;
//   - without GitHub, the remote origin must fetch every branch (`+refs/heads/*:refs/remotes/origin/*`, which a
//     single-branch or shallow clone does not) with no negative refspec, and refs/remotes/origin/HEAD must name its
//     default branch (git clone sets it, the checkout of a CI job usually does not);
//   - an entry with a wildcard, a negation or an expression is skipped, and without the option pedantic so is a
//     filter in which another entry matches the default branch.
type RuleUnmatchedBranchFilter struct {
	RuleBase
	branches *repoBranches
	// load, when set, reads the branches on the first workflow that has an entry to look at (the online checks ask
	// GitHub only then). It returns nil when they cannot be read.
	load func() *repoBranches
	// skip marks the rule as skipped for the file when a branch cannot be looked up, so that an ignore comment for
	// the finding it may have is not unused. Nil when the branches are known from the start.
	skip func(reason string)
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

// otherDefaultBranch returns main for master and master for main.
func otherDefaultBranch(name string) string {
	if name == "main" {
		return "master"
	}
	return "main"
}

// branchFilterEntry is an entry of a branch filter that the rule may report.
type branchFilterEntry struct {
	value  *String
	filter *WebhookEventFilter
	event  string
	where  string
	ignore bool
}

// VisitWorkflowPre is callback when visiting Workflow node before visiting its children.
func (rule *RuleUnmatchedBranchFilter) VisitWorkflowPre(n *Workflow) error {
	pedantic := rule.pedantic("unmatched-branch-filter")
	var entries []branchFilterEntry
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
				// Without the option pedantic only master and main of "branches" can be reported, and only when the filter
				// cannot match the other one, which is then the default branch: GitHub is not asked for nothing
				if isPlainBranchName(v.Value) && (pedantic || swappedDefaultBranches[v.Value] && !branchFilterMayMatch(f.filter, otherDefaultBranch(v.Value))) {
					entries = append(entries, branchFilterEntry{v, f.filter, hook.Hook.Value, f.where, f.ignore})
				}
			}
		}
	}
	if len(entries) == 0 {
		return nil
	}
	if rule.branches == nil && rule.load != nil {
		rule.branches, rule.load = rule.load(), nil
	}
	branches := rule.branches
	if branches == nil {
		return nil
	}
	for _, e := range entries {
		v := e.value
		exists, err := branches.has(v.Value)
		if err != nil {
			// The branch may exist: nothing is reported, and the rule counts as skipped
			if rule.skip != nil {
				rule.skip(fmt.Sprintf("the branch %q was not looked up on GitHub: %v", v.Value, err))
			}
			continue
		}
		if exists {
			continue
		}
		def := branches.defaultBranch
		if !e.ignore && swappedDefaultBranches[v.Value] && swappedDefaultBranches[def] && !branchFilterMayMatch(e.filter, def) {
			rule.ReportIDf("unmatched-branch-filter", v.Pos, "the entry %q of %q names no branch of the repository, whose default branch is %q, so %q never starts the workflow for %q. replace %q with %q", v.Value, e.where, def, e.event, def, v.Value, def)
			continue
		}
		if !pedantic {
			continue
		}
		effect := "matches nothing"
		if e.ignore {
			effect = "ignores nothing"
		}
		rule.ReportIDf("unmatched-branch-filter", v.Pos, "the entry %q of %q names no branch of the repository, so it %s. the branch may have been renamed or deleted, or the entry has a typo. %s", v.Value, e.where, effect, branches.source())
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

// repoBranches are the branches of a repository and its default branch: the ones that a git clone knows and the
// default branch of its remote origin, or the ones of the repository on GitHub.
type repoBranches struct {
	names         map[string]struct{}
	defaultBranch string
	// github is "owner/repo" when the branches are the ones of the repository on GitHub, empty when they are the ones
	// of the clone.
	github string
	// lookup, when set, tells whether a branch that names does not hold exists: the list of GitHub was cut short.
	lookup func(name string) (bool, error)
}

// has tells whether the repository has the branch. An error means that it is not known.
func (b *repoBranches) has(name string) (bool, error) {
	if _, ok := b.names[name]; ok {
		return true, nil
	}
	if b.lookup == nil {
		return false, nil
	}
	return b.lookup(name)
}

// source says where the branches come from, for the message of a finding.
func (b *repoBranches) source() string {
	if b.github != "" {
		return fmt.Sprintf("the branches are the ones of %s on GitHub and the local branches of the clone", b.github)
	}
	return "the branches are the ones of the clone, which \"git fetch\" updates"
}

// onlineBranchFilterLimit is how many branches are listed (one page of the API). A name that the list of a repository
// with more branches does not hold is looked up on its own.
const onlineBranchFilterLimit = 100

// onlineRepoBranches returns the branches of the repository on GitHub, with the local branches of the clone at root,
// which may not be pushed yet. It returns an error when GitHub does not answer or the local branches cannot be listed,
// so that the caller falls back to the branches of the clone.
func onlineRepoBranches(sess *onlineSession, slug, root string) (*repoBranches, error) {
	owner, repo, _ := strings.Cut(slug, "/")
	r, err := sess.Repository(owner, repo)
	if err != nil {
		return nil, err
	}
	if r.DefaultBranch == "" {
		return nil, errors.New("GitHub did not name the default branch")
	}
	l, err := sess.Branches(owner, repo, onlineBranchFilterLimit)
	if err != nil {
		return nil, err
	}
	names := map[string]struct{}{r.DefaultBranch: {}}
	for _, b := range l.Branches {
		names[b.Name] = struct{}{}
	}
	local, err := readLocalBranches(root)
	if err != nil {
		return nil, err
	}
	for _, n := range local {
		names[n] = struct{}{}
	}
	b := &repoBranches{names: names, defaultBranch: r.DefaultBranch, github: slug}
	if l.Truncated {
		b.lookup = func(name string) (bool, error) {
			_, found, err := sess.BranchCommit(owner, repo, name)
			return found, err
		}
	}
	return b, nil
}

type repoBranchesEntry struct {
	at       time.Time
	branches *repoBranches
}

var (
	repoBranchesMu    sync.Mutex
	repoBranchesCache = map[string]repoBranchesEntry{}
	localBranchCache  = map[string]localBranchesEntry{}
)

type localBranchesEntry struct {
	at    time.Time
	names []string
}

// readLocalBranches returns the local branches (refs/heads) of the git repository at root, nothing when it is not the
// root of one, and an error when git cannot list them. An answer is kept for repoPathsTTL like the one of
// readRepoBranches; a failure is not.
func readLocalBranches(root string) ([]string, error) {
	repoBranchesMu.Lock()
	defer repoBranchesMu.Unlock()
	if e, ok := localBranchCache[root]; ok && time.Since(e.at) < repoPathsTTL {
		return e.names, nil
	}
	var names []string
	if _, err := os.Stat(filepath.Join(root, ".git")); err == nil {
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		out, err := gitReadCommand(ctx, root, "for-each-ref", "--format=%(refname)", "refs/heads/").Output()
		cancel()
		if err != nil {
			return nil, fmt.Errorf("the local branches of the clone could not be listed: %w", err)
		}
		for _, ref := range strings.Split(string(out), "\n") {
			if name, ok := strings.CutPrefix(strings.TrimSpace(ref), "refs/heads/"); ok && name != "" {
				names = append(names, name)
			}
		}
	}
	localBranchCache[root] = localBranchesEntry{time.Now(), names}
	return names, nil
}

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
		const incomplete = "the clone may not know every branch of the repository: origin does not fetch every branch, or refs/remotes/origin/HEAD is not set"
		if env.online != nil {
			if slug := env.repository(); slug != "" {
				// GitHub is asked only for a workflow that has an entry to look at. When it cannot answer the clone is
				// read, and when the clone does not know every branch the rule is marked as skipped
				sess, log, skip := env.online, env.log, env.skipLater()
				r := NewRuleUnmatchedBranchFilter(nil)
				r.skip = skip
				r.load = func() *repoBranches {
					b, err := onlineRepoBranches(sess, slug, root)
					if err == nil {
						return b
					}
					if log != nil {
						log(fmt.Sprintf("Rule \"unmatched-branch-filter\": the branches of %s were not read (%v), so the ones of the clone are used", slug, err))
					}
					if b = readRepoBranches(root); b == nil {
						skip(incomplete)
					}
					return b
				}
				return []Rule{r}
			}
		}
		// The branches are read here and not in the visit, so that the rule is marked as skipped when the clone does
		// not know them: an ignore comment for a finding of a full clone then is not unused in a CI checkout
		branches := readRepoBranches(root)
		if branches == nil {
			env.Skip(incomplete)
			return nil
		}
		return []Rule{NewRuleUnmatchedBranchFilter(branches)}
	})
}
