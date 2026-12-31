//! Binding, declaration, module/block body, and decorator parsing.
use super::{Frame, Parser, is_ident_token};
use crate::{Rule, Token};

impl Parser<'_> {
    pub(crate) fn step_stmt(&mut self, frame: Frame) {
        match frame {
            Frame::Body {
                is_module,
                stop_at_rbrace,
            } => {
                if self.eof() || (stop_at_rbrace && self.at(Token::RBrace)) {
                    return;
                }
                if self.is_binding_start(is_module) {
                    self.stack.push(Frame::AfterBodyItem {
                        is_module,
                        stop_at_rbrace,
                    });
                    self.start_binding(is_module);
                    return;
                }
                if self.is_expr_start() {
                    self.stack.push(Frame::AfterBodyItem {
                        is_module,
                        stop_at_rbrace,
                    });
                    self.stack.push(Frame::AfterExprStmtSemi);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                    return;
                }
                if self.at(Token::Semicolon) {
                    self.err_cur_token("invalid syntax");
                    self.bump();
                    self.stack.push(Frame::Body {
                        is_module,
                        stop_at_rbrace,
                    });
                    return;
                }
                // Error token inside body: wrap in Error and advance so loop always makes progress.
                self.err_cur_token("invalid syntax");
                self.builder.start(Rule::Error);
                self.bump();
                self.builder.finish();
                self.stack.push(Frame::Body {
                    is_module,
                    stop_at_rbrace,
                });
            }
            Frame::AfterBodyItem {
                is_module,
                stop_at_rbrace,
            } => {
                if self.eof() || (stop_at_rbrace && self.at(Token::RBrace)) {
                    return;
                }
                self.stack.push(Frame::Body {
                    is_module,
                    stop_at_rbrace,
                });
            }
            Frame::AfterExprStmtSemi => {
                // Only trailing expression in a body omits `;`.
                if self.eat(Token::Semicolon) {
                    return;
                }
                if self.eof() || self.at(Token::RBrace) {
                    return;
                }
                // Unexpected token after expression in body: report and continue.
                self.expect(Token::Semicolon);
            }
            Frame::BindingAfterDecorators {
                is_module,
                has_decorators,
            } => {
                if self.at(Token::At) {
                    self.stack.push(Frame::BindingAfterDecorators {
                        is_module,
                        has_decorators: true,
                    });
                    self.start_decorator();
                    return;
                }
                let is_pub = self.at(Token::Pub);
                if has_decorators {
                    if is_pub {
                        self.builder.start(Rule::Visibility);
                        self.bump();
                        self.builder.finish();
                    }
                    if self.at(Token::Trait) {
                        self.finish_trait_binding_start();
                    } else if self.at(Token::Type) {
                        self.finish_type_binding_start();
                    } else if self.at(Token::Def) {
                        self.bump();
                        self.expect_ident();
                        self.stack.push(Frame::DefAfterName);
                    } else {
                        self.err_here("invalid syntax, expected 'type', 'trait', or 'def'");
                        self.builder.finish();
                    }
                    return;
                }
                let cp = self.builder.start_placeholder();
                if is_pub {
                    self.builder.start(Rule::Visibility);
                    self.bump();
                    self.builder.finish();
                }
                match self.current() {
                    Token::Let => {
                        self.bump();
                        if !is_pub && self.at(Token::Dollar) && self.nth(1) == Token::LParen {
                            self.builder.start(Rule::SpliceExpr);
                            self.bump(); // $
                            self.stack.push(Frame::LetAfterName {
                                cp,
                                has_simple_name: true,
                            });
                            self.stack.push(Frame::SpliceAfterDollar);
                        } else {
                            let simple = is_pub || self.let_lhs_is_simple();
                            if simple {
                                if self.at_ident() {
                                    self.bump_ident();
                                }
                                self.stack.push(Frame::LetAfterName {
                                    cp,
                                    has_simple_name: true,
                                });
                            } else {
                                self.stack.push(Frame::LetAfterColon {
                                    cp,
                                    has_simple_name: false,
                                });
                                self.stack.push(Frame::Pattern);
                            }
                        }
                    }
                    Token::Identifier
                        if self.contextual_word(0) == Some(Token::Decl)
                            && (is_pub
                                || (is_ident_token(self.nth(1))
                                    && self.nth(2) == Token::Colon)) =>
                    {
                        self.builder.complete_at(cp, Rule::DeclBinding);
                        self.bump_as(Token::Decl);
                        self.expect_ident();
                        self.expect(Token::Colon);
                        self.stack.push(Frame::DeclAfterColon);
                        self.stack.push(Frame::TypeScheme);
                    }
                    Token::Def => {
                        self.builder.complete_at(cp, Rule::DefBinding);
                        self.bump();
                        self.expect_ident();
                        self.stack.push(Frame::DefAfterName);
                    }
                    Token::Native => {
                        self.bump();
                        if self.at(Token::Type) {
                            self.builder.complete_at(cp, Rule::NativeTypeBinding);
                            self.bump();
                            self.expect_ident();
                            self.expect(Token::At);
                            self.expect(Token::Int);
                            self.expect(Token::Semicolon);
                            self.builder.finish();
                        } else {
                            self.builder.complete_at(cp, Rule::NativeBinding);
                            self.expect_ident();
                            self.expect(Token::Colon);
                            self.stack.push(Frame::DeclAfterColon);
                            self.stack.push(Frame::TypeScheme);
                        }
                    }
                    Token::Type => {
                        self.builder.complete_at(cp, Rule::TypeBinding);
                        self.finish_type_binding_start();
                    }
                    Token::Trait => {
                        self.builder.complete_at(cp, Rule::TraitBinding);
                        self.bump();
                        self.expect_ident();
                        self.expect(Token::LBrace);
                        self.stack.push(Frame::TraitMembers);
                    }
                    Token::Impl => {
                        self.builder.complete_at(cp, Rule::ImplBinding);
                        self.bump();
                        if self.is_impl_type_params() {
                            self.builder.start(Rule::TypeParameters);
                            self.bump(); // (
                            self.stack.push(Frame::ImplAfterFirstContract);
                            self.stack.push(Frame::Contract);
                            self.stack.push(Frame::TypeParams { first: true });
                        } else {
                            self.stack.push(Frame::ImplAfterFirstContract);
                            self.stack.push(Frame::Contract);
                        }
                    }
                    Token::Mod if is_module => {
                        self.builder.complete_at(cp, Rule::ModuleDeclaration);
                        self.bump();
                        if self.at_ident() {
                            self.bump_ident();
                        }
                        self.expect(Token::Semicolon);
                        self.builder.finish();
                    }
                    Token::Identifier
                        if self.contextual_word(0) == Some(Token::Use)
                            && (is_pub || is_ident_token(self.nth(1))) =>
                    {
                        self.builder.complete_at(cp, Rule::UseBinding);
                        self.bump_as(Token::Use);
                        self.parse_use_path();
                        self.stack.push(Frame::UseAfterPath);
                    }
                    Token::Identifier
                        if is_module
                            && self.contextual_word(0) == Some(Token::Data)
                            && (is_pub
                                || is_ident_token(self.nth(1))
                                || matches!(self.nth(1), Token::Colon | Token::Equal)) =>
                    {
                        self.builder.complete_at(cp, Rule::DataBinding);
                        self.bump_as(Token::Data);
                        if self.at_ident() {
                            self.bump_ident();
                        }
                        if self.eat(Token::Colon) {
                            self.stack.push(Frame::DataAfterEq);
                            self.stack.push(Frame::TypeScheme);
                        } else {
                            self.step_stmt(Frame::DataAfterEq);
                        }
                    }
                    Token::Identifier
                        if is_module
                            && self.contextual_word(0) == Some(Token::Static)
                            && (is_pub
                                || is_ident_token(self.nth(1))
                                || matches!(self.nth(1), Token::Colon | Token::Equal)) =>
                    {
                        self.builder.complete_at(cp, Rule::StaticBinding);
                        self.bump_as(Token::Static);
                        self.expect_ident();
                        self.stack.push(Frame::DefAfterName);
                    }
                    _ => {
                        self.builder.complete_at(cp, Rule::Error);
                        if !is_pub {
                            self.bump();
                        }
                        self.err_here("invalid syntax");
                        self.builder.finish();
                    }
                }
            }
            Frame::LetAfterName {
                cp,
                has_simple_name,
            } => {
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::LetAfterColon {
                        cp,
                        has_simple_name,
                    });
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.step_stmt(Frame::LetAfterColon {
                        cp,
                        has_simple_name,
                    });
                }
            }
            Frame::LetAfterColon {
                cp,
                has_simple_name,
            } => {
                self.expect(Token::Equal);
                self.stack.push(Frame::LetAfterEq {
                    cp,
                    has_simple_name,
                });
            }
            Frame::LetAfterEq {
                cp,
                has_simple_name,
            } => {
                if self.is_expr_start() {
                    self.stack.push(Frame::LetAfterVal {
                        cp,
                        has_simple_name,
                    });
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.builder.complete_at(
                        cp,
                        if has_simple_name {
                            Rule::LetBinding
                        } else {
                            Rule::LetPatternBinding
                        },
                    );
                    self.expect(Token::Semicolon);
                    self.builder.finish();
                }
            }
            Frame::LetAfterVal {
                cp,
                has_simple_name,
            } => {
                if self.eat(Token::Else) {
                    self.builder.complete_at(cp, Rule::LetElseBinding);
                    self.stack.push(Frame::LetAfterElse);
                    self.stack.push(Frame::Block);
                } else {
                    self.builder.complete_at(
                        cp,
                        if has_simple_name {
                            Rule::LetBinding
                        } else {
                            Rule::LetPatternBinding
                        },
                    );
                    self.expect(Token::Semicolon);
                    self.builder.finish();
                }
            }
            Frame::LetAfterElse => {
                self.expect(Token::Semicolon);
                self.builder.finish();
            }
            Frame::DeclAfterColon => {
                self.expect(Token::Semicolon);
                self.builder.finish();
            }
            Frame::DefAfterName => {
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::DefAfterColon);
                    self.stack.push(Frame::TypeScheme);
                } else {
                    self.step_stmt(Frame::DefAfterColon);
                }
            }
            Frame::DefAfterColon => {
                self.expect(Token::Equal);
                self.stack.push(Frame::DefAfterEq);
            }
            Frame::DefAfterEq => {
                if self.is_expr_start() {
                    self.stack.push(Frame::DeclAfterColon);
                    self.stack.push(Frame::Expr { min_bp: 0 });
                } else {
                    self.err_here("invalid syntax, expected expression");
                    self.expect(Token::Semicolon);
                    self.builder.finish();
                }
            }
            Frame::TypeAfterName => {
                if self.at(Token::LParen) {
                    self.builder.start(Rule::TypeParameters);
                    self.bump();
                    self.stack.push(Frame::TypeAfterParams);
                    self.stack.push(Frame::TypeParams { first: true });
                } else {
                    self.step_stmt(Frame::TypeAfterParams);
                }
            }
            Frame::TypeAfterParams => {
                self.expect(Token::Equal);
                match self.current() {
                    Token::StructInitializer => {
                        self.builder.start(Rule::StructInitializer);
                        self.bump();
                        if self.eat(Token::LBrace) {
                            self.stack.push(Frame::DeclAfterColon); // ; + finish TypeBinding
                            self.stack.push(Frame::StructFields { first: true });
                        } else if self.eat(Token::LParen) {
                            self.stack.push(Frame::DeclAfterColon);
                            self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish StructInitializer
                            self.stack.push(Frame::Expr { min_bp: 0 });
                        } else {
                            self.err_here("invalid syntax, expected '{' or '('");
                            self.builder.finish(); // StructInitializer
                            self.expect(Token::Semicolon);
                            self.builder.finish(); // TypeBinding
                        }
                    }
                    Token::EnumInitializer => {
                        self.builder.start(Rule::EnumInitializer);
                        self.bump();
                        self.expect(Token::LBrace);
                        self.stack.push(Frame::DeclAfterColon);
                        self.stack.push(Frame::EnumVariants { first: true });
                    }
                    _ if self.is_expr_start() => {
                        self.stack.push(Frame::DeclAfterColon);
                        self.stack.push(Frame::Expr { min_bp: 0 });
                    }
                    _ => {
                        self.expect(Token::Semicolon);
                        self.builder.finish();
                    }
                }
            }
            Frame::StructFields { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // StructInitializer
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
                self.builder.start(Rule::StructInitializerField);
                self.stack.push(Frame::StructFields { first: false });
                self.stack.push(Frame::StructFieldAfterColon);
                if self.at(Token::At) {
                    self.start_decorator();
                }
            }
            Frame::StructFieldAfterColon => {
                if self.at(Token::At) {
                    self.stack.push(Frame::StructFieldAfterColon);
                    self.start_decorator();
                    return;
                }
                self.expect_ident();
                self.expect(Token::Colon);
                self.stack.push(Frame::Finish); // StructInitializerField
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Frame::EnumVariants { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // EnumInitializer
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
                self.builder.start(Rule::EnumInitializerVariant);
                self.stack.push(Frame::EnumVariants { first: false });
                if self.at(Token::At) {
                    self.stack.push(Frame::EnumVariantAfterDecorators);
                    self.start_decorator();
                    return;
                }
                self.finish_enum_variant_after_decorators();
            }
            Frame::EnumVariantAfterDecorators => {
                if self.at(Token::At) {
                    self.stack.push(Frame::EnumVariantAfterDecorators);
                    self.start_decorator();
                    return;
                }
                self.finish_enum_variant_after_decorators();
            }
            Frame::EnumVariantAfterLParen => {
                self.expect(Token::RParen);
                self.builder.finish();
            }
            Frame::TraitMembers => {
                if self.eat(Token::RBrace) {
                    self.expect(Token::Semicolon);
                    self.builder.finish(); // TraitBinding
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected '}'");
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::TraitMember);
                self.stack.push(Frame::TraitMembers);
                if self.at(Token::At) {
                    self.stack.push(Frame::TraitMemberAfterDecorators);
                    self.start_decorator();
                } else {
                    self.finish_trait_member_body(false);
                }
            }
            Frame::TraitMemberAfterDecorators => {
                if self.at(Token::At) {
                    self.stack.push(Frame::TraitMemberAfterDecorators);
                    self.start_decorator();
                    return;
                }
                self.finish_trait_member_body(true);
            }
            Frame::TraitMemberSemi => {
                self.expect(Token::Semicolon);
                self.builder.finish(); // TraitMember
            }
            Frame::ImplAfterFirstContract => {
                if self.eat(Token::For) {
                    self.stack.push(Frame::ImplBeforeBody);
                    self.stack.push(Frame::Contract);
                } else {
                    self.step_stmt(Frame::ImplBeforeBody);
                }
            }
            Frame::ImplBeforeBody => {
                self.expect(Token::LBrace);
                self.stack.push(Frame::ImplMembers);
            }
            Frame::ImplMembers => {
                if self.eat(Token::RBrace) {
                    self.expect(Token::Semicolon);
                    self.builder.finish(); // ImplBinding
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected '}'");
                    self.builder.finish();
                    return;
                }
                self.builder.start(Rule::ImplMember);
                self.stack.push(Frame::ImplMembers);
                if self.at(Token::At) {
                    self.stack.push(Frame::ImplMemberAfterDecorators);
                    self.start_decorator();
                } else {
                    self.finish_impl_member_body();
                }
            }
            Frame::ImplMemberAfterDecorators => {
                if self.at(Token::At) {
                    self.stack.push(Frame::ImplMemberAfterDecorators);
                    self.start_decorator();
                    return;
                }
                self.finish_impl_member_body();
            }
            Frame::ImplMemberDefAfterColon => {
                self.expect(Token::Equal);
                self.stack.push(Frame::ImplMemberSemi);
                self.stack.push(Frame::Expr { min_bp: 0 });
            }
            Frame::ImplMemberSemi => {
                self.expect(Token::Semicolon);
                self.builder.finish(); // ImplMember
            }
            Frame::DecoratorAfterAt => {
                self.builder.start(Rule::DecoratorPath);
                if self.eat_ident() {
                    while self.eat(Token::DoubleColon) {
                        if !self.eat_ident() {
                            self.err_here("invalid syntax, expected identifier");
                            break;
                        }
                    }
                } else {
                    self.err_here("invalid syntax, expected identifier");
                }
                self.builder.finish(); // DecoratorPath
                if self.at(Token::LParen) {
                    self.builder.start(Rule::Arguments);
                    self.bump();
                    self.stack.push(Frame::Finish); // Decorator
                    self.stack.push(Frame::ArgsList {
                        first: true,
                        allow_splice_spread: true,
                        close: Token::RParen,
                    });
                } else {
                    self.builder.finish(); // Decorator
                }
            }
            Frame::UseAfterPath => {
                if self.at(Token::DoubleColon) && self.nth(1) == Token::LBrace {
                    self.builder.start(Rule::UseSelector);
                    self.bump(); // ::
                    self.builder.start(Rule::UseItems);
                    self.bump(); // {
                    self.stack.push(Frame::DeclAfterColon); // ; + finish UseBinding
                    self.stack.push(Frame::Finish); // UseSelector
                    self.stack.push(Frame::UseItems { first: true });
                } else {
                    if self.eat(Token::As) {
                        self.expect_ident();
                    }
                    self.expect(Token::Semicolon);
                    self.builder.finish(); // UseBinding
                }
            }
            Frame::UseItems { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // UseItems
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
                self.builder.start(Rule::UseItem);
                self.expect_ident();
                if self.eat(Token::As) {
                    self.expect_ident();
                }
                self.builder.finish(); // UseItem
                self.stack.push(Frame::UseItems { first: false });
            }
            Frame::DataAfterEq => {
                self.expect(Token::Equal);
                self.builder.start(Rule::DataImport);
                self.expect(Token::Import);
                if self.eat(Token::LParen) {
                    self.builder.start(Rule::DataFormat);
                    if let Some(fmt_tok) = self.is_data_format_word() {
                        self.bump_as(fmt_tok);
                    } else {
                        self.err_here("invalid syntax, expected json, yaml, or toml");
                    }
                    self.builder.finish(); // DataFormat
                    self.expect(Token::RParen);
                }
                if self.at(Token::StringStart)
                    || self.at(Token::RawStringStart)
                    || self.at(Token::MultiStringStart)
                    || self.at(Token::MultiRawStringStart)
                {
                    self.stack.push(Frame::DeclAfterColon); // ; + finish DataBinding
                    self.stack.push(Frame::Finish); // DataImport
                    self.stack.push(Frame::StringLiteral);
                } else {
                    self.builder.finish(); // DataImport
                    self.expect(Token::Semicolon);
                    self.builder.finish(); // DataBinding
                }
            }
            _ => unreachable!("non-stmt frame: {frame:?}"),
        }
    }

    fn start_binding(&mut self, is_module: bool) {
        if self.at(Token::At) {
            let kind = self.peek_decorated_binding_kind();
            self.builder.start(kind);
            self.stack.push(Frame::BindingAfterDecorators {
                is_module,
                has_decorators: true,
            });
            self.start_decorator();
            return;
        }
        self.step_stmt(Frame::BindingAfterDecorators {
            is_module,
            has_decorators: false,
        });
    }

    fn peek_decorated_binding_kind(&self) -> Rule {
        let mut k = 0usize;
        while self.nth(k) == Token::At {
            k += 1;
            if is_ident_token(self.nth(k)) {
                k += 1;
                while self.nth(k) == Token::DoubleColon && is_ident_token(self.nth(k + 1)) {
                    k += 2;
                }
            }
            if self.nth(k) == Token::LParen {
                let mut depth = 0usize;
                loop {
                    match self.nth(k) {
                        Token::LParen => depth += 1,
                        Token::RParen => {
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                k += 1;
                                break;
                            }
                        }
                        Token::EOF => return Rule::TypeBinding,
                        _ => {}
                    }
                    k += 1;
                }
            }
        }
        if self.nth(k) == Token::Pub {
            k += 1;
        }
        match self.nth(k) {
            Token::Trait => Rule::TraitBinding,
            Token::Def => Rule::DefBinding,
            _ => Rule::TypeBinding,
        }
    }

    fn finish_type_binding_start(&mut self) {
        self.bump(); // type
        self.expect_ident();
        self.stack.push(Frame::TypeAfterName);
    }

    fn finish_trait_binding_start(&mut self) {
        self.bump(); // trait
        self.expect_ident();
        self.expect(Token::LBrace);
        self.stack.push(Frame::TraitMembers);
    }

    fn finish_enum_variant_after_decorators(&mut self) {
        if !self.eat_ident() {
            self.err_here("invalid syntax, expected identifier");
        }
        if self.eat(Token::LParen) {
            self.stack.push(Frame::EnumVariantAfterLParen);
            self.stack.push(Frame::Expr { min_bp: 0 });
        } else {
            self.builder.finish(); // EnumInitializerVariant
        }
    }

    fn finish_impl_member_body(&mut self) {
        if self.at(Token::Pub) {
            self.builder.start(Rule::Visibility);
            self.bump();
            self.builder.finish();
        }
        match self.current() {
            Token::Def => {
                self.bump();
                self.expect_ident();
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::ImplMemberDefAfterColon);
                    self.stack.push(Frame::TypeScheme);
                } else {
                    self.step_stmt(Frame::ImplMemberDefAfterColon);
                }
            }
            Token::Native => {
                self.bump();
                self.expect_ident();
                self.expect(Token::Colon);
                self.stack.push(Frame::ImplMemberSemi);
                self.stack.push(Frame::TypeScheme);
            }
            _ => {
                self.err_here("expected 'def' or 'native' in impl block");
                if !self.eof() && !self.at(Token::RBrace) {
                    self.bump();
                }
                self.builder.finish(); // ImplMember
            }
        }
    }

    fn finish_trait_member_body(&mut self, has_decorator: bool) {
        if self.at(Token::Identifier) && self.contextual_word(0) == Some(Token::Decl) {
            self.bump_as(Token::Decl);
        } else if self.at(Token::Decl) {
            self.bump();
        } else {
            self.err_here("expected 'decl' in trait member");
            if !self.eof() && !self.at(Token::RBrace) {
                self.bump();
            }
            self.builder.finish(); // TraitMember
            return;
        }
        self.expect_ident();
        if self.eat(Token::Colon) {
            self.stack.push(Frame::TraitMemberSemi);
            if has_decorator && self.at(Token::FunctionType) {
                self.builder.start(Rule::FunctionContract);
                self.bump(); // Fn
                self.expect(Token::LParen);
                self.stack.push(Frame::FnContractAfterParams {
                    allow_missing_arrow: true,
                });
                self.stack.push(Frame::FnContractParams { first: true });
            } else {
                self.stack.push(Frame::Contract);
            }
        } else {
            if !has_decorator {
                self.err_here("expected ':' after trait member name");
            }
            self.expect(Token::Semicolon);
            self.builder.finish(); // TraitMember
        }
    }

    fn start_decorator(&mut self) {
        self.builder.start(Rule::Decorator);
        self.bump(); // @
        self.stack.push(Frame::DecoratorAfterAt);
    }

    fn parse_use_path(&mut self) {
        self.builder.start(Rule::UsePath);
        if self.eat_ident() {
            while self.at(Token::DoubleColon) && self.nth(1) != Token::LBrace {
                self.bump(); // ::
                if !self.eat_ident() {
                    self.err_here("invalid syntax, expected identifier");
                    break;
                }
            }
        } else {
            self.err_here("invalid syntax, expected identifier");
        }
        self.builder.finish(); // UsePath
    }
}
