//! Every expression of a workflow and the lines of the source (rule_batch_a_util.go), which the rules of batch A
//! and many others share. `reportWithFix` and `noFixLast` are [`RuleBase::report_with_fix`](crate::RuleBase) and
//! [`RuleBase::no_fix_last`](crate::RuleBase); `walkSteps` is
//! `jactionlint_workflow::ast::walk_steps`.

use std::borrow::Cow;

use jactionlint_core::gofmt::go_equal_fold;
use jactionlint_expr::ExprNode;
use jactionlint_workflow::ast::*;

use super::exprs::{cond_expr, placeholders};

/// `srcLineStart`: the byte offset of the first byte of the 1-based line. The text after a trailing line break is a
/// line (an empty one). `None` for a line which is not in the source.
pub fn src_line_start(src: &[u8], line: usize) -> Option<usize> {
    if line < 1 {
        return None;
    }
    if line == 1 {
        return Some(0);
    }
    src.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(line - 2).map(|(i, _)| i + 1)
}

/// `srcLineEnd`: the byte offset just after the last byte of the line which starts at `start`, excluding its line
/// break ("\n" or "\r\n").
pub fn src_line_end(src: &[u8], start: usize) -> usize {
    let Some(j) = src[start..].iter().position(|&b| b == b'\n') else { return src.len() };
    let end = start + j;
    if end > start && src[end - 1] == b'\r' { end - 1 } else { end }
}

/// `srcLineBreak`: the line break used by the source: "\r\n" when the first line ends with it.
pub fn src_line_break(src: &[u8]) -> &'static str {
    match src.iter().position(|&b| b == b'\n') {
        Some(i) if i > 0 && src[i - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// `exprTextOffset` (rule_expression.go): the byte offset in the text of the 1-based line and column (in characters)
/// of a token of an expression which was lexed from the text.
pub fn expr_text_offset(text: &str, line: usize, col: usize) -> usize {
    let b = text.as_bytes();
    let mut off = 0;
    for _ in 1..line {
        match b[off..].iter().position(|&c| c == b'\n') {
            Some(i) => off += i + 1,
            None => return b.len(),
        }
    }
    let mut c = 1;
    while c < col && off < b.len() && b[off] != b'\n' {
        off += text[off..].chars().next().map_or(1, char::len_utf8);
        c += 1;
    }
    off
}

/// One parsed `${{ }}` expression, or a bare expression in an `if:` condition (`exprOccurrence`).
#[derive(Debug, Clone)]
pub struct ExprOccurrence<'s> {
    /// The root of the syntax tree.
    pub root: ExprNode,
    /// The string which contains the expression.
    pub str: &'s Str,
    /// The string is an `if:` condition.
    pub cond: bool,
    base_line: usize,
    base_col: usize,
    /// The byte offset in the value where the text of the expression starts; the text is the rest of the value from
    /// there. They give the exact position of a token when the string knows where it is written in the file.
    value_off: usize,
}

impl ExprOccurrence<'_> {
    /// `PosOf`: the position in the source of a node of the syntax tree.
    pub fn pos_of(&self, n: &ExprNode) -> Pos {
        let t = n.token();
        let text = &self.str.value[self.value_off..];
        if let Some((l, c)) = self.str.value_at(self.value_off + expr_text_offset(text, t.line, t.column)) {
            return Pos::new(l, c);
        }
        let mut p = Pos::new(t.line - 1 + self.base_line, t.column - 1 + self.base_col);
        if t.line > 1 && self.str.indent > 0 {
            p.col = self.str.indent + t.column;
        }
        p
    }
}

/// `scanExpressions`: calls `f` for every expression in the string. Strings which do not parse are skipped: the
/// expression rule reports them.
pub fn scan_expressions<'s>(s: &'s Str, cond: bool, f: &mut dyn FnMut(&ExprOccurrence<'s>)) {
    if s.value.is_empty() {
        return;
    }
    if cond && !s.contains_expression() {
        let Ok(root) = cond_expr(s) else { return };
        let mut o =
            ExprOccurrence { root, str: s, cond: true, base_line: s.pos.line, base_col: s.pos.col, value_off: 0 };
        if s.indent > 0 {
            // The content of a literal block starts on the line after the "|"
            o.base_line = s.pos.line + 1;
            o.base_col = s.indent + 1;
        }
        f(&o);
        return;
    }
    let (line, mut col) = (s.pos.line, s.pos.col);
    if s.quoted {
        col += 1;
    }
    for p in placeholders(s).list {
        let offset = p.after;
        let (mut l, mut c) = (line, col + offset);
        if s.indent > 0 {
            let before = &s.value[..offset];
            l = s.pos.line + 1 + before.matches('\n').count();
            c = s.indent + 1 + offset - before.rfind('\n').map_or(0, |i| i + 1);
        }
        f(&ExprOccurrence { root: p.node, str: s, cond, base_line: l, base_col: c, value_off: offset });
    }
}

/// A string of a workflow which can contain expressions (`exprSite`).
#[derive(Debug, Clone)]
pub struct ExprSite<'w> {
    /// The job which contains the string. `None` for the strings of the workflow itself.
    pub job: Option<&'w Job>,
    /// The string. A value of a matrix which the parser did not read as a string is made into one without quoting.
    pub str: Cow<'w, Str>,
    /// The string is an `if:` condition.
    pub cond: bool,
}

struct Sites<'w, 'f> {
    f: &'f mut dyn FnMut(ExprSite<'w>),
}

/// The parser puts one string in two fields where a scalar is the expression of a whole section:
/// `container: ${{ ... }}` is the image and the expression of the container, and so for the group of `concurrency`,
/// the name of `environment`, the expression of the matrix of `strategy`, and the shell and the working directory of
/// `defaults.run: ${{ ... }}`. Go visits such a string once since it is one pointer; the port skips the second field
/// when it holds the string of the first. Other fields are never collapsed, even when a YAML alias gives them the
/// position and the value of another, since Go parses each into a string of its own.
fn shared<'w>(s: Option<&'w Str>, with: Option<&Str>) -> Option<&'w Str> {
    match (s, with) {
        (Some(s), Some(w)) if s.pos == w.pos && s.value == w.value => None,
        _ => s,
    }
}

impl<'w> Sites<'w, '_> {
    fn emit(&mut self, j: Option<&'w Job>, s: Option<&'w Str>, cond: bool) {
        if let Some(s) = s {
            self.emit_cow(j, Cow::Borrowed(s), cond);
        }
    }

    fn emit_cow(&mut self, j: Option<&'w Job>, s: Cow<'w, Str>, cond: bool) {
        (self.f)(ExprSite { job: j, str: s, cond });
    }

    fn all(&mut self, j: Option<&'w Job>, ss: Option<&'w Vec<Str>>) {
        for s in ss.into_iter().flatten() {
            self.emit(j, Some(s), false);
        }
    }

    /// The expression of a boolean or a number which is written as `${{ }}`.
    fn bool(&mut self, j: Option<&'w Job>, b: Option<&'w Bool>) {
        self.emit(j, b.and_then(|b| b.expression.as_ref()), false);
    }

    fn int(&mut self, j: Option<&'w Job>, b: Option<&'w Int>) {
        self.emit(j, b.and_then(|b| b.expression.as_ref()), false);
    }

    fn float(&mut self, j: Option<&'w Job>, b: Option<&'w Float>) {
        self.emit(j, b.and_then(|b| b.expression.as_ref()), false);
    }

    /// A value of a matrix is any YAML value.
    fn raw(&mut self, j: Option<&'w Job>, v: &'w RawYamlValue) {
        match v {
            RawYamlValue::String { str: Some(s), .. } => self.emit(j, Some(s), false),
            RawYamlValue::String { value, pos, .. } => {
                self.emit_cow(j, Cow::Owned(Str { value: value.clone(), pos: *pos, ..Default::default() }), false)
            }
            RawYamlValue::Array { elems, .. } => {
                for e in elems {
                    self.raw(j, e);
                }
            }
            RawYamlValue::Object { props, .. } => {
                for e in props.values() {
                    self.raw(j, e);
                }
            }
        }
    }

    fn env(&mut self, j: Option<&'w Job>, e: Option<&'w Env>) {
        let Some(e) = e else { return };
        self.emit(j, e.expression.as_ref(), false);
        for v in e.vars.iter().flat_map(|m| m.values()) {
            self.emit(j, Some(&v.value), false);
        }
        for s in &e.inserts {
            self.emit(j, Some(s), false);
        }
    }

    fn defaults(&mut self, j: Option<&'w Job>, d: Option<&'w Defaults>) {
        if let Some(r) = d.and_then(|d| d.run.as_ref()) {
            self.emit(j, r.expression.as_ref(), false);
            self.emit(j, shared(r.shell.as_ref(), r.expression.as_ref()), false);
            self.emit(j, shared(r.working_directory.as_ref(), r.expression.as_ref()), false);
        }
    }

    fn conc(&mut self, j: Option<&'w Job>, c: Option<&'w Concurrency>) {
        if let Some(c) = c {
            self.emit(j, c.expression.as_ref(), false);
            self.emit(j, shared(c.group.as_ref(), c.expression.as_ref()), false);
            self.emit(j, c.queue.as_ref(), false);
            self.bool(j, c.cancel_in_progress.as_ref());
        }
    }

    fn container(&mut self, j: Option<&'w Job>, c: Option<&'w Container>) {
        let Some(c) = c else { return };
        self.emit(j, c.expression.as_ref(), false);
        self.emit(j, shared(c.image.as_ref(), c.expression.as_ref()), false);
        if let Some(cr) = &c.credentials {
            self.emit(j, cr.expression.as_ref(), false);
            self.emit(j, cr.username.as_ref(), false);
            self.emit(j, cr.password.as_ref(), false);
        }
        self.env(j, c.env.as_ref());
        self.all(j, c.ports.as_ref());
        self.emit(j, c.ports_expression.as_ref(), false);
        self.all(j, c.volumes.as_ref());
        self.emit(j, c.volumes_expression.as_ref(), false);
        self.emit(j, c.options.as_ref(), false);
        self.emit(j, c.command.as_ref(), false);
        self.emit(j, c.entrypoint.as_ref(), false);
    }

    fn combinations(&mut self, j: Option<&'w Job>, cs: Option<&'w MatrixCombinations>) {
        let Some(cs) = cs else { return };
        self.emit(j, cs.expression.as_ref(), false);
        for c in &cs.combinations {
            self.emit(j, c.expression.as_ref(), false);
            for a in c.assigns.iter().flat_map(|m| m.values()) {
                self.raw(j, &a.value);
            }
        }
    }

    fn permissions(&mut self, j: Option<&'w Job>, p: Option<&'w Permissions>) {
        let Some(p) = p else { return };
        self.emit(j, p.all.as_ref(), false);
        for sc in p.scopes.iter().flat_map(|m| m.values()) {
            self.emit(j, Some(&sc.name), false);
            self.emit(j, Some(&sc.value), false);
        }
    }

    fn job(&mut self, j: &'w Job) {
        let jo = Some(j);
        self.emit(jo, j.name.as_ref(), false);
        self.emit(jo, j.if_.as_ref(), true);
        self.emit(jo, j.cache_mode.as_ref(), false);
        self.permissions(jo, j.permissions.as_ref());
        if let Some(r) = &j.runs_on {
            self.emit(jo, r.labels_expr.as_ref(), false);
            self.emit(jo, r.group.as_ref(), false);
            self.all(jo, r.labels.as_ref());
        }
        self.env(jo, j.env.as_ref());
        self.defaults(jo, j.defaults.as_ref());
        self.conc(jo, j.concurrency.as_ref());
        if let Some(e) = &j.environment {
            self.emit(jo, e.expression.as_ref(), false);
            self.emit(jo, shared(e.name.as_ref(), e.expression.as_ref()), false);
            self.emit(jo, e.url.as_ref(), false);
            self.bool(jo, e.deployment.as_ref());
        }
        for o in j.outputs.iter().flat_map(|m| m.values()) {
            self.emit(jo, Some(&o.value), false);
        }
        self.float(jo, j.timeout_minutes.as_ref());
        self.float(jo, j.cancel_timeout_minutes.as_ref());
        self.bool(jo, j.continue_on_error.as_ref());
        self.container(jo, j.container.as_ref());
        if let Some(s) = &j.services {
            self.emit(jo, s.expression.as_ref(), false);
            for s in s.value.iter().flat_map(|m| m.values()) {
                self.container(jo, Some(&s.container));
            }
        }
        if let Some(st) = &j.strategy {
            self.emit(jo, st.expression.as_ref(), false);
            self.bool(jo, st.fail_fast.as_ref());
            self.int(jo, st.max_parallel.as_ref());
            if let Some(m) = &st.matrix {
                self.emit(jo, shared(m.expression.as_ref(), st.expression.as_ref()), false);
                for r in m.rows.iter().flat_map(|m| m.values()) {
                    self.emit(jo, r.expression.as_ref(), false);
                    for v in &r.values {
                        self.raw(jo, v);
                    }
                }
                self.combinations(jo, m.include.as_ref());
                self.combinations(jo, m.exclude.as_ref());
            }
        }
        if let Some(c) = &j.workflow_call {
            self.emit(jo, c.uses.as_ref(), false);
            for i in c.inputs.iter().flat_map(|m| m.values()) {
                self.emit(jo, Some(&i.value), false);
            }
            for s in c.secrets.iter().flat_map(|m| m.values()) {
                self.emit(jo, Some(&s.value), false);
            }
        }
        if let Some(sn) = &j.snapshot {
            self.emit(jo, sn.image_name.as_ref(), false);
            self.emit(jo, sn.version.as_ref(), false);
            self.emit(jo, sn.if_.as_ref(), true);
        }
        walk_steps(j.steps.as_deref().unwrap_or_default(), &mut |s| self.step(jo, s));
    }

    fn step(&mut self, jo: Option<&'w Job>, s: &'w Step) {
        self.emit(jo, s.name.as_ref(), false);
        self.emit(jo, s.if_.as_ref(), true);
        self.env(jo, s.env.as_ref());
        self.bool(jo, s.continue_on_error.as_ref());
        self.float(jo, s.timeout_minutes.as_ref());
        self.bool(jo, s.background.as_ref());
        match &s.exec {
            Some(Exec::Run(e)) => {
                self.emit(jo, e.run.as_ref(), false);
                self.emit(jo, e.shell.as_ref(), false);
                self.emit(jo, e.working_directory.as_ref(), false);
            }
            Some(Exec::Action(e)) => {
                self.emit(jo, e.uses.as_ref(), false);
                self.emit(jo, e.inputs_expression.as_ref(), false);
                for s in &e.input_inserts {
                    self.emit(jo, Some(s), false);
                }
                for i in e.inputs.iter().flat_map(|m| m.values()) {
                    self.emit(jo, Some(&i.value), false);
                }
                self.emit(jo, e.entrypoint.as_ref(), false);
                self.emit(jo, e.args.as_ref(), false);
            }
            _ => {}
        }
    }
}

/// `workflowExprSites`: calls `f` for every string of the workflow which can hold an expression. It visits every
/// field of the syntax tree which the parser reads as a string, a boolean, a number or a matrix value, so a rule
/// which looks at expressions does not miss one in `strategy:`, the timeouts or `continue-on-error:`. The test
/// `visits_every_expression` keeps it in sync with the syntax tree.
pub fn workflow_expr_sites<'w>(w: &'w Workflow, f: &mut dyn FnMut(ExprSite<'w>)) {
    let mut x = Sites { f };
    x.emit(None, w.name.as_ref(), false);
    x.emit(None, w.run_name.as_ref(), false);
    x.permissions(None, w.permissions.as_ref());
    x.emit(None, w.cache_mode.as_ref(), false);
    x.env(None, w.env.as_ref());
    x.defaults(None, w.defaults.as_ref());
    x.conc(None, w.concurrency.as_ref());
    for e in w.on.iter().flatten() {
        // The value of an output of a reusable workflow is an expression
        if let Event::WorkflowCall(c) = e {
            for o in c.outputs.iter().flat_map(|m| m.values()) {
                x.emit(None, o.value.as_ref(), false);
            }
            // The default of an input is evaluated with the github, inputs and vars contexts
            for i in c.inputs.iter().flatten() {
                x.emit(None, i.default.as_ref(), false);
            }
        }
    }
    for j in w.jobs.iter().flat_map(|m| m.values()) {
        x.job(j);
    }
}

/// `workflowExprs`: calls `f` for every expression of the workflow.
pub fn workflow_exprs<'w>(w: &'w Workflow, f: &mut dyn FnMut(&ExprSite<'w>, &ExprOccurrence<'_>)) {
    workflow_expr_sites(w, &mut |site| {
        let s: &Str = &site.str;
        scan_expressions(s, site.cond, &mut |o| f(&site, o));
    });
}

/// `isContextVariable`: the node is a reference to the named context, e.g. "secrets".
pub fn is_context_variable(n: &ExprNode, name: &str) -> bool {
    matches!(n, ExprNode::Variable { name: v, .. } if go_equal_fold(v, name))
}

/// `secretNameOf`: the name of the secret when the node is a direct access to one (`secrets.NAME` or
/// `secrets['NAME']`).
pub fn secret_name_of(n: &ExprNode) -> Option<&str> {
    match n {
        ExprNode::ObjectDeref { receiver, property } if is_context_variable(receiver, "secrets") => Some(property),
        ExprNode::IndexAccess { operand, index } if is_context_variable(operand, "secrets") => match index.as_ref() {
            ExprNode::String { value, .. } => Some(value),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests;
