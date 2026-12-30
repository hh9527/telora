//! Automated syntax migrations for Telora source files.
use crate::syntax::telora::{
    CstData, Token,
    cst::{Node, NodeRef},
};

pub struct FixResult {
    pub output: String,
    pub fixes: usize,
}

/// Apply safe, deterministic syntax migrations to a complete Telora source.
/// Currently migrates deprecated `# ...` line comments to `// ...` while
/// preserving byte-0 `#!...` shebangs and string literals verbatim.
pub fn fix(source: &str) -> Result<FixResult, String> {
    let mut database = crate::SourceDatabase::default();
    let id = database.add("<fix>", source);
    let original = crate::syntax::telora::parse(id, source);
    if let Some(error) = original
        .diagnostics
        .iter()
        .find(|d| d.severity == crate::source::Severity::Error)
    {
        return Err(database.render(error));
    }
    let spans = legacy_comment_spans(&original.syntax);
    if spans.is_empty() {
        return Ok(FixResult {
            output: source.to_owned(),
            fixes: 0,
        });
    }
    let fixes = spans.len();
    let mut output = source.to_owned();
    for span in spans.into_iter().rev() {
        if output.as_bytes().get(span.start) != Some(&b'#') {
            return Err("unexpected legacy comment span; source was not written".into());
        }
        output.replace_range(span.start..span.start + 1, "//");
    }
    let fixed_id = database.add("<fix-check>", &output);
    let fixed = crate::syntax::telora::parse(fixed_id, &output);
    // Fail closed: migrated source must parse without errors or remaining legacy comments.
    if fixed.has_errors() || !legacy_comment_spans(&fixed.syntax).is_empty() {
        return Err("migration did not produce clean source; source was not written".into());
    }
    Ok(FixResult { output, fixes })
}

fn legacy_comment_spans(cst: &CstData) -> Vec<core::ops::Range<usize>> {
    let mut spans = Vec::new();
    for index in 0..cst.node_count() {
        let node = NodeRef(index);
        if matches!(cst.get(node), Node::Token(Token::LegacyComment, _)) {
            spans.push(cst.span(node));
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_hash_comments_and_is_idempotent() {
        let input = concat!(
            "# leading\n",
            "    # indented\r\n",
            "def x = 1; # trailing\n",
            "def y = 2; # eof",
        );
        let result = fix(input).unwrap();
        assert_eq!(result.fixes, 4);
        assert_eq!(
            result.output,
            concat!(
                "// leading\n",
                "    // indented\r\n",
                "def x = 1; // trailing\n",
                "def y = 2; // eof",
            )
        );
        let second = fix(&result.output).unwrap();
        assert_eq!(second.fixes, 0);
        assert_eq!(second.output, result.output);
    }

    #[test]
    fn preserves_shebang_strings_and_modern_comments() {
        let input = concat!(
            "#!/usr/bin/env telora\n",
            "// keep line comment\n",
            "/* # keep in block comment */\n",
            "def a = \"# in string\";\n",
            "def b = `# in concat`;\n",
            "def c = r#\"# in raw\"#;\n",
            "def d = r##\"a # b\"##;\n",
            "def e = \"\"\"\n  | # in multi\n  \"\"\";\n",
            "def f = b\"# in bytes\";\n",
            "def g = 1; // # in line comment\n",
            "# migrate me\n",
        );
        let result = fix(input).unwrap();
        assert_eq!(result.fixes, 1);
        assert!(result.output.starts_with("#!/usr/bin/env telora\n"));
        assert!(result.output.contains("/* # keep in block comment */"));
        assert!(result.output.contains("\"# in string\""));
        assert!(result.output.contains("`# in concat`"));
        assert!(result.output.contains("r#\"# in raw\"#"));
        assert!(result.output.contains("r##\"a # b\"##"));
        assert!(result.output.contains("| # in multi"));
        assert!(result.output.contains("b\"# in bytes\""));
        assert!(result.output.contains("// # in line comment"));
        assert!(result.output.ends_with("// migrate me\n"));
    }

    #[test]
    fn rejects_invalid_source() {
        assert!(fix("# old\ndef x = [;").is_err());
    }
}
