//! Iterative Pratt expression parser + postfix chains + primaries (O(1) stack on long chains).
use super::{Frame, Parser, is_ident_token, is_non_primary_keyword};
use crate::{Rule, Token};

/// Left/right binding powers matching `tree-sitter-telora/grammar.js`.
/// Returns `(rule, left_bp, right_bp)` for left-associative binary ops.
fn infix_bp(tok: Token) -> Option<(Rule, u8, u8)> {
    Some(match tok {
        Token::Pipe => (Rule::PipelineExpr, 2, 3),
        Token::OrOr => (Rule::BinaryExpr, 4, 5),
        Token::AndAnd => (Rule::BinaryExpr, 6, 7),
        Token::Less
        | Token::LessEqual
        | Token::Greater
        | Token::GreaterEqual
        | Token::EqualEqual
        | Token::BangEqual => (Rule::BinaryExpr, 8, 9),
        Token::StructUpdate => (Rule::BinaryExpr, 9, 10),
        Token::BitOr => (Rule::BinaryExpr, 10, 11),
        Token::BitXor => (Rule::BinaryExpr, 11, 12),
        Token::BitAnd => (Rule::BinaryExpr, 12, 13),
        Token::Plus | Token::Minus => (Rule::BinaryExpr, 14, 15),
        Token::Star | Token::Slash | Token::Percent => (Rule::BinaryExpr, 16, 17),
        _ => return None,
    })
}

impl Parser<'_> {
    pub(crate) fn step_expr(&mut self, frame: Frame) {
        match frame {
            Frame::Expr { min_bp } => {
                // Unary prefix `-` / `!` (bp = 18)
                if matches!(self.current(), Token::Minus | Token::Bang) {
                    let cp = self.builder.start(Rule::UnaryExpr);
                    self.bump();
                    self.stack.push(Frame::ExprContinue {
                        cp,
                        min_bp,
                        prev_was_splice: false,
                    });
                    self.stack.push(Frame::UnaryDone);
                    self.stack.push(Frame::Expr { min_bp: 18 });
                    return;
                }
                let cp = self.builder.checkpoint();
                let prev_was_splice = self.current() == Token::Dollar;
                self.stack.push(Frame::ExprContinue {
                    cp,
                    min_bp,
                    prev_was_splice,
                });
                self.start_primary();
            }
            Frame::ExprContinue {
                mut cp,
                min_bp,
                mut prev_was_splice,
            } => {
                // Tight iterative loop for postfix chains and same/higher-precedence left-assoc ops.
                loop {
                    let tok = self.current();

                    // Splice path `$(e)::ident` (bp 21)
                    if prev_was_splice && tok == Token::DoubleColon && min_bp <= 21 {
                        cp = self.builder.start_at(cp, Rule::SplicePathExpr);
                        self.bump(); // ::
                        self.expect_ident();
                        self.builder.finish();
                        prev_was_splice = false;
                        continue;
                    }

                    // Associated path `Type(Args)::ident` (bp 21)
                    if !prev_was_splice && tok == Token::DoubleColon && min_bp <= 21 {
                        cp = self.builder.start_at(cp, Rule::AssociatedPathExpr);
                        self.bump(); // ::
                        self.expect_ident();
                        self.builder.finish();
                        continue;
                    }

                    // Propagate `?` (bp 30)
                    if tok == Token::Question && min_bp <= 30 {
                        cp = self.builder.start_at(cp, Rule::PropagateExpr);
                        self.bump();
                        self.builder.finish();
                        prev_was_splice = false;
                        continue;
                    }

                    // Call `expr(args)` (bp 28)
                    if tok == Token::LParen && min_bp <= 28 {
                        cp = self.builder.start_at(cp, Rule::CallExpr);
                        self.builder.start(Rule::Arguments);
                        self.bump();
                        self.stack.push(Frame::ExprContinue {
                            cp,
                            min_bp,
                            prev_was_splice: false,
                        });
                        self.stack.push(Frame::CallDone);
                        self.stack.push(Frame::ArgsList {
                            first: true,
                            allow_splice_spread: true,
                            close: Token::RParen,
                        });
                        return;
                    }

                    // Type apply `expr@[...]` (bp 26)
                    if tok == Token::At && self.nth(1) == Token::LBracket && min_bp <= 26 {
                        cp = self.builder.start_at(cp, Rule::TypeApplyExpr);
                        self.bump(); // @
                        self.builder.start(Rule::TypeArguments);
                        self.bump(); // [
                        self.stack.push(Frame::ExprContinue {
                            cp,
                            min_bp,
                            prev_was_splice: false,
                        });
                        self.stack.push(Frame::TypeApplyDone);
                        self.stack.push(Frame::TypeArgsList { first: true });
                        return;
                    }

                    // Index `expr[idx]` (bp 24)
                    if tok == Token::LBracket && min_bp <= 24 {
                        cp = self.builder.start_at(cp, Rule::IndexExpr);
                        self.bump(); // [
                        self.stack.push(Frame::ExprContinue {
                            cp,
                            min_bp,
                            prev_was_splice: false,
                        });
                        self.stack.push(Frame::IndexDone);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                        return;
                    }

                    // Section `expr\(...)` (bp 22)
                    if tok == Token::SectionLParen && min_bp <= 22 {
                        cp = self.builder.start_at(cp, Rule::SectionExpr);
                        self.builder.start(Rule::SectionArguments);
                        self.bump(); // \(
                        self.stack.push(Frame::ExprContinue {
                            cp,
                            min_bp,
                            prev_was_splice: false,
                        });
                        self.stack.push(Frame::SectionDone);
                        self.stack.push(Frame::SectionArgsList { first: true });
                        return;
                    }

                    // Dot postfix `expr.<suffix>` (bp 20)
                    if tok == Token::Dot && min_bp <= 20 {
                        cp = self.builder.start_at(cp, Rule::DotPostfixExpr);
                        self.bump(); // .
                        self.stack.push(Frame::ExprContinue {
                            cp,
                            min_bp,
                            prev_was_splice: false,
                        });
                        self.stack.push(Frame::DotSuffix);
                        return;
                    }

                    // Binary / pipeline operators
                    if let Some((rule, lbp, rbp)) = infix_bp(tok)
                        && lbp >= min_bp
                    {
                        cp = self.builder.start_at(cp, rule);
                        self.bump();
                        self.stack.push(Frame::BinaryRhsDone {
                            outer_cp: cp,
                            min_bp,
                        });
                        self.stack.push(Frame::Expr { min_bp: rbp });
                        return;
                    }

                    break;
                }
            }
            Frame::BinaryRhsDone { outer_cp, min_bp } => {
                self.builder.finish(); // BinaryExpr / PipelineExpr
                self.stack.push(Frame::ExprContinue {
                    cp: outer_cp,
                    min_bp,
                    prev_was_splice: false,
                });
            }
            Frame::UnaryDone => {
                self.builder.finish(); // UnaryExpr
            }
            Frame::CallDone => {
                self.builder.finish(); // CallExpr
            }
            Frame::TypeApplyDone => {
                self.builder.finish(); // TypeApplyExpr
            }
            Frame::IndexDone => {
                self.expect(Token::RBracket);
                self.builder.finish(); // IndexExpr
            }
            Frame::SectionDone => {
                self.builder.finish(); // SectionExpr
            }
            Frame::DotSuffix => match self.current() {
                Token::Int => {
                    // Tree-sitter omits Rule::IntExpr wrapper inside ProjectionSuffix.
                    self.builder.start(Rule::ProjectionSuffix);
                    self.bump();
                    self.builder.finish(); // ProjectionSuffix
                    self.builder.finish(); // DotPostfixExpr
                }
                Token::Type => {
                    self.builder.start(Rule::MetadataSuffix);
                    self.bump();
                    self.builder.finish(); // MetadataSuffix
                    self.builder.finish(); // DotPostfixExpr
                }
                tok if is_ident_token(tok) => {
                    if self.nth(1) == Token::Bang && self.nth(2) == Token::LParen {
                        self.builder.start(Rule::PostfixIntrinsicSuffix);
                        self.bump_ident(); // ident
                        self.bump(); // !
                        self.builder.start(Rule::Arguments);
                        self.bump(); // (
                        self.stack.push(Frame::Finish); // DotPostfixExpr
                        self.stack.push(Frame::Finish); // PostfixIntrinsicSuffix
                        self.stack.push(Frame::ArgsList {
                            first: true,
                            allow_splice_spread: true,
                            close: Token::RParen,
                        });
                    } else if self.nth(1) == Token::LParen {
                        self.builder.start(Rule::MethodCallSuffix);
                        self.bump_ident(); // ident
                        self.builder.start(Rule::Arguments);
                        self.bump(); // (
                        self.stack.push(Frame::Finish); // DotPostfixExpr
                        self.stack.push(Frame::Finish); // MethodCallSuffix
                        self.stack.push(Frame::ArgsList {
                            first: true,
                            allow_splice_spread: true,
                            close: Token::RParen,
                        });
                    } else if self.nth(1) == Token::At
                        && self.nth(2) == Token::LBracket
                        && self.dot_ident_is_generic_method_call()
                    {
                        self.builder.start(Rule::MethodCallSuffix);
                        self.bump_ident(); // ident
                        self.bump(); // @
                        self.builder.start(Rule::TypeArguments);
                        self.bump(); // [
                        self.stack.push(Frame::Finish); // DotPostfixExpr
                        self.stack.push(Frame::MethodCallAfterTypeArgs);
                        self.stack.push(Frame::TypeArgsList { first: true });
                    } else {
                        self.builder.start(Rule::ProjectionSuffix);
                        self.bump_ident();
                        self.builder.finish(); // ProjectionSuffix
                        self.builder.finish(); // DotPostfixExpr
                    }
                }
                Token::LBrace => {
                    self.builder.start(Rule::FieldProjectionSuffix);
                    self.bump(); // {
                    self.stack.push(Frame::Finish); // DotPostfixExpr
                    self.stack.push(Frame::FieldProjEntries { first: true });
                }
                Token::Dollar => {
                    self.builder.start(Rule::SpliceExpr);
                    self.bump(); // $
                    self.stack.push(Frame::Finish); // DotPostfixExpr
                    self.stack.push(Frame::SpliceAfterDollar);
                }
                _ => {
                    self.err_here("expected member after '.'");
                    self.builder.finish(); // DotPostfixExpr
                }
            },
            Frame::MethodCallAfterTypeArgs => {
                self.builder.start(Rule::Arguments);
                self.expect(Token::LParen);
                self.stack.push(Frame::Finish); // MethodCallSuffix
                self.stack.push(Frame::ArgsList {
                    first: true,
                    allow_splice_spread: true,
                    close: Token::RParen,
                });
            }
            Frame::FieldProjEntries { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // FieldProjectionSuffix
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected '}'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or '}'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RBrace) {
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::FieldProjectionEntry);
                self.expect_ident();
                if self.eat(Token::As) {
                    self.expect_ident();
                }
                self.builder.finish();
                self.stack.push(Frame::FieldProjEntries { first: false });
            }
            Frame::ArgsList {
                first,
                allow_splice_spread,
                close,
            } => {
                if self.eat(close) {
                    self.builder.finish();
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected ')'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    if matches!(self.current(), Token::RParen | Token::RBracket | Token::RBrace) {
                        self.err_here(format!(
                            "invalid syntax, expected {}",
                            super::token_label(close)
                        ));
                    } else {
                        self.err_here("invalid syntax, expected ',' or ')'");
                    }
                    self.builder.finish();
                    return;
                }
                if self.eat(close) {
                    self.builder.finish();
                    return;
                }
                self.stack.push(Frame::ArgsList {
                    first: false,
                    allow_splice_spread,
                    close,
                });
                if allow_splice_spread && self.at(Token::Dollar) && self.nth(1) == Token::LParen && self.nth(2) == Token::Ellipsis {
                    self.builder.start(Rule::SpliceSpreadExpr);
                    self.bump(); // $
                    self.bump(); // (
                    self.bump(); // ...
                    self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
            }
            Frame::SectionArgsList { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish(); // SectionArguments
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected ')'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or ')'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RParen) {
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::Argument);
                self.stack.push(Frame::SectionArgsList { first: false });
                if matches!(self.current(), Token::Placeholder | Token::IndexedPlaceholder) {
                    self.bump();
                    self.builder.finish(); // Argument
                } else {
                    self.stack.push(Frame::Finish); // Argument
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
            }
            Frame::TypeArgsList { first } => {
                if self.eat(Token::RBracket) {
                    self.builder.finish(); // TypeArguments
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected ']'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or ']'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RBracket) {
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::TypeArgument);
                self.stack.push(Frame::TypeArgsList { first: false });
                if self.eat(Token::Placeholder) {
                    self.builder.finish(); // TypeArgument
                } else {
                    self.stack.push(Frame::Finish); // TypeArgument
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
            }
            Frame::ArrayItems { first, close } => {
                if self.eat(close) {
                    self.builder.finish();
                    return;
                }
                if self.eof() {
                    let msg = if close == Token::RParen {
                        "invalid syntax, expected one of: ',', ')'"
                    } else {
                        "invalid syntax, expected ']'"
                    };
                    self.err_here(msg);
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    let msg = if close == Token::RParen {
                        "invalid syntax, expected one of: ',', ')'"
                    } else {
                        "invalid syntax, expected ']'"
                    };
                    self.err_here(msg);
                    self.builder.finish();
                    return;
                }
                if self.eat(close) {
                    self.builder.finish();
                    return;
                }
                self.stack.push(Frame::ArrayItems { first: false, close });
                if self.at(Token::Ellipsis) {
                    self.builder.start(Rule::SpreadExpr);
                    self.bump();
                    self.stack.push(Frame::ArrayItemDone);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else if self.at(Token::Dollar)
                    && self.nth(1) == Token::LParen
                    && self.nth(2) == Token::Ellipsis
                {
                    self.builder.start(Rule::SpliceSpreadExpr);
                    self.bump(); // $
                    self.bump(); // (
                    self.bump(); // ...
                    self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
            }
            Frame::ArrayItemDone => {
                self.builder.finish();
            }
            Frame::DictItems { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // DictExpr
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected '}'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or '}'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RBrace) {
                    self.builder.finish();
                    return;
                }
                self.stack.push(Frame::DictItems { first: false });
                if self.at(Token::Ellipsis) {
                    self.builder.start(Rule::SpreadExpr);
                    self.bump();
                    self.stack.push(Frame::Finish);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else if self.at(Token::Dollar)
                    && self.nth(1) == Token::LParen
                    && self.nth(2) == Token::Ellipsis
                {
                    self.builder.start(Rule::SpliceSpreadExpr);
                    self.bump(); // $
                    self.bump(); // (
                    self.bump(); // ...
                    self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.builder.start(Rule::DictField);
                    self.step_expr(Frame::DictFieldAfterDecorators);
                }
            }
            Frame::DictFieldAfterDecorators => {
                if self.at(Token::At) {
                    self.builder.start(Rule::Decorator);
                    self.bump();
                    self.stack.push(Frame::DictFieldAfterDecorators);
                    self.stack.push(Frame::DecoratorAfterAt);
                    return;
                }
                if self.at_ident() {
                    self.bump_ident();
                    if self.eat(Token::Colon) {
                        self.stack.push(Frame::DictFieldAfterColon);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                    } else {
                        // Shorthand `{ name }`
                        self.builder.finish(); // DictField
                    }
                } else if self.at(Token::StringStart)
                    || self.at(Token::RawStringStart)
                    || self.at(Token::MultiStringStart)
                    || self.at(Token::MultiRawStringStart)
                {
                    self.stack.push(Frame::DictFieldAfterStringKey);
                    self.stack.push(Frame::StringLiteral);
                } else if self.at(Token::Dollar) && self.nth(1) == Token::LParen {
                    self.stack.push(Frame::DictFieldAfterStringKey);
                    self.builder.start(Rule::SpliceExpr);
                    self.bump(); // $
                    self.stack.push(Frame::SpliceAfterDollar);
                } else {
                    self.err_here("invalid syntax, expected dict field name");
                    self.builder.finish();
                }
            }
            Frame::DictFieldAfterStringKey => {
                self.expect(Token::Colon);
                self.stack.push(Frame::DictFieldAfterColon);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Frame::DictFieldAfterColon => {
                self.builder.finish(); // DictField
            }
            Frame::Block => {
                self.builder.start(Rule::Block);
                if self.expect(Token::LBrace) {
                    self.stack.push(Frame::BlockAfterLBrace);
                } else {
                    self.builder.finish();
                }
            }
            Frame::BlockAfterLBrace => {
                self.builder.start(Rule::Body);
                self.stack.push(Frame::CloseBlockRBrace);
                self.stack.push(Frame::Finish); // Body
                self.stack.push(Frame::Body {
                    is_module: false,
                    stop_at_rbrace: true,
                });
            }
            Frame::CloseBlockRBrace => {
                self.expect(Token::RBrace);
                self.builder.finish(); // Block
            }
            Frame::ClosureAfterParams => {
                if self.eat(Token::Arrow) {
                    self.stack.push(Frame::ClosureAfterArrow);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.step_expr(Frame::ClosureAfterArrow);
                }
            }
            Frame::ClosureAfterArrow => {
                self.stack.push(Frame::Finish); // Closure
                self.stack.push(Frame::Block);
            }
            Frame::ParamsList { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish(); // Parameters
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected ')'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or ')'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RParen) {
                    self.builder.finish();
                    return;
                }
                if self.at(Token::Dollar)
                    && self.nth(1) == Token::LParen
                    && self.nth(2) == Token::Ellipsis
                {
                    self.stack.push(Frame::ParamsList { first: false });
                    self.builder.start(Rule::SpliceSpreadExpr);
                    self.bump(); // $
                    self.bump(); // (
                    self.bump(); // ...
                    self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else if self.at(Token::Dollar) && self.nth(1) == Token::LParen {
                    self.builder.start(Rule::Parameter);
                    self.stack.push(Frame::ParamsList { first: false });
                    self.stack.push(Frame::ParamAfterSpliceName);
                    self.builder.start(Rule::SpliceExpr);
                    self.bump(); // $
                    self.stack.push(Frame::SpliceAfterDollar);
                } else {
                    self.builder.start(Rule::Parameter);
                    if !self.eat(Token::Placeholder) {
                        self.expect_ident();
                    }
                    self.stack.push(Frame::ParamsList { first: false });
                    if self.eat(Token::Colon) {
                        self.stack.push(Frame::ParamAfterName);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                    } else {
                        self.builder.finish(); // Parameter
                    }
                }
            }
            Frame::ParamAfterSpliceName => {
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::ParamAfterName);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.builder.finish(); // Parameter
                }
            }
            Frame::ParamAfterName => {
                self.builder.finish(); // Parameter
            }
            Frame::IfAfterCond => {
                self.stack.push(Frame::IfAfterThen);
                self.stack.push(Frame::Block);
            }
            Frame::IfAfterThen => {
                self.expect(Token::Else);
                self.stack.push(Frame::Finish); // IfExpr
                self.stack.push(Frame::CtrlBlock);
            }
            Frame::IfLetAfterEq => {
                self.expect(Token::Equal);
                self.stack.push(Frame::IfLetAfterCond);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Frame::IfLetAfterCond => {
                self.stack.push(Frame::IfLetAfterThen);
                self.stack.push(Frame::Block);
            }
            Frame::IfLetAfterThen => {
                self.expect(Token::Else);
                self.stack.push(Frame::Finish); // IfLetExpr
                self.stack.push(Frame::CtrlBlock);
            }
            Frame::CtrlBlock => match self.current() {
                Token::If if self.nth(1) == Token::Let => {
                    self.builder.start(Rule::IfLetExpr);
                    self.bump(); // if
                    self.bump(); // let
                    self.stack.push(Frame::IfLetAfterEq);
                    self.stack.push(Frame::Pattern);
                }
                Token::If => {
                    self.builder.start(Rule::IfExpr);
                    self.bump(); // if
                    self.stack.push(Frame::IfAfterCond);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
                Token::Match => {
                    self.builder.start(Rule::MatchExpr);
                    self.bump(); // match
                    self.stack.push(Frame::MatchAfterScrutinee);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
                Token::Return => {
                    self.builder.start(Rule::ReturnExpr);
                    self.bump(); // return
                    self.stack.push(Frame::ReturnAfterExpr);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
                _ => self.step_expr(Frame::Block),
            },
            Frame::MatchAfterScrutinee => {
                self.expect(Token::LBrace);
                self.stack.push(Frame::MatchArms { first: true });
            }
            Frame::MatchArms { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // MatchExpr
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected '}'");
                    self.builder.finish();
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or '}'");
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::RBrace) {
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::MatchArm);
                self.stack.push(Frame::MatchArms { first: false });
                self.stack.push(Frame::MatchArmAfterPat);
                self.stack.push(Frame::Pattern);
            }
            Frame::MatchArmAfterPat => {
                if self.eat(Token::If) {
                    self.stack.push(Frame::MatchArmAfterGuard);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else if self.eat(Token::FatArrow) {
                    self.stack.push(Frame::Finish); // MatchArm
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.err_here("invalid syntax, expected one of: '=>', 'if'");
                    if self.is_expr_start() {
                        self.stack.push(Frame::Finish);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                    } else {
                        self.builder.finish();
                    }
                }
            }
            Frame::MatchArmAfterGuard => {
                self.expect(Token::FatArrow);
                self.stack.push(Frame::Finish); // MatchArm
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Frame::ReturnAfterExpr => {
                self.expect(Token::Semicolon);
                self.builder.finish(); // ReturnExpr
            }
            Frame::StringLiteral => {
                self.builder.start(Rule::StringLiteral);
                if self.eat(Token::RawStringStart) {
                    while self.eat(Token::StringText) {}
                    self.eat(Token::RawStringEnd);
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::MultiStringStart) {
                    while is_multi_content_token(self.current()) {
                        self.bump();
                    }
                    self.eat(Token::MultiStringEnd);
                    self.builder.finish();
                    return;
                }
                if self.eat(Token::MultiRawStringStart) {
                    while matches!(
                        self.current(),
                        Token::LinePrefix | Token::StringText | Token::Error
                    ) {
                        self.bump();
                    }
                    self.eat(Token::MultiRawStringEnd);
                    self.builder.finish();
                    return;
                }
                self.expect(Token::StringStart);
                while is_string_content_token(self.current()) {
                    self.bump();
                }
                self.eat(Token::StringEnd);
                self.builder.finish();
            }
            Frame::ConcatParts { multi } => {
                let end_tok = if multi {
                    Token::MultiConcatEnd
                } else {
                    Token::ConcatEnd
                };
                loop {
                    let cur = self.current();
                    if if multi {
                        is_multi_content_token(cur)
                    } else {
                        is_string_content_token(cur)
                    } {
                        self.bump();
                    } else if cur == Token::InterpolationStart {
                        self.builder.start(Rule::Interpolation);
                        self.bump(); // \{
                        self.stack.push(Frame::ConcatParts { multi });
                        self.stack.push(Frame::ConcatInterpDone);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                        return;
                    } else if cur == end_tok {
                        self.bump();
                        self.builder.finish(); // ConcatExpression
                        return;
                    } else {
                        self.builder.finish();
                        return;
                    }
                }
            }
            Frame::ConcatInterpDone => {
                self.expect(Token::RBrace);
                self.builder.finish(); // Interpolation
            }
            Frame::SpliceAfterDollar => {
                self.expect(Token::LParen);
                self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish SpliceExpr
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            _ => unreachable!("non-expr frame: {frame:?}"),
        }
    }

    fn start_primary(&mut self) {
        match self.current() {
            Token::Int => {
                self.builder.start(Rule::IntExpr);
                self.bump();
                self.builder.finish();
            }
            Token::Float => {
                self.builder.start(Rule::FloatExpr);
                self.bump();
                self.builder.finish();
            }
            Token::BytesStart => {
                self.builder.start(Rule::BytesExpr);
                self.bump(); // BytesStart
                while is_string_content_token(self.current()) {
                    self.bump();
                }
                self.eat(Token::BytesEnd);
                self.builder.finish();
            }
            Token::MultiBytesStart => {
                self.builder.start(Rule::BytesExpr);
                self.bump(); // MultiBytesStart
                while is_multi_content_token(self.current()) {
                    self.bump();
                }
                self.eat(Token::MultiBytesEnd);
                self.builder.finish();
            }
            Token::StringStart
            | Token::RawStringStart
            | Token::MultiStringStart
            | Token::MultiRawStringStart => {
                self.builder.start(Rule::StringExpr);
                self.stack.push(Frame::Finish);
                self.stack.push(Frame::StringLiteral);
            }
            Token::ConcatStart => {
                self.builder.start(Rule::StringExpr);
                self.builder.start(Rule::ConcatExpression);
                self.bump(); // `
                self.stack.push(Frame::Finish); // StringExpr
                self.stack.push(Frame::ConcatParts { multi: false });
            }
            Token::MultiConcatStart => {
                self.builder.start(Rule::StringExpr);
                self.builder.start(Rule::ConcatExpression);
                self.bump(); // ```
                self.stack.push(Frame::Finish); // StringExpr
                self.stack.push(Frame::ConcatParts { multi: true });
            }
            tok if tok == Token::Identifier || is_non_primary_keyword(tok) => {
                if self.nth(1) == Token::Bang && self.nth(2) == Token::LParen {
                    self.builder.start(Rule::NamedIntrinsic);
                    self.bump_ident(); // ident
                    self.bump(); // !
                    self.bump(); // (
                    self.stack.push(Frame::ArgsList {
                        first: true,
                        allow_splice_spread: true,
                        close: Token::RParen,
                    });
                } else if self.nth(1) == Token::DoubleColon {
                    self.builder.start(Rule::StaticPathExpr);
                    self.builder.start(Rule::StaticPath);
                    self.bump_ident(); // ident
                    while self.eat(Token::DoubleColon) {
                        if !self.eat_ident() {
                            self.err_here("invalid syntax, expected identifier");
                            break;
                        }
                    }
                    self.builder.finish(); // StaticPath
                    self.builder.finish(); // StaticPathExpr
                } else {
                    self.builder.start(Rule::VariableExpr);
                    self.bump_ident();
                    self.builder.finish();
                }
            }
            Token::Interpreter => {
                if self.nth(1) == Token::Bang && self.nth(2) == Token::LParen {
                    self.builder.start(Rule::InterpreterIntrinsic);
                    self.bump(); // interpreter
                    self.bump(); // !
                    self.bump(); // (
                    self.stack.push(Frame::ArgsList {
                        first: true,
                        allow_splice_spread: true,
                        close: Token::RParen,
                    });
                } else {
                    self.builder.start(Rule::LegacyInterpreterExpr);
                    self.bump(); // interpreter
                    self.expect(Token::LParen);
                    self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                    self.stack.push(Frame::Expr { min_bp: 0 });
                }
            }
            Token::Do => {
                self.builder.start(Rule::DoExpr);
                self.bump(); // do
                self.stack.push(Frame::Finish); // DoExpr
                self.stack.push(Frame::Block);
            }
            Token::If if self.nth(1) == Token::Let => {
                self.builder.start(Rule::IfLetExpr);
                self.bump(); // if
                self.bump(); // let
                self.stack.push(Frame::IfLetAfterEq);
                self.stack.push(Frame::Pattern);
            }
            Token::If => {
                self.builder.start(Rule::IfExpr);
                self.bump(); // if
                self.stack.push(Frame::IfAfterCond);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Token::Match => {
                self.builder.start(Rule::MatchExpr);
                self.bump(); // match
                self.stack.push(Frame::MatchAfterScrutinee);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Token::Return => {
                self.builder.start(Rule::ReturnExpr);
                self.bump(); // return
                self.stack.push(Frame::ReturnAfterExpr);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Token::LParen => {
                self.builder.start(Rule::ParenExpr);
                self.bump(); // (
                self.stack.push(Frame::ArrayItems {
                    first: true,
                    close: Token::RParen,
                });
            }
            Token::LBracket => {
                self.builder.start(Rule::ArrayExpr);
                self.bump(); // [
                self.stack.push(Frame::ArrayItems {
                    first: true,
                    close: Token::RBracket,
                });
            }
            Token::LBrace => {
                if self.is_dict_expr() {
                    self.builder.start(Rule::DictExpr);
                    self.bump(); // {
                    self.stack.push(Frame::DictItems { first: true });
                } else {
                    self.builder.start(Rule::Block);
                    self.bump(); // {
                    self.stack.push(Frame::BlockAfterLBrace);
                }
            }
            Token::FunctionType => {
                self.builder.start(Rule::FunctionContract);
                self.bump(); // Fn
                self.expect(Token::LParen);
                self.stack.push(Frame::FnContractAfterParams {
                    allow_missing_arrow: false,
                });
                self.stack.push(Frame::FnContractParams { first: true });
            }
            Token::Fn => {
                self.builder.start(Rule::Closure);
                self.bump(); // fn
                self.builder.start(Rule::Parameters);
                self.expect(Token::LParen);
                self.stack.push(Frame::ClosureAfterParams);
                self.stack.push(Frame::ParamsList { first: true });
            }
            Token::Dollar => {
                self.builder.start(Rule::SpliceExpr);
                self.bump(); // $
                self.stack.push(Frame::SpliceAfterDollar);
            }
            _ => {
                self.err_here("invalid syntax, expected expression");
                self.builder.start(Rule::Error);
                if !self.eof()
                    && !matches!(
                        self.current(),
                        Token::RParen | Token::RBracket | Token::RBrace | Token::Semicolon | Token::Comma
                    )
                {
                    self.bump();
                }
                self.builder.finish();
            }
        }
    }
}

#[inline]
fn is_string_content_token(tok: Token) -> bool {
    matches!(
        tok,
        Token::StringText
            | Token::EscChar
            | Token::EscAscii
            | Token::EscUnicode
            | Token::EscWhitespace
            | Token::EscUnknown
            | Token::EscUnterminated
    )
}

#[inline]
fn is_multi_content_token(tok: Token) -> bool {
    matches!(tok, Token::LinePrefix | Token::Error) || is_string_content_token(tok)
}
