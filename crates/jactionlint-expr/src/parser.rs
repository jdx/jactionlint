//! The parser of expressions (expr_parser.go).

use super::ExprError;
use super::ast::{CompareOpKind, ExprNode, LogicalOpKind};
use super::lexer::{ExprLexer, Token, TokenKind};
use jactionlint_core::gofmt::{self, go_quote, go_to_lower};

/// The parser of expressions (`ExprParser`).
#[derive(Debug, Default)]
pub struct ExprParser {}

impl ExprParser {
    pub fn new() -> ExprParser {
        ExprParser {}
    }

    /// Parses the tokens of the lexer into a syntax tree (`ExprParser.Parse`). The lexer is left after the end
    /// marker `}}`, so [`ExprLexer::offset`] is the length of the expression.
    pub fn parse(&mut self, lexer: &mut ExprLexer) -> Result<ExprNode, ExprError> {
        let cur = lexer.next_token();
        let mut p = Parser { cur, lexer, err: None, depth: 0 };

        let root = p.parse_logical_or();
        if let Some(e) = p.take_err() {
            return Err(e);
        }
        let Some(root) = root else {
            unreachable!("the parser failed without an error");
        };

        if p.cur.kind != TokenKind::End {
            // It did not reach the end of the sequence
            let mut kinds = vec![p.cur.kind.as_str()];
            loop {
                let t = p.lexer.next_token();
                if t.kind == TokenKind::End {
                    break;
                }
                kinds.push(t.kind.as_str());
            }
            p.error(format!(
                "parser did not reach end of input after parsing the expression. {} remaining token(s) in the input: {}",
                kinds.len(),
                jactionlint_core::gofmt::quotes(&kinds)
            ));
            return Err(p.err.take().expect("the error was just set"));
        }

        Ok(root)
    }
}

/// Lexes and parses the source up to the end marker `}}`. It returns the syntax tree and the number of bytes
/// which the expression took, including `}}`.
pub fn parse_expression(src: &str) -> Result<(ExprNode, usize), ExprError> {
    let mut l = ExprLexer::new(src);
    let n = ExprParser::new().parse(&mut l)?;
    Ok((n, l.offset()))
}

/// How deeply an expression may nest: parentheses, `!`, arguments, indexes and the operands of a chain of binary
/// operators, which the parser reads by recursion. Go has no limit, because its stacks grow; here a deeper
/// expression is an error instead of overflowing the stack of the thread, in the parser or later in the checker
/// which walks the tree. GitHub itself rejects expressions deeper than 50 (`ExpressionConstants.MaxDepth` in
/// actions/runner), so the limit only changes what is reported about input that cannot run anyway.
pub const MAX_NESTING: usize = 128;

pub(super) struct Parser<'l, 's> {
    pub(super) cur: Token,
    pub(super) lexer: &'l mut ExprLexer<'s>,
    pub(super) err: Option<ExprError>,
    /// The current depth of recursion, see [`MAX_NESTING`].
    pub(super) depth: usize,
}

impl Parser<'_, '_> {
    pub(super) fn error(&mut self, msg: String) {
        if self.err.is_none() {
            self.err = Some(ExprError::at_token("expression-syntax", &self.cur, msg));
        }
    }

    fn unexpected(&mut self, place: &str, expected: &[TokenKind]) {
        if self.err.is_some() {
            return;
        }
        let names: Vec<&str> = expected.iter().map(|k| k.as_str()).collect();
        let what = if self.cur.kind == TokenKind::End {
            "end of input".to_string()
        } else {
            format!("token {}", go_quote(self.cur.kind.as_str()))
        };
        let msg =
            format!("unexpected {what} while parsing {place}. expecting {}", jactionlint_core::gofmt::quotes(&names));
        self.error(msg);
    }

    /// The error of the lexer, else the error of the parser (`ExprParser.Err`).
    pub(super) fn take_err(&mut self) -> Option<ExprError> {
        if let Some(e) = self.lexer.err() {
            return Some(e.clone());
        }
        self.err.take()
    }

    /// Runs one level of recursion of the parser, or fails when the expression nests deeper than [`MAX_NESTING`].
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= MAX_NESTING {
            self.too_deep();
            return None;
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    fn too_deep(&mut self) {
        self.error(format!("expression is nested too deeply. it can nest at most {MAX_NESTING} levels"));
    }

    fn next(&mut self) -> Token {
        let t = self.lexer.next_token();
        std::mem::replace(&mut self.cur, t)
    }

    fn parse_ident(&mut self) -> Option<ExprNode> {
        let ident = self.next(); // eat ident
        if self.cur.kind == TokenKind::LeftParen {
            // A function call is parsed as a primary expression: only built-in functions can be called, so the
            // callee is always a name.
            self.next(); // eat '('
            let mut args = Vec::new();
            if self.cur.kind == TokenKind::RightParen {
                self.next(); // eat ')'
            } else {
                loop {
                    let arg = self.parse_logical_or()?;
                    args.push(arg);
                    match self.cur.kind {
                        TokenKind::Comma => {
                            self.next(); // eat ','
                        }
                        TokenKind::RightParen => {
                            self.next(); // eat ')'
                            break;
                        }
                        _ => {
                            self.unexpected("arguments of function call", &[TokenKind::Comma, TokenKind::RightParen]);
                            return None;
                        }
                    }
                }
            }
            return Some(ExprNode::FuncCall { callee: ident.value.clone(), args, tok: ident });
        }
        // Keywords are case-sensitive: TRUE, FALSE and NULL are variables
        Some(match ident.value.as_str() {
            "null" => ExprNode::Null { tok: ident },
            "true" => ExprNode::Bool { value: true, tok: ident },
            "false" => ExprNode::Bool { value: false, tok: ident },
            // Variable names are case-insensitive: github.event and GITHUB.event are the same
            _ => ExprNode::Variable { name: go_to_lower(&ident.value), tok: ident },
        })
    }

    fn parse_nested_expr(&mut self) -> Option<ExprNode> {
        self.next(); // eat '('
        let nested = self.parse_logical_or()?;
        if self.cur.kind == TokenKind::RightParen {
            self.next(); // eat ')'
        } else {
            self.unexpected("closing ')' of nested expression (...)", &[TokenKind::RightParen]);
            return None;
        }
        Some(nested)
    }

    pub(super) fn parse_int(&mut self) -> Option<ExprNode> {
        // A number literal is "any number format supported by JSON", so an integer literal is not limited to 64
        // bits. When it does not fit, it is a float literal: every number is a float64 at evaluation time, and the
        // checker treats both the same.
        match go_parse_int(&self.cur.value) {
            Ok(i) => {
                let t = self.next(); // eat int
                Some(ExprNode::Int { value: i, tok: t })
            }
            Err(e) => {
                if e == NumError::Range {
                    // A decimal integer which does not fit in 64 bits; ParseFloat gives the infinity on overflow
                    let f = match gofmt::go_parse_float(&self.cur.value) {
                        Ok(f) => Some(f),
                        Err(m) if m.ends_with("value out of range") => {
                            Some(if self.cur.value.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY })
                        }
                        Err(_) => None,
                    };
                    if let Some(f) = f {
                        let t = self.next(); // eat int
                        return Some(ExprNode::Float { value: f, tok: t });
                    }
                }
                let v = &self.cur.value;
                let msg =
                    format!("parsing invalid integer literal {}: {}", go_quote(v), e.message("strconv.ParseInt", v));
                self.error(msg);
                None
            }
        }
    }

    pub(super) fn parse_float(&mut self) -> Option<ExprNode> {
        match gofmt::go_parse_float(&self.cur.value) {
            Ok(f) => {
                let t = self.next(); // eat float
                Some(ExprNode::Float { value: f, tok: t })
            }
            Err(e) => {
                let msg = format!("parsing invalid float literal {}: {e}", go_quote(&self.cur.value));
                self.error(msg);
                None
            }
        }
    }

    fn parse_string(&mut self) -> ExprNode {
        let t = self.next(); // eat string
        // Strip the quotes. Go strips the first byte: the token of a string at the very start of the input includes
        // a byte order mark, which leaves invalid UTF-8 in Go and U+FFFD here.
        let b = t.value.as_bytes();
        let s = String::from_utf8_lossy(&b[1..b.len() - 1]);
        let value = s.replace("''", "'"); // unescape ''
        ExprNode::String { value, tok: t }
    }

    fn parse_primary_expr(&mut self) -> Option<ExprNode> {
        match self.cur.kind {
            TokenKind::Ident => self.parse_ident(),
            TokenKind::LeftParen => self.parse_nested_expr(),
            TokenKind::Int => self.parse_int(),
            TokenKind::Float => self.parse_float(),
            TokenKind::String => Some(self.parse_string()),
            _ => {
                self.unexpected(
                    "variable access, function call, null, bool, int, float or string",
                    &[TokenKind::Ident, TokenKind::LeftParen, TokenKind::Int, TokenKind::Float, TokenKind::String],
                );
                None
            }
        }
    }

    /// A chain of postfix operators (`a.b.c[0].*`) is read in a loop, but each operator wraps the tree so far in a
    /// new node, so the chain counts towards [`MAX_NESTING`] like recursion does.
    fn parse_postfix_op(&mut self) -> Option<ExprNode> {
        let mut ret = self.parse_primary_expr()?;
        let mut chain = 0;
        loop {
            if matches!(self.cur.kind, TokenKind::Dot | TokenKind::LeftBracket) {
                chain += 1;
                if self.depth + chain > MAX_NESTING {
                    self.too_deep();
                    return None;
                }
            }
            match self.cur.kind {
                TokenKind::Dot => {
                    self.next(); // eat '.'
                    match self.cur.kind {
                        TokenKind::Star => {
                            self.next(); // eat '*'
                            ret = ExprNode::ArrayDeref { receiver: Box::new(ret) };
                        }
                        TokenKind::Ident => {
                            let t = self.next(); // eat 'b' of 'a.b'
                            // Property names are case-insensitive: github.event and github.EVENT are the same
                            ret = ExprNode::ObjectDeref { receiver: Box::new(ret), property: go_to_lower(&t.value) };
                        }
                        _ => {
                            self.unexpected(
                                "object property dereference like 'a.b' or array element dereference like 'a.*'",
                                &[TokenKind::Ident, TokenKind::Star],
                            );
                            return None;
                        }
                    }
                }
                TokenKind::LeftBracket => {
                    self.next(); // eat '['
                    // The index is a child of the new node, as deep as the chain
                    self.depth += chain;
                    let idx = self.parse_logical_or();
                    self.depth -= chain;
                    let idx = idx?;
                    ret = ExprNode::IndexAccess { operand: Box::new(ret), index: Box::new(idx) };
                    if self.cur.kind != TokenKind::RightBracket {
                        self.unexpected("closing bracket ']' for index access", &[TokenKind::RightBracket]);
                        return None;
                    }
                    self.next(); // eat ']'
                }
                _ => return Some(ret),
            }
        }
    }

    fn parse_prefix_op(&mut self) -> Option<ExprNode> {
        if self.cur.kind != TokenKind::Not {
            return self.parse_postfix_op();
        }
        let t = self.next(); // eat '!'
        let o = self.nested(Self::parse_prefix_op)?;
        Some(ExprNode::NotOp { operand: Box::new(o), tok: t })
    }

    fn parse_compare_bin_op(&mut self) -> Option<ExprNode> {
        let l = self.parse_prefix_op()?;
        let kind = match self.cur.kind {
            TokenKind::Less => CompareOpKind::Less,
            TokenKind::LessEq => CompareOpKind::LessEq,
            TokenKind::Greater => CompareOpKind::Greater,
            TokenKind::GreaterEq => CompareOpKind::GreaterEq,
            TokenKind::Eq => CompareOpKind::Eq,
            TokenKind::NotEq => CompareOpKind::NotEq,
            _ => return Some(l),
        };
        self.next(); // eat the operator
        let r = self.nested(Self::parse_compare_bin_op)?;
        Some(ExprNode::CompareOp { kind, left: Box::new(l), right: Box::new(r) })
    }

    fn parse_logical_and(&mut self) -> Option<ExprNode> {
        let l = self.parse_compare_bin_op()?;
        if self.cur.kind != TokenKind::And {
            return Some(l);
        }
        self.next(); // eat &&
        let r = self.nested(Self::parse_logical_and)?;
        Some(ExprNode::LogicalOp { kind: LogicalOpKind::And, left: Box::new(l), right: Box::new(r) })
    }

    /// Every nested expression (in parentheses, an argument, an index) starts here, so this counts one level.
    fn parse_logical_or(&mut self) -> Option<ExprNode> {
        self.nested(Self::parse_logical_or_inner)
    }

    fn parse_logical_or_inner(&mut self) -> Option<ExprNode> {
        let l = self.parse_logical_and()?;
        if self.cur.kind != TokenKind::Or {
            return Some(l);
        }
        self.next(); // eat ||
        let r = self.parse_logical_or()?;
        Some(ExprNode::LogicalOp { kind: LogicalOpKind::Or, left: Box::new(l), right: Box::new(r) })
    }
}

/// An error of strconv.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NumError {
    Syntax,
    Range,
}

impl NumError {
    /// The message of `strconv.NumError`.
    pub(super) fn message(self, func: &str, input: &str) -> String {
        let what = match self {
            NumError::Syntax => "invalid syntax",
            NumError::Range => "value out of range",
        };
        format!("{func}: parsing {}: {what}", go_quote(input))
    }
}

/// `strconv.ParseInt(s, 0, 64)`: decimal, or hex, octal or binary with a prefix.
pub(super) fn go_parse_int(s: &str) -> Result<i64, NumError> {
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() {
        return Err(NumError::Syntax);
    }
    let lower = digits.to_ascii_lowercase();
    let (base, body) = if let Some(rest) = lower.strip_prefix("0x") {
        (16, rest.to_string())
    } else if let Some(rest) = lower.strip_prefix("0b") {
        (2, rest.to_string())
    } else if let Some(rest) = lower.strip_prefix("0o") {
        (8, rest.to_string())
    } else if lower.len() > 1 && lower.starts_with('0') {
        (8, lower[1..].to_string())
    } else {
        (10, lower)
    };
    if body.is_empty() {
        return Err(NumError::Syntax);
    }
    let mut n: u64 = 0;
    for c in body.chars() {
        let d = c.to_digit(base).ok_or(NumError::Syntax)?;
        n = n.checked_mul(u64::from(base)).and_then(|n| n.checked_add(u64::from(d))).ok_or(NumError::Range)?;
    }
    if neg {
        if n > 1 << 63 {
            return Err(NumError::Range);
        }
        Ok((n as i64).wrapping_neg())
    } else {
        i64::try_from(n).map_err(|_| NumError::Range)
    }
}
