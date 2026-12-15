//! The `${{ }}` placeholders of the strings of a workflow (expr_cache.go, expr_literal.go and expr_scan.go).
//!
//! Go keeps the parsed expressions of a string on the string, so that the rules share one parse of each. The port
//! parses them again for each rule that asks; the results are the same (see the tests), only slower. A cache can come
//! later without changing the callers.

use jactionlint_expr::{ExprError, ExprLexer, ExprNode, ExprParser, Token};
use jactionlint_workflow::ast::{Bool, Pos, Str, go_space};
use jactionlint_workflow::scalar_map::count_runes;

use super::source::SourceIndex;

/// One parsed `${{ }}` of a string (`placeholder`).
#[derive(Debug, Clone, PartialEq)]
pub struct Placeholder {
    /// The byte offset in the value of the text after the `${{`.
    pub after: usize,
    /// The syntax tree of the text.
    pub node: ExprNode,
    /// The number of bytes the expression took, including the closing `}}`.
    pub n: usize,
}

/// The parsed `${{ }}` of a string up to the first which does not parse (`stringExprs`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Placeholders {
    pub list: Vec<Placeholder>,
    /// The scan stopped at a placeholder which does not parse. `err` is its error and `err_after` the offset of its
    /// text.
    pub failed: bool,
    pub err: Option<ExprError>,
    pub err_after: usize,
}

/// `String.placeholders`: the parsed `${{ }}` placeholders of the string up to the first one which does not parse.
pub fn placeholders(s: &Str) -> Placeholders {
    let mut c = Placeholders::default();
    let value = s.value.as_str();
    let mut pos = 0;
    while let Some(i) = value[pos..].find("${{") {
        let after = pos + i + 3;
        let mut l = ExprLexer::new(&value[after..]);
        match ExprParser::new().parse(&mut l) {
            Ok(node) => {
                let n = l.offset();
                c.list.push(Placeholder { after, node, n });
                pos = after + n;
            }
            Err(e) => {
                c.failed = true;
                c.err = Some(e);
                c.err_after = after;
                return c;
            }
        }
    }
    c
}

/// `String.condExpr`: parses the string as an `if:` condition which is not wrapped in `${{ }}`.
pub fn cond_expr(s: &Str) -> Result<ExprNode, ExprError> {
    parse_src(&s.value)
}

/// Parses the text as one expression; `}}` is appended since the lexer reads it as the end of the tokens.
fn parse_src(text: &str) -> Result<ExprNode, ExprError> {
    let src = format!("{text}}}}}");
    ExprParser::new().parse(&mut ExprLexer::new(&src))
}

/// `String.templateExprs`: the syntax trees of the `${{ }}` expressions of the string, and false when one of them does
/// not parse. The expressions parsed before the failure are returned either way.
pub fn template_exprs(s: &Str) -> (Vec<ExprNode>, bool) {
    let c = placeholders(s);
    (c.list.into_iter().map(|p| p.node).collect(), !c.failed)
}

/// `String.constantNode`: the syntax tree of the string when it is one `${{ }}` expression which is a literal string
/// or boolean, such as `${{ 'max' }}` or `${{ true }}`.
pub fn constant_node(s: Option<&Str>) -> Option<ExprNode> {
    let s = s?;
    if !s.is_expression_assigned() {
        return None;
    }
    let mut ps = placeholders(s);
    if ps.failed || ps.list.len() != 1 {
        return None;
    }
    let n = ps.list.pop()?.node;
    matches!(n, ExprNode::String { .. } | ExprNode::Bool { .. }).then_some(n)
}

/// `String.literalString`: the value of the string when it is known without evaluating anything: a string without
/// expressions, or one expression which is a string literal (`${{ 'max' }}`).
pub fn literal_string(s: Option<&Str>) -> Option<String> {
    let s = s?;
    if !s.contains_expression() {
        return Some(s.value.clone());
    }
    match constant_node(Some(s)) {
        Some(ExprNode::String { value, .. }) => Some(value),
        _ => None,
    }
}

/// `Bool.literalTrue`: the boolean is known to be true without evaluating anything: `true` or `${{ true }}`.
pub fn literal_true(b: Option<&Bool>) -> bool {
    let Some(b) = b else { return false };
    match &b.expression {
        None => b.value,
        Some(e) => matches!(constant_node(Some(e)), Some(ExprNode::Bool { value: true, .. })),
    }
}

/// One `${{ }}` placeholder inside a string (`exprSpan`), from [`scan_exprs`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExprSpan {
    /// The byte offset in the value of the `${{`.
    pub start: usize,
    /// The byte offset in the value just after the `}}`.
    pub end: usize,
    /// The text between `${{` and `}}`.
    pub src: String,
    /// The syntax tree of `src`.
    pub node: ExprNode,
    /// The source position of the first character after `${{`. The tokens of `node` are relative to it.
    pub line: usize,
    pub col: usize,
    /// The offset in the value where `src` starts.
    pub base: usize,
}

impl ExprSpan {
    /// `Text`: the whole placeholder including `${{` and `}}`, given the string it was scanned from.
    pub fn text<'s>(&self, s: &'s Str) -> &'s str {
        &s.value[self.start..self.end]
    }

    /// `TokPos`: the source position of a token of the syntax tree. `idx` and `s` are the index and the string given
    /// to [`scan_exprs`].
    pub fn tok_pos(&self, idx: Option<&SourceIndex>, s: &Str, t: &Token) -> Pos {
        token_pos(idx, s, self.base, t)
    }
}

/// `tokenPos`: the source position of a token of an expression which starts at the offset `base` of the value.
pub fn token_pos(idx: Option<&SourceIndex>, s: &Str, base: usize, t: &Token) -> Pos {
    let (line, col) = super::source::value_position(idx, s, base + t.offset);
    Pos::new(line, col)
}

/// `valuePos`: the source position of the byte at `off` of the value of the string. For a literal block scalar it is
/// the position in the block. For the other strings it assumes that the value is on one line, which holds for the
/// first line of a multi-line scalar only.
pub fn value_pos(s: &Str, off: usize) -> (usize, usize) {
    if let Some(p) = s.value_at(off) {
        return p;
    }
    if s.literal && s.indent > 0 {
        let before = &s.value[..off];
        let nl = before.matches('\n').count();
        let last = before.rfind('\n').map_or(0, |i| i + 1);
        return (s.pos.line + 1 + nl, s.indent + 1 + count_runes(&before.as_bytes()[last..]));
    }
    let mut col = s.pos.col + count_runes(&s.value.as_bytes()[..off]);
    if s.quoted {
        col += 1;
    }
    (s.pos.line, col)
}

/// `scanExprs`: the `${{ }}` placeholders of the string, up to the first which does not parse (the expression rule
/// reports such an error). The index, when there is one, makes the positions of the tokens exact in a string which
/// spans several lines; pass it again to [`ExprSpan::tok_pos`].
pub fn scan_exprs(s: &Str) -> Vec<ExprSpan> {
    let value = s.value.as_str();
    let mut ret = Vec::new();
    for p in placeholders(s).list {
        let rest = &value[p.after..];
        if p.n < 2 || &rest[p.n - 2..p.n] != "}}" {
            return ret;
        }
        let (line, col) = value_pos(s, p.after);
        ret.push(ExprSpan {
            start: p.after - 3,
            end: p.after + p.n,
            src: rest[..p.n - 2].to_string(),
            node: p.node,
            line,
            col,
            base: p.after,
        });
    }
    ret
}

/// `parseWholeExpr`: parses a condition or another value which is a whole expression, wrapped in `${{ }}` or not. It
/// returns the syntax tree, the text of the expression and the byte offset in the value where the text starts.
/// `None` when the value is not exactly one expression.
pub fn parse_whole_expr(s: &Str) -> Option<(ExprNode, String, usize)> {
    let value = s.value.as_str();
    let trimmed = value.trim_matches(go_space);
    let lead = value.len() - value.trim_start_matches([' ', '\t', '\r', '\n']).len();
    if trimmed.starts_with("${{") {
        if !s.is_expression_assigned() {
            return None;
        }
        let inner = trimmed.strip_prefix("${{").unwrap_or(trimmed);
        let inner = inner.strip_suffix("}}").unwrap_or(inner);
        let node = parse_src(inner).ok()?;
        return Some((node, inner.to_string(), lead + 3));
    }
    if value.contains("${{") {
        return None;
    }
    let node = parse_src(trimmed).ok()?;
    Some((node, trimmed.to_string(), lead))
}

/// `isExprIdentChar`: the byte can be in a property access such as `github.event.issue-number`.
pub fn is_expr_ident_char(c: u8) -> bool {
    c == b'_' || c == b'-' || c == b'.' || c.is_ascii_alphanumeric()
}

#[cfg(test)]
mod tests;
