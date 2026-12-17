//! The port of rule_obfuscation.go: obfuscated usages of GitHub Actions features, which work but are written in a
//! way that makes other tools (and readers) miss what they do. The rule checks the path of `uses:`; the expressions
//! are checked by the expression rule (`RuleExpression.checkObfuscation`), which calls [`expression_findings`].

use jactionlint_core::gofmt::{go_atoi, go_quote};
use jactionlint_core::{Fix, NoFix, NoFixCode, TextEdit};
use jactionlint_expr::{ExprNode, ExprSemanticsChecker, LogicalOpKind, Token, TokenKind, visit_expr_node};
use jactionlint_workflow::ast::{Exec, Job, Step, Str};
use jactionlint_workflow::uses::{SELF_REPOSITORY_USES_PREFIX, UsesKind, UsesRef};

use crate::pass::{Pass, VisitResult};
use crate::rule::{ActionScope, Rule, RuleBase, RuleFactory};
use crate::support::helpers::chain_root;
use crate::support::refs::CondTruth;
use crate::support::source::SourceIndex;

const ID: &str = "obfuscation";

/// `RuleObfuscation`.
pub struct RuleObfuscation {
    base: RuleBase,
    /// The source of the file, to attach fixes. Without it the findings have no fix.
    src: Option<SourceIndex>,
}

impl RuleObfuscation {
    /// `NewRuleObfuscation`.
    pub fn new(src: Option<&[u8]>) -> RuleObfuscation {
        RuleObfuscation {
            base: RuleBase::new(ID, "Checks for obfuscated paths at \"uses:\""),
            src: src.map(SourceIndex::new),
        }
    }

    fn check_uses(&mut self, s: Option<&Str>) {
        let Some(s) = s else { return };
        let Some((path, clean)) = obfuscated_uses_path(&s.value) else { return };
        if clean.is_empty() {
            self.base.report_id(
                ID,
                s.pos,
                format!(
                    "path of {} has redundant or empty segments (\"//\", \".\" or \"..\"). write the path in its plain form",
                    go_quote(&s.value)
                ),
            );
            self.base.no_fix_last(NoFix {
                code: NoFixCode::NeedsJudgment,
                reason: "the path climbs out of the repository, so it has no plain form to write. point it at the action by hand".to_string(),
                option: String::new(),
            });
            return;
        }
        let msg = format!(
            "path of {} has redundant or empty segments (\"//\", \".\" or \"..\"). write it as {}",
            go_quote(&s.value),
            go_quote(&format!("{clean}{}", &s.value[path.len()..]))
        );
        // GitHub resolves the path on its own, so the plain form is expected but not guaranteed to be the same
        // reference. That is why the fix is unsafe.
        let no_fix = NoFix {
            code: NoFixCode::UnsupportedShape,
            reason: "the value is not written in a way the fix can edit exactly, write the plain path by hand"
                .to_string(),
            option: String::new(),
        };
        let off = self.src.as_ref().and_then(|idx| idx.value_offset(s, 0).filter(|&off| idx.matches(off, path)));
        match off {
            Some(off) => {
                let fix = Fix {
                    description: "Write the path of uses: in its plain form".to_string(),
                    unsafe_: true,
                    edits: vec![TextEdit { start: off, end: off + path.len(), new_text: clean }],
                };
                self.base.report_with_fix(ID, s.pos, msg, Some(fix));
            }
            None => {
                self.base.report_id(ID, s.pos, msg);
                self.base.no_fix_last(no_fix);
            }
        }
    }
}

/// `obfuscatedUsesPath`: whether the path of the `uses:` value has empty, "." or ".." segments. It returns the path
/// (the value up to the ref) and its plain form. The plain form is empty when it cannot be computed (the path climbs
/// out of the repository).
pub fn obfuscated_uses_path(v: &str) -> Option<(&str, String)> {
    if v.contains("${{") || v.starts_with("docker://") {
        return None;
    }
    let path = match v.find('@') {
        Some(i) => &v[..i],
        None => v,
    };
    if UsesRef::parse(v).kind == UsesKind::Invalid {
        return None; // reported by the action rule
    }
    let (prefix, rest) = if let Some(r) = path.strip_prefix("./") {
        ("./", r)
    } else if let Some(r) = path.strip_prefix(SELF_REPOSITORY_USES_PREFIX) {
        (SELF_REPOSITORY_USES_PREFIX, r)
    } else {
        ("", path)
    };
    if rest.is_empty() {
        return None; // the root of the repository
    }
    let mut segs: Vec<&str> = rest.split('/').collect();
    let trailing = segs.len() > 1 && segs.last() == Some(&"");
    if trailing {
        segs.pop();
    }
    let mut obfuscated = false;
    let mut out: Vec<&str> = Vec::new();
    let mut climbs = false;
    for sg in segs {
        match sg {
            "" | "." => obfuscated = true,
            ".." => {
                if out.is_empty() && !prefix.is_empty() {
                    // ./../other-checkout/action refers to a repository checked out next to this one
                    out.push(sg);
                } else if out.is_empty() || (prefix.is_empty() && out.len() <= 2) {
                    obfuscated = true;
                    climbs = true;
                } else if out.last() == Some(&"..") {
                    out.push(sg);
                } else {
                    obfuscated = true;
                    out.pop();
                }
            }
            _ => out.push(sg),
        }
    }
    if !obfuscated {
        return None;
    }
    if climbs || out.is_empty() {
        return Some((path, String::new()));
    }
    let mut clean = format!("{prefix}{}", out.join("/"));
    if trailing {
        clean.push('/');
    }
    Some((path, clean))
}

impl Pass for RuleObfuscation {
    fn visit_job_pre(&mut self, n: &Job) -> VisitResult {
        if let Some(c) = &n.workflow_call {
            self.check_uses(c.uses.as_ref());
        }
        Ok(())
    }

    fn visit_step(&mut self, n: &Step) -> VisitResult {
        if let Some(Exec::Action(e)) = &n.exec {
            self.check_uses(e.uses.as_ref());
        }
        Ok(())
    }
}

impl Rule for RuleObfuscation {
    fn base(&self) -> &RuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut RuleBase {
        &mut self.base
    }
}

/// The factory of the rule, which `rule::PORTED` lists.
pub static FACTORY: RuleFactory = RuleFactory {
    name: ID,
    ids: &[ID],
    action: ActionScope::Applies,
    action_except: &[],
    new: |env| vec![Box::new(RuleObfuscation::new(Some(env.src)))],
};

fn eq_fold(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// `checkObfuscation` of rule_obfuscation.go, a method of `RuleExpression`: the expressions which are written in a
/// roundabout way. `fromJSON(toJSON(x))` returns `x`, and `format()` with literal arguments is a constant string.
/// `workflow_key` is the key of the context availability of the place of the expression. It returns the findings in
/// the order v2 reports them: the line and the column of the token in the text of the expression (which the caller
/// converts with `exprPos`) and the message. Their ID is "obfuscation".
pub fn expression_findings(expr: &ExprNode, workflow_key: &str) -> Vec<(usize, usize, String)> {
    let mut ret = Vec::new();
    let is_if = workflow_key.ends_with(".if");
    let sema = ExprSemanticsChecker::new(false, None, None);
    let at = |t: &Token, msg: String| (t.line, t.column, msg);
    if !is_if && sema.is_constant(expr) {
        // The if: conditions are reported by the constant-condition rule.
        let tok = expr.token();
        if let ExprNode::FuncCall { callee, args, .. } = expr
            && eq_fold(callee, "format")
            && let Some(res) = format_of_literals(args)
        {
            if opens_expression(&res) {
                return ret;
            }
            ret.push(at(
                tok,
                format!(
                    "format() is called with literal arguments only so its result is the constant {}. write the string itself",
                    go_quote(&res)
                ),
            ));
            return ret;
        }
        if constant_opens_expression(expr) {
            return ret;
        }
        ret.push(at(
            tok,
            "the expression is constant so it can be replaced by its value. write the value itself".to_string(),
        ));
        return ret;
    }
    // inside is the part of the expression that was reported as a whole: what it holds is not reported again.
    let mut inside: Option<&ExprNode> = None;
    visit_expr_node(expr, |n, _, entering| {
        if let Some(i) = inside {
            if !entering && std::ptr::eq(n, i) {
                inside = None;
            }
            return;
        }
        if !entering {
            return;
        }
        if !(is_if && std::ptr::eq(n, expr)) && reducible_operation(&sema, n) {
            // A part that has a constant result in the middle of an expression that does not, such as
            // `toJSON('ubuntu-24.04')` or `'true' && 'false'`. A call of format() with literals has its own message
            // below, and fromJSON() is not a constant function: it is how a workflow writes a list or an object in a
            // matrix. A whole constant condition of an if: is the business of constant-condition, a part of one is not.
            ret.push(at(
                n.token(),
                "this part of the expression has a constant result, so it can be replaced by its value. write the value itself"
                    .to_string(),
            ));
            inside = Some(n);
            return;
        }
        if let ExprNode::IndexAccess { index, .. } = n {
            match index.as_ref() {
                ExprNode::String { .. } | ExprNode::Int { .. } => {}
                _ => {
                    if let Some(ExprNode::Variable { name, .. }) = chain_root(index)
                        && eq_fold(name, "matrix")
                    {
                        return; // the matrix is how a workflow selects a value by name, `fromJSON(x)[matrix.tool]`
                    }
                    ret.push(at(
                        index.token(),
                        "the index is computed, which hides which property is read from tools that look for it. use a literal property name or a matrix to select the value".to_string(),
                    ));
                }
            }
            return;
        }
        let ExprNode::FuncCall { callee, args, tok } = n else { return };
        match callee.to_ascii_lowercase().as_str() {
            "fromjson" => {
                if args.len() != 1 {
                    return;
                }
                if let ExprNode::FuncCall { callee: inner, args: inner_args, .. } = &args[0]
                    && eq_fold(inner, "toJSON")
                    && inner_args.len() == 1
                    && !is_context_chain(&inner_args[0])
                {
                    ret.push(at(
                        tok,
                        "fromJSON(toJSON(...)) returns its argument unchanged. remove both calls".to_string(),
                    ));
                    inside = Some(n);
                }
            }
            "format" => {
                if is_if && std::ptr::eq(n, expr) {
                    return; // a constant condition is reported by the constant-condition rule
                }
                if let Some(res) = format_of_literals(args) {
                    ret.push(at(
                        tok,
                        format!(
                            "format() is called with literal arguments only so its result is the constant {}. write the string itself",
                            go_quote(&res)
                        ),
                    ));
                }
            }
            _ => {}
        }
    });
    ret
}

/// `opensExpression`: whether the text cannot stand in the file in place of the expression that makes it. GitHub
/// reads `${{` as the start of an expression wherever it is, so a constant is the only way to write these characters
/// (`${{ '${{' }} x }}`). A text that ends with the first characters of `${{` is the same case when the file goes on
/// with the rest, as in `${{ '$' }}{{ x }}`.
fn opens_expression(s: &str) -> bool {
    s.contains("${{") || s.ends_with('$') || s.ends_with("${")
}

/// `constantOpensExpression`: [`opens_expression`] for the value of a constant expression: `true && '$'` is `$`, and
/// a format() in a format() can put `${{` together from pieces. An expression whose value is not computed here
/// (toJSON(), fromJSON(), join()) counts when a string in it holds a `$`.
fn constant_opens_expression(expr: &ExprNode) -> bool {
    if let Some(values) = constant_values(expr) {
        return values.iter().any(|v| opens_expression(&v.text));
    }
    let mut found = false;
    visit_expr_node(expr, |n, _, entering| {
        if let ExprNode::String { value, .. } = n
            && entering
            && value.contains('$')
        {
            found = true;
        }
    });
    found
}

/// `constantValue`: a value that a constant expression can have: the text that GitHub writes for it, and whether
/// `&&` and `||` take it as true.
#[derive(Debug, Clone)]
struct ConstantValue {
    text: String,
    truth: CondTruth,
}

/// `maxConstantValues` bounds the values which [`constant_values`] follows, and `maxConstantText` the size of one: a
/// format() in a format() can double its argument at each level.
const MAX_CONSTANT_VALUES: usize = 16;
const MAX_CONSTANT_TEXT: usize = 1 << 16;

fn string_node(value: String) -> ExprNode {
    ExprNode::String {
        value,
        tok: Token { kind: TokenKind::String, value: String::new(), offset: 0, line: 0, column: 0 },
    }
}

/// `constantValues`: the values the expression can have, and `None` when they are not computed. There is more than
/// one where the truth of the left side of `&&` or `||` is not known, as for a comparison.
fn constant_values(expr: &ExprNode) -> Option<Vec<ConstantValue>> {
    let one = |text: String, truth: CondTruth| Some(vec![ConstantValue { text, truth }]);
    match expr {
        ExprNode::String { value, .. } => one(value.clone(), CondTruth::of(!value.is_empty())),
        ExprNode::Int { value, .. } => one(value.to_string(), CondTruth::of(*value != 0)),
        ExprNode::Bool { value, .. } => one(value.to_string(), CondTruth::of(*value)),
        ExprNode::Null { .. } => one(String::new(), CondTruth::False),
        // "true" or "false", which open nothing
        ExprNode::NotOp { .. } | ExprNode::CompareOp { .. } => one("true".to_string(), CondTruth::Unknown),
        ExprNode::LogicalOp { kind, left, right } => {
            let left = constant_values(left)?;
            let right = constant_values(right)?;
            // the value of the left side which decides the result without the right one
            let decides = if *kind == LogicalOpKind::Or { CondTruth::True } else { CondTruth::False };
            let mut ret = Vec::new();
            let mut use_right = false;
            for l in left {
                use_right = use_right || l.truth != decides;
                if l.truth == decides || l.truth == CondTruth::Unknown {
                    ret.push(l);
                }
            }
            if use_right {
                ret.extend(right);
            }
            (ret.len() <= MAX_CONSTANT_VALUES).then_some(ret)
        }
        ExprNode::FuncCall { callee, args, .. } => match callee.to_ascii_lowercase().as_str() {
            "contains" | "startswith" | "endswith" => one("true".to_string(), CondTruth::Unknown),
            "format" => {
                // the arguments as literals, one list for each combination of their values
                let mut calls: Vec<Vec<ExprNode>> = vec![Vec::new()];
                for a in args {
                    let values = constant_values(a)?;
                    if calls.len() * values.len() > MAX_CONSTANT_VALUES {
                        return None;
                    }
                    let mut next = Vec::new();
                    for c in &calls {
                        for v in &values {
                            let mut c = c.clone();
                            c.push(string_node(v.text.clone()));
                            next.push(c);
                        }
                    }
                    calls = next;
                }
                let mut ret = Vec::new();
                for c in &calls {
                    if format_may_exceed(c, MAX_CONSTANT_TEXT) {
                        return None;
                    }
                    let res = format_of_literals(c)?;
                    let truth = CondTruth::of(!res.is_empty());
                    ret.push(ConstantValue { text: res, truth });
                }
                Some(ret)
            }
            _ => None,
        },
        _ => None,
    }
}

/// `formatMayExceed`: whether format() with these string arguments can be longer than the limit, without building
/// the result: each "{" of the format can put the longest argument in once.
fn format_may_exceed(args: &[ExprNode], limit: usize) -> bool {
    let Some(ExprNode::String { value: f, .. }) = args.first() else { return false };
    let longest = args[1..]
        .iter()
        .filter_map(|a| match a {
            ExprNode::String { value, .. } => Some(value.len()),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let n = f.matches('{').count();
    // Go computes (limit-len(f))/longest in int, which is negative (and rounds toward zero) when the format is long
    f.len() > limit || (longest > 0 && (n as i64) > (limit as i64 - f.len() as i64) / longest as i64)
}

/// `reducibleOperation`: whether the node is an operation, not a plain literal, whose result is constant: a
/// comparison, a logical operator, a negation or a call of a constant function (`contains`, `startsWith`, `toJSON`,
/// ...) with constant arguments. Its operands are all constants, so the result can be written down. format() is left
/// to its own check.
fn reducible_operation(sema: &ExprSemanticsChecker, n: &ExprNode) -> bool {
    match n {
        ExprNode::NotOp { .. } | ExprNode::CompareOp { .. } | ExprNode::LogicalOp { .. } => {
            sema.is_constant(n) && !calls_format(n)
        }
        ExprNode::FuncCall { callee, .. } => !eq_fold(callee, "format") && sema.is_constant(n) && !calls_format(n),
        _ => false,
    }
}

/// `callsFormat`: whether the expression has a call of format(), whose literal result has a message of its own.
fn calls_format(n: &ExprNode) -> bool {
    let mut found = false;
    visit_expr_node(n, |c, _, entering| {
        if let ExprNode::FuncCall { callee, .. } = c
            && entering
            && eq_fold(callee, "format")
        {
            found = true;
        }
    });
    found
}

/// `formatOfLiterals`: format() for arguments which are all literals. `None` as well when the arguments it puts in
/// make the result longer than [`MAX_CONSTANT_TEXT`]: v2 builds it whatever its size, and a format which repeats a
/// long argument can make gigabytes.
pub fn format_of_literals(args: &[ExprNode]) -> Option<String> {
    let Some(ExprNode::String { value: s, .. }) = args.first() else { return None };
    let mut vals = Vec::with_capacity(args.len() - 1);
    for a in &args[1..] {
        match a {
            ExprNode::String { value, .. } => vals.push(value.clone()),
            ExprNode::Int { value, .. } => vals.push(value.to_string()),
            ExprNode::Bool { value, .. } => vals.push(value.to_string()),
            ExprNode::Null { .. } => vals.push(String::new()),
            _ => return None, // a float is formatted by GitHub in a way which is not reproduced here
        }
    }
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' => {
                if i + 1 < b.len() && b[i + 1] == b'{' {
                    out.push(b'{');
                    i += 2;
                    continue;
                }
                let j = s[i..].find('}')?;
                let n = go_atoi(&s[i + 1..i + j]).ok()?;
                if n < 0 || n as usize >= vals.len() {
                    return None;
                }
                out.extend_from_slice(vals[n as usize].as_bytes());
                if out.len() > MAX_CONSTANT_TEXT {
                    return None;
                }
                i += j + 1;
            }
            b'}' => {
                if i + 1 < b.len() && b[i + 1] == b'}' {
                    out.push(b'}');
                    i += 2;
                    continue;
                }
                return None;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    // the bytes are those of the strings, cut at ASCII characters only
    Some(String::from_utf8(out).expect("format of valid UTF-8 strings"))
}

/// `isContextChain`: whether the node is a property access like `matrix.container`. The round trip
/// `fromJSON(toJSON(matrix.container))` is a known workaround to make a value of a context an object, so it is not
/// reported.
fn is_context_chain(n: &ExprNode) -> bool {
    match n {
        ExprNode::Variable { .. } => true,
        ExprNode::ObjectDeref { receiver, .. } | ExprNode::ArrayDeref { receiver } => is_context_chain(receiver),
        ExprNode::IndexAccess { operand, .. } => is_context_chain(operand),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
