//! Pure-Rust explicit-stack parser for Telora (O(1) OS call stack).
mod builder;
mod expr;
mod pat;
mod stmt;
mod ty;

use crate::lexer::Lexed;
use crate::{ParseError, ParseOutput, Rule, Token};
use builder::{Checkpoint, EventBuilder};

pub(crate) fn parse_cancellable(
    lexed: Lexed,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<ParseOutput> {
    let Lexed {
        tokens,
        spans,
        errors,
        source_len,
        contextual_words,
    } = lexed;
    let non_trivia: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, t)| (!t.is_trivia()).then_some(i))
        .collect();

    let mut p = Parser {
        source_len,
        tokens: &tokens,
        spans: &spans,
        contextual_words,
        non_trivia,
        cursor: 0,
        builder: EventBuilder::new(),
        errors,
        stack: Vec::new(),
    };
    p.builder.start(Rule::Program);
    p.builder.start(Rule::ModuleBody);
    p.stack.push(Frame::Finish); // ModuleBody
    p.stack.push(Frame::Body {
        is_module: true,
        stop_at_rbrace: false,
    });

    let mut steps = 0usize;
    while let Some(frame) = p.stack.pop() {
        if steps % 256 == 0 && cancelled() {
            return None;
        }
        steps += 1;
        p.step(frame);
    }

    let builder = p.builder;
    let errors = p.errors;
    let syntax = builder.finish_build(tokens, spans, cancelled)?;
    Some(ParseOutput { syntax, errors })
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Frame {
    Finish,
    Body {
        is_module: bool,
        stop_at_rbrace: bool,
    },
    AfterBodyItem {
        is_module: bool,
        stop_at_rbrace: bool,
    },
    AfterExprStmtSemi,
    // Bindings / declarations
    BindingAfterDecorators {
        is_module: bool,
        has_decorators: bool,
    },
    LetAfterName {
        cp: Checkpoint,
        has_simple_name: bool,
    },
    LetAfterColon {
        cp: Checkpoint,
        has_simple_name: bool,
    },
    LetAfterEq {
        cp: Checkpoint,
        has_simple_name: bool,
    },
    LetAfterVal {
        cp: Checkpoint,
        has_simple_name: bool,
    },
    LetAfterElse,
    DeclAfterColon,
    DefAfterName,
    DefAfterColon,
    DefAfterEq,
    TypeAfterName,
    TypeAfterParams,
    StructFields {
        first: bool,
    },
    StructFieldAfterColon,
    EnumVariants {
        first: bool,
    },
    EnumVariantAfterDecorators,
    EnumVariantAfterLParen,
    TraitMembers,
    TraitMemberAfterDecorators,
    TraitMemberSemi,
    ImplAfterFirstContract,
    ImplBeforeBody,
    ImplMembers,
    ImplMemberAfterDecorators,
    ImplMemberDefAfterColon,
    ImplMemberSemi,
    DecoratorAfterAt,
    UseAfterPath,
    UseItems {
        first: bool,
    },
    DataAfterEq,
    // Expressions
    Expr {
        min_bp: u8,
    },
    ExprContinue {
        cp: Checkpoint,
        min_bp: u8,
        prev_was_splice: bool,
    },
    BinaryRhsDone {
        outer_cp: Checkpoint,
        min_bp: u8,
    },
    UnaryDone,
    CallDone,
    TypeApplyDone,
    IndexDone,
    SectionDone,
    DotSuffix,
    MethodCallAfterTypeArgs,
    FieldProjEntries {
        first: bool,
    },
    ArgsList {
        first: bool,
        allow_splice_spread: bool,
        close: Token,
    },
    SectionArgsList {
        first: bool,
    },
    TypeArgsList {
        first: bool,
    },
    ArrayItems {
        first: bool,
        close: Token,
    },
    ArrayItemDone,
    DictItems {
        first: bool,
    },
    DictFieldAfterDecorators,
    DictFieldAfterStringKey,
    DictFieldAfterColon,
    Block,
    BlockAfterLBrace,
    CloseBlockRBrace,
    ClosureAfterParams,
    ClosureAfterArrow,
    ParamsList {
        first: bool,
    },
    ParamAfterName,
    ParamAfterSpliceName,
    IfAfterCond,
    IfAfterThen,
    IfLetAfterEq,
    IfLetAfterCond,
    IfLetAfterThen,
    CtrlBlock,
    MatchAfterScrutinee,
    MatchArms {
        first: bool,
    },
    MatchArmAfterPat,
    MatchArmAfterGuard,
    ReturnAfterExpr,
    StringLiteral,
    ConcatParts {
        multi: bool,
    },
    ConcatInterpDone,
    SpliceAfterDollar,
    // Contracts / Types
    TypeScheme,
    TypeSchemeAfterFor,
    TypeParams {
        first: bool,
    },
    TraitBounds {
        first: bool,
    },
    Contract,
    ContractArgs {
        first: bool,
    },
    ContractArrayItems {
        first: bool,
    },
    UnitContractItems {
        first: bool,
    },
    FnContractParams {
        first: bool,
    },
    FnContractAfterParams {
        allow_missing_arrow: bool,
    },
    // Patterns
    Pattern,
    TuplePatItems {
        first: bool,
    },
    StructPatFields {
        first: bool,
    },
}

pub(crate) struct Parser<'a> {
    pub(crate) source_len: usize,
    pub(crate) tokens: &'a [Token],
    pub(crate) spans: &'a [crate::Span],
    pub(crate) contextual_words: Vec<(usize, Token)>,
    pub(crate) non_trivia: Vec<usize>,
    pub(crate) cursor: usize,
    pub(crate) builder: EventBuilder,
    pub(crate) errors: Vec<ParseError>,
    pub(crate) stack: Vec<Frame>,
}

impl<'a> Parser<'a> {
    fn step(&mut self, frame: Frame) {
        match frame {
            Frame::Finish => self.builder.finish(),
            Frame::Body { .. }
            | Frame::AfterBodyItem { .. }
            | Frame::AfterExprStmtSemi
            | Frame::BindingAfterDecorators { .. }
            | Frame::LetAfterName { .. }
            | Frame::LetAfterColon { .. }
            | Frame::LetAfterEq { .. }
            | Frame::LetAfterVal { .. }
            | Frame::LetAfterElse
            | Frame::DeclAfterColon
            | Frame::DefAfterName
            | Frame::DefAfterColon
            | Frame::DefAfterEq
            | Frame::TypeAfterName
            | Frame::TypeAfterParams
            | Frame::StructFields { .. }
            | Frame::StructFieldAfterColon
            | Frame::EnumVariants { .. }
            | Frame::EnumVariantAfterDecorators
            | Frame::EnumVariantAfterLParen
            | Frame::TraitMembers
            | Frame::TraitMemberAfterDecorators
            | Frame::TraitMemberSemi
            | Frame::ImplAfterFirstContract
            | Frame::ImplBeforeBody
            | Frame::ImplMembers
            | Frame::ImplMemberAfterDecorators
            | Frame::ImplMemberDefAfterColon
            | Frame::ImplMemberSemi
            | Frame::DecoratorAfterAt
            | Frame::UseAfterPath
            | Frame::UseItems { .. }
            | Frame::DataAfterEq => self.step_stmt(frame),

            Frame::Expr { .. }
            | Frame::ExprContinue { .. }
            | Frame::BinaryRhsDone { .. }
            | Frame::UnaryDone
            | Frame::CallDone
            | Frame::TypeApplyDone
            | Frame::IndexDone
            | Frame::SectionDone
            | Frame::DotSuffix
            | Frame::MethodCallAfterTypeArgs
            | Frame::FieldProjEntries { .. }
            | Frame::ArgsList { .. }
            | Frame::SectionArgsList { .. }
            | Frame::TypeArgsList { .. }
            | Frame::ArrayItems { .. }
            | Frame::ArrayItemDone
            | Frame::DictItems { .. }
            | Frame::DictFieldAfterDecorators
            | Frame::DictFieldAfterStringKey
            | Frame::DictFieldAfterColon
            | Frame::Block
            | Frame::BlockAfterLBrace
            | Frame::CloseBlockRBrace
            | Frame::ClosureAfterParams
            | Frame::ClosureAfterArrow
            | Frame::ParamsList { .. }
            | Frame::ParamAfterName
            | Frame::ParamAfterSpliceName
            | Frame::IfAfterCond
            | Frame::IfAfterThen
            | Frame::IfLetAfterEq
            | Frame::IfLetAfterCond
            | Frame::IfLetAfterThen
            | Frame::CtrlBlock
            | Frame::MatchAfterScrutinee
            | Frame::MatchArms { .. }
            | Frame::MatchArmAfterPat
            | Frame::MatchArmAfterGuard
            | Frame::ReturnAfterExpr
            | Frame::StringLiteral
            | Frame::ConcatParts { .. }
            | Frame::ConcatInterpDone
            | Frame::SpliceAfterDollar => self.step_expr(frame),

            Frame::TypeScheme
            | Frame::TypeSchemeAfterFor
            | Frame::TypeParams { .. }
            | Frame::TraitBounds { .. }
            | Frame::Contract
            | Frame::ContractArgs { .. }
            | Frame::ContractArrayItems { .. }
            | Frame::UnitContractItems { .. }
            | Frame::FnContractParams { .. }
            | Frame::FnContractAfterParams { .. } => self.step_ty(frame),

            Frame::Pattern
            | Frame::TuplePatItems { .. }
            | Frame::StructPatFields { .. } => self.step_pat(frame),
        }
    }

    #[inline]
    pub(crate) fn eof(&self) -> bool {
        self.cursor >= self.non_trivia.len()
    }

    #[inline]
    pub(crate) fn nth(&self, offset: usize) -> Token {
        self.non_trivia
            .get(self.cursor + offset)
            .map_or(Token::EOF, |&i| self.tokens[i])
    }

    #[inline]
    pub(crate) fn current(&self) -> Token {
        self.nth(0)
    }

    #[inline]
    pub(crate) fn at(&self, kind: Token) -> bool {
        self.current() == kind
    }

    #[inline]
    pub(crate) fn cur_pos(&self) -> usize {
        self.non_trivia
            .get(self.cursor)
            .map_or(self.source_len, |&i| self.spans[i].start)
    }

    #[inline]
    pub(crate) fn contextual_word(&self, offset: usize) -> Option<Token> {
        let &tok_idx = self.non_trivia.get(self.cursor + offset)?;
        if self.tokens[tok_idx] != Token::Identifier {
            return None;
        }
        self.contextual_words
            .binary_search_by_key(&tok_idx, |&(idx, _)| idx)
            .ok()
            .map(|pos| self.contextual_words[pos].1)
    }

    #[inline]
    pub(crate) fn bump(&mut self) -> usize {
        let idx = self.non_trivia[self.cursor];
        self.cursor += 1;
        self.builder.token(idx);
        idx
    }

    #[inline]
    pub(crate) fn bump_as(&mut self, kind: Token) -> usize {
        let idx = self.non_trivia[self.cursor];
        self.cursor += 1;
        self.builder.token_as(idx, kind);
        idx
    }

    #[inline]
    pub(crate) fn eat(&mut self, kind: Token) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect(&mut self, kind: Token) -> bool {
        if self.eat(kind) {
            true
        } else {
            let pos = self.cur_pos();
            self.errors.push(ParseError::new(
                pos..pos,
                format!("invalid syntax, expected {}", token_label(kind)),
            ));
            false
        }
    }

    pub(crate) fn err_here(&mut self, message: impl Into<String>) {
        let pos = self.cur_pos();
        self.errors.push(ParseError::new(pos..pos, message));
    }

    pub(crate) fn err_cur_token(&mut self, message: impl Into<String>) {
        if let Some(&i) = self.non_trivia.get(self.cursor) {
            self.errors
                .push(ParseError::new(self.spans[i].clone(), message));
        } else {
            self.err_here(message);
        }
    }

    pub(crate) fn is_binding_start(&self, is_module: bool) -> bool {
        match self.current() {
            Token::Let => !matches!(
                self.nth(1),
                Token::Dot
                    | Token::RParen
                    | Token::RBrace
                    | Token::RBracket
                    | Token::Comma
                    | Token::Semicolon
                    | Token::EqualEqual
                    | Token::BangEqual
                    | Token::Plus
                    | Token::Minus
                    | Token::Star
                    | Token::Slash
                    | Token::AndAnd
                    | Token::OrOr
                    | Token::Pipe
                    | Token::Question
            ),
            Token::Def => is_ident_token(self.nth(1)) || matches!(self.nth(1), Token::Colon | Token::Equal),
            Token::Native => is_ident_token(self.nth(1)),
            Token::Type => is_ident_token(self.nth(1)),
            Token::Trait => is_ident_token(self.nth(1)) || self.nth(1) == Token::LBrace,
            Token::Impl => is_ident_token(self.nth(1)) || self.nth(1) == Token::LParen,
            Token::Pub => is_ident_token(self.nth(1)),
            Token::At => true,
            Token::Mod => is_module && (is_ident_token(self.nth(1)) || self.nth(1) == Token::Semicolon),
            Token::Identifier => match self.contextual_word(0) {
                Some(Token::Use) => is_ident_token(self.nth(1)),
                Some(Token::Decl) => is_ident_token(self.nth(1)) && self.nth(2) == Token::Colon,
                Some(Token::Data) | Some(Token::Static) => {
                    is_module
                        && (is_ident_token(self.nth(1))
                            || matches!(self.nth(1), Token::Colon | Token::Equal))
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub(crate) fn at_ident(&self) -> bool {
        is_ident_token(self.current())
    }

    pub(crate) fn bump_ident(&mut self) -> usize {
        self.bump_as(Token::Identifier)
    }

    pub(crate) fn eat_ident(&mut self) -> bool {
        if self.at_ident() {
            self.bump_ident();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect_ident(&mut self) -> bool {
        if self.eat_ident() {
            true
        } else {
            self.err_here("invalid syntax, expected identifier");
            false
        }
    }

    pub(crate) fn is_expr_start(&self) -> bool {
        matches!(
            self.current(),
            Token::Int
                | Token::Float
                | Token::StringStart
                | Token::ConcatStart
                | Token::RawStringStart
                | Token::BytesStart
                | Token::MultiStringStart
                | Token::MultiConcatStart
                | Token::MultiRawStringStart
                | Token::MultiBytesStart
                | Token::Identifier
                | Token::Interpreter
                | Token::Do
                | Token::If
                | Token::LParen
                | Token::LBracket
                | Token::LBrace
                | Token::FunctionType
                | Token::Fn
                | Token::Match
                | Token::Return
                | Token::Dollar
                | Token::Minus
                | Token::Bang
        ) || is_non_primary_keyword(self.current())
    }

    /// Disambiguate `{ ... }` between `DictExpr` and `Block` (matching `grammar.js`).
    pub(crate) fn is_dict_expr(&self) -> bool {
        debug_assert!(self.at(Token::LBrace));
        let t1 = self.nth(1);
        let t2 = self.nth(2);
        match t1 {
            Token::RBrace | Token::Ellipsis | Token::At => true,
            tok if is_ident_token(tok) => matches!(t2, Token::Colon | Token::Comma | Token::RBrace),
            Token::StringStart
            | Token::RawStringStart
            | Token::MultiStringStart
            | Token::MultiRawStringStart => self.after_string_is_colon(1),
            Token::Dollar if t2 == Token::LParen => {
                self.nth(3) == Token::Ellipsis || self.after_dollar_paren_is_colon(1)
            }
            _ => false,
        }
    }

    fn after_dollar_paren_is_colon(&self, start_offset: usize) -> bool {
        if self.nth(start_offset) != Token::Dollar || self.nth(start_offset + 1) != Token::LParen {
            return false;
        }
        let mut depth = 0usize;
        let mut k = start_offset + 1;
        loop {
            match self.nth(k) {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.nth(k + 1) == Token::Colon;
                    }
                }
                Token::EOF => return false,
                _ => {}
            }
            k += 1;
        }
    }

    fn after_string_is_colon(&self, start_offset: usize) -> bool {
        let mut k = start_offset;
        let end_tok = match self.nth(k) {
            Token::StringStart => Token::StringEnd,
            Token::RawStringStart => Token::RawStringEnd,
            Token::MultiStringStart => Token::MultiStringEnd,
            Token::MultiRawStringStart => Token::MultiRawStringEnd,
            _ => return false,
        };
        k += 1;
        while self.nth(k) != end_tok && self.nth(k) != Token::EOF {
            k += 1;
        }
        if self.nth(k) == end_tok {
            k += 1;
        }
        self.nth(k) == Token::Colon
    }

    /// Disambiguate `impl ( ... )` between `impl(T: Bound) Trait for Type` and `impl (A, B) for Type`.
    pub(crate) fn is_impl_type_params(&self) -> bool {
        if !self.at(Token::LParen) {
            return false;
        }
        let mut depth = 0usize;
        let mut k = 0usize;
        loop {
            match self.nth(k) {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let next = self.nth(k + 1);
                        return !matches!(next, Token::For | Token::LBrace | Token::EOF);
                    }
                }
                Token::EOF => return false,
                _ => {}
            }
            k += 1;
        }
    }

    /// True if `.<ident>@[...]` is immediately followed by `(`.
    pub(crate) fn dot_ident_is_generic_method_call(&self) -> bool {
        if self.nth(1) != Token::At || self.nth(2) != Token::LBracket {
            return false;
        }
        let mut depth = 0usize;
        let mut k = 2usize;
        loop {
            match self.nth(k) {
                Token::LBracket => depth += 1,
                Token::RBracket => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return self.nth(k + 1) == Token::LParen;
                    }
                }
                Token::EOF => return false,
                _ => {}
            }
            k += 1;
        }
    }

    /// True if `let <cur>` starts a simple `ident (: expr)? = ...` binding rather than a pattern.
    pub(crate) fn let_lhs_is_simple(&self) -> bool {
        match self.current() {
            tok if is_ident_token(tok) => matches!(
                self.nth(1),
                Token::Colon | Token::Equal | Token::Semicolon | Token::EOF
            ),
            Token::Equal => true,
            _ => false,
        }
    }

    pub(crate) fn is_data_format_word(&self) -> Option<Token> {
        match self.contextual_word(0) {
            Some(tok @ (Token::Json | Token::Yaml | Token::Toml)) => Some(tok),
            _ => None,
        }
    }
}

pub(crate) fn is_ident_token(tok: Token) -> bool {
    matches!(
        tok,
        Token::Identifier
            | Token::Let
            | Token::Decl
            | Token::Def
            | Token::Do
            | Token::Native
            | Token::For
            | Token::Type
            | Token::Trait
            | Token::Impl
            | Token::Fn
            | Token::FunctionType
            | Token::Interpreter
            | Token::If
            | Token::Else
            | Token::Match
            | Token::Return
            | Token::Mod
            | Token::Pub
            | Token::Use
            | Token::Data
            | Token::Static
            | Token::Import
            | Token::As
            | Token::StructInitializer
            | Token::EnumInitializer
            | Token::Json
            | Token::Yaml
            | Token::Toml
    )
}

pub(crate) fn is_non_primary_keyword(tok: Token) -> bool {
    is_ident_token(tok)
        && !matches!(
            tok,
            Token::Identifier
                | Token::Do
                | Token::Fn
                | Token::FunctionType
                | Token::Interpreter
                | Token::If
                | Token::Match
                | Token::Return
        )
}

pub(crate) fn token_label(kind: Token) -> &'static str {
    match kind {
        Token::LParen => "'('",
        Token::RParen => "')'",
        Token::LBrace => "'{'",
        Token::RBrace => "'}'",
        Token::LBracket => "'['",
        Token::RBracket => "']'",
        Token::Comma => "','",
        Token::Colon => "':'",
        Token::Semicolon => "';'",
        Token::Equal => "'='",
        Token::Arrow => "'->'",
        Token::FatArrow => "'=>'",
        Token::StringStart | Token::StringEnd => "'\"'",
        Token::ConcatStart | Token::ConcatEnd => "'`'",
        Token::RawStringStart | Token::RawStringEnd => "raw string delimiter",
        Token::BytesStart | Token::BytesEnd => "bytes literal delimiter",
        Token::MultiStringStart | Token::MultiStringEnd => "'\"\"\"'",
        Token::MultiConcatStart | Token::MultiConcatEnd => "'```'",
        Token::MultiRawStringStart | Token::MultiRawStringEnd => "raw multiline string delimiter",
        Token::MultiBytesStart | Token::MultiBytesEnd => "multiline bytes literal delimiter",
        Token::LinePrefix => "'|'",
        Token::DoubleColon => "'::'",
        Token::For => "'for'",
        Token::Else => "'else'",
        Token::Identifier => "identifier",
        Token::Int => "integer",
        _ => "token",
    }
}
