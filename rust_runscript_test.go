package jactionlint

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/jdx/jactionlint/v2/internal/runscript"
)

// The analysis of run: scripts in the Rust port (the runscript module of crates/jactionlint-shell, docs/rust-port.md)
// is a port of internal/runscript and must describe every script the same way. TestRustRunscript writes the scripts
// of the corpus of TestRustShellAST, each with a dump of everything runscript finds in it, into the fixtures of the
// crate when JACTIONLINT_UPDATE_RUST_SHELL=1, and checks the fixture otherwise. The Rust test
// tests/runscript_differential.rs analyzes the same scripts and compares its own dump.
//
// The committed fixture is a sample of the corpus. To compare every script, write the full corpus to a file and
// point the Rust test to it:
//
//	JACTIONLINT_RUST_RUNSCRIPT_FULL=/tmp/runscript-full.txt go test -run TestRustRunscript
//	JACTIONLINT_RUST_RUNSCRIPT_FULL=/tmp/runscript-full.txt cargo test -p jactionlint-shell --test runscript_differential
var rustRunscriptPath = filepath.Join("crates", "jactionlint-shell", "tests", "data", "runscript.txt")

// rustRunscriptSample is how many scripts of the corpus are committed, the first ones by the hash of their text.
const rustRunscriptSample = 300

func TestRustRunscript(t *testing.T) {
	corpus := rustShellCorpus(t)
	// The edge cases of the shell parser are scripts too, many of them odd
	for _, c := range rustShellEdgeCases() {
		corpus = append(corpus, rustShellCase{"edge:" + c.name, c.script})
	}
	sample := corpus
	if len(sample) > rustRunscriptSample {
		sample = sample[:rustRunscriptSample]
	}
	if full := os.Getenv("JACTIONLINT_RUST_RUNSCRIPT_FULL"); full != "" {
		if err := os.WriteFile(full, []byte(rustRunscriptFixture(corpus)), 0o644); err != nil {
			t.Fatal(err)
		}
		t.Logf("wrote %d scripts to %s", len(corpus), full)
	}
	want := rustRunscriptFixture(sample)
	if os.Getenv("JACTIONLINT_UPDATE_RUST_SHELL") == "1" {
		if err := os.WriteFile(rustRunscriptPath, []byte(want), 0o644); err != nil {
			t.Fatal(err)
		}
		return
	}
	have, err := os.ReadFile(rustRunscriptPath)
	if err != nil {
		t.Fatal(err)
	}
	if string(have) != want {
		t.Errorf("%s is not what internal/runscript makes of its scripts; run JACTIONLINT_UPDATE_RUST_SHELL=1 go test -run TestRustRunscript", rustRunscriptPath)
	}
}

// rustRunscriptFixture renders the cases: "=== <name> <length in bytes>", the script, "---" and the dump.
func rustRunscriptFixture(cases []rustShellCase) string {
	var b strings.Builder
	for _, c := range cases {
		fmt.Fprintf(&b, "=== %s %d\n%s\n---\n", c.name, len(c.script), c.script)
		b.WriteString(rustRunscriptDump(c.script))
	}
	return b.String()
}

// rustRunscriptDump analyzes the script as bash and writes every field of the result, the result of every method of
// the package on it, and SyntaxError of the script. tests/runscript_differential.rs writes the same.
func rustRunscriptDump(script string) string {
	var b strings.Builder
	pf := func(f string, a ...any) { fmt.Fprintf(&b, f+"\n", a...) }
	if p := runscript.SyntaxError(script); p != nil {
		pf("syntax-error %d %q", p.Offset, p.Text)
	}
	s, err := runscript.Analyze(script, "bash")
	if err != nil {
		var pe *runscript.ParseError
		if !errors.As(err, &pe) {
			pf("error %q", err.Error())
		} else {
			pf("parse-error %q", err.Error())
		}
		return b.String()
	}
	if err := runscript.CheckInvariants(s); err != nil {
		pf("invariants %q", err.Error())
	}
	cmds := map[*runscript.Command]int{}
	for i, c := range s.Commands {
		cmds[c] = i
	}
	cmdList := func(cs []*runscript.Command) string {
		out := make([]string, len(cs))
		for i, c := range cs {
			out[i] = fmt.Sprint(cmds[c])
		}
		return "[" + strings.Join(out, " ") + "]"
	}
	pipes := map[*runscript.Pipeline]int{}
	for i, p := range s.Pipelines {
		pipes[p] = i
	}
	redirects := map[*runscript.Redirect]int{}
	heredocs := map[*runscript.Heredoc]int{}
	for i, r := range s.Redirects {
		redirects[r] = i
		if r.Heredoc != nil {
			heredocs[r.Heredoc] = i
		}
	}
	assigns := map[*runscript.Assignment]int{}
	for i, a := range s.Assignments {
		assigns[a] = i
	}
	loc := func(l runscript.Loc) string { return fmt.Sprintf("%d-%d@%d:%d", l.Offset, l.End, l.Line, l.Col) }
	word := func(w *runscript.Word) string {
		if w == nil {
			return "nil"
		}
		var fl []string
		for _, f := range []struct {
			on   bool
			name string
		}{{w.Quoted, "quoted"}, {w.Glob, "glob"}, {w.Subst, "subst"}, {w.ProcSubst, "procsubst"}, {w.IsExpr(), "whole"}, {w.HasExpr(), "hasexpr"}, {w.Literal(), "literal"}, {w.Dynamic(), "dynamic"}} {
			if f.on {
				fl = append(fl, f.name)
			}
		}
		v, _ := w.Var()
		vn, ok := s.VarName(w)
		return fmt.Sprintf("{%s raw=%q value=%q exprs=%s vars=%s [%s] var=%q varname=%q,%v subs=%s}", loc(w.Loc), w.Raw, w.Value, rustQuotes(w.Exprs), rustQuotes(w.Vars), strings.Join(fl, " "), v, vn, ok, cmdList(w.Subs))
	}
	idx := func(i int, ok bool) string {
		if !ok {
			return "-"
		}
		return fmt.Sprint(i)
	}
	for _, e := range s.Exprs {
		pf("expr %s text=%q raw=%q", loc(e.Loc), e.Text, e.Raw)
	}
	for i, c := range s.Commands {
		pipe := "-"
		if c.Pipeline != nil {
			pipe = fmt.Sprintf("%d/%d", pipes[c.Pipeline], c.Stage)
		}
		pf("cmd %d %s name=%q tool=%q wrappers=%s decl=%v tested=%v andonly=%v loopcond=%v loopbody=%v infunc=%v cond=%v pipe=%s verb=%q sub1=%q",
			i, loc(c.Loc), c.Name, c.Tool, rustQuotes(c.Wrappers), c.Decl, c.Tested, c.AndOnly, c.LoopCond, c.LoopBody, c.InFunc, c.Cond, pipe, c.Verb(), c.Sub(1))
		name := "nil"
		for j, w := range c.Words {
			pf("  word %s", word(w))
			if w == c.NameWord {
				name = fmt.Sprint(j)
			}
		}
		if c.NameWord != nil && name == "nil" {
			name = "other " + word(c.NameWord)
		}
		pf("  nameword %s", name)
		for _, w := range c.Args {
			pf("  arg %s", word(w))
		}
		for _, f := range c.Flags {
			pf("  flag %q word=%s value=%s", f.Name, word(f.Word), word(f.Value))
		}
		for _, w := range c.Positional {
			pf("  pos %s", word(w))
		}
		var as, rs []string
		for _, a := range c.Assigns {
			as = append(as, fmt.Sprint(assigns[a]))
		}
		for _, r := range c.Redirects {
			rs = append(rs, fmt.Sprint(redirects[r]))
		}
		pf("  assigns=[%s] redirects=[%s]", strings.Join(as, " "), strings.Join(rs, " "))
		if in := c.Installs(); in != nil {
			pf("  install cmd=%d tool=%q eco=%q verb=%q run=%v global=%v locked=%v noscripts=%v manifest=%v", cmds[in.Cmd], in.Tool, in.Ecosystem, in.Verb, in.Run, in.Global, in.Locked, in.NoScripts, in.FromManifest)
			for _, p := range in.Packages {
				pf("    pkg spec=%q name=%q ver=%q kind=%s pinned=%v dyn=%v local=%v word=%s", p.Spec, p.Name, p.Version, p.Kind, p.Pinned, p.Dynamic, p.Local, word(p.Word))
			}
			for _, w := range in.Requirements {
				pf("    req %s", word(w))
			}
		}
		if p := c.Publishes(); p != nil {
			pf("  publish cmd=%d tool=%q verb=%q kind=%q dry=%v registry=%s", cmds[p.Cmd], p.Tool, p.Verb, p.Kind, p.DryRun, word(p.Registry))
		}
		if sh, str := c.ShellString(); str != nil || sh != "" {
			pf("  shellstring %q %s", sh, word(str))
		}
		if interp, code := c.InlineCode(); code != nil || interp != "" {
			pf("  inline %q %s", interp, word(code))
		}
		pf("  replace=%q stdin=%v shell=%v", c.ReplaceString(), c.ReadsStdin(), c.IsShell())
	}
	for i, p := range s.Pipelines {
		pf("pipeline %d %s negated=%v tested=%v", i, loc(p.Loc), p.Negated, p.Tested)
		for _, st := range p.Stages {
			pf("  stage %s cmds=%s", loc(st.Loc), cmdList(st.Commands))
		}
	}
	for i, r := range s.Redirects {
		cmd, ok := cmds[r.Cmd]
		pf("redirect %d %s op=%q fd=%q target=%s append=%v write=%v cmd=%s group=%v inner=%s tee=%v", i, loc(r.Loc), r.Op, r.Fd, word(r.Target), r.Append, r.Write, idx(cmd, ok), r.Group, cmdList(r.Inner), r.Tee)
		if h := r.Heredoc; h != nil {
			pf("  heredoc %s delim=%q quoted=%v tabs=%v body=%q exprs=%s", loc(h.Loc), h.Delim, h.Quoted, h.Tabs, h.Body, rustQuotes(h.Exprs))
		}
	}
	for i, a := range s.Assignments {
		cmd, ok := cmds[a.Cmd]
		pf("assignment %d %s name=%q value=%s append=%v array=%v cond=%v cmd=%s", i, loc(a.Loc), a.Name, word(a.Value), a.Append, a.Array, a.Cond, idx(cmd, ok))
	}
	for _, g := range s.Guards {
		pf("guard %s var=%q regex=%q literals=%s bare=%v scope=%d", loc(g.Loc), g.Var, g.Regex, rustQuotes(g.Literals), g.Bare, g.ScopeEnd)
	}
	for _, x := range s.Totals {
		pf("total %s name=%q", loc(x.Loc), x.Name)
	}
	for _, v := range s.ForVars {
		pf("forvar %s name=%q", loc(v.Loc), v.Name)
		for _, w := range v.Items {
			pf("  item %s", word(w))
		}
	}
	if len(s.Funcs) > 0 {
		pf("funcs %s", rustQuotes(s.Funcs))
	}
	for _, w := range s.WritesTo("GITHUB_ENV", "GITHUB_PATH", "GITHUB_OUTPUT", "GITHUB_STATE") {
		h, ok := heredocs[w.Heredoc]
		pf("write var=%q redirect=%d append=%v producers=%s heredoc=%s exprs=%s", w.Var, redirects[w.Redirect], w.Append, cmdList(w.Producers), idx(h, ok), rustQuotes(w.Exprs))
	}
	for _, p := range s.ShellPipes() {
		pipe, ok := pipes[p.Pipeline]
		pf("shellpipe form=%q downloader=%d shell=%d url=%s pipeline=%s", p.Form, cmds[p.Downloader], cmds[p.Shell], word(p.URL), idx(pipe, ok))
	}
	n := len(s.Source)
	ranges := func(in func(int) bool) string {
		var out []string
		start := -1
		for off := 0; off <= n+1; off++ {
			on := off <= n && in(off)
			switch {
			case on && start < 0:
				start = off
			case !on && start >= 0:
				out = append(out, fmt.Sprintf("%d-%d", start, off))
				start = -1
			}
		}
		return strings.Join(out, " ")
	}
	if r := ranges(s.InSplitList); r != "" {
		pf("split %s", r)
	}
	if r := ranges(s.InAssignValue); r != "" {
		pf("assign-value %s", r)
	}
	origins := []runscript.Origin{{Line: 3, Col: 7, Literal: true, Indent: 4}, {Line: 3, Col: 7, Literal: true}, {Line: 5, Col: 12}, {Line: 5, Col: 12, Quoted: true}}
	offsets := []int{0, n / 3, n / 2, n, n + 10}
	for _, c := range s.Commands {
		offsets = append(offsets, c.Offset, c.End)
	}
	var ps []string
	for _, off := range offsets {
		for _, o := range origins {
			p := s.Position(o, off)
			ps = append(ps, fmt.Sprintf("%d:%d:%v", p.Line, p.Col, p.Exact))
		}
	}
	pf("positions %s", strings.Join(ps, " "))
	return b.String()
}

// rustQuotes is %q of a slice of strings: ["a" "b"].
func rustQuotes(ss []string) string {
	out := make([]string, len(ss))
	for i, s := range ss {
		out[i] = fmt.Sprintf("%q", s)
	}
	return "[" + strings.Join(out, " ") + "]"
}
