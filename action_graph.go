package jactionlint

import (
	"context"
	"fmt"
	"os"
	"path"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"sync"
	"time"
)

// This file finds which local workflows run a composite action. The rules which depend on the
// context of a run (the event which triggered the workflow) cannot tell it from the action.yml, so they
// ask the repository: every `uses: ./path` of a workflow step (or of another local action, or of a
// reusable workflow called by a workflow) is an edge of a graph, and the callers of an action are the
// workflows which reach it.

// ActionCaller is one local workflow which (directly or through other local actions and reusable
// workflows) runs an action.
type ActionCaller struct {
	// Workflow is the path of the workflow file, relative to the root of the repository with "/" as the
	// separator.
	Workflow string
	// Via lists the local actions and reusable workflows between the workflow and the action, outermost
	// first, as paths relative to the root of the repository. It is empty when the workflow runs the
	// action in one of its own steps.
	Via []string
	// Events are the events which trigger the workflow, without workflow_call. They are empty when the
	// workflow is only called by other workflows, which is not known.
	Events []Event
	// calls are the steps of the workflow that run the action, when the workflow runs it in one of its own steps
	// (Via is empty). They tell what the workflow passes to the action. They are nil for a call through
	// another action or reusable workflow.
	calls []*ExecAction
}

// ActionCallers are the local workflows which run an action. It lets the rules which depend on the
// context of the run (the trigger) judge the steps of a composite action.
//
// The context is the most dangerous one among the callers: an action called by a "pull_request" workflow
// and by a "pull_request_target" workflow is checked as if it ran in the second one. When no local
// workflow calls the action (it is published for other repositories, or only used by workflows
// which are not in the repository), Callers is empty and the rules assume nothing about the trigger:
// they judge the action by its own steps.
type ActionCallers struct {
	// Dir is the directory of the action relative to the root of the repository with "/" as the
	// separator. It is "." for an action.yml in the root.
	Dir string
	// Callers are sorted by the path of the workflow.
	Callers []*ActionCaller
}

// Known reports whether a local workflow runs the action.
func (c *ActionCallers) Known() bool {
	return c != nil && len(c.Callers) > 0
}

// Events returns the events of all callers.
func (c *ActionCallers) Events() []Event {
	if c == nil {
		return nil
	}
	var ret []Event
	for _, cl := range c.Callers {
		ret = append(ret, cl.Events...)
	}
	return ret
}

// Dangerous returns the caller whose trigger is the most dangerous, and the name of the trigger. It
// returns nil when no caller has an event.
func (c *ActionCallers) Dangerous() (*ActionCaller, string) {
	if c == nil {
		return nil, ""
	}
	var best *ActionCaller
	bestName := ""
	bestRank := -1
	for _, cl := range c.Callers {
		for _, e := range cl.Events {
			if r := triggerDanger(e.EventName()); r > bestRank {
				best, bestName, bestRank = cl, e.EventName(), r
			}
		}
	}
	return best, bestName
}

// RunsOn reports whether any caller runs on the event.
func (c *ActionCallers) RunsOn(event string) (*ActionCaller, bool) {
	if c == nil {
		return nil, false
	}
	for _, cl := range c.Callers {
		for _, e := range cl.Events {
			if e.EventName() == event {
				return cl, true
			}
		}
	}
	return nil, false
}

// Describe tells in a message where the context comes from, for example
// "called from .github/workflows/release.yml, which runs on pull_request_target". When no workflow calls
// the action it says so. It is "" when the action is not a composite action.
func (c *ActionCallers) Describe() string {
	if !c.Known() {
		return "no local workflow calls this action, so only its own steps are considered"
	}
	cl, trigger := c.Dangerous()
	if cl == nil {
		cl = c.Callers[0]
		return "called from " + cl.describe()
	}
	return fmt.Sprintf("called from %s, which runs on %q", c.who(cl), trigger)
}

// who names the caller and counts the other callers.
func (c *ActionCallers) who(cl *ActionCaller) string {
	if n := len(c.Callers) - 1; n > 0 {
		return fmt.Sprintf("%s and %d other workflow(s)", cl.describe(), n)
	}
	return cl.describe()
}

func (cl *ActionCaller) describe() string {
	if len(cl.Via) == 0 {
		return cl.Workflow
	}
	return cl.Workflow + " (through " + strings.Join(cl.Via, " and ") + ")"
}

// triggerDanger ranks the events by how much an attacker controls of a run and by the privileges of the
// run. A higher number is more dangerous.
func triggerDanger(event string) int {
	switch event {
	case "pull_request_target":
		return 6
	case "workflow_run", "issue_comment":
		return 5
	case "issues", "pull_request_review_comment", "pull_request_review", "discussion", "discussion_comment":
		return 4
	case "pull_request":
		return 3
	case "push", "fork", "watch", "release", "create":
		return 2
	case "workflow_dispatch", "repository_dispatch", "schedule":
		return 1
	}
	return 0
}

// TriggerEvents returns the events which decide the context a workflow-level rule judges. They are the events of
// the workflow, or, for the metadata of an action, those of the workflows which call it (see
// ActionCallers).
func (w *Workflow) TriggerEvents() []Event {
	if w.Action != nil {
		return w.Action.Callers.Events()
	}
	return w.On
}

// graphNode identifies a workflow or an action in the call graph.
type graphNode struct {
	// kind is 'w' for a workflow file and 'a' for the directory of an action.
	kind byte
	path string
}

// callGraph is the call graph of the workflows and actions of one repository. It is built on first
// use and then read-only, except for the memoized callers.
type callGraph struct {
	root string

	// callees maps a node to the nodes it calls. An action which does not exist on disk has no entry.
	callees map[graphNode][]graphNode
	// workflowFiles are the files of the workflows by path relative to the root with "/". The parsed workflows are not
	// kept: they hold the text of every file of the repository, and only the triggers of the callers of an action are
	// read later (see workflow).
	workflowFiles map[string]string
	workflowOn    map[string][]Event
	// actions are the parsed actions by directory, nil for a directory which has none.
	actions map[string]*Workflow
	// actionFiles are the files the actions were read from, relative to the root with "/".
	actionFiles map[string]string
	// callers is the reverse of callees.
	callers map[graphNode][]graphNode
	// calls are the steps of a node that run the local action of another node.
	calls map[[2]graphNode][]*ExecAction
	// groups are the concurrency groups of each workflow by path, for the workflows that have a group which can be compared
	// (see groupsOfWorkflow).
	groups map[string]*workflowGroups
	// notInheriting holds the edges from a workflow to a reusable workflow that has a job calling it without
	// "secrets: inherit".
	notInheriting map[[2]graphNode]bool
	// jobCalls are the jobs of a workflow that call the local reusable workflow of another node, by the edge.
	jobCalls map[[2]graphNode][]*Job

	mu   sync.Mutex
	memo map[string]*ActionCallers
}

// localTarget turns the value of a `uses:` into the node it calls, if it is a local action or
// workflow of the repository.
func localTarget(value string) (graphNode, bool) {
	spec, ok := canonLocalUsesSpec(value)
	if !ok || strings.Contains(spec, "${{") {
		return graphNode{}, false
	}
	p := path.Clean(strings.TrimPrefix(spec, "./"))
	if p == ".." || strings.HasPrefix(p, "../") {
		return graphNode{}, false
	}
	if strings.HasSuffix(p, ".yml") || strings.HasSuffix(p, ".yaml") {
		return graphNode{'w', p}, true
	}
	return graphNode{'a', p}, true
}

func newCallGraph(root string) *callGraph {
	g := &callGraph{
		root:          root,
		callees:       map[graphNode][]graphNode{},
		workflowFiles: map[string]string{},
		workflowOn:    map[string][]Event{},
		actions:       map[string]*Workflow{},
		actionFiles:   map[string]string{},
		callers:       map[graphNode][]graphNode{},
		calls:         map[[2]graphNode][]*ExecAction{},

		groups:        map[string]*workflowGroups{},
		notInheriting: map[[2]graphNode]bool{},
		jobCalls:      map[[2]graphNode][]*Job{},
		memo:          map[string]*ActionCallers{},
	}

	wfDir := filepath.Join(root, ".github", "workflows")
	files, _ := projectWorkflowFiles(wfDir) // a missing directory has no workflows
	var queue []graphNode
	for _, f := range files {
		rel, err := filepath.Rel(root, f)
		if err != nil {
			continue
		}
		rel = filepath.ToSlash(rel)
		src, err := os.ReadFile(f)
		if err != nil {
			continue
		}
		w, _ := Parse(src)
		if w == nil {
			continue
		}
		g.workflowFiles[rel] = f
		n := graphNode{'w', rel}
		if gr := groupsOfWorkflow(w); gr != nil {
			g.groups[rel] = gr
		}
		for _, j := range w.Jobs {
			if j == nil {
				continue
			}
			if j.WorkflowCall != nil && j.WorkflowCall.Uses != nil {
				if t, ok := localTarget(j.WorkflowCall.Uses.Value); ok {
					g.addEdge(n, t, &queue)
					if t.kind == 'w' {
						g.jobCalls[[2]graphNode{n, t}] = append(g.jobCalls[[2]graphNode{n, t}], j)
					}
					if !j.WorkflowCall.InheritSecrets {
						g.notInheriting[[2]graphNode{n, t}] = true
					}
				}
			}
			g.addStepEdges(n, j.Steps, &queue)
		}
	}

	// Actions in the usual places have no caller necessarily, but they are nodes of the graph.
	for _, d := range standardActionDirs(root) {
		g.addNode(graphNode{'a', d}, &queue)
	}

	// Load the actions the workflows call, and the ones those call, until nothing is new. This also
	// terminates on a cycle because every directory is loaded once.
	for len(queue) > 0 {
		n := queue[0]
		queue = queue[1:]
		if n.kind == 'a' {
			g.loadAction(n, &queue)
		}
	}

	for from, tos := range g.callees {
		for _, to := range tos {
			g.callers[to] = append(g.callers[to], from)
		}
	}
	for _, froms := range g.callers {
		sort.Slice(froms, func(i, j int) bool { return froms[i].path < froms[j].path })
	}
	return g
}

func (g *callGraph) addNode(n graphNode, queue *[]graphNode) {
	if n.kind != 'a' {
		return
	}
	if _, ok := g.actions[n.path]; ok {
		return
	}
	g.actions[n.path] = nil // mark as seen
	*queue = append(*queue, n)
}

func (g *callGraph) addEdge(from, to graphNode, queue *[]graphNode) {
	if from == to || slices.Contains(g.callees[from], to) {
		return
	}
	g.callees[from] = append(g.callees[from], to)
	g.addNode(to, queue)
}

func (g *callGraph) addStepEdges(from graphNode, steps []*Step, queue *[]graphNode) {
	walkSteps(steps, func(s *Step) {
		a, ok := s.Exec.(*ExecAction)
		if !ok || a.Uses == nil {
			return
		}
		if t, ok := localTarget(a.Uses.Value); ok {
			g.addEdge(from, t, queue)
			g.calls[[2]graphNode{from, t}] = append(g.calls[[2]graphNode{from, t}], a)
		}
	})
}

// loadAction reads and parses the metadata of the action in the directory, if there is any.
func (g *callGraph) loadAction(n graphNode, queue *[]graphNode) {
	for _, name := range actionFileNames {
		rel := path.Join(n.path, name)
		if !IsActionPath(rel) {
			continue // a file directly in the workflows directory is a workflow, which is linted as one
		}
		src, err := os.ReadFile(filepath.Join(g.root, filepath.FromSlash(rel)))
		if err != nil {
			continue
		}
		// A file that does not parse is still linted, which reports why, and has no steps to follow
		g.actionFiles[n.path] = rel
		w, _ := ParseAction(src)
		if w == nil {
			return
		}
		g.actions[n.path] = w
		for _, j := range w.Jobs {
			g.addStepEdges(n, j.Steps, queue)
		}
		return
	}
}

// skippedActionSearchDirs are the directories which the search for actions does not enter: dependencies and
// test fixtures hold action.yml files which are not the actions of the repository.
var skippedActionSearchDirs = map[string]bool{
	".git": true, "node_modules": true, "vendor": true, "testdata": true, "fixtures": true, ".venv": true, "venv": true,
	"target": true, "dist": true,
}

// standardActionDirs lists the directories of the actions of the repository: the root, any directory
// under .github/actions and any other directory with an action.yml or action.yaml, such as the actions
// of a repository that keeps several of them in its subdirectories (`hassfest/action.yml`), also below
// ".github/workflows". Dependencies and test fixtures are skipped; an action in one of them is still
// linted when a `uses:` refers to it or its file is given.
//
// When the root is a git work tree, the files are the ones git lists, so an ignored tree (build output,
// a cache) and a repository cloned inside the root are not read at all. Otherwise the tree is walked, which
// does not enter a nested repository either.
func standardActionDirs(root string) []string {
	files, ok := gitActionFiles(root)
	if !ok {
		files = walkActionFiles(root)
	}
	var dirs []string
	for _, rel := range files {
		// An action.yml directly in .github/workflows is a workflow for GitHub, which IsActionPath knows
		if !IsActionPath(rel) || slices.ContainsFunc(strings.Split(path.Dir(rel), "/"), func(s string) bool { return skippedActionSearchDirs[s] }) {
			continue
		}
		if d := path.Dir(rel); !slices.Contains(dirs, d) {
			dirs = append(dirs, d)
		}
	}
	return dirs
}

// gitActionFiles returns the action.yml and action.yaml files which git lists in the work tree of root, relative
// to root with "/" in sorted order: the tracked ones which exist and the untracked ones which are not ignored. The
// untracked ones are left out when the repository says not to show them (status.showUntrackedFiles=no), as a
// repository of dotfiles in a home directory does, since git would otherwise read the whole home directory. It
// reports false when git cannot list the files.
func gitActionFiles(root string) ([]string, bool) {
	if _, err := os.Stat(filepath.Join(root, ".git")); err != nil {
		return nil, false
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	args := []string{"ls-files", "-z", "--cached"}
	if out, err := gitReadCommand(ctx, root, "config", "--get", "status.showUntrackedFiles").Output(); err != nil || strings.TrimSpace(string(out)) != "no" {
		args = append(args, "--others", "--exclude-standard")
	}
	args = append(args, "--", ":(glob)**/action.yml", ":(glob)**/action.yaml")
	out, err := gitReadCommand(ctx, root, args...).Output()
	if err != nil {
		return nil, false
	}
	var files []string
	for _, f := range strings.Split(string(out), "\x00") {
		if f == "" || slices.Contains(files, f) {
			continue // a file with a merge conflict is listed once for each stage
		}
		if s, err := os.Stat(filepath.Join(root, filepath.FromSlash(f))); err != nil || s.IsDir() {
			continue // a tracked file which was deleted
		}
		files = append(files, f)
	}
	sort.Strings(files)
	return files, true
}

// walkActionFiles walks the tree of root for action.yml and action.yaml files when git cannot list them, and
// returns them relative to root with "/". It does not enter the directories which are never searched for actions
// nor another repository below root (a directory with .git or .jj), whose actions are not the ones of this one.
func walkActionFiles(root string) []string {
	var files []string
	_ = filepath.WalkDir(root, func(p string, d os.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			if p == root {
				return nil
			}
			if skippedActionSearchDirs[d.Name()] {
				return filepath.SkipDir
			}
			for _, m := range repositoryMarkers {
				if _, err := os.Lstat(filepath.Join(p, m)); err == nil {
					return filepath.SkipDir
				}
			}
			return nil
		}
		if n := d.Name(); n == "action.yml" || n == "action.yaml" {
			if rel, err := filepath.Rel(root, p); err == nil {
				files = append(files, filepath.ToSlash(rel))
			}
		}
		return nil
	})
	return files
}

// actionPaths returns the metadata files of all actions of the repository: the ones in the usual places
// and the ones which a local `uses:` refers to. The paths are absolute and sorted.
func (g *callGraph) actionPaths() []string {
	var ret []string
	for _, rel := range g.actionFiles {
		ret = append(ret, filepath.Join(g.root, filepath.FromSlash(rel)))
	}
	sort.Strings(ret)
	return ret
}

// triggersOf returns the events of the workflow, which is read again when the first caller of an action asks for them.
// The caller holds g.mu.
func (g *callGraph) triggersOf(rel string) []Event {
	if on, ok := g.workflowOn[rel]; ok {
		return on
	}
	var on []Event
	if src, err := os.ReadFile(g.workflowFiles[rel]); err == nil {
		if w, _ := Parse(src); w != nil {
			on = w.On
		}
	}
	g.workflowOn[rel] = on
	return on
}

// calleeGroupsOf returns the concurrency groups of the local reusable workflows which the workflow at the path (relative to
// the root with "/") calls, by their paths.
func (g *callGraph) calleeGroupsOf(rel string) map[string]*workflowGroups {
	var ret map[string]*workflowGroups
	for _, to := range g.callees[graphNode{'w', rel}] {
		if to.kind != 'w' || g.groups[to.path] == nil {
			continue
		}
		if ret == nil {
			ret = map[string]*workflowGroups{}
		}
		ret[to.path] = g.groups[to.path]
	}
	return ret
}

// callersOf returns the workflows which run the action in the directory (relative to the root with "/").
func (g *callGraph) callersOf(dir string) *ActionCallers {
	dir = path.Clean(dir)
	g.mu.Lock()
	defer g.mu.Unlock()
	if c, ok := g.memo[dir]; ok {
		return c
	}

	// Breadth first search upwards. visited makes a cycle (an action which calls itself, directly or
	// not) harmless, and the first path found to a workflow is a shortest one.
	type item struct {
		node graphNode
		via  []string // nodes between the item and the action, outermost first
	}
	start := graphNode{'a', dir}
	visited := map[graphNode]bool{start: true}
	queue := []item{{start, nil}}
	found := map[string]*ActionCaller{}
	for len(queue) > 0 {
		it := queue[0]
		queue = queue[1:]
		via := it.via
		if it.node != start {
			via = append([]string{it.node.path}, it.via...)
		}
		for _, from := range g.callers[it.node] {
			if visited[from] {
				continue
			}
			visited[from] = true
			if from.kind != 'w' {
				queue = append(queue, item{from, via})
				continue
			}
			on := g.triggersOf(from.path)
			called := len(g.callers[from]) > 0
			var events []Event
			for _, e := range on {
				if _, ok := e.(*WorkflowCallEvent); !ok {
					events = append(events, e)
				}
			}
			if len(events) > 0 || !called {
				found[from.path] = &ActionCaller{Workflow: from.path, Via: via, Events: events}
				if it.node == start {
					found[from.path].calls = g.calls[[2]graphNode{from, start}]
				}
			}
			// A reusable workflow runs in the context of the workflow calling it.
			if called {
				queue = append(queue, item{from, via})
			}
		}
	}

	ret := &ActionCallers{Dir: dir}
	for _, c := range found {
		ret.Callers = append(ret.Callers, c)
	}
	sort.Slice(ret.Callers, func(i, j int) bool { return ret.Callers[i].Workflow < ret.Callers[j].Workflow })
	g.memo[dir] = ret
	return ret
}

// callerWarning tells that the metadata of an action is called from a workflow with a trigger that
// an outsider controls (see triggerDanger), for the findings that get worse because of it. It is ""
// for a workflow, and for an action which no local workflow calls or which only runs on the triggers
// of the repository's own people.
func (w *Workflow) callerWarning() string {
	if w == nil || w.Action == nil {
		return ""
	}
	cl, trigger := w.Action.Callers.Dangerous()
	if cl == nil || triggerDanger(trigger) < 4 {
		return ""
	}
	return fmt.Sprintf("this action is called from %s, which runs on %q", w.Action.Callers.who(cl), trigger)
}

// allCallersInheritSecrets reports whether the workflow at the path (relative to the root with "/") is called
// by at least one local workflow and every job that calls it passes "secrets: inherit".
func (g *callGraph) allCallersInheritSecrets(rel string) bool {
	to := graphNode{'w', rel}
	froms := g.callers[to]
	for _, from := range froms {
		if g.notInheriting[[2]graphNode{from, to}] {
			return false
		}
	}
	return len(froms) > 0
}

// callerJobsOf returns the jobs of the local workflows that call the reusable workflow at the path (relative to the
// root with "/") directly, sorted by the path of their workflow. It does not look at the workflows that call those.
func (g *callGraph) callerJobsOf(rel string) []*Job {
	to := graphNode{'w', rel}
	var ret []*Job
	for _, from := range g.callers[to] {
		if from.kind == 'w' {
			ret = append(ret, g.jobCalls[[2]graphNode{from, to}]...)
		}
	}
	return ret
}

// WorkflowCallers are the events of the local workflows which run a reusable workflow. Unlike the callers of an
// action they are not judged by the most dangerous one: a rule asks which events can reach the workflow.
type WorkflowCallers struct {
	// Events are the events of the workflows which call it, directly or through other reusable workflows, without
	// workflow_call.
	Events []Event
	// Known is true when every chain of calls ends in a local workflow with its own events. It is false when the
	// workflow has no local caller, or a caller which is itself only called (by workflows of other repositories,
	// which are not known).
	Known bool
}

// callerEventsOf returns the events of the workflows which call the reusable workflow at the path (relative to the
// root with "/").
func (g *callGraph) callerEventsOf(rel string) *WorkflowCallers {
	g.mu.Lock()
	defer g.mu.Unlock()
	ret := &WorkflowCallers{Known: true}
	start := graphNode{'w', rel}
	if len(g.callers[start]) == 0 {
		ret.Known = false
		return ret
	}
	visited := map[graphNode]bool{start: true}
	queue := []graphNode{start}
	for len(queue) > 0 {
		n := queue[0]
		queue = queue[1:]
		for _, from := range g.callers[n] {
			if visited[from] {
				continue
			}
			visited[from] = true
			if from.kind != 'w' {
				ret.Known = false
				continue
			}
			own := 0
			for _, e := range g.triggersOf(from.path) {
				if _, ok := e.(*WorkflowCallEvent); !ok {
					ret.Events = append(ret.Events, e)
					own++
				}
			}
			if len(g.callers[from]) > 0 {
				queue = append(queue, from)
			} else if own == 0 {
				// Only called, and nothing in the repository calls it
				ret.Known = false
			}
		}
	}
	return ret
}

// actorEvents returns the events which can start the run of the workflow and whether they are known. For the
// metadata of an action they are the events of the workflows which call it. For a reusable workflow they are its
// own events and those of its callers, and the callers must be known: a workflow that nothing in the repository
// calls may be called by another repository on any event.
func (w *Workflow) actorEvents() ([]Event, bool) {
	if w.Action != nil {
		ev := w.Action.Callers.Events()
		return ev, len(ev) > 0
	}
	var ret []Event
	called := false
	for _, e := range w.On {
		if _, ok := e.(*WorkflowCallEvent); ok {
			called = true
		} else {
			ret = append(ret, e)
		}
	}
	if called {
		if w.callerEvents == nil || !w.callerEvents.Known {
			return nil, false
		}
		ret = append(ret, w.callerEvents.Events...)
	}
	return ret, len(ret) > 0
}
