use crate::{CstData, Node, NodeRef, Rule, Token, lexer, parse, parse_cancellable, parse_chunks_cancellable};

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
        .filter(|(t, _)| !t.is_trivia())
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
            (Token::RawStringStart, "r\""),
            (Token::RawStringEnd, "\""),
            (Token::RawStringStart, "r#\""),
            (Token::StringText, "a\"b"),
            (Token::RawStringEnd, "\"#"),
            (Token::RawStringStart, "r##\""),
            (Token::StringText, "x\"#y"),
            (Token::RawStringEnd, "\"##"),
        ]
    );

    let interp = r#"`a \{b + `c \{d}`} e`"#;
    let toks = non_trivia_tokens(interp);
    assert_eq!(
        toks.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
        vec![
            Token::ConcatStart,
            Token::StringText,
            Token::InterpolationStart,
            Token::Identifier,
            Token::Plus,
            Token::ConcatStart,
            Token::StringText,
            Token::InterpolationStart,
            Token::Identifier,
            Token::RBrace,
            Token::ConcatEnd,
            Token::RBrace,
            Token::StringText,
            Token::ConcatEnd,
        ]
    );

    let esc = r#""\n\x41\u{1F600}\q""#;
    let lexed = lexer::lex(esc);
    assert_eq!(
        lexed.tokens,
        vec![
            Token::StringStart,
            Token::EscChar,
            Token::EscAscii,
            Token::EscUnicode,
            Token::EscUnknown,
            Token::StringText,
            Token::StringEnd,
        ]
    );
    assert_eq!(&esc[lexed.spans[4].clone()], "\\");
    assert_eq!(&esc[lexed.spans[5].clone()], "q");
    assert_eq!(lexed.errors.len(), 1);
    assert!(lexed.errors[0].message.contains("unsupported string escape"));

    let unterm = "\"\\";
    let lexed = lexer::lex(unterm);
    assert_eq!(
        lexed.tokens,
        vec![Token::StringStart, Token::EscUnterminated, Token::StringEnd]
    );
    assert_eq!(lexed.spans[2], 2..2);
    assert_eq!(lexed.errors.len(), 2);
    assert!(lexed.errors[0].message.contains("unterminated string escape"));
    assert!(lexed.errors[1].message.contains("unclosed string"));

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
    assert_eq!(
        non_trivia_tokens(bytes),
        vec![
            (Token::BytesStart, "b\""),
            (Token::StringText, "hi"),
            (Token::EscChar, "\\n"),
            (Token::BytesEnd, "\""),
        ]
    );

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
    for (prefix, suffix) in [("\"", "\""), ("//", "\n1"), ("/*", "*/"), ("r##\"", "\"##"), ("", "")] {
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
    let expected = [
        (
            "b\"abc",
            vec![
                (Token::BytesStart, "b\""),
                (Token::StringText, "abc"),
                (Token::BytesEnd, ""),
            ],
        ),
        (
            "b\"",
            vec![(Token::BytesStart, "b\""), (Token::BytesEnd, "")],
        ),
    ];
    for (src, tokens) in expected {
        let lexed = lexer::lex(src);
        assert_eq!(lexed.errors.len(), 1, "lexer errors for {src:?}: {:?}", lexed.errors);
        let parsed = parse(src);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
        let mut rebuilt = String::new();
        for i in 0..parsed.syntax.node_count() {
            let nr = NodeRef(i);
            if let Node::Token(tok, _) = parsed.syntax.get(nr) {
                let span = parsed.syntax.span(nr);
                if !tok.write_from_len(span.end - span.start, &mut rebuilt) {
                    rebuilt.push_str(&src[span]);
                }
            }
        }
        assert_eq!(rebuilt, src);
        assert_eq!(parsed.errors.len(), 1, "errors for {src:?}: {:?}", parsed.errors);
        assert!(
            parsed.errors[0].message.contains("unclosed bytes literal"),
            "errors for {src:?}: {:?}",
            parsed.errors
        );
        assert_eq!(non_trivia_tokens(src), tokens);
    }

    let escaped_nl = "b\"a\\\nb\"";
    let parsed = parse(escaped_nl);
    assert_eq!(reconstruct(&parsed.syntax, escaped_nl), escaped_nl);
    assert_eq!(parsed.errors.len(), 1, "{:?}", parsed.errors);
    assert!(
        parsed.errors[0].message.contains("unsupported bytes escape"),
        "{:?}",
        parsed.errors
    );
    assert_eq!(
        non_trivia_tokens(escaped_nl),
        vec![
            (Token::BytesStart, "b\""),
            (Token::StringText, "a"),
            (Token::EscUnknown, "\\"),
            (Token::StringText, "\nb"),
            (Token::BytesEnd, "\""),
        ]
    );
}

#[test]
fn bytes_literal_supports_nul_and_full_hex_escapes() {
    let src = "b\"\\0\\x00\\x54\\xff\"";
    let parsed = parse(src);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, src), src);
    assert_eq!(
        non_trivia_tokens(src),
        vec![
            (Token::BytesStart, "b\""),
            (Token::EscChar, "\\0"),
            (Token::EscAscii, "\\x00"),
            (Token::EscAscii, "\\x54"),
            (Token::EscAscii, "\\xff"),
            (Token::BytesEnd, "\""),
        ]
    );
    let bad = "b\"\\x1\"";
    let parsed_bad = parse(bad);
    assert_eq!(parsed_bad.errors.len(), 1, "{:?}", parsed_bad.errors);
}

#[test]
fn unclosed_raw_strings_report_single_parser_error() {
    let cases = [
        (
            "r\"",
            vec![(Token::RawStringStart, "r\""), (Token::RawStringEnd, "")],
        ),
        (
            "r#\"abc",
            vec![
                (Token::RawStringStart, "r#\""),
                (Token::StringText, "abc"),
                (Token::RawStringEnd, ""),
            ],
        ),
        (
            "r##\"a\"#b",
            vec![
                (Token::RawStringStart, "r##\""),
                (Token::StringText, "a\"#b"),
                (Token::RawStringEnd, ""),
            ],
        ),
    ];
    for (src, tokens) in cases {
        let lexed = lexer::lex(src);
        assert_eq!(lexed.errors.len(), 1, "lexer errors for {src:?}: {:?}", lexed.errors);
        let parsed = parse(src);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
        let mut rebuilt = String::new();
        for i in 0..parsed.syntax.node_count() {
            let nr = NodeRef(i);
            if let Node::Token(tok, _) = parsed.syntax.get(nr) {
                let span = parsed.syntax.span(nr);
                if !tok.write_from_len(span.end - span.start, &mut rebuilt) {
                    rebuilt.push_str(&src[span]);
                }
            }
        }
        assert_eq!(rebuilt, src);
        assert_eq!(parsed.errors.len(), 1, "errors for {src:?}: {:?}", parsed.errors);
        assert!(
            parsed.errors[0].message.contains("unclosed raw string"),
            "errors for {src:?}: {:?}",
            parsed.errors
        );
        assert_eq!(non_trivia_tokens(src), tokens);
    }

    // Nested unclosed string inside unclosed concat interpolation unwinds both cleanly.
    let nested = "`outer \\{ \"inner";
    let nested_toks = non_trivia_tokens(nested);
    assert!(nested_toks.contains(&(Token::StringEnd, "")));
    assert!(nested_toks.contains(&(Token::ConcatEnd, "")));
    let nested_parsed = parse(nested);
    assert_eq!(reconstruct(&nested_parsed.syntax, nested), nested);
    assert!(
        nested_parsed
            .errors
            .iter()
            .any(|e| e.message.contains("unclosed string")),
        "{:?}",
        nested_parsed.errors
    );
    assert!(
        nested_parsed
            .errors
            .iter()
            .any(|e| e.message.contains("expected '}'")),
        "{:?}",
        nested_parsed.errors
    );
    assert!(
        nested_parsed
            .errors
            .iter()
            .any(|e| e.message.contains("unclosed concat string")),
        "{:?}",
        nested_parsed.errors
    );

    // Repeated quotes immediately before the closing delimiter must not swallow or prematurely close.
    let repeated = r##"r#"a""#"##;
    let parsed = parse(repeated);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, repeated), repeated);
    assert_eq!(
        non_trivia_tokens(repeated),
        vec![
            (Token::RawStringStart, "r#\""),
            (Token::StringText, "a\""),
            (Token::RawStringEnd, "\"#"),
        ]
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

#[test]
fn whitespace_tokens_split_runs_and_reconstruct_from_length() {
    let ws = "   \t\t\r\n\r\n\r\r\n\n\n\x0B\x0C";
    let lexed = lexer::lex(ws);
    assert!(lexed.errors.is_empty(), "{:?}", lexed.errors);
    let pairs: Vec<(Token, usize)> = lexed
        .tokens
        .iter()
        .zip(lexed.spans.iter())
        .map(|(&t, s)| (t, s.end - s.start))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (Token::Spaces, 3),
            (Token::Tabs, 2),
            (Token::Crlf, 4),
            (Token::Cr, 1),
            (Token::Crlf, 2),
            (Token::Lf, 2),
            (Token::VTab, 1),
            (Token::FormFeed, 1),
        ]
    );
    let mut rebuilt = String::new();
    for (tok, len) in pairs {
        assert!(tok.write_from_len(len, &mut rebuilt), "expected length-reconstructible {tok:?}");
    }
    assert_eq!(rebuilt, ws);

    // Verify full mixed snippet reconstructs identically via write_from_len fallback.
    let snippet = concat!(
        "#!/usr/bin/env telora\n",
        "use std::json as j;\r\n\r\n",
        "// line comment\n",
        "# legacy comment\n",
        "/* outer /* inner */ outer */\n",
        "\t// comment\r\r\n",
        "data cfg = import(json) \"./a.json\";\n",
        "def s = `hi \\{x} \"ok\"\\n\\x41\\u{1F600}`;\n",
        "def r = r##\"a\"#b\"##;\n",
        "def b = b\"hi\\n\";\n",
    );
    let parsed = parse(snippet);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    let mut out = String::with_capacity(snippet.len());
    for i in 0..parsed.syntax.node_count() {
        let nr = NodeRef(i);
        if let Node::Token(tok, _) = parsed.syntax.get(nr) {
            let span = parsed.syntax.span(nr);
            if !tok.write_from_len(span.end - span.start, &mut out) {
                out.push_str(&snippet[span]);
            }
        }
    }
    assert_eq!(out, snippet);
}

#[test]
fn chunked_parse_matches_contiguous_across_every_boundary() {
    let source = concat!(
        "#!/usr/bin/env telora\n",
        "use std::json as j;\r\n\r\n",
        "// line comment\n",
        "# legacy comment\n",
        "/* outer /* inner */ outer */\n",
        "decl foo: Fn(Int) -> Int;\r\r\n",
        "data cfg = import(json) \"./a.json\";\n",
        "data y = import(yaml) \"./b.yaml\";\n",
        "data t = import(toml) \"./c.toml\";\n",
        "def f = fn(x) { [ ...x ] |> g\\(_0, _1234567890123) };\n",
        "def i = interpreter!(1);\n",
        "def u = a <~ { k: 1 };\n",
        "def r = r##\"a\"#\"\"##;\n",
        "def b = b\"hi\\n\";\n",
        "def c = `a \\{b} c`;\n",
        "def e = \"\\u{1F600}\\x41\\   \\n\";\n",
        "def n = 123.45e-6;\n",
        "// trailing comment",
    );
    let fingerprint = |cst: &CstData| {
        (0..cst.node_count())
            .map(|i| {
                let nr = NodeRef(i);
                match cst.get(nr) {
                    Node::Rule(r, off) => (Some(r), None, usize::from(off), cst.span(nr)),
                    Node::Token(t, _) => (None, Some(t), 0, cst.span(nr)),
                }
            })
            .collect::<Vec<_>>()
    };

    let contiguous = parse(source);
    assert!(contiguous.errors.is_empty(), "{:?}", contiguous.errors);
    let expected_fp = fingerprint(&contiguous.syntax);

    for step in [1usize, 2, 3, 5] {
        let mut chunks = Vec::new();
        let mut chars = source.char_indices().peekable();
        while let Some(&(start, _)) = chars.peek() {
            let mut end = source.len();
            for _ in 0..step {
                chars.next();
            }
            if let Some(&(next_start, _)) = chars.peek() {
                end = next_start;
            }
            chunks.push(&source[start..end]);
        }
        let chunked = parse_chunks_cancellable(chunks.into_iter(), &mut || false)
            .expect("uncancelled chunked parse");
        assert_eq!(chunked.errors, contiguous.errors, "step={step}");
        assert_eq!(fingerprint(&chunked.syntax), expected_fp, "step={step}");
    }

    // Also verify unclosed literals & escapes across 1-char chunks match contiguous parse.
    for broken in [
        "def x = \"abc",
        "def x = r##\"a\"#b",
        "def x = b\"hi\\",
        "def x = \"\\u{12",
        "def x = \"\\u{1234567}\"",
        "def x = \"\\x4",
        "def x = \"\\x4g\"",
        "def x = \"\\q\"",
        "def x = \"\\",
        "def x = /* unclosed",
        "def x = /*/",
        "def x = /* a /* b */",
    ] {
        let base = parse(broken);
        for i in 0..base.syntax.node_count() {
            let nr = NodeRef(i);
            if matches!(base.syntax.get(nr), Node::Token(Token::EscUnknown, _)) {
                let span = base.syntax.span(nr);
                assert_eq!(span.end - span.start, 1, "EscUnknown len != 1 in {broken:?}: {span:?}");
            }
        }
        let chunks: Vec<&str> = broken
            .char_indices()
            .map(|(i, c)| &broken[i..i + c.len_utf8()])
            .collect();
        let chunked = parse_chunks_cancellable(chunks.into_iter(), &mut || false)
            .expect("uncancelled chunked parse");
        assert_eq!(chunked.errors, base.errors, "broken={broken:?}");
        assert_eq!(fingerprint(&chunked.syntax), fingerprint(&base.syntax), "broken={broken:?}");
    }
}

fn rebuild_via_len(cst: &CstData, src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for i in 0..cst.node_count() {
        let nr = NodeRef(i);
        if let Node::Token(tok, _) = cst.get(nr) {
            let span = cst.span(nr);
            if !tok.write_from_len(span.end - span.start, &mut out) {
                out.push_str(&src[span]);
            }
        }
    }
    out
}

#[test]
fn multiline_block_strings_lex_parse_recover_and_reconstruct() {
    let fingerprint = |cst: &CstData| {
        (0..cst.node_count())
            .map(|i| {
                let nr = NodeRef(i);
                match cst.get(nr) {
                    Node::Rule(r, off) => (Some(r), None, usize::from(off), cst.span(nr)),
                    Node::Token(t, _) => (None, Some(t), 0, cst.span(nr)),
                }
            })
            .collect::<Vec<_>>()
    };

    let all_kinds = concat!(
        "def empty = \"\"\"\n\"\"\";\n",
        "def s = \"\"\"\n",
        "    | line 1\n",
        "    |\n",
        "    |   indented   \\\r\n",
        "    | \"quotes\" and \"\"\" and \\t\\x41\\u{1F600}\n",
        "    \"\"\";\n",
        "def r = r\"\"\"\n",
        "    | \\d+ and \"\"\"\n",
        "    \"\"\";\n",
        "def c = ```\n",
        "    | hi \\{name}\n",
        "    | ```code```\n",
        "    ```;\n",
        "def b = b\"\"\"\n",
        "    | hi  \\\n",
        "    | there\\r\n",
        "    \"\"\";\n",
        "def singles = [\"\", ``, r\"\", b\"\"];\n",
    );
    let parsed = parse(all_kinds);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
    assert_eq!(rebuild_via_len(&parsed.syntax, all_kinds), all_kinds);

    // 1-char chunked parse parity across all 4 multiline kinds.
    let chars: Vec<&str> = all_kinds
        .char_indices()
        .map(|(i, ch)| &all_kinds[i..i + ch.len_utf8()])
        .collect();
    let chunked = parse_chunks_cancellable(chars.into_iter(), &mut || false).expect("chunked");
    assert_eq!(chunked.errors, parsed.errors);
    assert_eq!(fingerprint(&chunked.syntax), fingerprint(&parsed.syntax));

    // Missing space after '|' reports diagnostic and preserves text.
    let nospace = "def x = \"\"\"\n|nospace\n\"\"\";";
    let ns_parsed = parse(nospace);
    assert_eq!(rebuild_via_len(&ns_parsed.syntax, nospace), nospace);
    assert_eq!(ns_parsed.errors.len(), 1, "{:?}", ns_parsed.errors);
    assert!(
        ns_parsed.errors[0]
            .message
            .contains("expected space or newline after '|' line prefix"),
        "{:?}",
        ns_parsed.errors
    );

    // Trailing text on opening line reports diagnostic and recovers body + closing delimiter.
    let bad_open = "def x = \"\"\"oops\n| ok\n\"\"\";";
    let bo_parsed = parse(bad_open);
    assert_eq!(rebuild_via_len(&bo_parsed.syntax, bad_open), bad_open);
    assert_eq!(bo_parsed.errors.len(), 1, "{:?}", bo_parsed.errors);
    assert!(
        bo_parsed.errors[0]
            .message
            .contains("expected newline after \"\"\""),
        "{:?}",
        bo_parsed.errors
    );

    // Line-level stop-loss recovery: missing closing delimiter terminates before next binding.
    let unclosed = "def a = \"\"\"\n    | line 1\ndef b = 2;";
    let uc_parsed = parse(unclosed);
    assert_eq!(rebuild_via_len(&uc_parsed.syntax, unclosed), unclosed);
    assert!(
        uc_parsed
            .errors
            .iter()
            .any(|e| e.message.contains("unclosed multiline string")),
        "{:?}",
        uc_parsed.errors
    );
    let toks = non_trivia_tokens(unclosed);
    assert!(toks.contains(&(Token::MultiStringEnd, "")), "{toks:?}");
    assert!(toks.contains(&(Token::Identifier, "b")), "{toks:?}");
    let mut def_count = 0usize;
    for i in 0..uc_parsed.syntax.node_count() {
        if uc_parsed.syntax.match_rule(NodeRef(i), Rule::DefBinding) {
            def_count += 1;
        }
    }
    assert_eq!(def_count, 2, "expected both def a and def b to parse");

    let uc_chars: Vec<&str> = unclosed
        .char_indices()
        .map(|(i, ch)| &unclosed[i..i + ch.len_utf8()])
        .collect();
    let uc_chunked =
        parse_chunks_cancellable(uc_chars.into_iter(), &mut || false).expect("uc chunked");
    assert_eq!(uc_chunked.errors, uc_parsed.errors);
    assert_eq!(fingerprint(&uc_chunked.syntax), fingerprint(&uc_parsed.syntax));
}

#[test]
fn unified_trait_impl_method_call_and_associated_path_parse() {
    let src = r#"
trait DatasetMeta {
    @meta::attr(Type)
    decl order_by_itag;
    @meta::attr(Type)
    decl by: Fn(String);
    decl spec: Fn() -> DatasetSpec;
};

impl Display for String {
    def fmt = fn(value, f) { write_str(f, value) };
};

impl(A) Array(A) {
    pub def length: Fn(Self) -> Int = array::length;
    pub def map: for(B) Fn(Self, Fn(A) -> B) -> Array(B) = array::map;
    native raw_len: Fn(Self) -> Int;
};

def use_it = fn(xs, s, f) {
    let a = xs.map(f);
    let b = xs.map@[String](f);
    let c = (s.cb)(1);
    let d = s.cb@[Int];
    let e = Array(Int)::map@[String](xs, f);
    let g = Array(String)::empty();
    (a, b, c, d, e, g)
};
"#;
    let parsed = parse(src);
    assert!(parsed.errors.is_empty(), "errors: {:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, src), src);
    assert_eq!(rebuild_via_len(&parsed.syntax, src), src);

    let count = |rule: Rule| {
        (0..parsed.syntax.node_count())
            .filter(|&i| parsed.syntax.match_rule(NodeRef(i), rule))
            .count()
    };
    assert_eq!(count(Rule::TraitBinding), 1);
    assert_eq!(count(Rule::TraitMember), 3);
    assert_eq!(count(Rule::ImplBinding), 2);
    assert_eq!(count(Rule::ImplMember), 4);
    assert_eq!(count(Rule::MethodCallSuffix), 2);
    assert_eq!(count(Rule::AssociatedPathExpr), 2);

    // `s.cb@[Int]` without trailing `(` is NOT a method call.
    assert!(count(Rule::TypeApplyExpr) >= 2);

    // Malformed old comma-separated trait/impl produce errors and recover.
    let old_syntax = "trait T { a: Fn(Self) -> Int, };\nimpl T for Int { a: fn(x) { x }, };";
    let bad = parse(old_syntax);
    assert!(!bad.errors.is_empty(), "expected syntax errors for old trait/impl syntax");
    assert_eq!(reconstruct(&bad.syntax, old_syntax), old_syntax);
}

#[test]
fn parses_and_reconstructs_decorated_impl_members() {
    let src = r#"impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) { o.amount > 100 };
    @meta::abi_import("sdk:onto:Order::tag")
    @meta::indexed
    def tag: Fn(Self) -> String = fn(o) { o.name };
};
"#;
    let parsed = parse(src);
    assert!(parsed.errors.is_empty(), "errors: {:?}", parsed.errors);
    assert_eq!(reconstruct(&parsed.syntax, src), src);
    assert_eq!(rebuild_via_len(&parsed.syntax, src), src);
    let count = |rule: Rule| {
        (0..parsed.syntax.node_count())
            .filter(|&i| parsed.syntax.match_rule(NodeRef(i), rule))
            .count()
    };
    assert_eq!(count(Rule::ImplMember), 2);
    assert_eq!(count(Rule::Decorator), 3);
}

#[test]
fn line_comments_block_comments_and_shebang() {
    use crate::lexer::lex;

    // `//` line comments with LF, CRLF, CR, EOF without newline, and inside interpolation.
    for src in [
        "def x = 1; // lf\n",
        "def x = 1; // crlf\r\n",
        "def x = 1; // cr\rdef y = 2;",
        "def x = 1; // eof",
        "def s = `a \\{ 1 // inner\n } b`;",
    ] {
        let parsed = parse(src);
        assert!(parsed.errors.is_empty(), "src={src:?} errors={:?}", parsed.errors);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
    }

    // `/* ... */` empty, extra stars, inline, multiline, deeply nested, and division unaffected.
    for src in [
        "def x = /**/ 1;",
        "def x = /***/ 1;",
        "def x = foo(1, /* ms */ 30);",
        "def x = /*\n * multi\n * line\n */ 1;",
        "/* 1 /* 2 /* 3 */ 2 */ 1 */ def x = 1;",
        "def q = a / b / c;",
    ] {
        let parsed = parse(src);
        assert!(parsed.errors.is_empty(), "src={src:?} errors={:?}", parsed.errors);
        assert_eq!(reconstruct(&parsed.syntax, src), src);
    }

    let nested = lex("/* outer /* inner */ outer */ def x = 1;");
    assert!(nested.errors.is_empty(), "{:?}", nested.errors);
    assert_eq!(nested.tokens[0], Token::BlockComment);
    assert_eq!(nested.spans[0], 0..29);

    // Unterminated block comments emit ParseError and keep Token::BlockComment trivia.
    for (src, expect_nested) in [
        ("/* abc", false),
        ("/*/", false),
        ("/* a /* b */", true),
    ] {
        let lexed = lex(src);
        assert_eq!(lexed.tokens[0], Token::BlockComment, "src={src:?}");
        assert_eq!(lexed.errors.len(), 1, "src={src:?} errors={:?}", lexed.errors);
        assert_eq!(
            lexed.errors[0].message.contains("nested"),
            expect_nested,
            "src={src:?} msg={:?}",
            lexed.errors[0].message
        );
    }

    // Shebang allowed only at byte 0.
    let shebang = "#!/usr/bin/env telora\ndef x = 1;";
    let sb = lex(shebang);
    assert!(sb.errors.is_empty(), "{:?}", sb.errors);
    assert_eq!(sb.tokens[0], Token::Comment);
    assert_eq!(&shebang[sb.spans[0].clone()], "#!/usr/bin/env telora");

    for legacy in ["\n#!/usr/bin/env telora", " #!foo", "# comment"] {
        let lexed = lex(legacy);
        assert!(
            lexed.errors.is_empty(),
            "expected no lexer error for {legacy:?}, got {:?}",
            lexed.errors
        );
        assert!(
            lexed.tokens.contains(&Token::LegacyComment),
            "expected Token::LegacyComment for {legacy:?}, got {:?}",
            lexed.tokens
        );
        assert!(
            !lexed.tokens.contains(&Token::Comment),
            "did not expect Token::Comment for {legacy:?}, got {:?}",
            lexed.tokens
        );
        assert!(
            !lexed.tokens.contains(&Token::Error),
            "did not expect Token::Error for {legacy:?}, got {:?}",
            lexed.tokens
        );
    }

    // Raw strings with `#` remain valid.
    let raw = "def r = r#\"a\"b\"#; def r2 = r##\"x\"#y\"##;";
    let raw_parsed = parse(raw);
    assert!(raw_parsed.errors.is_empty(), "{:?}", raw_parsed.errors);
    assert_eq!(reconstruct(&raw_parsed.syntax, raw), raw);
}
