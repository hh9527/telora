//! Pure-Rust, zero-dependency, explicit-stack lossless lexer & CST parser for Telora.
pub mod cst;
pub mod lexer;
mod parser;
pub mod token;

pub use cst::{CstChildren, CstData, CstIndex, Node, NodeRef, Rule, Span};
pub use token::Token;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub span: Span,
    pub message: String,
}

impl ParseError {
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub struct ParseOutput {
    pub syntax: CstData,
    pub errors: Vec<ParseError>,
}

pub fn parse(source: &str) -> ParseOutput {
    parse_cancellable(source, &mut || false).expect("uncancelled parse")
}

pub fn parse_cancellable(
    source: &str,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<ParseOutput> {
    if cancelled() {
        return None;
    }
    let lexed = lexer::lex_cancellable(source, cancelled)?;
    if cancelled() {
        return None;
    }
    parser::parse_cancellable(source, lexed, cancelled)
}

pub fn parse_chunks_cancellable<'a>(
    chunks: impl Iterator<Item = &'a str>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<ParseOutput> {
    if cancelled() {
        return None;
    }
    let mut source = String::new();
    for (idx, chunk) in chunks.enumerate() {
        if idx % 256 == 0 && cancelled() {
            return None;
        }
        source.push_str(chunk);
    }
    parse_cancellable(&source, cancelled)
}

#[cfg(test)]
mod tests;
