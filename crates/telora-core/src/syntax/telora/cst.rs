//! Flat semantic CST: stable node indices and borrowed traversal, without parser state.
pub type Diagnostic = codespan_reporting::diagnostic::Diagnostic<()>;
pub use telora_cst::{CstChildren, CstData, CstIndex, Node, NodeRef, Rule, Span};
