//! Type schemes, type parameters, trait bounds, and contracts.
use super::{Frame, Parser, is_ident_token};
use crate::{Rule, Token};

impl Parser<'_> {
    pub(crate) fn step_ty(&mut self, frame: Frame) {
        match frame {
            Frame::TypeScheme => {
                self.builder.start(Rule::TypeScheme);
                if self.eat(Token::For) {
                    self.builder.start(Rule::TypeParameters);
                    self.expect(Token::LParen);
                    self.stack.push(Frame::TypeSchemeAfterFor);
                    self.stack.push(Frame::TypeParams { first: true });
                } else {
                    self.stack.push(Frame::Finish); // TypeScheme
                    self.stack.push(Frame::Contract);
                }
            }
            Frame::TypeSchemeAfterFor => {
                self.stack.push(Frame::Finish); // TypeScheme
                self.stack.push(Frame::Contract);
            }
            Frame::TypeParams { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish(); // TypeParameters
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
                self.builder.start(Rule::TypeParameter);
                self.expect_ident();
                self.stack.push(Frame::TypeParams { first: false });
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::TraitBounds { first: true });
                } else {
                    self.builder.finish(); // TypeParameter
                }
            }
            Frame::TraitBounds { first } => {
                if !first && !self.eat(Token::Plus) {
                    self.builder.finish(); // TypeParameter
                    return;
                }
                self.builder.start(Rule::TraitBound);
                let _ = self.eat(Token::Question);
                self.stack.push(Frame::TraitBounds { first: false });
                self.stack.push(Frame::Finish); // TraitBound
                self.stack.push(Frame::Contract);
            }
            Frame::Contract => match self.current() {
                Token::FunctionType => {
                    self.builder.start(Rule::FunctionContract);
                    self.bump(); // Fn
                    self.expect(Token::LParen);
                    self.stack.push(Frame::FnContractAfterParams {
                        allow_missing_arrow: false,
                    });
                    self.stack.push(Frame::FnContractParams { first: true });
                }
                tok if is_ident_token(tok) => {
                    self.builder.start(Rule::ContractExpr);
                    self.builder.start(Rule::ContractPath);
                    if self.nth(1) == Token::DoubleColon {
                        self.builder.start(Rule::StaticPath);
                        self.bump_ident();
                        while self.eat(Token::DoubleColon) {
                            if !self.eat_ident() {
                                self.err_here("invalid syntax, expected identifier");
                                break;
                            }
                        }
                        self.builder.finish(); // StaticPath
                    } else {
                        self.bump_ident();
                        while self.eat(Token::Dot) {
                            if !self.eat_ident() {
                                self.err_here("invalid syntax, expected identifier");
                                break;
                            }
                        }
                    }
                    self.builder.finish(); // ContractPath
                    if self.eat(Token::LParen) {
                        self.stack.push(Frame::ContractArgs { first: true });
                    } else {
                        self.builder.finish(); // ContractExpr
                    }
                }
                Token::LParen => {
                    self.builder.start(Rule::UnitContract);
                    self.bump(); // (
                    self.stack.push(Frame::UnitContractItems { first: true });
                }
                _ => {
                    self.err_here("invalid syntax, expected type contract");
                    self.builder.start(Rule::Error);
                    self.builder.finish();
                }
            },
            Frame::ContractArgs { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish();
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
                self.stack.push(Frame::ContractArgs { first: false });
                if self.at(Token::LBracket) {
                    self.builder.start(Rule::ContractArray);
                    self.bump();
                    self.stack.push(Frame::ContractArrayItems { first: true });
                } else {
                    self.stack.push(Frame::Contract);
                }
            }
            Frame::ContractArrayItems { first } => {
                if self.eat(Token::RBracket) {
                    self.builder.finish(); // ContractArray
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
                self.stack.push(Frame::ContractArrayItems { first: false });
                self.stack.push(Frame::Contract);
            }
            Frame::UnitContractItems { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish(); // UnitContract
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
                self.stack.push(Frame::UnitContractItems { first: false });
                self.stack.push(Frame::Contract);
            }
            Frame::FnContractParams { first } => {
                if self.eat(Token::RParen) {
                    return;
                }
                if self.eof() {
                    self.err_here("invalid syntax, expected ')'");
                    return;
                }
                if !first && !self.eat(Token::Comma) {
                    self.err_here("invalid syntax, expected ',' or ')'");
                    return;
                }
                if self.eat(Token::RParen) {
                    return;
                }
                self.stack.push(Frame::FnContractParams { first: false });
                if self.at(Token::LBracket) {
                    self.err_cur_token(
                        "invalid syntax, expected a parameter type, not a type list",
                    );
                    self.builder.start(Rule::Error);
                    self.builder.start(Rule::ContractArray);
                    self.bump();
                    self.stack.push(Frame::Finish); // Error
                    self.stack.push(Frame::ContractArrayItems { first: true });
                } else {
                    self.stack.push(Frame::Contract);
                }
            }
            Frame::FnContractAfterParams {
                allow_missing_arrow,
            } => {
                if self.eat(Token::Arrow) {
                    self.stack.push(Frame::Finish); // FunctionContract
                    self.stack.push(Frame::Contract);
                } else {
                    if !allow_missing_arrow {
                        self.err_here("invalid syntax, expected '->' and a return type");
                    }
                    self.builder.finish(); // FunctionContract
                }
            }
            _ => unreachable!("non-ty frame: {frame:?}"),
        }
    }
}
