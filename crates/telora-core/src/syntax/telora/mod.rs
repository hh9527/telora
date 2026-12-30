pub mod ast;
pub mod cst;
mod token;
pub use cst::CstData;
pub use token::Token;

fn convert_errors(errors: Vec<telora_cst::ParseError>) -> Vec<cst::Diagnostic> {
    errors
        .into_iter()
        .map(|error| {
            cst::Diagnostic::error()
                .with_message(error.message)
                .with_labels(vec![codespan_reporting::diagnostic::Label::primary(
                    (),
                    error.span,
                )])
        })
        .collect()
}

/// Parse with cooperative cancellation. A cancelled parse publishes no CST.
/// Checks during chunk gathering, lexing, parsing, and structural validation.
/// Individual node operations are not preemptible.
pub fn parse_document_cancellable(
    source_id: crate::source::SourceId,
    source: &crate::document::DocumentText,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<super::Parse<CstData>> {
    let mut is_cancelled = false;
    let mut check = || {
        if !is_cancelled && cancelled() {
            is_cancelled = true;
        }
        is_cancelled
    };
    let output = telora_cst::parse_chunks_cancellable(source.chunks(), &mut check)?;
    finish_parse_cancellable(
        source_id,
        output.syntax,
        convert_errors(output.errors),
        &mut check,
    )
}

pub fn parse(source_id: crate::source::SourceId, source: &str) -> super::Parse<CstData> {
    let output = telora_cst::parse(source);
    finish_parse_cancellable(
        source_id,
        output.syntax,
        convert_errors(output.errors),
        &mut || false,
    )
    .expect("uncancelled parse")
}

pub fn parse_document(
    source_id: crate::source::SourceId,
    source: &crate::document::DocumentText,
) -> super::Parse<CstData> {
    parse_document_cancellable(source_id, source, &mut || false).expect("uncancelled parse")
}

fn finish_parse_cancellable(
    source_id: crate::source::SourceId,
    syntax: CstData,
    diagnostics: Vec<cst::Diagnostic>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<super::Parse<CstData>> {
    if cancelled() {
        return None;
    }
    let mut diagnostics = super::convert_diagnostics(source_id, diagnostics);
    let mut starts: std::collections::BTreeSet<_> = diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.locs.first().map(|loc| loc.start))
        .collect();
    for issue in ast::validate_cancellable(source_id, &syntax, cancelled)? {
        if cancelled() {
            return None;
        }
        let diagnostic = issue.into_diagnostic();
        let start = diagnostic.locs[0].start;
        if starts.insert(start) {
            diagnostics.push(diagnostic);
        }
    }
    for index in 0..syntax.node_count() {
        if index % 1024 == 0 && cancelled() {
            return None;
        }
        let node = cst::NodeRef(index);
        if matches!(syntax.get(node), cst::Node::Token(Token::LegacyComment, _)) {
            diagnostics.push(crate::source::Diagnostic {
                severity: crate::source::Severity::Warning,
                message:
                    "deprecated '#' line comment; use '//' instead (run 'telora fix' to migrate)"
                        .into(),
                locs: vec![
                    crate::source::Location::from_usize(source_id, syntax.span(node))
                        .expect("lexer span fits registered source"),
                ],
            });
        }
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.locs.first().map_or(u32::MAX, |loc| loc.start));
    if cancelled() {
        return None;
    }
    Some(super::Parse {
        syntax,
        diagnostics,
    })
}

#[cfg(test)]
mod tests;
