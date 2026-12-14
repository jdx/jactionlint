//! The syntax tree of expressions (expr_ast.go).

use std::fmt;

use super::lexer::Token;

/// The kind of a comparison operator: `<`, `<=`, `>`, `>=`, `==` or `!=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareOpKind {
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Eq,
    NotEq,
}

impl CompareOpKind {
    /// Reports whether it is `==` or `!=`.
    pub fn is_equality_op(self) -> bool {
        matches!(self, CompareOpKind::Eq | CompareOpKind::NotEq)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CompareOpKind::Less => "<",
            CompareOpKind::LessEq => "<=",
            CompareOpKind::Greater => ">",
            CompareOpKind::GreaterEq => ">=",
            CompareOpKind::Eq => "==",
            CompareOpKind::NotEq => "!=",
        }
    }
}

impl fmt::Display for CompareOpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The kind of a logical operator: `&&` or `||`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalOpKind {
    And,
    Or,
}

impl LogicalOpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LogicalOpKind::And => "&&",
            LogicalOpKind::Or => "||",
        }
    }
}

impl fmt::Display for LogicalOpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A node of the syntax tree of an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprNode {
    /// A variable such as `github`. The name is in lower case: names are case-insensitive.
    Variable { name: String, tok: Token },
    /// The literal `null`.
    Null { tok: Token },
    /// The literal `true` or `false`.
    Bool { value: bool, tok: Token },
    /// An integer literal.
    Int { value: i64, tok: Token },
    /// A float literal, or an integer literal which does not fit in 64 bits.
    Float { value: f64, tok: Token },
    /// A string literal. The value has the quotes removed and the escapes `''` resolved.
    String { value: String, tok: Token },
    /// A property dereference like `foo.bar`. The property is in lower case.
    ObjectDeref { receiver: Box<ExprNode>, property: String },
    /// An object filter like `foo.*`.
    ArrayDeref { receiver: Box<ExprNode> },
    /// An index access like `foo[0]` or `foo['bar']`.
    IndexAccess { operand: Box<ExprNode>, index: Box<ExprNode> },
    /// The operator `!`.
    NotOp { operand: Box<ExprNode>, tok: Token },
    /// A comparison.
    CompareOp { kind: CompareOpKind, left: Box<ExprNode>, right: Box<ExprNode> },
    /// `&&` or `||`.
    LogicalOp { kind: LogicalOpKind, left: Box<ExprNode>, right: Box<ExprNode> },
    /// A call of a built-in function. The callee is as written, in its case.
    FuncCall { callee: String, args: Vec<ExprNode>, tok: Token },
}

impl ExprNode {
    /// The first token of the node, which gives its position.
    pub fn token(&self) -> &Token {
        match self {
            ExprNode::Variable { tok, .. }
            | ExprNode::Null { tok }
            | ExprNode::Bool { tok, .. }
            | ExprNode::Int { tok, .. }
            | ExprNode::Float { tok, .. }
            | ExprNode::String { tok, .. }
            | ExprNode::NotOp { tok, .. }
            | ExprNode::FuncCall { tok, .. } => tok,
            ExprNode::ObjectDeref { receiver, .. } | ExprNode::ArrayDeref { receiver } => receiver.token(),
            ExprNode::IndexAccess { operand, .. } => operand.token(),
            ExprNode::CompareOp { left, .. } | ExprNode::LogicalOp { left, .. } => left.token(),
        }
    }
}

fn visit<'a>(n: &'a ExprNode, p: Option<&'a ExprNode>, f: &mut impl FnMut(&'a ExprNode, Option<&'a ExprNode>, bool)) {
    f(n, p, true);
    match n {
        ExprNode::ObjectDeref { receiver, .. } | ExprNode::ArrayDeref { receiver } => visit(receiver, Some(n), f),
        ExprNode::IndexAccess { operand, index } => {
            // The index is visited before the operand, which the untrusted input checker needs
            visit(index, Some(n), f);
            visit(operand, Some(n), f);
        }
        ExprNode::NotOp { operand, .. } => visit(operand, Some(n), f),
        ExprNode::CompareOp { left, right, .. } | ExprNode::LogicalOp { left, right, .. } => {
            visit(left, Some(n), f);
            visit(right, Some(n), f);
        }
        ExprNode::FuncCall { args, .. } => {
            for a in args {
                visit(a, Some(n), f);
            }
        }
        _ => {}
    }
    f(n, p, false);
}

/// Visits the syntax tree depth first (`VisitExprNode`). The function is called twice for each node: with
/// `entering` true before its children and false after them. The parent of the root is `None`.
pub fn visit_expr_node<'a>(n: &'a ExprNode, mut f: impl FnMut(&'a ExprNode, Option<&'a ExprNode>, bool)) {
    visit(n, None, &mut f);
}
