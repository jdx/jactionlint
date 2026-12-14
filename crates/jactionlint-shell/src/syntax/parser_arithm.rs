// Ported from syntax/parser_arithm.go of mvdan.cc/sh v3.14.1.
// Copyright (c) 2016, Daniel Martí <mvdan@mvdan.cc>. BSD-3-Clause, see LICENSE-mvdan-sh in this crate.

//! The parser of arithmetic expressions. The function names are those of Bash's expr.c, as in mvdan.cc/sh.

use super::lexer::rune_of;
use super::nodes::{ArithmExpr, BinaryArithm, ParamExp, ParenArithm, Pos, UnaryArithm, Word, WordPart, valid_name};
use super::parser::{NESTING_CHAIN, NESTING_LEVEL, Parser, Quote, q, qt};
use super::tokens::{BinAritOperator, Token, UnAritOperator};

impl<'a> Parser<'a> {
    /// arithmExpr parses an arithmetic expression. With `compact` (for `let`), spaces end it.
    pub(crate) fn arithm_expr(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.nested(NESTING_LEVEL, |p| p.arithm_expr_comma(compact))
    }

    fn arithm_expr_comma(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_assign, &[BinAritOperator::Comma])
    }

    fn arithm_expr_assign(&mut self, compact: bool) -> Option<ArithmExpr> {
        // Assign is different from the other binary operators because it's right-associative and needs to check
        // that it's placed after a name
        let value = self.arithm_expr_ternary(compact);
        let op = match BinAritOperator::from_token(self.tok) {
            Some(
                op @ (BinAritOperator::AddAssgn
                | BinAritOperator::SubAssgn
                | BinAritOperator::MulAssgn
                | BinAritOperator::QuoAssgn
                | BinAritOperator::RemAssgn
                | BinAritOperator::AndAssgn
                | BinAritOperator::OrAssgn
                | BinAritOperator::XorAssgn
                | BinAritOperator::ShlAssgn
                | BinAritOperator::ShrAssgn
                | BinAritOperator::Assgn),
            ) => op,
            _ => return value,
        };
        if compact && self.spaced {
            return value;
        }
        if !is_arith_name(value.as_ref()) {
            let text = format!("{} must follow a name", qt(self.tok));
            self.pos_err(self.pos, text);
        }
        let pos = self.pos;
        let tok = self.tok;
        self.next_arith_op(compact);
        let y = self.nested(NESTING_CHAIN, |p| p.arithm_expr_assign(compact));
        if y.is_none() {
            self.follow_err_exp_tok(pos, tok);
        }
        Some(ArithmExpr::BinaryArithm(Box::new(BinaryArithm {
            op_pos: pos,
            op,
            x: value.unwrap_or_default(),
            y: y.unwrap_or_default(),
        })))
    }

    fn arithm_expr_ternary(&mut self, compact: bool) -> Option<ArithmExpr> {
        let value = self.arithm_expr_lor(compact);
        if self.tok != Token::Quest || (compact && self.spaced) {
            return value;
        }
        if value.is_none() {
            self.cur_err(format!("{} must follow an expression", qt(self.tok)));
        }
        let quest_pos = self.pos;
        self.next_arith_op(compact);
        if self.tok == Token::Colon {
            self.follow_err_exp_tok(quest_pos, Token::Quest);
        }
        let true_expr = self.arithm_expr(compact);
        if true_expr.is_none() {
            self.follow_err_exp_tok(quest_pos, Token::Quest);
        }
        if self.tok != Token::Colon {
            let text = format!("ternary operator missing {} after {}", qt(Token::Colon), qt(Token::Quest));
            self.pos_err(quest_pos, text);
        }
        let colon_pos = self.pos;
        self.next_arith_op(compact);
        let false_expr = self.nested(NESTING_CHAIN, |p| p.arithm_expr_ternary(compact));
        if false_expr.is_none() {
            self.follow_err_exp_tok(colon_pos, Token::Colon);
        }
        Some(ArithmExpr::BinaryArithm(Box::new(BinaryArithm {
            op_pos: quest_pos,
            op: BinAritOperator::TernQuest,
            x: value.unwrap_or_default(),
            y: ArithmExpr::BinaryArithm(Box::new(BinaryArithm {
                op_pos: colon_pos,
                op: BinAritOperator::TernColon,
                x: true_expr.unwrap_or_default(),
                y: false_expr.unwrap_or_default(),
            })),
        })))
    }

    fn arithm_expr_lor(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_land, &[BinAritOperator::OrArit, BinAritOperator::XorBool])
    }

    fn arithm_expr_land(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_bor, &[BinAritOperator::AndArit])
    }

    fn arithm_expr_bor(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_bxor, &[BinAritOperator::Or])
    }

    fn arithm_expr_bxor(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_band, &[BinAritOperator::Xor])
    }

    fn arithm_expr_band(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_equality, &[BinAritOperator::And])
    }

    fn arithm_expr_equality(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_comparison, &[BinAritOperator::Eql, BinAritOperator::Neq])
    }

    fn arithm_expr_comparison(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(
            compact,
            Parser::arithm_expr_shift,
            &[BinAritOperator::Lss, BinAritOperator::Gtr, BinAritOperator::Leq, BinAritOperator::Geq],
        )
    }

    fn arithm_expr_shift(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(compact, Parser::arithm_expr_addition, &[BinAritOperator::Shl, BinAritOperator::Shr])
    }

    fn arithm_expr_addition(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(
            compact,
            Parser::arithm_expr_multiplication,
            &[BinAritOperator::Add, BinAritOperator::Sub],
        )
    }

    fn arithm_expr_multiplication(&mut self, compact: bool) -> Option<ArithmExpr> {
        self.arithm_expr_binary(
            compact,
            Parser::arithm_expr_power,
            &[BinAritOperator::Mul, BinAritOperator::Quo, BinAritOperator::Rem],
        )
    }

    fn arithm_expr_power(&mut self, compact: bool) -> Option<ArithmExpr> {
        // Power is different from the other binary operators because it's right-associative
        let value = self.arithm_expr_unary(compact);
        if self.tok != Token::Power || (compact && self.spaced) {
            return value;
        }
        if value.is_none() {
            self.cur_err(format!("{} must follow an expression", qt(self.tok)));
        }
        let op = self.tok;
        let pos = self.pos;
        self.next_arith_op(compact);
        let y = self.nested(NESTING_CHAIN, |p| p.arithm_expr_power(compact));
        if y.is_none() {
            self.follow_err_exp_tok(pos, op);
        }
        Some(ArithmExpr::BinaryArithm(Box::new(BinaryArithm {
            op_pos: pos,
            op: BinAritOperator::Pow,
            x: value.unwrap_or_default(),
            y: y.unwrap_or_default(),
        })))
    }

    fn arithm_expr_unary(&mut self, compact: bool) -> Option<ArithmExpr> {
        if !compact {
            self.got(Token::Newl);
        }
        if let Some(
            op @ (UnAritOperator::Not | UnAritOperator::BitNegation | UnAritOperator::Plus | UnAritOperator::Minus),
        ) = UnAritOperator::from_token(self.tok)
        {
            let op_pos = self.pos;
            self.next_arith_op(compact);
            let x = self.nested(NESTING_CHAIN, |p| p.arithm_expr_unary(compact));
            if x.is_none() {
                self.follow_err_exp(op_pos, q(op.as_str()));
            }
            return Some(ArithmExpr::UnaryArithm(Box::new(UnaryArithm {
                op_pos,
                op,
                post: false,
                x: x.unwrap_or_default(),
            })));
        }
        self.arithm_expr_value(compact)
    }

    fn arithm_expr_value(&mut self, compact: bool) -> Option<ArithmExpr> {
        let x = match self.tok {
            Token::AddAdd | Token::SubSub => {
                let op_pos = self.pos;
                let op = if self.tok == Token::AddAdd { UnAritOperator::Inc } else { UnAritOperator::Dec };
                self.next_arith(compact);
                if self.tok != Token::LitWord {
                    self.follow_err(op_pos, q(op.as_str()), "a literal".to_string());
                }
                let x = self.nested(NESTING_CHAIN, |p| p.arithm_expr_value(compact));
                return Some(ArithmExpr::UnaryArithm(Box::new(UnaryArithm {
                    op_pos,
                    op,
                    post: false,
                    x: x.unwrap_or_default(),
                })));
            }
            Token::LeftParen => {
                let lparen = self.pos;
                self.next_arith_op(compact);
                let x = self.follow_arithm(Token::LeftParen, lparen);
                let rparen = self.matched(lparen, Token::LeftParen, Token::RightParen);
                if self.quote == Quote::PARAM_EXP_ARITHM && self.tok == Token::LitWord {
                    self.lang_err(lparen, "zsh", "subscript flags".to_string());
                }
                ArithmExpr::ParenArithm(Box::new(ParenArithm { lparen, rparen, x: x.unwrap_or_default() }))
            }
            Token::LeftBrack => {
                self.cur_err(format!("{} must follow a name like a[i]", qt(self.tok)));
                ArithmExpr::default()
            }
            Token::Colon => {
                let text = format!("ternary operator missing {} before {}", qt(Token::Quest), qt(Token::Colon));
                self.cur_err(text);
                ArithmExpr::default()
            }
            Token::LitWord => {
                let l = self.lit(self.pos, self.val.clone());
                self.next();
                if self.tok != Token::LeftBrack {
                    ArithmExpr::Word(Parser::word_one(WordPart::Lit(l)))
                } else {
                    let index = self.either_index();
                    let pe = ParamExp { short: true, param: Some(l), index, ..Default::default() };
                    ArithmExpr::Word(Parser::word_one(WordPart::ParamExp(Box::new(pe))))
                }
            }
            tok => {
                if tok == Token::BckQuote && self.quote == Quote::ARITHM_EXPR_LET && self.open_bquotes > 0 {
                    return None;
                }
                ArithmExpr::Word(self.get_word()?)
            }
        };

        if compact && self.spaced {
            return Some(x);
        }
        if !compact {
            self.got(Token::Newl);
        }

        if self.tok == Token::AddAdd || self.tok == Token::SubSub {
            if !is_arith_name(Some(&x)) {
                self.cur_err(format!("{} must follow a name", qt(self.tok)));
            }
            let op = if self.tok == Token::AddAdd { UnAritOperator::Inc } else { UnAritOperator::Dec };
            let u = UnaryArithm { op_pos: self.pos, op, post: true, x };
            self.next_arith(compact);
            return Some(ArithmExpr::UnaryArithm(Box::new(u)));
        }
        Some(x)
    }

    /// nextArith consumes a token. It returns true if compact and the token was followed by spaces.
    fn next_arith(&mut self, compact: bool) -> bool {
        self.next();
        if compact && self.spaced {
            return true;
        }
        if !compact {
            self.got(Token::Newl);
        }
        false
    }

    fn next_arith_op(&mut self, compact: bool) {
        let pos = self.pos;
        let tok = self.tok;
        if self.next_arith(compact) {
            self.follow_err_exp_tok(pos, tok);
        }
    }

    /// arithmExprBinary is used for all left-associative binary operators.
    fn arithm_expr_binary(
        &mut self,
        compact: bool,
        next_op: fn(&mut Parser<'a>, bool) -> Option<ArithmExpr>,
        operators: &[BinAritOperator],
    ) -> Option<ArithmExpr> {
        self.nested(0, |p| p.arithm_expr_binary_nested(compact, next_op, operators))
    }

    fn arithm_expr_binary_nested(
        &mut self,
        compact: bool,
        next_op: fn(&mut Parser<'a>, bool) -> Option<ArithmExpr>,
        operators: &[BinAritOperator],
    ) -> Option<ArithmExpr> {
        let mut value = next_op(self, compact);
        loop {
            let found = operators.iter().copied().find(|op| self.tok == op.token());
            let Some(found) = found else {
                return value;
            };
            if compact && self.spaced {
                return value;
            }
            if value.is_none() {
                self.cur_err(format!("{} must follow an expression", qt(self.tok)));
            }
            if !self.deeper(NESTING_CHAIN) {
                return value;
            }
            let pos = self.pos;
            self.next_arith_op(compact);
            let y = next_op(self, compact);
            if y.is_none() {
                self.follow_err_exp(pos, q(found.as_str()));
            }
            value = Some(ArithmExpr::BinaryArithm(Box::new(BinaryArithm {
                op_pos: pos,
                op: found,
                x: value.unwrap_or_default(),
                y: y.unwrap_or_default(),
            })));
        }
    }

    pub(crate) fn follow_arithm(&mut self, ftok: Token, fpos: Pos) -> Option<ArithmExpr> {
        let x = self.arithm_expr(false);
        if x.is_none() {
            self.follow_err_exp_tok(fpos, ftok);
        }
        x
    }

    fn follow_err_exp_tok(&mut self, pos: Pos, tok: Token) {
        self.follow_err_exp(pos, qt(tok));
    }

    fn peek_arithm_end(&self) -> bool {
        self.tok == Token::RightParen && self.r == rune_of(')')
    }

    pub(crate) fn arithm_matching_err(&mut self, pos: Pos, left: Token, right: Token) {
        match self.tok {
            Token::Lit | Token::LitWord => {
                let text = format!("not a valid arithmetic operator: {}", q(&self.val));
                self.cur_err(text);
            }
            Token::LeftBrack => {
                self.cur_err(format!("{} must follow a name like a[i]", qt(Token::LeftBrack)));
            }
            Token::Colon => {
                let text = format!("ternary operator missing {} before {}", qt(Token::Quest), qt(Token::Colon));
                self.cur_err(text);
            }
            Token::RightParen | Token::Eof => self.matching_err(pos, left, right),
            Token::Period => self.lang_err(self.pos, "zsh", "floating point arithmetic".to_string()),
            _ => {
                if self.quote.intersects(Quote::ALL_ARITHM_EXPR) {
                    self.cur_err(format!("not a valid arithmetic operator: {}", qt(self.tok)));
                }
                self.matching_err(pos, left, right);
            }
        }
    }

    pub(crate) fn matched_arithm(&mut self, lpos: Pos, left: Token, right: Token) {
        if !self.got(right) {
            self.arithm_matching_err(lpos, left, right);
        }
    }

    pub(crate) fn arithm_end(&mut self, ltok: Token, lpos: Pos, old: super::parser::SaveState) -> Pos {
        if !self.peek_arithm_end() {
            self.arithm_matching_err(lpos, ltok, Token::DblRightParen);
        }
        self.rune();
        self.post_nested(old);
        let pos = self.pos;
        self.next();
        pos
    }
}

/// isArithName: whether the expression is a name, or `a[i]`, as the left side of an assignment.
fn is_arith_name(left: Option<&ArithmExpr>) -> bool {
    let Some(ArithmExpr::Word(Word { parts })) = left else {
        return false;
    };
    match parts.as_slice() {
        [WordPart::Lit(l)] => valid_name(&l.value),
        [WordPart::ParamExp(pe)] => pe.naked_index(),
        _ => false,
    }
}
