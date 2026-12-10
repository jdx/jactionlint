package jactionlint

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"

	"go.yaml.in/yaml/v4"
)

func expectedMapping(where string, n *yaml.Node) error {
	return fmt.Errorf(
		"yaml: %s must be mapping node but %s node was found at line %d, column %d",
		where,
		nodeKindName(n.Kind),
		n.Line,
		n.Column,
	)
}

// ReusableWorkflowMetadataInput is an input metadata for validating local reusable workflow file.
type ReusableWorkflowMetadataInput struct {
	// Name is a name of the input defined in the reusable workflow.
	Name string
	// Required is true when 'required' field of the input is set to true and no default value is set.
	Required bool
	// Type is a type of the input. When the input type is unknown, 'any' type is set.
	Type ExprType
}

// UnmarshalYAML implements yaml.Unmarshaler.
func (input *ReusableWorkflowMetadataInput) UnmarshalYAML(n *yaml.Node) error {
	type metadata struct {
		Required bool    `yaml:"required"`
		Default  *string `yaml:"default"`
		Type     string  `yaml:"type"`
	}

	var md metadata
	if err := n.Decode(&md); err != nil {
		return err
	}

	input.Required = md.Required && md.Default == nil
	switch md.Type {
	case "boolean":
		input.Type = BoolType{}
	case "number":
		input.Type = NumberType{}
	case "string":
		input.Type = StringType{}
	default:
		input.Type = AnyType{}
	}

	return nil
}

// ReusableWorkflowMetadataInputs is a map from input name to reusable wokflow input metadata. The
// keys are in lower case since input names of workflow calls are case insensitive.
type ReusableWorkflowMetadataInputs map[string]*ReusableWorkflowMetadataInput

// UnmarshalYAML implements yaml.Unmarshaler.
func (inputs *ReusableWorkflowMetadataInputs) UnmarshalYAML(n *yaml.Node) error {
	if n.Kind != yaml.MappingNode {
		return expectedMapping("on.workflow_call.inputs", n)
	}

	md := make(ReusableWorkflowMetadataInputs, len(n.Content)/2)
	for i := 0; i < len(n.Content); i += 2 {
		k, v := n.Content[i], n.Content[i+1]

		var m ReusableWorkflowMetadataInput
		if err := v.Decode(&m); err != nil {
			return err
		}
		m.Name = k.Value
		if m.Type == nil {
			m.Type = AnyType{} // Reach here when `v` is null node
		}

		md[strings.ToLower(k.Value)] = &m
	}

	*inputs = md
	return nil
}

// ReusableWorkflowMetadataSecret is a secret metadata for validating local reusable workflow file.
type ReusableWorkflowMetadataSecret struct {
	// Name is a name of the secret in the reusable workflow.
	Name string
	// Required indicates whether the secret is required by its reusable workflow. When this value
	// is true, workflow calls must set this secret unless secrets are not inherited.
	Required bool `yaml:"required"`
}

// ReusableWorkflowMetadataSecrets is a map from secret name to reusable wokflow secret metadata.
// The keys are in lower case since secret names of workflow calls are case insensitive.
type ReusableWorkflowMetadataSecrets map[string]*ReusableWorkflowMetadataSecret

// UnmarshalYAML implements yaml.Unmarshaler.
func (secrets *ReusableWorkflowMetadataSecrets) UnmarshalYAML(n *yaml.Node) error {
	if n.Kind != yaml.MappingNode {
		return expectedMapping("on.workflow_call.secrets", n)
	}

	md := make(ReusableWorkflowMetadataSecrets, len(n.Content)/2)
	for i := 0; i < len(n.Content); i += 2 {
		k, v := n.Content[i], n.Content[i+1]

		var s ReusableWorkflowMetadataSecret
		if err := v.Decode(&s); err != nil {
			return err
		}
		s.Name = k.Value

		md[strings.ToLower(k.Value)] = &s
	}

	*secrets = md
	return nil
}

// ReusableWorkflowMetadataOutput is an output metadata for validating local reusable workflow file.
type ReusableWorkflowMetadataOutput struct {
	// Name is a name of the output in the reusable workflow.
	Name string
}

// ReusableWorkflowMetadataOutputs is a map from output name to reusable wokflow output metadata.
// The keys are in lower case since output names of workflow calls are case insensitive.
type ReusableWorkflowMetadataOutputs map[string]*ReusableWorkflowMetadataOutput

// UnmarshalYAML implements yaml.Unmarshaler.
func (outputs *ReusableWorkflowMetadataOutputs) UnmarshalYAML(n *yaml.Node) error {
	if n.Kind != yaml.MappingNode {
		return expectedMapping("on.workflow_call.outputs", n)
	}

	md := make(ReusableWorkflowMetadataOutputs, len(n.Content)/2)
	for i := 0; i < len(n.Content); i += 2 {
		k := n.Content[i]
		md[strings.ToLower(k.Value)] = &ReusableWorkflowMetadataOutput{
			Name: k.Value,
		}
	}

	*outputs = md
	return nil
}

// ReusableWorkflowMetadata is metadata to validate local reusable workflows. This struct does not
// contain all metadata from YAML file. It only contains metadata which is necessary to validate
// reusable workflow files by jactionlint.
type ReusableWorkflowMetadata struct {
	Inputs  ReusableWorkflowMetadataInputs  `yaml:"inputs"`
	Outputs ReusableWorkflowMetadataOutputs `yaml:"outputs"`
	Secrets ReusableWorkflowMetadataSecrets `yaml:"secrets"`
	// JobPermissions is per-job effective permission requirements declared by the callee. Each value
	// is the job's own permissions, or the workflow-level permissions when the job omits them.
	// A value of nil means the callee did not declare any permissions for that job (it inherits
	// from the caller's grant, so nothing to compare).
	JobPermissions map[string]*ReusableWorkflowPermissions
}

// ReusableWorkflowPermissions represents the effective `permissions:` declared by a callee job.
// Either All is set (e.g. "read-all", "write-all") or Scopes carries per-scope permission levels.
// An empty value (All == "" and Scopes empty) is the explicit `permissions: {}` form, meaning all
// scopes are "none".
type ReusableWorkflowPermissions struct {
	// All is the special form: "read-all" or "write-all". Empty when Scopes is used or when the
	// permission was explicitly set to `{}`.
	All string
	// Scopes is the per-scope permission level mapping (scope name → "read"/"write"/"none").
	Scopes map[string]string
}

// LocalReusableWorkflowCache is a cache for local reusable workflow metadata files. It avoids find/read/parse
// local reusable workflow YAML files. This cache is dedicated for a single project (repository)
// indicated by 'proj' field. One LocalReusableWorkflowCache instance needs to be created per one
// project.
type LocalReusableWorkflowCache struct {
	mu    sync.RWMutex
	proj  *Project // maybe nil
	cache map[string]*ReusableWorkflowMetadata
	// failures are the causes why a workflow could not be loaded, by the key of the cache. Every search of
	// that workflow fails again, so every workflow that calls it reports it and the linter keeps the first
	// finding in the order of the files, instead of the one of whichever goroutine searched first.
	failures map[string]reusableFailure
	// secretUses summarizes secret reads by the key of the cache. A nil value means the callee is unknown.
	secretUses map[string]*calleeSecretUse
	cwd        string
	dbg        io.Writer
}

type calleeSecretUse struct {
	unknown    bool            // dynamic access, invalid expression, or secrets passed to a nested workflow via inherit
	inEnv      map[string]bool // names in lower case
	outsideEnv map[string]bool
}

func summarizeCalleeSecretUse(w *Workflow) *calleeSecretUse {
	u := &calleeSecretUse{inEnv: map[string]bool{}, outsideEnv: map[string]bool{}}
	for _, j := range w.Jobs {
		if j != nil && j.WorkflowCall != nil && j.WorkflowCall.InheritSecrets {
			u.unknown = true
			return u
		}
	}
	workflowExprSites(w, func(site exprSite) {
		if u.unknown {
			return
		}
		var roots []ExprNode
		if site.Cond && !site.Str.ContainsExpression() {
			root, err := site.Str.condExpr()
			if err != nil {
				u.unknown = true
				return
			}
			roots = []ExprNode{root}
		} else {
			var ok bool
			roots, ok = site.Str.templateExprs()
			if !ok {
				u.unknown = true
				return
			}
		}
		names := u.outsideEnv
		if site.Job != nil && site.Job.Environment != nil {
			names = u.inEnv
		}
		for _, root := range roots {
			VisitExprNode(root, func(node, parent ExprNode, entering bool) {
				if !entering {
					return
				}
				if name, ok := secretNameOf(node); ok {
					names[strings.ToLower(name)] = true
				}
				if isContextVariable(node, "secrets") {
					if _, ok := secretNameOf(parent); !ok {
						u.unknown = true
					}
				}
			})
		}
	})
	return u
}

// secretUse returns a summary of reads in a local reusable workflow. A nil result means the callee
// cannot be inspected. Calling this method is thread-safe.
func (c *LocalReusableWorkflowCache) secretUse(spec string) *calleeSecretUse {
	if c.proj == nil || ContainsExpression(spec) {
		return nil
	}
	ref := ParseUses(spec)
	if !ref.isLocalWorkflowCall() || selfRepositoryProblem(spec) != "" {
		return nil
	}
	key := ref.Path
	file := filepath.Join(c.proj.RootDir(), filepath.FromSlash(key))
	if !isPathInDir(c.proj.RootDir(), file) {
		return nil
	}
	c.mu.RLock()
	u, ok := c.secretUses[key]
	c.mu.RUnlock()
	if ok {
		return u
	}
	if src, err := os.ReadFile(file); err == nil {
		if w, errs := Parse(src); w != nil && len(errs) == 0 {
			if _, ok := w.FindWorkflowCallEvent(); ok {
				u = summarizeCalleeSecretUse(w) // A partial tree could miss a job which reads the secret
			}
		}
	}
	c.mu.Lock()
	if c.secretUses == nil {
		c.secretUses = map[string]*calleeSecretUse{}
	}
	c.secretUses[key] = u
	c.mu.Unlock()
	return u
}

func (c *LocalReusableWorkflowCache) debug(format string, args ...interface{}) {
	if c.dbg == nil {
		return
	}
	format = "[LocalReusableWorkflowCache] " + format + "\n"
	fmt.Fprintf(c.dbg, format, args...)
}

func (c *LocalReusableWorkflowCache) readCache(key string) (*ReusableWorkflowMetadata, bool) {
	c.mu.RLock()
	m, ok := c.cache[key]
	c.mu.RUnlock()
	return m, ok
}

// reusableFailure is why a reusable workflow could not be loaded. Exactly one field is set.
type reusableFailure struct {
	read  error  // the file could not be read
	parse string // the file is invalid
}

func (f reusableFailure) err(spec string) error {
	if f.read != nil {
		return fmt.Errorf("could not read reusable workflow file for %q: %w", spec, f.read)
	}
	return fmt.Errorf("error while parsing reusable workflow %q: %s", spec, f.parse)
}

func (c *LocalReusableWorkflowCache) failure(key string) (reusableFailure, bool) {
	c.mu.RLock()
	f, ok := c.failures[key]
	c.mu.RUnlock()
	return f, ok
}

func (c *LocalReusableWorkflowCache) writeFailure(key string, f reusableFailure) {
	c.mu.Lock()
	if c.failures == nil {
		c.failures = map[string]reusableFailure{}
	}
	c.failures[key] = f
	c.cache[key] = nil
	c.mu.Unlock()
}

func (c *LocalReusableWorkflowCache) writeCache(key string, val *ReusableWorkflowMetadata) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.cache == nil {
		return // The null cache of files outside a project remembers nothing
	}
	c.cache[key] = val
}

// FindMetadata finds/parses a reusable workflow metadata located by the 'spec' argument. When project
// is not set to 'proj' field or the spec is not a local reference, this method immediately returns with nil.
//
// An invalid workflow returns its error at every search. The linter keeps only the first of the findings
// which describe a workflow and not the call of it (see sharedFindings), so the finding is in the first
// file of the run which calls the workflow, whichever goroutine searched first.
//
// Calling this method is thread-safe.
func (c *LocalReusableWorkflowCache) FindMetadata(spec string) (*ReusableWorkflowMetadata, error) {
	if c.proj == nil || ContainsExpression(spec) {
		return nil, nil
	}
	// The cache is keyed by the canonical form so that both spellings share one entry, but errors
	// quote `spec` so they name the workflow the way the workflow author wrote it.
	key, ok := canonLocalUsesSpec(spec)
	if !ok {
		return nil, nil
	}

	if f, ok := c.failure(key); ok {
		return nil, f.err(spec)
	}
	if m, ok := c.readCache(key); ok {
		c.debug("Cache hit for %s: %v", spec, m)
		return m, nil
	}

	file := filepath.Join(c.proj.RootDir(), filepath.FromSlash(key))
	src, err := os.ReadFile(file)
	if err != nil {
		f := reusableFailure{read: err}
		c.writeFailure(key, f) // Remember the workflow file was not found
		return nil, f.err(spec)
	}

	m, err := parseReusableWorkflowMetadata(src)
	if err != nil {
		f := reusableFailure{parse: strings.ReplaceAll(err.Error(), "\n", " ")}
		c.writeFailure(key, f) // Remember the workflow file was invalid
		return nil, f.err(spec)
	}

	c.debug("New reusable workflow metadata at %s: %v", file, m)
	c.writeCache(key, m)
	return m, nil
}

func (c *LocalReusableWorkflowCache) convWorkflowPathToSpec(p string) (string, bool) {
	if c.proj == nil {
		return "", false
	}
	if !filepath.IsAbs(p) {
		p = filepath.Join(c.cwd, p)
	}
	r := c.proj.RootDir()
	if !isPathInDir(r, p) {
		return "", false
	}
	p, err := filepath.Rel(r, p)
	if err != nil {
		return "", false // Unreachable
	}
	p = filepath.ToSlash(p)
	if !strings.HasPrefix(p, "./") {
		p = "./" + p
	}
	return p, true
}

// WriteWorkflowCallEvent writes reusable workflow metadata by converting from WorkflowCallEvent AST
// node. The 'wpath' parameter is a path to the workflow file of the AST, which is a relative to the
// project root directory or an absolute path.
// This method does nothing when (1) no project is set, (2) it could not convert the workflow path
// to workflow call spec, (3) some cache for the workflow is already existing.
// This method is thread safe.
func (c *LocalReusableWorkflowCache) WriteWorkflowCallEvent(wpath string, event *WorkflowCallEvent) {
	c.WriteWorkflowCallEventFromWorkflow(wpath, event, nil)
}

// WriteWorkflowCallEventFromWorkflow is like WriteWorkflowCallEvent but additionally records each
// job's effective `permissions:` requirement from the full Workflow AST. Passing a non-nil 'w'
// enables caller/callee permission checks downstream. Same do-nothing conditions and thread-safety
// guarantees as WriteWorkflowCallEvent apply.
func (c *LocalReusableWorkflowCache) WriteWorkflowCallEventFromWorkflow(wpath string, event *WorkflowCallEvent, w *Workflow) {
	// Convert workflow path to workflow call spec
	spec, ok := c.convWorkflowPathToSpec(wpath)
	if !ok {
		return
	}
	c.debug("Workflow call spec from workflow path %s: %s", wpath, spec)

	c.mu.RLock()
	_, ok = c.cache[spec]
	c.mu.RUnlock()
	if ok {
		return
	}

	m := &ReusableWorkflowMetadata{
		Inputs:  ReusableWorkflowMetadataInputs{},
		Outputs: ReusableWorkflowMetadataOutputs{},
		Secrets: ReusableWorkflowMetadataSecrets{},
	}

	for _, i := range event.Inputs {
		var t ExprType = AnyType{}
		switch i.Type {
		case WorkflowCallEventInputTypeBoolean:
			t = BoolType{}
		case WorkflowCallEventInputTypeNumber:
			t = NumberType{}
		case WorkflowCallEventInputTypeString:
			t = StringType{}
		}
		m.Inputs[i.ID] = &ReusableWorkflowMetadataInput{
			Type:     t,
			Required: i.Required != nil && i.Required.Value && i.Default == nil,
			Name:     i.Name.Value,
		}
	}

	for n, o := range event.Outputs {
		m.Outputs[n] = &ReusableWorkflowMetadataOutput{
			Name: o.Name.Value,
		}
	}

	for n, s := range event.Secrets {
		r := s.Required != nil && s.Required.Value
		m.Secrets[n] = &ReusableWorkflowMetadataSecret{
			Required: r,
			Name:     s.Name.Value,
		}
	}

	if w != nil && len(w.Jobs) > 0 {
		wp := convertASTPermissions(w.Permissions)
		m.JobPermissions = map[string]*ReusableWorkflowPermissions{}
		for id, j := range w.Jobs {
			if j == nil {
				continue
			}
			// j.ID preserves the user's original casing; the map key is lowercased by the AST.
			// parseReusableWorkflowMetadata uses the raw YAML key for the same reason.
			name := id
			if j.ID != nil {
				name = j.ID.Value
			}
			if j.Permissions != nil {
				m.JobPermissions[name] = convertASTPermissions(j.Permissions)
			} else {
				m.JobPermissions[name] = wp
			}
		}
	}

	c.mu.Lock()
	c.cache[spec] = m
	c.mu.Unlock()

	c.debug("Workflow call metadata from workflow %s: %v", wpath, m)
}

func parseReusableWorkflowMetadata(src []byte) (*ReusableWorkflowMetadata, error) {
	type workflow struct {
		On          yaml.Node `yaml:"on"`
		Permissions yaml.Node `yaml:"permissions"`
		Jobs        yaml.Node `yaml:"jobs"`
	}

	var w workflow
	if err := yaml.Unmarshal(src, &w); err != nil {
		return nil, err // Unreachable
	}

	n := &w.On
	if n.Line == 0 && n.Column == 0 {
		return nil, fmt.Errorf("\"on:\" is not found")
	}

	var m *ReusableWorkflowMetadata

	switch n.Kind {
	case yaml.MappingNode:
		// on:
		//   workflow_call:
		for i := 0; i < len(n.Content); i += 2 {
			k := strings.ToLower(n.Content[i].Value)
			if k == "workflow_call" {
				var v ReusableWorkflowMetadata
				if err := n.Content[i+1].Decode(&v); err != nil {
					return nil, err
				}
				m = &v
				break
			}
		}
	case yaml.ScalarNode:
		// on: workflow_call
		if v := strings.ToLower(n.Value); v == "workflow_call" {
			m = &ReusableWorkflowMetadata{}
		}
	case yaml.SequenceNode:
		// on: [workflow_call]
		for _, c := range n.Content {
			e := strings.ToLower(c.Value)
			if e == "workflow_call" {
				m = &ReusableWorkflowMetadata{}
				break
			}
		}
	}

	if m == nil {
		return nil, fmt.Errorf("\"workflow_call\" event trigger is not found in \"on:\" at line %d, column %d", n.Line, n.Column)
	}

	// Decode top-level permissions (if any).
	wp, err := decodePermissionsNode(&w.Permissions)
	if err != nil {
		return nil, err
	}

	// Decode jobs.<id>.permissions for each job, and compute the effective per-job map.
	jobsNode := &w.Jobs
	if jobsNode.Kind == yaml.MappingNode && len(jobsNode.Content) > 0 {
		m.JobPermissions = map[string]*ReusableWorkflowPermissions{}
		for i := 0; i < len(jobsNode.Content); i += 2 {
			idNode := jobsNode.Content[i]
			jobNode := jobsNode.Content[i+1]
			if jobNode.Kind != yaml.MappingNode {
				continue
			}
			var jp *ReusableWorkflowPermissions
			seen := false
			for j := 0; j < len(jobNode.Content); j += 2 {
				if strings.ToLower(jobNode.Content[j].Value) == "permissions" {
					seen = true
					p, err := decodePermissionsNode(jobNode.Content[j+1])
					if err != nil {
						return nil, err
					}
					jp = p
					break
				}
			}
			if !seen {
				jp = wp
			}
			m.JobPermissions[idNode.Value] = jp
		}
	}

	return m, nil
}

// convertASTPermissions translates a parsed *Permissions AST node into a *ReusableWorkflowPermissions.
// Returns nil when p is nil (the workflow/job did not declare permissions).
func convertASTPermissions(p *Permissions) *ReusableWorkflowPermissions {
	if p == nil {
		return nil
	}
	if p.All != nil {
		return &ReusableWorkflowPermissions{All: strings.ToLower(p.All.Value)}
	}
	scopes := map[string]string{}
	for n, s := range p.Scopes {
		if s == nil || s.Value == nil {
			continue
		}
		scopes[strings.ToLower(n)] = strings.ToLower(s.Value.Value)
	}
	return &ReusableWorkflowPermissions{Scopes: scopes}
}

// decodePermissionsNode parses a `permissions:` yaml node into a *ReusableWorkflowPermissions.
// Returns nil when the node is absent or null (meaning "not declared").
func decodePermissionsNode(n *yaml.Node) (*ReusableWorkflowPermissions, error) {
	if n == nil || n.Kind == 0 {
		return nil, nil
	}
	for n.Kind == yaml.AliasNode && n.Alias != nil {
		n = n.Alias
	}
	switch n.Kind {
	case yaml.ScalarNode:
		v := strings.ToLower(n.Value)
		if v == "" || v == "null" || v == "~" {
			return nil, nil
		}
		// "read-all" / "write-all" form.
		return &ReusableWorkflowPermissions{All: v}, nil
	case yaml.MappingNode:
		p := &ReusableWorkflowPermissions{Scopes: map[string]string{}}
		for i := 0; i < len(n.Content); i += 2 {
			k := n.Content[i].Value
			vn := n.Content[i+1]
			for vn.Kind == yaml.AliasNode && vn.Alias != nil {
				vn = vn.Alias
			}
			v := vn.Value
			p.Scopes[strings.ToLower(k)] = strings.ToLower(v)
		}
		return p, nil
	}
	return nil, nil
}

// NewLocalReusableWorkflowCache creates a new LocalReusableWorkflowCache instance for the given
// project. 'cwd' is a current working directory as an absolute file path. The 'Local' means that
// the cache instance is project-local. It is not available across multiple projects.
func NewLocalReusableWorkflowCache(proj *Project, cwd string, dbg io.Writer) *LocalReusableWorkflowCache {
	return &LocalReusableWorkflowCache{
		proj:  proj,
		cache: map[string]*ReusableWorkflowMetadata{},
		cwd:   cwd,
		dbg:   dbg,
	}
}

func newNullLocalReusableWorkflowCache(dbg io.Writer) *LocalReusableWorkflowCache {
	// Null cache. Cache never hits. It is used when project is not found
	return &LocalReusableWorkflowCache{dbg: dbg}
}

// LocalReusableWorkflowCacheFactory is a factory object to create a LocalReusableWorkflowCache
// instance per project.
type LocalReusableWorkflowCacheFactory struct {
	caches map[string]*LocalReusableWorkflowCache
	cwd    string
	dbg    io.Writer
}

// NewLocalReusableWorkflowCacheFactory creates a new LocalReusableWorkflowCacheFactory instance.
func NewLocalReusableWorkflowCacheFactory(cwd string, dbg io.Writer) *LocalReusableWorkflowCacheFactory {
	return &LocalReusableWorkflowCacheFactory{map[string]*LocalReusableWorkflowCache{}, cwd, dbg}
}

// GetCache returns a new or existing LocalReusableWorkflowCache instance per project. When a instance
// was already created for the project, this method returns the existing instance. Otherwise it creates
// a new instance and returns it.
func (f *LocalReusableWorkflowCacheFactory) GetCache(p *Project) *LocalReusableWorkflowCache {
	if p == nil {
		return newNullLocalReusableWorkflowCache(f.dbg)
	}
	r := p.RootDir()
	if c, ok := f.caches[r]; ok {
		return c
	}
	c := NewLocalReusableWorkflowCache(p, f.cwd, f.dbg)
	f.caches[r] = c
	return c
}
