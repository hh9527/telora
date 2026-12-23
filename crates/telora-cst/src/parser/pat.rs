//! Pattern parsing (identifier, literal, constructor, tuple, struct).
use super::{Frame, Parser};
use crate::{Rule, Token};

impl Parser<'_> {
    pub(crate) fn step_pat(&mut self, frame: Frame) {
        match frame {
            Frame::Pattern => match self.current() {
                Token::Placeholder => {
                    self.builder.start(Rule::IdentifierPattern);
                    self.bump();
                    self.builder.finish();
                }
                Token::Identifier => {
                    if self.nth(1) == Token::DoubleColon {
                        self.builder.start(Rule::ConstructorPattern);
                        self.builder.start(Rule::StaticPath);
                        self.bump();
                        while self.eat(Token::DoubleColon) {
                            if !self.eat(Token::Identifier) {
                                self.err_here("invalid syntax, expected identifier");
                                break;
                            }
                        }
                        self.builder.finish(); // StaticPath
                        if self.eat(Token::LParen) {
                            self.stack.push(Frame::EnumVariantAfterLParen); // ) + finish
                            self.stack.push(Frame::Pattern);
                        } else {
                            self.builder.finish(); // ConstructorPattern
                        }
                    } else if self.nth(1) == Token::Dot {
                        self.builder.start(Rule::ConstructorPattern);
                        self.bump();
                        while self.eat(Token::Dot) {
                            if !self.eat(Token::Identifier) {
                                self.err_here("invalid syntax, expected identifier");
                                break;
                            }
                        }
                        if self.eat(Token::LParen) {
                            self.stack.push(Frame::EnumVariantAfterLParen);
                            self.stack.push(Frame::Pattern);
                        } else {
                            self.builder.finish();
                        }
                    } else if self.nth(1) == Token::LParen {
                        self.builder.start(Rule::ConstructorPattern);
                        self.bump();
                        self.bump(); // (
                        self.stack.push(Frame::EnumVariantAfterLParen);
                        self.stack.push(Frame::Pattern);
                    } else {
                        self.builder.start(Rule::IdentifierPattern);
                        self.bump();
                        self.builder.finish();
                    }
                }
                Token::Int => {
                    self.builder.start(Rule::IntPattern);
                    self.bump();
                    self.builder.finish();
                }
                Token::Float => {
                    self.builder.start(Rule::FloatPattern);
                    self.bump();
                    self.builder.finish();
                }
                Token::DoubleQuote | Token::RawString => {
                    self.builder.start(Rule::StringPattern);
                    self.stack.push(Frame::Finish);
                    self.stack.push(Frame::StringLiteral);
                }
                Token::LParen => {
                    self.builder.start(Rule::TuplePattern);
                    self.bump();
                    self.stack.push(Frame::TuplePatItems { first: true });
                }
                Token::LBrace => {
                    self.builder.start(Rule::StructPattern);
                    self.bump();
                    self.stack.push(Frame::StructPatFields { first: true });
                }
                _ => {
                    self.err_here("invalid syntax, expected pattern");
                    self.builder.start(Rule::Error);
                    self.builder.finish();
                }
            },
            Frame::TuplePatItems { first } => {
                if self.eat(Token::RParen) {
                    self.builder.finish(); // TuplePattern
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
                self.stack.push(Frame::TuplePatItems { first: false });
                self.stack.push(Frame::Pattern);
            }
            Frame::StructPatFields { first } => {
                if self.eat(Token::RBrace) {
                    self.builder.finish(); // StructPattern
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
                self.builder.start(Rule::StructPatternField);
                self.expect(Token::Identifier);
                self.stack.push(Frame::StructPatFields { first: false });
                if self.eat(Token::Colon) {
                    self.stack.push(Frame::Finish); // StructPatternField
                    self.stack.push(Frame::Pattern);
                } else {
                    self.builder.finish(); // StructPatternField
                }
            }
            _ => unreachable!("non-pat frame: {frame:?}"),
        }
    }
}
