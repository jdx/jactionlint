//! The builder of command.go: it converts the syntax tree into a [`Script`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::command::{Assignment, Command, resolve};
use super::install::install_of;
use super::{Loc, Script, Word, byte_slice};
use crate::syntax::{BinCmdOperator, BinaryCmd, CallExpr, DeclClause, File, Loop, Node, Pos, Stmt, walk};

/// Why the exit status of a statement is looked at (testedKind).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TestedKind {
    /// `if`, `elif`, `||`, `!`
    Other,
    /// the left operand of `&&`
    And,
    /// the condition of `while` or `until`
    Loop,
}

/// builder converts the syntax tree. The maps of v2 keyed by nodes are keyed by the addresses of the nodes, which
/// do not move while the tree is borrowed.
pub(super) struct Builder<'s, 'f> {
    pub(super) s: &'s mut Script,
    /// Offsets of the text the parser saw -> offsets of the script; None when they are the same.
    omap: Option<Vec<usize>>,
    pub(super) call_cmds: HashMap<*const CallExpr, usize>,
    decl_cmds: HashMap<*const DeclClause, usize>,
    /// Pipes whose chain is already collected by the outermost BinaryCmd.
    pub(super) seen_pipe: HashSet<*const BinaryCmd>,
    /// Negated pipelines.
    pub(super) negated: HashSet<*const BinaryCmd>,
    /// Pipelines whose status is tested, see Pipeline::tested.
    pub(super) tested: HashSet<*const BinaryCmd>,
    /// Commands whose status is tested, see Command::tested, and why (Command::and_only, Command::loop_cond).
    tested_calls: HashSet<*const CallExpr>,
    tested_and: HashSet<*const CallExpr>,
    tested_loop: HashSet<*const CallExpr>,
    tested_other: HashSet<*const CallExpr>,
    /// See Command::loop_body.
    loop_body: HashSet<*const CallExpr>,
    /// See Command::in_func.
    func_body: HashSet<*const CallExpr>,
    /// The pipelines (indexes of Script::pipelines) and the statements of their stages.
    pub(super) pending: Vec<(usize, Vec<&'f Stmt>)>,
    /// The redirects (indexes of Script::redirects) of compound commands and the span of the command.
    pub(super) groups: Vec<(usize, usize, usize)>,
    done_calls: HashSet<*const CallExpr>,
    done_decls: HashSet<*const DeclClause>,
    /// Commands by offset.
    pub(super) sorted: Vec<usize>,
}

impl<'s, 'f> Builder<'s, 'f> {
    pub(super) fn new(s: &'s mut Script, omap: Option<Vec<usize>>) -> Self {
        Builder {
            s,
            omap,
            call_cmds: HashMap::new(),
            decl_cmds: HashMap::new(),
            seen_pipe: HashSet::new(),
            negated: HashSet::new(),
            tested: HashSet::new(),
            tested_calls: HashSet::new(),
            tested_and: HashSet::new(),
            tested_loop: HashSet::new(),
            tested_other: HashSet::new(),
            loop_body: HashSet::new(),
            func_body: HashSet::new(),
            pending: Vec::new(),
            groups: Vec::new(),
            done_calls: HashSet::new(),
            done_decls: HashSet::new(),
            sorted: Vec::new(),
        }
    }

    pub(super) fn build(mut self, f: &'f File) {
        walk(Node::File(f), &mut |n| {
            match n {
                Some(Node::Stmt(st)) => {
                    if st.negated {
                        self.mark_tested_as(TestedKind::Other, &[st]);
                    }
                    self.stmt(st);
                }
                Some(Node::CallExpr(c)) => self.call(c),
                Some(Node::DeclClause(d)) => self.decl(d),
                Some(Node::IfClause(c)) => {
                    let cond: Vec<&Stmt> = c.cond.iter().collect();
                    self.mark_tested_as(TestedKind::Other, &cond);
                }
                Some(Node::WhileClause(c)) => {
                    let cond: Vec<&Stmt> = c.cond.iter().collect();
                    self.mark_tested_as(TestedKind::Loop, &cond);
                    self.mark_loop_body(&c.do_);
                }
                Some(Node::FuncDecl(fd)) => {
                    self.mark_func_body(&fd.body);
                    // A function of the bash variant always has its name: a declaration without one is an error
                    if let Some(name) = &fd.name {
                        self.s.funcs.push(name.value.clone());
                    }
                }
                Some(Node::ForClause(fc)) => {
                    self.mark_loop_body(&fc.do_);
                    if let Loop::WordIter(it) = &fc.loop_ {
                        for w in &it.items {
                            self.split_word(w);
                        }
                    }
                }
                Some(Node::Assign(a)) => {
                    if let Some(arr) = &a.array {
                        for el in &arr.elems {
                            if let Some(v) = &el.value {
                                self.split_word(v);
                            }
                        }
                    }
                }
                Some(Node::BinaryCmd(bc)) => {
                    if bc.op == BinCmdOperator::AndStmt {
                        self.mark_tested_as(TestedKind::And, &[&bc.x]);
                    } else if bc.op == BinCmdOperator::OrStmt {
                        self.mark_tested_as(TestedKind::Other, &[&bc.x]);
                    }
                    if is_pipe(bc.op) && !self.seen_pipe.contains(&(bc as *const BinaryCmd)) {
                        self.pipeline(bc);
                    }
                }
                _ => {}
            }
            true
        });
        for (&call, &ci) in &self.call_cmds {
            let c = &mut self.s.commands[ci];
            if self.loop_body.contains(&call) {
                c.loop_body = true;
            }
            if self.func_body.contains(&call) {
                c.in_func = true;
            }
            if self.tested_calls.contains(&call) {
                c.tested = true;
                c.and_only = self.tested_and.contains(&call)
                    && !self.tested_other.contains(&call)
                    && !self.tested_loop.contains(&call);
                c.loop_cond = self.tested_loop.contains(&call);
            }
        }
        self.sorted = (0..self.s.commands.len()).collect();
        let commands = &self.s.commands;
        self.sorted.sort_by_key(|&i| commands[i].loc.offset);
        self.link_subs();
        // v2 resolves the name, the tool and the arguments of a command when it makes the command. They are
        // resolved here, once every word knows the commands of its substitutions, so that the arguments share the
        // words of the command, subs included; nothing before reads them.
        for c in &mut self.s.commands {
            if !c.decl {
                resolve(c);
            }
        }
        self.flow(f);
        self.finish_pipelines();
        self.finish_groups();
        self.aliases();
        for c in &mut self.s.commands {
            c.install = install_of(c).map(Box::new);
        }
        self.sort_redirects();
    }

    /// Links the commands of substitutions to the words they are in.
    fn link_subs(&mut self) {
        enum Target {
            Word(usize, usize),
            Assign(usize),
            Redirect(usize),
        }
        let mut links = Vec::new();
        for (ci, c) in self.s.commands.iter().enumerate() {
            for (k, w) in c.words.iter().enumerate() {
                if w.subst {
                    links.push((Target::Word(ci, k), self.commands_within(&w.loc, Some(ci))));
                }
            }
            for &ai in &c.assigns {
                if let Some(v) = &self.s.assignments[ai].value
                    && v.subst
                {
                    links.push((Target::Assign(ai), self.commands_within(&v.loc, Some(ci))));
                }
            }
        }
        // the value of a plain assignment (`A=$(cmd)`) is not a word of a command
        for (ai, a) in self.s.assignments.iter().enumerate() {
            if a.cmd.is_none()
                && let Some(v) = &a.value
                && v.subst
            {
                links.push((Target::Assign(ai), self.commands_within(&v.loc, None)));
            }
        }
        for (ri, r) in self.s.redirects.iter().enumerate() {
            if let Some(t) = &r.target
                && t.subst
            {
                links.push((Target::Redirect(ri), self.commands_within(&t.loc, None)));
            }
        }
        for (target, subs) in links {
            match target {
                Target::Word(ci, k) => Arc::make_mut(&mut self.s.commands[ci].words[k]).subs = subs,
                Target::Assign(ai) => {
                    if let Some(v) = &mut self.s.assignments[ai].value {
                        v.subs = subs;
                    }
                }
                Target::Redirect(ri) => {
                    if let Some(t) = &mut self.s.redirects[ri].target {
                        Arc::make_mut(t).subs = subs;
                    }
                }
            }
        }
    }

    /// commandsWithin: the commands inside the span of a word, other than `own`.
    fn commands_within(&self, w: &Loc, own: Option<usize>) -> Vec<usize> {
        let cmds = &self.s.commands;
        let mut i = self.sorted.partition_point(|&c| cmds[c].loc.offset < w.offset);
        let mut out = Vec::new();
        while i < self.sorted.len() && cmds[self.sorted[i]].loc.offset < w.end {
            let c = self.sorted[i];
            if Some(c) != own && cmds[c].loc.end <= w.end {
                out.push(c);
            }
            i += 1;
        }
        out
    }

    /// Sorts the redirects by offset (sortRedirects) and renumbers the references to them.
    fn sort_redirects(&mut self) {
        let redirects = std::mem::take(&mut self.s.redirects);
        let mut order: Vec<usize> = (0..redirects.len()).collect();
        order.sort_by_key(|&i| redirects[i].loc.offset);
        let mut new_index = vec![0; redirects.len()];
        for (new, &old) in order.iter().enumerate() {
            new_index[old] = new;
        }
        let mut slots: Vec<Option<_>> = redirects.into_iter().map(Some).collect();
        self.s.redirects = order.iter().filter_map(|&i| slots[i].take()).collect();
        for c in &mut self.s.commands {
            for r in &mut c.redirects {
                *r = new_index[*r];
            }
        }
    }

    pub(super) fn decl(&mut self, n: &DeclClause) {
        if !self.done_decls.insert(n) {
            return;
        }
        // v2 skips a clause with no argument and no variant, which the parser never makes: the variant is always set
        let ci = self.s.commands.len();
        let (start, end) = (self.off(n.pos()), self.off_end(n.end()));
        let mut c = Command { index: ci, loc: self.s.loc(start, end), decl: true, ..Default::default() };
        c.name = n.variant.value.clone();
        let name_word = Arc::new(Word {
            loc: self.s.loc(self.off(n.variant.pos()), self.off_end(n.variant.end())),
            raw: n.variant.value.clone(),
            value: n.variant.value.clone(),
            ..Default::default()
        });
        c.name_word = Some(name_word.clone());
        c.words = vec![name_word];
        for a in &n.args {
            if let Some(ai) = self.assign(a, Some(ci)) {
                c.assigns.push(ai);
            }
        }
        self.s.commands.push(c);
        self.decl_cmds.insert(n, ci);
    }

    fn assign(&mut self, a: &crate::syntax::Assign, owner: Option<usize>) -> Option<usize> {
        let name = a.name.as_ref()?;
        let assignment = Assignment {
            loc: self.s.loc(self.off(a.pos()), self.off_end(a.end())),
            name: name.value.clone(),
            value: a.value.as_ref().map(|v| self.word(v)),
            append: a.append,
            array: a.array.is_some(),
            cond: false,
            cmd: owner,
        };
        self.s.assignments.push(assignment);
        Some(self.s.assignments.len() - 1)
    }

    pub(super) fn call(&mut self, n: &CallExpr) {
        if !self.done_calls.insert(n) {
            return;
        }
        if n.args.is_empty() {
            // `A=1` statement
            for a in &n.assigns {
                self.assign(a, None);
            }
            return;
        }
        let ci = self.s.commands.len();
        let (start, end) = (self.off(n.pos()), self.off_end(n.end()));
        let mut c = Command { index: ci, loc: self.s.loc(start, end), ..Default::default() };
        for a in &n.assigns {
            if let Some(ai) = self.assign(a, Some(ci)) {
                c.assigns.push(ai);
            }
        }
        for w in &n.args {
            c.words.push(Arc::new(self.word(w)));
        }
        self.call_cmds.insert(n, ci);
        self.s.commands.push(c);
    }

    /// The command made of a call or declaration statement, if any.
    pub(super) fn command_of_call(&self, n: &CallExpr) -> Option<usize> {
        self.call_cmds.get(&(n as *const CallExpr)).copied()
    }

    pub(super) fn command_of_decl(&self, n: &DeclClause) -> Option<usize> {
        self.decl_cmds.get(&(n as *const DeclClause)).copied()
    }

    /// markLoopBody records the commands of the body of a loop, see Command::loop_body.
    fn mark_loop_body(&mut self, body: &[Stmt]) {
        for st in body {
            walk(Node::Stmt(st), &mut |n| {
                if let Some(Node::CallExpr(call)) = n {
                    self.loop_body.insert(call);
                }
                true
            });
        }
    }

    /// markFuncBody records the commands of the body of a function, see Command::in_func.
    fn mark_func_body(&mut self, body: &Stmt) {
        walk(Node::Stmt(body), &mut |n| {
            if let Some(Node::CallExpr(call)) = n {
                self.func_body.insert(call);
            }
            true
        });
    }

    /// splitWord records a word whose unquoted expansions the shell splits into several items on purpose.
    fn split_word(&mut self, w: &crate::syntax::Word) {
        let span = (self.off(w.pos()), self.off_end(w.end()));
        self.s.split_words.push(span);
    }

    /// off is the offset of a position of the parser in the original script.
    pub(super) fn off(&self, p: Pos) -> usize {
        let o = p.offset();
        match &self.omap {
            None => o,
            Some(omap) if o >= omap.len() => self.s.source.len(),
            Some(omap) => omap[o],
        }
    }

    /// offEnd is like off for the end of a node, which is the offset after its last byte: a "\r" removed after the
    /// node does not belong to it.
    pub(super) fn off_end(&self, p: Pos) -> usize {
        let o = p.offset();
        match &self.omap {
            Some(omap) if o > 0 => {
                if o > omap.len() {
                    self.s.source.len()
                } else {
                    omap[o - 1] + 1
                }
            }
            _ => self.off(p),
        }
    }

    pub(super) fn src(&self, start: usize, end: usize) -> String {
        if start > end || end > self.s.source.len() {
            return String::new();
        }
        byte_slice(&self.s.source, start, end)
    }

    /// markTested records that the script handles the exit status of the statements: the pipelines and commands in
    /// them are tested. It follows the places where the shell ignores `set -e`: the operands of `&&` and `||` (all
    /// but the last one of the list, which the caller selects), and the commands of groups and subshells there.
    pub(super) fn mark_tested_as(&mut self, kind: TestedKind, stmts: &[&Stmt]) {
        for st in stmts {
            match &st.cmd {
                Some(crate::syntax::Command::BinaryCmd(c)) => {
                    if is_pipe(c.op) {
                        self.tested.insert(&**c);
                    } else {
                        self.mark_tested_as(kind, &[&c.x, &c.y]);
                    }
                }
                Some(crate::syntax::Command::CallExpr(c)) => {
                    self.tested_calls.insert(c);
                    match kind {
                        TestedKind::And => self.tested_and.insert(c),
                        TestedKind::Loop => self.tested_loop.insert(c),
                        TestedKind::Other => self.tested_other.insert(c),
                    };
                }
                Some(crate::syntax::Command::Block(c)) => {
                    let list: Vec<&Stmt> = c.stmts.iter().collect();
                    self.mark_tested_as(kind, &list);
                }
                Some(crate::syntax::Command::Subshell(c)) => {
                    let list: Vec<&Stmt> = c.stmts.iter().collect();
                    self.mark_tested_as(kind, &list);
                }
                _ => {}
            }
        }
    }
}

pub(super) fn is_pipe(op: BinCmdOperator) -> bool {
    op == BinCmdOperator::Pipe || op == BinCmdOperator::PipeAll
}
