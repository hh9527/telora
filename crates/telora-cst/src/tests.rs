use crate::{CstData, Node, NodeRef, Rule, Token, lexer, parse, parse_cancellable};

fn reconstruct(cst: &CstData, source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for i in 0..cst.node_count() {
        let nr = NodeRef(i);
        if let Node::Token(..) = cst.get(nr) {
            out.push_str(&source[cst.span(nr)]);
        }
    }
    out
}

fn non_trivia_tokens(source: &str) -> Vec<(Token, &str)> {
    let lexed = lexer::lex(source);
    lexed
        .tokens
        .into_iter()
        .zip(lexed.spans)
        .filter(|(t, _)| !matches!(t, Token::Whitespace | Token::Comment))
        .map(|(t, s)| (t, &source[s]))
        .collect()
}

#[test]
fn node_size_is_8_bytes_on_64_bit() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(core::mem::size_of::<Node>(), 8);
}

#[test]
fn lexer_raw_strings_escapes_bytes_and_concat_interpolation() {
    let raw = "r\"\" r#\"a\"b\"# r##\"x\"#y\"##";
    let toks = non_trivia_tokens(raw);
    assert_eq!(
        toks,
        vec![
            (Token::RawString, "r\"\""),
            (Token::RawString, "r#\"a\"b\"#"),
            (Token::RawString, "r##\"x\"#y\"##"),
        ]
    );

    let interp = r#"`a \{b + `c \{d}`} e`"#;
    let toks = non_trivia_tokens(interp);
    assert_eq!(
        toks.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        vec![
            Token::Backtick,
            Token::StringText,
            Token::InterpolationStart,
            Token::Identifier,
            Token::Plus,
            Token::Backtick,
            Token::StringText,
            Token::InterpolationStart,
            Token::Identifier,
            Token::RBrace,
            Token::Backtick,
            Token::RBrace,
            Token::StringText,
            Token::Backtick,
        ]
    );

    let esc = r#""\n\x41\u{1F600}\q""#;
    let lexed = lexer::lex(esc);
    assert_eq!(
        lexed.tokens,
        vec![
            Token::DoubleQuote,
            Token::EscapeSequence,
            Token::EscapeSequence,
            Token::EscapeSequence,
            Token::UnknownEscapeSequence,
            Token::DoubleQuote,
        ]
    );
    assert_eq!(lexed.errors.len(), 1);
    assert!(lexed.errors[0].message.contains("unsupported string escape"));

    let unterm = "\"\\";
    let lexed = lexer::lex(unterm);
    assert_eq!(
        lexed.tokens,
        vec![Token::DoubleQuote, Token::UnterminatedEscapeSequence]
    );
    assert_eq!(lexed.errors.len(), 1);

    let proj = "t.0.1 + 0.1";
    let toks = non_trivia_tokens(proj);
    assert_eq!(
        toks,
        vec![
            (Token::Identifier, "t"),
            (Token::Dot, "."),
            (Token::Int, "0"),
            (Token::Dot, "."),
            (Token::Int, "1"),
            (Token::Plus, "+"),
            (Token::Float, "0.1"),
        ]
    );

    let bytes = r#"b"hi\n""#;
    assert_eq!(non_trivia_tokens(bytes), vec![(Token::Bytes, r#"b"hi\n""#)]);

    let words = "json yaml toml";
    assert_eq!(
        non_trivia_tokens(words),
        vec![
            (Token::Identifier, "json"),
            (Token::Identifier, "yaml"),
            (Token::Identifier, "toml"),
        ]
    );
}

#[test]
fn cancellation_latches_on_long_tokens() {
    let long_ws_escape = format!("\"\\{}\"", " ".repeat(2 * 1024 * 1024));
    for (prefix, suffix) in [("\"", "\""), ("#", "\n1"), ("r##\"", "\"##"), ("", "")] {
        let text = format!("{prefix}{}{suffix}", "x".repeat(2 * 1024 * 1024));
        let mut calls = 0usize;
        let stop_at = 2;
        let parsed = parse_cancellable(&text, &mut || {
            calls += 1;
            calls == stop_at
        });
        assert!(parsed.is_none(), "expected cancellation for {prefix:?}");
        assert_eq!(calls, stop_at);
        let full = parse_cancellable(&text, &mut || false).expect("normal parse");
        assert!(full.errors.is_empty(), "errors for {prefix:?}: {:?}", full.errors);
        assert_eq!(reconstruct(&full.syntax, &text), text);
    }
    let long_num = "1".repeat(2 * 1024 * 1024);
    for (label, text) in [("number", long_num.as_str()), ("ws_escape", long_ws_escape.as_str())] {
        let mut calls = 0usize;
        let stop_at = 2;
        let parsed = parse_cancellable(text, &mut || {
            calls += 1;
            calls == stop_at
        });
        assert!(parsed.is_none(), "expected cancellation for {label}");
        assert_eq!(calls, stop_at);
        let full = parse_cancellable(text, &mut || false).expect("normal parse");
        assert!(full.errors.is_empty(), "errors for {label}: {:?}", full.errors);
        assert_eq!(reconstruct(&full.syntax, text), text);
    }
}

#[test]
fn deep_nesting_and_long_chains_use_bounded_native_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let depth = 20_000;
            for (open, close) in [("(", ")"), ("[", "]")] {
                let text = format!("{}1{}", open.repeat(depth), close.repeat(depth));
                let parsed = parse(&text);
                assert!(parsed.errors.is_empty(), "errors: {:?}", parsed.errors);
                assert!(parsed.syntax.node_count() > depth);
                assert_eq!(reconstruct(&parsed.syntax, &text), text);
            }
            let text = format!("{}1", "1 + ".repeat(depth));
            let parsed = parse(&text);
            assert!(parsed.errors.is_empty(), "errors: {:?}", parsed.errors);
            assert_eq!(reconstruct(&parsed.syntax, &text), text);

            // All 8 flat chain shapes from `codegen_stack_safety.rs`
            for value in [
                format!("{}1", "1 + ".repeat(2000)),
                format!("1{}", ".ty!(Int)".repeat(2000)),
                format!("1{}", ".dbg!()".repeat(2000)),
                format!("1{}", " |> fn(x) { x }".repeat(2000)),
                format!(
                    "do {{ def ident: Fn(Int) -> Int = fn(x) {{ x }}; ident{}(1) }}",
                    "\\(_)".repeat(2000)
                ),
                format!(
                    "do {{ type R = struct {{ a: Int }}; let r: R = {{ a: 1 }}; (r{}).a }}",
                    " <~ { a: 1 }".repeat(2000)
                ),
                format!(
                    "do {{ type R = struct {{ a: Int }}; let r: R = {{ a: 1 }}; r{}.a }}",
                    ".{a}.ty!(R)".repeat(2000)
                ),
                format!(
                    "do {{ type R = struct {{ next: Fn() -> Array(R), a: Int }}; def make: Fn() -> Array(R) = fn() {{ [{{ next: make, a: 1 }}] }}; make()[0]{}.a }}",
                    ".next()[0]".repeat(2000)
                ),
            ] {
                let parsed = parse(&value);
                assert!(
                    parsed.errors.is_empty(),
                    "chain errors for {}: {:?}",
                    &value[..value.len().min(80)],
                    parsed.errors
                );
                assert_eq!(reconstruct(&parsed.syntax, &value), value);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn recovery_fixtures_are_lossless_and_preserve_following_bindings() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/hir-lower");

    let text = std::fs::read_to_string(base.join("delimiter-recovery.telora")).unwrap();
    let parsed = parse(&text);
    assert_eq!(reconstruct(&parsed.syntax, &text), text);
    assert_eq!(parsed.errors.len(), 1, "{:?}", parsed.errors);
    assert!(parsed.errors[0].message.contains(']'), "{:?}", parsed.errors);
    assert_eq!(parsed.errors[0].span.start, text.find(')').unwrap());
    assert_eq!(parsed.errors[0].span.start, parsed.errors[0].span.end);

    let text = std::fs::read_to_string(base.join("unclosed-string.telora")).unwrap();
    let parsed = parse(&text);
    assert_eq!(reconstruct(&parsed.syntax, &text), text);
    assert!(
        parsed.errors.iter().any(|e| e.message.contains("unclosed string")),
        "{:?}",
        parsed.errors
    );

    let text = std::fs::read_to_string(base.join("trivia-only.telora")).unwrap();
    let parsed = parse(&text);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, &text), text);
    assert!(parsed.syntax.match_rule(NodeRef::ROOT, Rule::Program));

    let text = std::fs::read_to_string(base.join("static-modules.telora")).unwrap();
    let parsed = parse(&text);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, &text), text);
}

#[test]
fn contextual_keywords_work_as_identifiers_without_breaking_syntax() {
    let cases = [
        "type Foo = struct { name: String, type: Int };",
        "def a = { name: \"x\", type: 1 };",
        "def b = { type };",
        "def f = fn(trait) { trait.relation };",
        "def g = fn(x) { type == 1 };",
        "def h = fn(x: Int) -> Int { let r = x.type; r };",
        "def sig: Fn(Int) -> Int = fn(x) { x };",
        "def p = match v { { type: t } => t };",
    ];
    for src in cases {
        let parsed = parse(src);
        assert!(parsed.errors.is_empty(), "errors for {src:?}: {:?}", parsed.errors);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
    }

    // Verify `T.type` still parses as MetadataSuffix.
    let meta = parse("def m = T.type;");
    assert!(meta.errors.is_empty(), "{:?}", meta.errors);
    let mut found_meta = false;
    for i in 0..meta.syntax.node_count() {
        if meta.syntax.match_rule(NodeRef(i), Rule::MetadataSuffix) {
            found_meta = true;
            break;
        }
    }
    assert!(found_meta, "expected MetadataSuffix for T.type");

    // Verify `Fn(Int) -> Int` still parses as FunctionContract.
    let fnc = parse("def sig: Fn(Int) -> Int = fn(x) { x };");
    assert!(fnc.errors.is_empty(), "{:?}", fnc.errors);
    let mut found_fn_contract = false;
    for i in 0..fnc.syntax.node_count() {
        if fnc.syntax.match_rule(NodeRef(i), Rule::FunctionContract) {
            found_fn_contract = true;
            break;
        }
    }
    assert!(found_fn_contract, "expected FunctionContract for Fn(Int) -> Int");
}

#[test]
fn unclosed_bytes_and_escaped_newline_preserve_bytes_token() {
    for src in ["b\"abc", "b\""] {
        let parsed = parse(src);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
        assert!(
            parsed
                .errors
                .iter()
                .any(|e| e.message.contains("unclosed bytes literal")),
            "errors for {src:?}: {:?}",
            parsed.errors
        );
        assert_eq!(non_trivia_tokens(src), vec![(Token::Bytes, src)]);
    }

    let escaped_nl = "b\"a\\\nb\"";
    let parsed = parse(escaped_nl);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, escaped_nl), escaped_nl);
    assert_eq!(
        non_trivia_tokens(escaped_nl),
        vec![(Token::Bytes, escaped_nl)]
    );
}

#[test]
fn empty_rhs_pattern_let_completes_as_let_pattern_binding() {
    let src = "do { let (a, b) = ; a }";
    let parsed = parse(src);
    assert_eq!(reconstruct(&parsed.syntax, src), src);
    let mut found_pattern = false;
    let mut found_plain = false;
    for i in 0..parsed.syntax.node_count() {
        let nr = NodeRef(i);
        if parsed.syntax.match_rule(nr, Rule::LetPatternBinding) {
            found_pattern = true;
        }
        if parsed.syntax.match_rule(nr, Rule::LetBinding) {
            found_plain = true;
        }
    }
    assert!(found_pattern, "expected Rule::LetPatternBinding");
    assert!(!found_plain, "did not expect Rule::LetBinding");
}
