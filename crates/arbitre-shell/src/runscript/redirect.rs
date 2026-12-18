//! redirect.go: redirections, here documents, pipelines and the writes to the files of the runner.

use std::sync::Arc;

use super::builder::{Builder, is_pipe};
use super::{Loc, Script, Word};
use crate::syntax::{self, BinaryCmd, Node, RedirOperator, Stmt, walk};

/// A redirection (`>> file`, `2>&1`, `<<EOF`) or, with `tee` set, a file `tee` writes to.
#[derive(Clone, Debug, Default)]
pub struct Redirect {
    pub loc: Loc,
    /// The operator as written: > >> >| &> &>> < <> <& >& << <<- <<<. It is "tee" for tee redirects.
    pub op: String,
    /// The file descriptor in front of the operator (`2` of `2>`), "" if there is none.
    pub fd: String,
    /// The file, descriptor, here-string or the heredoc delimiter. It is None for nothing.
    pub target: Option<Arc<Word>>,
    /// Whether the redirect appends (`>>`, `&>>`, `tee -a`).
    pub append: bool,
    /// Whether the redirect writes to a file named by `target` (not to a descriptor like `>&2`).
    pub write: bool,
    /// The here document of `<<` and `<<-`.
    pub heredoc: Option<Heredoc>,
    /// The simple command the redirect is attached to (an index of [`Script::commands`]), None if it is attached to
    /// a group or to nothing.
    pub cmd: Option<usize>,
    /// Whether the redirect is attached to a compound command (`{ ...; } >> f`, `( ... ) > f`, `if ...; fi > f`,
    /// `while ...; done > f`). `inner` are the simple commands inside it.
    pub group: bool,
    pub inner: Vec<usize>,
    /// Whether this is not a real redirect but a file argument of the tee command (`cmd`). The data comes from the
    /// previous stages of the pipeline of `cmd`.
    pub tee: bool,
}

/// A here document.
#[derive(Clone, Debug, Default)]
pub struct Heredoc {
    pub loc: Loc,
    /// The delimiter without quotes.
    pub delim: String,
    /// Whether the delimiter is quoted (`<<'EOF'`), which means the body is not expanded.
    pub quoted: bool,
    /// Whether leading tabs are stripped (`<<-`).
    pub tabs: bool,
    /// The body as written, without the delimiter line.
    pub body: String,
    /// The inner texts of the `${{ }}` expressions in the body.
    pub exprs: Vec<String>,
}

/// A sequence of two or more commands connected with `|` or `|&`.
#[derive(Clone, Debug, Default)]
pub struct Pipeline {
    pub loc: Loc,
    pub stages: Vec<Stage>,
    pub negated: bool,
    /// Whether the script looks at the exit status of the pipeline: it is the condition of `if`, `elif`, `while` or
    /// `until`, or an operand of `&&` or `||` which is not the last of the list. A failure is then not hidden but
    /// handled.
    pub tested: bool,
}

/// One element of a pipeline. It is a single command or a compound command, so it can contain several simple
/// commands.
#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub loc: Loc,
    /// The simple commands of the stage, without the ones in command substitutions: indexes of
    /// [`Script::commands`].
    pub commands: Vec<usize>,
}

/// A place where data is written to a file named by a shell variable, found by [`Script::writes_to`].
#[derive(Clone, Debug)]
pub struct Write<'a> {
    /// The name of the variable, as asked for (not an alias).
    pub var: String,
    /// The redirect or tee argument which writes the file.
    pub redirect: &'a Redirect,
    /// Whether the file is appended to.
    pub append: bool,
    /// The simple commands whose output goes into the file: the command itself or the commands of the group, and the
    /// earlier stages of its pipeline. Indexes of [`Script::commands`].
    pub producers: Vec<usize>,
    /// A here document which feeds the command, None if there is none.
    pub heredoc: Option<&'a Heredoc>,
    /// The inner texts of all `${{ }}` expressions in the producers' words and the heredoc.
    pub exprs: Vec<String>,
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

impl<'f> Builder<'_, 'f> {
    /// stmt attaches the redirections of a statement to the command or group they belong to.
    pub(super) fn stmt(&mut self, st: &'f Stmt) {
        let mut owner = None;
        let mut group = false;
        match &st.cmd {
            Some(syntax::Command::CallExpr(c)) => {
                self.call(c);
                owner = self.command_of_call(c);
            }
            Some(syntax::Command::DeclClause(c)) => {
                self.decl(c);
                owner = self.command_of_decl(c);
            }
            Some(syntax::Command::BinaryCmd(c)) => {
                if st.negated && is_pipe(c.op) {
                    self.negated.insert(&**c);
                }
                group = true;
            }
            None => {}
            Some(_) => group = true,
        }
        for r in &st.redirs {
            let ri = self.redirect(r, owner);
            if group
                && owner.is_none()
                && let Some(cmd) = &st.cmd
            {
                self.s.redirects[ri].group = true;
                self.groups.push((ri, self.off(cmd.pos()), self.off_end(cmd.end())));
            }
        }
    }

    fn redirect(&mut self, r: &syntax::Redirect, owner: Option<usize>) -> usize {
        let mut red = Redirect {
            loc: self.s.loc(self.off(r.pos()), self.off_end(r.end())),
            op: r.op.as_str().to_string(),
            target: Some(Arc::new(self.word(&r.word))),
            cmd: owner,
            ..Default::default()
        };
        if let Some(n) = &r.n {
            red.fd = n.value.clone();
        }
        match r.op {
            RedirOperator::AppOut | RedirOperator::AppAll => {
                red.append = true;
                red.write = true;
            }
            RedirOperator::RdrOut | RedirOperator::RdrClob | RedirOperator::RdrAll | RedirOperator::RdrInOut => {
                red.write = true;
            }
            RedirOperator::DplOut => {
                // `>&2` and `>&-` duplicate descriptors, `>&file` writes stdout and stderr to the file
                if let Some(t) = &red.target
                    && t.value != "-"
                    && !is_digits(&t.value)
                {
                    red.write = true;
                }
            }
            RedirOperator::Hdoc | RedirOperator::DashHdoc => {
                let mut h = Heredoc { loc: red.loc, tabs: r.op == RedirOperator::DashHdoc, ..Default::default() };
                if let Some(t) = &red.target {
                    h.delim = t.value.clone();
                    h.quoted = t.quoted;
                }
                if let Some(hdoc) = &r.hdoc {
                    let (start, end) = (self.off(hdoc.pos()), self.off_end(hdoc.end()));
                    h.body = self.src(start, end);
                    if let Some(i) = h.body.rfind('\n')
                        && h.body[i + 1..].trim_start_matches(['\t', ' ']) == h.delim
                    {
                        // the line with the closing delimiter belongs to the here document in the tree
                        h.body.truncate(i + 1);
                    }
                    h.exprs = self.exprs_in(start, end);
                    h.loc = self.s.loc(start, end);
                }
                red.heredoc = Some(h);
            }
            _ => {}
        }
        let ri = self.s.redirects.len();
        if let Some(c) = owner {
            self.s.commands[c].redirects.push(ri);
        }
        self.s.redirects.push(red);
        ri
    }

    /// exprsIn returns the inner texts of the expressions between the offsets.
    pub(super) fn exprs_in(&self, start: usize, end: usize) -> Vec<String> {
        self.s.exprs.iter().filter(|e| e.loc.offset >= start && e.loc.end <= end).map(|e| e.text.clone()).collect()
    }

    /// directCommands returns the commands in [start, end) which are not inside a word (a command substitution) of
    /// another command. `sorted` must be set.
    fn direct_commands(&self, start: usize, end: usize) -> Vec<usize> {
        let cmds = &self.s.commands;
        let mut i = self.sorted.partition_point(|&c| cmds[c].loc.offset < start);
        let mut inside = Vec::new();
        while i < self.sorted.len() && cmds[self.sorted[i]].loc.offset < end {
            if cmds[self.sorted[i]].loc.end <= end {
                inside.push(self.sorted[i]);
            }
            i += 1;
        }
        // union of the substitution words, as sorted disjoint intervals
        let mut iv = Vec::new();
        for &c in &inside {
            for w in &cmds[c].words {
                if w.subst {
                    iv.push((w.loc.offset, w.loc.end));
                }
            }
            for &a in &cmds[c].assigns {
                if let Some(v) = &self.s.assignments[a].value
                    && v.subst
                {
                    iv.push((v.loc.offset, v.loc.end));
                }
            }
        }
        if iv.is_empty() {
            return inside;
        }
        iv.sort_by_key(|x| x.0);
        let mut merged: Vec<(usize, usize)> = vec![iv[0]];
        for &x in &iv[1..] {
            let last = merged.last_mut().unwrap();
            if x.0 <= last.1 {
                last.1 = last.1.max(x.1);
            } else {
                merged.push(x);
            }
        }
        inside
            .into_iter()
            .filter(|&c| {
                let (off, end) = (cmds[c].loc.offset, cmds[c].loc.end);
                let j = merged.partition_point(|m| m.1 <= off);
                !(j < merged.len() && merged[j].0 <= off && end <= merged[j].1)
            })
            .collect()
    }

    pub(super) fn finish_groups(&mut self) {
        for k in 0..self.groups.len() {
            let (ri, start, end) = self.groups[k];
            self.s.redirects[ri].inner = self.direct_commands(start, end);
        }
        // tee writes to its file arguments
        for ci in 0..self.s.commands.len() {
            let c = &self.s.commands[ci];
            if c.tool != "tee" {
                continue;
            }
            let append = c.has_flag(&["-a", "--append"]);
            let tees: Vec<Redirect> = c
                .positional
                .iter()
                .map(|w| Redirect {
                    loc: w.loc,
                    op: "tee".to_string(),
                    target: Some(w.clone()),
                    append,
                    write: true,
                    cmd: Some(ci),
                    tee: true,
                    ..Default::default()
                })
                .collect();
            self.s.redirects.extend(tees);
        }
    }

    pub(super) fn pipeline(&mut self, n: &'f BinaryCmd) {
        let mut stmts = Vec::new();
        self.flatten(n, &mut stmts);
        let p = Pipeline {
            loc: self.s.loc(self.off(n.pos()), self.off_end(n.end())),
            negated: self.negated.contains(&(n as *const BinaryCmd)),
            tested: self.tested.contains(&(n as *const BinaryCmd)),
            stages: Vec::new(),
        };
        self.s.pipelines.push(p);
        self.pending.push((self.s.pipelines.len() - 1, stmts));
    }

    fn flatten(&mut self, bc: &'f BinaryCmd, stmts: &mut Vec<&'f Stmt>) {
        self.seen_pipe.insert(bc);
        match &bc.x.cmd {
            Some(syntax::Command::BinaryCmd(l)) if is_pipe(l.op) && bc.x.redirs.is_empty() && !bc.x.negated => {
                self.flatten(l, stmts)
            }
            _ => stmts.push(&bc.x),
        }
        stmts.push(&bc.y);
    }

    pub(super) fn finish_pipelines(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        for (p, stages) in &pending {
            for st in stages {
                let (start, end) = (self.off(st.pos()), self.off_end(st.end()));
                let (mut cs, mut ce) = (start, end);
                if let Some(cmd) = &st.cmd {
                    // a here document makes the statement extend over its body
                    (cs, ce) = (self.off(cmd.pos()), self.off_end(cmd.end()));
                }
                let stage = Stage { loc: self.s.loc(start, end), commands: self.direct_commands(cs, ce) };
                self.clear_overwritten_and_only(st);
                let idx = self.s.pipelines[*p].stages.len();
                for &c in &stage.commands {
                    self.s.commands[c].pipeline = Some(*p);
                    self.s.commands[c].stage = idx;
                }
                self.s.pipelines[*p].stages.push(stage);
            }
        }
    }

    /// clearOverwrittenAndOnly clears and_only for the commands of the stage which are in a `{ }` group or `( )`
    /// subshell of the stage, in a statement which is not the last one of the group. The status of the group is the
    /// status of its last statement, so a later statement overwrites the failure of the `&&` list. Pipelines and
    /// substitutions inside the stage are not entered: their commands are judged for the stage of their own pipeline,
    /// and a group around them says nothing about how that pipeline hides a failure.
    fn clear_overwritten_and_only(&mut self, stage: &Stmt) {
        let mut clear = Vec::new();
        for n in own_nodes(Node::Stmt(stage)) {
            let stmts = match n {
                Node::Block(g) => &g.stmts,
                Node::Subshell(g) => &g.stmts,
                _ => continue,
            };
            for st in stmts.iter().take(stmts.len().saturating_sub(1)) {
                for m in own_nodes(Node::Stmt(st)) {
                    if let Node::CallExpr(call) = m
                        && let Some(c) = self.command_of_call(call)
                    {
                        clear.push(c);
                    }
                }
            }
        }
        for c in clear {
            self.s.commands[c].and_only = false;
        }
    }

    /// aliases records `NAME=$VAR` assignments so that `>> $NAME` can be resolved to VAR.
    pub(super) fn aliases(&mut self) {
        let mut aliases = std::collections::HashMap::new();
        for a in &self.s.assignments {
            if a.append || a.array {
                continue;
            }
            if let Some(v) = a.value.as_ref().and_then(|v| v.var()) {
                aliases.insert(a.name.clone(), v.to_string());
            }
        }
        self.s.aliases = aliases;
    }
}

/// The nodes under root in the order of walk, without the pipelines and substitutions and what is in them (the
/// ownCommands of clearOverwrittenAndOnly).
fn own_nodes(root: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    walk(root, &mut |n| {
        let Some(n) = n else {
            return true;
        };
        match n {
            Node::BinaryCmd(b) if is_pipe(b.op) => return false,
            Node::CmdSubst(_) | Node::ProcSubst(_) => return false,
            _ => {}
        }
        out.push(n);
        true
    });
    out
}

impl Script {
    /// VarName resolves the word to the name of a shell variable, following `NAME=$VAR` assignments of the script.
    /// It returns None if the word is not exactly a plain parameter expansion.
    pub fn var_name(&self, w: Option<&Word>) -> Option<String> {
        let mut v = w?.var()?.to_string();
        for _ in 0..4 {
            match self.aliases.get(&v) {
                Some(a) if *a != v => v = a.clone(),
                _ => break,
            }
        }
        Some(v)
    }

    /// WritesTo returns all writes to files named by one of the variables (without `$`): `>> $GITHUB_ENV`,
    /// `> "${GITHUB_ENV}"`, `tee -a "$GITHUB_PATH"`, `{ ...; } >> $GITHUB_OUTPUT` and heredocs feeding them. The names
    /// must match exactly: `$GITHUB_ENV_x` and `$GITHUB_ENVIRONMENT` are other variables. Variables which are assigned
    /// from the variable (`F=$GITHUB_ENV; echo x >> "$F"`) are resolved. Targets which are only built from the
    /// variable (`$GITHUB_ENV.bak`, `$RUNNER_TEMP/$GITHUB_ENV`) do not match.
    pub fn writes_to(&self, var_names: &[&str]) -> Vec<Write<'_>> {
        let mut out = Vec::new();
        for r in &self.redirects {
            if !r.write {
                continue;
            }
            let Some(v) = self.var_name(r.target.as_deref()) else {
                continue;
            };
            if !var_names.contains(&v.as_str()) {
                continue;
            }
            let mut w = Write {
                var: v,
                redirect: r,
                append: r.append,
                producers: Vec::new(),
                heredoc: None,
                exprs: Vec::new(),
            };
            if r.group {
                w.producers.extend(&r.inner);
            } else if let Some(c) = r.cmd {
                w.producers.push(c);
            }
            if let Some(c) = r.cmd
                && let Some(p) = self.commands[c].pipeline
            {
                for st in &self.pipelines[p].stages[..self.commands[c].stage] {
                    w.producers.extend(&st.commands);
                }
            }
            for &ci in &w.producers {
                let c = &self.commands[ci];
                for &o in &c.redirects {
                    if let Some(h) = &self.redirects[o].heredoc {
                        w.heredoc = Some(h);
                    }
                }
                for &o in &c.redirects {
                    let o = &self.redirects[o];
                    if o.op == "<<<"
                        && let Some(t) = &o.target
                    {
                        // here-string
                        w.exprs.extend(t.exprs.iter().cloned());
                    }
                }
                for word in &c.words {
                    w.exprs.extend(word.exprs.iter().cloned());
                }
                for &a in &c.assigns {
                    if let Some(v) = &self.assignments[a].value {
                        w.exprs.extend(v.exprs.iter().cloned());
                    }
                }
            }
            if let Some(h) = w.heredoc {
                w.exprs.extend(h.exprs.iter().cloned());
            }
            out.push(w);
        }
        out
    }
}
