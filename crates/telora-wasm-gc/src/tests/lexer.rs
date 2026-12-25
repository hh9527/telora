//! Tests for `std::string` byte primitives, `std::lexer` Glushkov DFA compiler,
//! `"TLX1"` binary jump table parity across WasmGC, JS (`telora-js`), and Rust `lexer_rt`.
use super::eval_val;
use crate::GcValue;
use std::path::PathBuf;
use std::process::Command;
use telora_core::lexer_rt::DfaTable;

fn run_js_answer(source: &str) -> serde_json::Value {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let compiler_wasm = repo.join("target/wasm32-unknown-unknown/release/telora_compiler_wasm.wasm");
    let host_wasm = repo.join("target/wasm32-unknown-unknown/release/telora_host_wasm.wasm");
    let driver = repo.join("crates/telora-compiler-wasm/js/telora-node.mjs");
    let payload = serde_json::json!({
        "compiler": compiler_wasm.to_string_lossy(),
        "host": host_wasm.to_string_lossy(),
        "driver": driver.to_string_lossy(),
        "source": source,
    });
    let script = format!(
        r#"
import fs from "node:fs";
import {{ createTeloraNodeCompiler }} from {driver_url:?};
const cfg = {payload};
const c = createTeloraNodeCompiler({{
  compilerWasm: fs.readFileSync(cfg.compiler),
  hostWasm: fs.readFileSync(cfg.host),
}});
const res = c.compileTeloraToJs({{ root_module: "main", source: cfg.source, export: "answer" }});
if (!res.ok) {{
  console.error(JSON.stringify(res));
  process.exit(1);
}}
const ans = await c.runJs(res.js, "answer");
const out = JSON.stringify(ans, (_k, v) => v instanceof Uint8Array ? Array.from(v) : v);
process.stdout.write(out);
"#,
        driver_url = format!("file://{}", driver.display()),
        payload = serde_json::to_string(&payload).unwrap(),
    );
    let out = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(script)
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node JS execution failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse JS JSON output")
}

#[test]
fn string_byte_primitives_wasm_and_js() {
    let src = r#"
use std::string as string;
pub def answer: (Int, Int, Int, Int, Option(String), Option(String), Option(String)) = {
    let s = "A甲类";
    (
        string::byte_len(s),
        string::byte_at(s, 0),
        string::byte_at(s, 1),
        string::byte_at(s, 99),
        string::slice_bytes(s, 1, 4),
        string::slice_bytes(s, 1, 2),
        string::slice_bytes(s, 0, 100),
    )
};
"#;
    let w = eval_val(src);
    let GcValue::Tuple(fields) = w else {
        panic!("expected tuple, got {w:?}");
    };
    assert_eq!(fields[0], GcValue::Int(7));
    assert_eq!(fields[1], GcValue::Int(65)); // 'A'
    assert_eq!(fields[2], GcValue::Int(0xE7)); // lead byte of '甲'
    assert_eq!(fields[3], GcValue::Int(-1));
    assert!(matches!(
        &fields[4],
        GcValue::Enum(name, Some(p)) if name == "Some" && **p == GcValue::String("甲".into())
    ));
    assert!(matches!(
        &fields[5],
        GcValue::Enum(name, None) if name == "None"
    ));
    assert!(matches!(
        &fields[6],
        GcValue::Enum(name, None) if name == "None"
    ));

    let j = run_js_answer(src);
    assert_eq!(j[0], 7);
    assert_eq!(j[1], 65);
    assert_eq!(j[2], 0xE7);
    assert_eq!(j[3], -1);
    assert_eq!(j[4], serde_json::json!({ "tag": "Some", "value": "甲" }));
    assert_eq!(j[5], serde_json::json!({ "tag": "None" }));
    assert_eq!(j[6], serde_json::json!({ "tag": "None" }));
}

const DARI_LEXER_MODULE: &str = r##"
use std::array as array;
use std::lexer as lex;

type Tok = enum {
    KwFrom, KwConnect, KwAs, KwIn, KwTrue, KwFalse,
    Pipe, Arrow, ColonColon, QDot, Dollar, Bang,
    LParen, RParen, LBrace, RBrace, LBracket, RBracket,
    Comma, Colon, Dot,
    EqEq, BangEq, LtEq, GtEq, Lt, Gt, AndAnd, OrOr,
    Plus, Minus, Star, Slash, Percent, Crlf,
    Spaces, Tabs, Lf,
    Ident, Int, Float, String, Comment, Error,
};

def tok_from_id: Fn(Int) -> Tok = fn(id) {
    match id {
        0 => Tok::KwFrom, 1 => Tok::KwConnect, 2 => Tok::KwAs, 3 => Tok::KwIn,
        4 => Tok::KwTrue, 5 => Tok::KwFalse, 6 => Tok::Pipe, 7 => Tok::Arrow,
        8 => Tok::ColonColon, 9 => Tok::QDot, 10 => Tok::Dollar, 11 => Tok::Bang,
        12 => Tok::LParen, 13 => Tok::RParen, 14 => Tok::LBrace, 15 => Tok::RBrace,
        16 => Tok::LBracket, 17 => Tok::RBracket, 18 => Tok::Comma, 19 => Tok::Colon,
        20 => Tok::Dot, 21 => Tok::EqEq, 22 => Tok::BangEq, 23 => Tok::LtEq,
        24 => Tok::GtEq, 25 => Tok::Lt, 26 => Tok::Gt, 27 => Tok::AndAnd,
        28 => Tok::OrOr, 29 => Tok::Plus, 30 => Tok::Minus, 31 => Tok::Star,
        32 => Tok::Slash, 33 => Tok::Percent, 34 => Tok::Crlf, 35 => Tok::Spaces,
        36 => Tok::Tabs, 37 => Tok::Lf, 38 => Tok::Ident, 39 => Tok::Int,
        40 => Tok::Float, 41 => Tok::String, 42 => Tok::Comment, _ => Tok::Error,
    }
};

def bs_ident_start: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digits: lex::ByteSet = lex::bs_range(48, 57);
def bs_ident_cont: lex::ByteSet = lex::bs_union(bs_ident_start, bs_digits);
def bs_str_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(34), lex::bs_single(92)));
def bs_comment_body: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(10), lex::bs_single(13)));

def dari_rules: Array(lex::RuleSpec) = [
    # Keywords (declared before Ident so equal-length ties resolve to keywords)
    lex::rule(0, lex::lit("from")),
    lex::rule(1, lex::lit("connect")),
    lex::rule(2, lex::lit("as")),
    lex::rule(3, lex::lit("in")),
    lex::rule(4, lex::lit("True")),
    lex::rule(5, lex::lit("False")),
    # Multi-char operators
    lex::rule(6, lex::lit("|>")),
    lex::rule(7, lex::lit("->")),
    lex::rule(8, lex::lit("::")),
    lex::rule(9, lex::lit("?.")),
    lex::rule(21, lex::lit("==")),
    lex::rule(22, lex::lit("!=")),
    lex::rule(23, lex::lit("<=")),
    lex::rule(24, lex::lit(">=")),
    lex::rule(27, lex::lit("&&")),
    lex::rule(28, lex::lit("||")),
    lex::rule(34, lex::lit("\r\n")),
    # Single-char operators & punctuation
    lex::rule(10, lex::lit("$")),
    lex::rule(11, lex::lit("!")),
    lex::rule(12, lex::lit("(")),
    lex::rule(13, lex::lit(")")),
    lex::rule(14, lex::lit("{")),
    lex::rule(15, lex::lit("}")),
    lex::rule(16, lex::lit("[")),
    lex::rule(17, lex::lit("]")),
    lex::rule(18, lex::lit(",")),
    lex::rule(19, lex::lit(":")),
    lex::rule(20, lex::lit(".")),
    lex::rule(25, lex::lit("<")),
    lex::rule(26, lex::lit(">")),
    lex::rule(29, lex::lit("+")),
    lex::rule(30, lex::lit("-")),
    lex::rule(31, lex::lit("*")),
    lex::rule(32, lex::lit("/")),
    lex::rule(33, lex::lit("%")),
    # Repeat trivia
    lex::rule(35, lex::plus(lex::lit(" "))),
    lex::rule(36, lex::plus(lex::lit("\t"))),
    lex::rule(37, lex::plus(lex::lit("\n"))),
    # Dynamic tokens
    lex::rule(38, lex::seq([lex::class_of(bs_ident_start), lex::star(lex::class_of(bs_ident_cont))])),
    lex::rule(39, lex::plus(lex::class_of(bs_digits))),
    lex::rule(40, lex::seq([lex::plus(lex::class_of(bs_digits)), lex::lit("."), lex::plus(lex::class_of(bs_digits))])),
    lex::rule(41, lex::seq([
        lex::byte(34),
        lex::star(lex::alt([
            lex::class_of(bs_str_plain),
            lex::seq([lex::byte(92), lex::any()]),
        ])),
        lex::byte(34),
    ])),
    lex::rule(42, lex::seq([lex::lit("#"), lex::star(lex::class_of(bs_comment_body))])),
];

def dari_lexer: lex::Lexer(Tok) = lex::compile(44, dari_rules, tok_from_id, 43);
"##;

#[test]
fn dari_query_lexer_telora_wasm_js_and_rust_parity() {
    let sample1 = "from!(xx::BBB as a) |> connect!(a->role as b) |> project({ f1: a.x, f2: deny_none(b.y) })";
    let sample2 = "# 中文注释\nfrom!(demo::Items as i) |> filter(i.label == \"甲\\\"ok\\\" #no\" && i.x >= 12.5) @";

    let src = format!(
        r#"
{DARI_LEXER_MODULE}

def count_cursor: Fn(lex::Cursor(Tok), Int) -> Int = fn(cur, n) {{
    match lex::next(cur) {{
        None => n,
        Some(step) => count_cursor(step.2, n + 1),
    }}
}};

pub def answer: (
    Bytes,
    (Int, Int, Int, Int),
    (Array((Int, Int)), Array(String)),
    String,
    Int,
    (Array((Int, Int)), Array(String)),
    String,
) = {{
    let s1 = {sample1:?};
    let s2 = {sample2:?};
    let st = dari_lexer.stats;
    let r1 = lex::lex_raw(dari_lexer, s1);
    let rec1 = lex::reconstruct_raw(dari_lexer, r1.0, r1.1);
    let cur_cnt1 = count_cursor(lex::start(dari_lexer, s1), 0);
    let r2 = lex::lex_raw(dari_lexer, s2);
    let rec2 = lex::reconstruct_raw(dari_lexer, r2.0, r2.1);
    (
        lex::table_bytes(dari_lexer),
        (st.fixed_kinds, st.repeat_kinds, st.affix_kinds, st.dynamic_kinds),
        r1,
        rec1,
        cur_cnt1,
        r2,
        rec2,
    )
}};
"#
    );

    let w = eval_val(&src);
    let GcValue::Tuple(fields) = w else {
        panic!("expected tuple");
    };
    let GcValue::Bytes(table_bytes) = &fields[0] else {
        panic!("expected Bytes table");
    };
    assert_eq!(&table_bytes[0..4], b"TLX2");

    // 1) Auto-inferred TokenRepr counts: 35 Fixed, 3 Repeat, 0 Affix, 6 Dynamic
    let GcValue::Tuple(counts) = &fields[1] else {
        panic!("expected counts tuple");
    };
    assert_eq!(counts[0], GcValue::Int(35));
    assert_eq!(counts[1], GcValue::Int(3));
    assert_eq!(counts[2], GcValue::Int(0));
    assert_eq!(counts[3], GcValue::Int(6));

    // 2) Lossless source-free reconstruction + cursor parity
    assert_eq!(fields[3], GcValue::String(sample1.into()));
    assert_eq!(fields[6], GcValue::String(sample2.into()));

    let decode_raw = |val: &GcValue| -> (Vec<(u16, u32)>, Vec<String>) {
        let GcValue::Tuple(pair) = val else {
            panic!("expected raw pair");
        };
        let GcValue::Array(toks) = &pair[0] else {
            panic!("expected tokens array");
        };
        let GcValue::Array(dyns) = &pair[1] else {
            panic!("expected dyns array");
        };
        let ts = toks
            .iter()
            .map(|t| {
                let GcValue::Tuple(f) = t else {
                    panic!("expected tok pair");
                };
                let (GcValue::Int(k), GcValue::Int(n)) = (&f[0], &f[1]) else {
                    panic!("expected int pair");
                };
                (*k as u16, *n as u32)
            })
            .collect();
        let ds = dyns
            .iter()
            .map(|d| {
                let GcValue::String(s) = d else {
                    panic!("expected dyn string");
                };
                s.clone()
            })
            .collect();
        (ts, ds)
    };

    let (w_toks1, w_dyns1) = decode_raw(&fields[2]);
    let (w_toks2, w_dyns2) = decode_raw(&fields[5]);
    assert_eq!(fields[4], GcValue::Int(w_toks1.len() as i64));

    // 3) Rust `telora_core::lexer_rt::DfaTable` consumes the exact same TLX1 bytes!
    let rust_table = DfaTable::parse(table_bytes).expect("Rust DfaTable::parse TLX1");
    assert_eq!(rust_table.lex_all(sample1, 0, 43), (w_toks1.clone(), w_dyns1.clone()));
    assert_eq!(rust_table.lex_all(sample2, 0, 43), (w_toks2.clone(), w_dyns2.clone()));

    // 4) JS backend parity!
    let j = run_js_answer(&src);
    let js_table: Vec<u8> = j[0]
        .as_array()
        .expect("js table bytes")
        .iter()
        .map(|v| v.as_u64().unwrap() as u8)
        .collect();
    assert_eq!(js_table, *table_bytes);
    assert_eq!(j[3].as_str().unwrap(), sample1);
    assert_eq!(j[6].as_str().unwrap(), sample2);
    assert_eq!(j[4].as_u64().unwrap(), w_toks1.len() as u64);

    let decode_js_raw = |v: &serde_json::Value| -> (Vec<(u16, u32)>, Vec<String>) {
        let ts = v[0]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_u64().unwrap() as u16, p[1].as_u64().unwrap() as u32))
            .collect();
        let ds = v[1]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect();
        (ts, ds)
    };
    assert_eq!(decode_js_raw(&j[2]), (w_toks1, w_dyns1));
    assert_eq!(decode_js_raw(&j[5]), (w_toks2, w_dyns2));
}

#[test]
fn stateful_tlx2_interpolation_nested_comment_and_raw_string_parity() {
    // One declarative, ZERO-callback Telora lexer exercising ALL 4 stateful TLX2 strategies:
    //   Mode 0: Normal
    //   Mode 1: Double-quoted string with `${ ... }` interpolation
    //   Mode 2: Nested block comment `/* /* ... */ */` (KeepSpan + IncParam + DecOrPop)
    //   Mode 3: Raw string `r#*"..."#*` (PushWithLen + PopIfLenGe + auto AffixRepeat!)
    //
    // Token kinds (0..18, Error=18):
    //   0: Spaces (Repeat " ")
    //   1: Ident (Dynamic)
    //   2: Int (Dynamic)
    //   3: Colon (Fixed ":")
    //   4: LBrace (Fixed "{")
    //   5: RBrace (Fixed "}")
    //   6: InterpStart (Fixed "${")
    //   7: InterpEnd (Fixed "}")
    //   8: StrStart (Fixed "\"")
    //   9: StrEnd (Fixed "\"")
    //  10: StrText (Dynamic)
    //  11: BlockComment (Dynamic — KeepSpan!)
    //  12: RawStrStart (AffixRepeat ("r", "#", "\""))
    //  13: RawStrBody (Dynamic — accumulated span!)
    //  14: RawStrEnd (AffixRepeat ("\"", "#", ""))
    //  15: Hash (Fixed "#")
    //  16: EscapedChar (Dynamic)
    //  17: Lf (Repeat "\n")
    //  18: Error (Dynamic)
    let sample_interp = r#"/* a /* inner */ b */ "hi ${ { x: 1 } } and ${ "nested" }!""#;
    let sample_raw = r#####"r##"a "b"# c"## r###""#### r"plain""#####;
    let sample_unclosed_comment = "x /* unclosed";
    let sample_unclosed_raw = r###"x r##"unclosed"###;

    let src = format!(
        r##"
use std::array as array;
use std::lexer as lex;

type K = enum {{
    Spaces, Ident, Int, Colon, LBrace, RBrace,
    InterpStart, InterpEnd, StrStart, StrEnd, StrText,
    BlockComment, RawStrStart, RawStrBody, RawStrEnd,
    Hash, EscapedChar, Lf, Error,
}};

def k_from_id: Fn(Int) -> K = fn(id) {{
    match id {{
        0 => K::Spaces, 1 => K::Ident, 2 => K::Int, 3 => K::Colon,
        4 => K::LBrace, 5 => K::RBrace, 6 => K::InterpStart, 7 => K::InterpEnd,
        8 => K::StrStart, 9 => K::StrEnd, 10 => K::StrText, 11 => K::BlockComment,
        12 => K::RawStrStart, 13 => K::RawStrBody, 14 => K::RawStrEnd,
        15 => K::Hash, 16 => K::EscapedChar, 17 => K::Lf, _ => K::Error,
    }}
}};

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_ident: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);
def bs_str_plain: lex::ByteSet = lex::diff(
    lex::bs_any(),
    lex::bs_union(lex::bs_union(lex::bs_single(34), lex::bs_single(92)), lex::bs_single(36)),
);
def bs_comment_plain: lex::ByteSet = lex::diff(
    lex::bs_any(),
    lex::bs_union(lex::bs_single(47), lex::bs_single(42)),
);
def bs_raw_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_single(34));

def rules: Array(lex::RuleSpec) = [
    # Mode 0: Normal
    lex::rule_action(0, 12, lex::seq([lex::lit("r"), lex::star(lex::byte(35)), lex::lit("\"")]), lex::Action::PushWithLen((3, 2))),
    lex::rule_keep(0, 11, lex::lit("/*"), lex::Action::Push(2)),
    lex::rule_action(0, 8, lex::byte(34), lex::Action::Push(1)),
    lex::rule_action(0, 4, lex::lit("{{"), lex::Action::IncParam),
    lex::rule_action(0, 7, lex::lit("}}"), lex::Action::DecOrPop(5)),
    lex::rule(0, lex::plus(lex::lit(" "))),
    lex::rule(17, lex::plus(lex::lit("\n"))),
    lex::rule(3, lex::lit(":")),
    lex::rule(15, lex::byte(35)),
    lex::rule(1, lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
    lex::rule(2, lex::plus(lex::class_of(bs_digit))),

    # Mode 1: Double-quoted string with `${{ ... }}` interpolation
    lex::rule_action(1, 9, lex::byte(34), lex::Action::Pop),
    lex::rule_action(1, 6, lex::lit("${{"), lex::Action::Push(0)),
    lex::rule_in(1, 16, lex::seq([lex::byte(92), lex::any()])),
    lex::rule_in(1, 10, lex::plus(lex::class_of(bs_str_plain))),
    lex::rule_in(1, 10, lex::byte(36)),

    # Mode 2: Nested block comment (KeepSpan accumulates into ONE BlockComment token)
    lex::rule_keep(2, 11, lex::lit("/*"), lex::Action::IncParam),
    lex::rule_keep(2, 11, lex::lit("*/"), lex::Action::DecOrPop(11)),
    lex::rule_keep(2, 11, lex::plus(lex::class_of(bs_comment_plain)), lex::Action::Stay),
    lex::rule_keep(2, 11, lex::byte(47), lex::Action::Stay),
    lex::rule_keep(2, 11, lex::byte(42), lex::Action::Stay),

    # Mode 3: Raw string `r#*"..."#*` (PopIfLenGe rewinds extra trailing `#`!)
    lex::rule_action(3, 14, lex::seq([lex::byte(34), lex::star(lex::byte(35))]), lex::Action::PopIfLenGe((1, 13))),
    lex::rule_keep(3, 13, lex::plus(lex::class_of(bs_raw_plain)), lex::Action::Stay),
];

def stateful_lexer: lex::Lexer(K) = lex::compile(19, rules, k_from_id, 18);

def repr_tag: Fn(lex::TokenRepr) -> String = fn(r) {{
    match r {{
        lex::TokenRepr::Fixed(_) => "Fixed",
        lex::TokenRepr::Repeat(_) => "Repeat",
        lex::TokenRepr::AffixRepeat((p, f, s)) =>
            match (p, f, s) {{
                ("r", "#", "\"") => "Affix:r#\"",
                ("\"", "#", "") => "Affix:\"#",
                _ => "Affix:other",
            }},
        lex::TokenRepr::Dynamic => "Dynamic",
    }}
}};

pub def answer: (
    Bytes,
    (String, String, String, String, String),
    (Array((Int, Int)), Array(String)),
    String,
    (Array((Int, Int)), Array(String)),
    String,
    (Array((Int, Int)), Array(String)),
    String,
    (Array((Int, Int)), Array(String)),
    String,
) = {{
    let s1 = {s1:?};
    let s2 = {s2:?};
    let s3 = {s3:?};
    let s4 = {s4:?};
    let r1 = lex::lex_raw(stateful_lexer, s1);
    let r2 = lex::lex_raw(stateful_lexer, s2);
    let r3 = lex::lex_raw(stateful_lexer, s3);
    let r4 = lex::lex_raw(stateful_lexer, s4);
    let rs = stateful_lexer.reprs;
    let rtag = fn(i: Int) {{
        match array::get(rs, i) {{
            Some(rp) => repr_tag(rp),
            None => "Missing",
        }}
    }};
    (
        lex::table_bytes(stateful_lexer),
        (rtag(11), rtag(12), rtag(13), rtag(14), rtag(7)),
        r1, lex::reconstruct_raw(stateful_lexer, r1.0, r1.1),
        r2, lex::reconstruct_raw(stateful_lexer, r2.0, r2.1),
        r3, lex::reconstruct_raw(stateful_lexer, r3.0, r3.1),
        r4, lex::reconstruct_raw(stateful_lexer, r4.0, r4.1),
    )
}};
"##,
        s1 = sample_interp,
        s2 = sample_raw,
        s3 = sample_unclosed_comment,
        s4 = sample_unclosed_raw,
    );

    let w = eval_val(&src);
    let GcValue::Tuple(fields) = w else {
        panic!("expected tuple");
    };
    let GcValue::Bytes(table_bytes) = &fields[0] else {
        panic!("expected Bytes TLX2 table");
    };
    assert_eq!(&table_bytes[0..4], b"TLX2");

    // 1) Auto-inferred TokenRepr verification:
    //    BlockComment(11)=Dynamic, RawStrStart(12)=AffixRepeat("r","#","\""),
    //    RawStrBody(13)=Dynamic, RawStrEnd(14)=AffixRepeat("\"","#",""), InterpEnd(7)=Fixed
    let GcValue::Tuple(tags) = &fields[1] else {
        panic!("expected repr tags tuple");
    };
    assert_eq!(tags[0], GcValue::String("Dynamic".into()));
    assert_eq!(tags[1], GcValue::String("Affix:r#\"".into()));
    assert_eq!(tags[2], GcValue::String("Dynamic".into()));
    assert_eq!(tags[3], GcValue::String("Affix:\"#".into()));
    assert_eq!(tags[4], GcValue::String("Fixed".into()));

    // 2) Source-free lossless reconstruction for ALL 4 samples (including unclosed EOF!)
    assert_eq!(fields[3], GcValue::String(sample_interp.into()));
    assert_eq!(fields[5], GcValue::String(sample_raw.into()));
    assert_eq!(fields[7], GcValue::String(sample_unclosed_comment.into()));
    assert_eq!(fields[9], GcValue::String(sample_unclosed_raw.into()));

    let decode_raw = |val: &GcValue| -> (Vec<(u16, u32)>, Vec<String>) {
        let GcValue::Tuple(pair) = val else { panic!("expected pair"); };
        let GcValue::Array(toks) = &pair[0] else { panic!("expected toks"); };
        let GcValue::Array(dyns) = &pair[1] else { panic!("expected dyns"); };
        let ts = toks.iter().map(|t| {
            let GcValue::Tuple(f) = t else { panic!("expected tok tuple"); };
            let (GcValue::Int(k), GcValue::Int(n)) = (&f[0], &f[1]) else { panic!("expected ints"); };
            (*k as u16, *n as u32)
        }).collect();
        let ds = dyns.iter().map(|d| {
            let GcValue::String(s) = d else { panic!("expected string"); };
            s.clone()
        }).collect();
        (ts, ds)
    };

    let r1 = decode_raw(&fields[2]);
    let r2 = decode_raw(&fields[4]);
    let r3 = decode_raw(&fields[6]);
    let r4 = decode_raw(&fields[8]);

    // 3) Check exact stateful semantics:
    //    - Nested comment merged into ONE BlockComment(11) of length 21 ("/* a /* inner */ b */")
    assert_eq!(r1.0[0], (11, 21));
    assert_eq!(r1.1[0], "/* a /* inner */ b */");
    //    - Nested braces `{ x: 1 }` produce LBrace(4)/RBrace(5), outer `}` produces InterpEnd(7)
    let r1_kinds: Vec<u16> = r1.0.iter().map(|&(k, _)| k).collect();
    assert_eq!(
        r1_kinds,
        vec![
            11, 0, // BlockComment, Spaces
            8, 10, 6, 0, 4, 0, 1, 3, 0, 2, 0, 5, 0, 7, // "hi ${ { x: 1 } }
            10, 6, 0, 8, 10, 9, 0, 7, // and ${ "nested" }
            10, 9, // !"
        ]
    );

    //    - Raw strings:
    //      r##"a "b"# c"## => RawStrStart(12, 4), RawStrBody(13, 9), RawStrEnd(14, 3)
    //      r###""####     => RawStrStart(12, 5), RawStrEnd(14, 4), Hash(15, 1)  [rewound extra `#`!]
    //      r"plain"       => RawStrStart(12, 2), RawStrBody(13, 5), RawStrEnd(14, 1)
    assert_eq!(
        r2.0,
        vec![
            (12, 4), (13, 8), (14, 3),
            (0, 1),
            (12, 5), (14, 4), (15, 1),
            (0, 1),
            (12, 2), (13, 5), (14, 1),
        ]
    );
    assert_eq!(r2.1, vec!["a \"b\"# c", "plain"]);

    //    - Unclosed comment & unclosed raw string flushed cleanly as Error(18) at EOF
    assert_eq!(r3.0.last().copied(), Some((18, 11))); // "/* unclosed"
    assert_eq!(r4.0.last().copied(), Some((18, 8)));  // "unclosed"

    // 4) Rust `DfaTable::parse` parity on ALL 4 stateful inputs!
    let rust_table = DfaTable::parse(table_bytes).expect("Rust DfaTable::parse TLX2");
    assert_eq!(rust_table.lex_all(sample_interp, 0, 18), r1);
    assert_eq!(rust_table.lex_all(sample_raw, 0, 18), r2);
    assert_eq!(rust_table.lex_all(sample_unclosed_comment, 0, 18), r3);
    assert_eq!(rust_table.lex_all(sample_unclosed_raw, 0, 18), r4);

    // 5) JS backend parity on ALL 4 stateful inputs!
    let j = run_js_answer(&src);
    let js_table: Vec<u8> = j[0]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u8)
        .collect();
    assert_eq!(js_table, *table_bytes);
    assert_eq!(j[3].as_str().unwrap(), sample_interp);
    assert_eq!(j[5].as_str().unwrap(), sample_raw);
    assert_eq!(j[7].as_str().unwrap(), sample_unclosed_comment);
    assert_eq!(j[9].as_str().unwrap(), sample_unclosed_raw);

    let decode_js_raw = |v: &serde_json::Value| -> (Vec<(u16, u32)>, Vec<String>) {
        let ts = v[0].as_array().unwrap().iter().map(|p| (p[0].as_u64().unwrap() as u16, p[1].as_u64().unwrap() as u32)).collect();
        let ds = v[1].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        (ts, ds)
    };
    assert_eq!(decode_js_raw(&j[2]), r1);
    assert_eq!(decode_js_raw(&j[4]), r2);
    assert_eq!(decode_js_raw(&j[6]), r3);
    assert_eq!(decode_js_raw(&j[8]), r4);
}

#[test]
fn pop_replay_tlx2_parity() {
    // Exercises OP_POP_REPLAY (op 8) in ALL 3 paths:
    //   1) Mode 1 (LineStr): '\n' pops back to Mode 0 WITHOUT consuming '\n', so Mode 0 emits Lf.
    //   2) Mode 2 (SpanBlock, keep_span): '\n' flushes accumulated body as Error and replays '\n' in Mode 0.
    //   3) Mode 0 (empty stack fallback): '!' emits Bang and consumes '!' without looping.
    let s1 = "\"ok\" \"unclosed\ndef";
    let s2 = "/* oops\ndef!";

    let src = format!(
        r##"
use std::lexer as lex;

type K = enum {{ Spaces, Lf, KwDef, Ident, Bang, StrStart, StrEnd, StrText, BlockComment, Error }};
def k_from_id: Fn(Int) -> K = fn(id) {{
    match id {{
        0 => K::Spaces, 1 => K::Lf, 2 => K::KwDef, 3 => K::Ident, 4 => K::Bang,
        5 => K::StrStart, 6 => K::StrEnd, 7 => K::StrText, 8 => K::BlockComment, _ => K::Error,
    }}
}};

def bs_alpha: lex::ByteSet = lex::bs_range(97, 122);
def bs_line_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(34), lex::bs_single(10)));
def bs_blk_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_union(lex::bs_single(47), lex::bs_single(42)), lex::bs_single(10)));

def rules: Array(lex::RuleSpec) = [
    # Mode 0: Normal
    lex::rule_keep(0, 8, lex::lit("/*"), lex::Action::Push(2)),
    lex::rule_action(0, 5, lex::byte(34), lex::Action::Push(1)),
    lex::rule_action(0, 4, lex::lit("!"), lex::Action::PopReplay),
    lex::rule(2, lex::lit("def")),
    lex::rule(0, lex::plus(lex::lit(" "))),
    lex::rule(1, lex::plus(lex::lit("\n"))),
    lex::rule(3, lex::plus(lex::class_of(bs_alpha))),

    # Mode 1: Single-line string; newline replays in Mode 0
    lex::rule_action(1, 6, lex::byte(34), lex::Action::Pop),
    lex::rule_action(1, 9, lex::byte(10), lex::Action::PopReplay),
    lex::rule_in(1, 7, lex::plus(lex::class_of(bs_line_plain))),

    # Mode 2: Keep-span block comment; newline flushes span as Error and replays '\n' in Mode 0
    lex::rule_keep(2, 8, lex::lit("*/"), lex::Action::Pop),
    lex::rule_action(2, 9, lex::byte(10), lex::Action::PopReplay),
    lex::rule_keep(2, 8, lex::plus(lex::class_of(bs_blk_plain)), lex::Action::Stay),
    lex::rule_keep(2, 8, lex::byte(47), lex::Action::Stay),
    lex::rule_keep(2, 8, lex::byte(42), lex::Action::Stay),
];

def lx: lex::Lexer(K) = lex::compile(10, rules, k_from_id, 9);

pub def answer: (
    Bytes,
    (Array((Int, Int)), Array(String)),
    String,
    (Array((Int, Int)), Array(String)),
    String,
) = {{
    let a = {s1:?};
    let b = {s2:?};
    let ra = lex::lex_raw(lx, a);
    let rb = lex::lex_raw(lx, b);
    (lex::table_bytes(lx), ra, lex::reconstruct_raw(lx, ra.0, ra.1), rb, lex::reconstruct_raw(lx, rb.0, rb.1))
}};
"##
    );

    let w = eval_val(&src);
    let GcValue::Tuple(fields) = w else { panic!("expected tuple"); };
    let GcValue::Bytes(table_bytes) = &fields[0] else { panic!("expected TLX2 bytes"); };
    assert_eq!(fields[2], GcValue::String(s1.into()));
    assert_eq!(fields[4], GcValue::String(s2.into()));

    let decode_raw = |val: &GcValue| -> (Vec<(u16, u32)>, Vec<String>) {
        let GcValue::Tuple(pair) = val else { panic!("expected pair"); };
        let GcValue::Array(toks) = &pair[0] else { panic!("expected toks"); };
        let GcValue::Array(dyns) = &pair[1] else { panic!("expected dyns"); };
        let ts = toks.iter().map(|t| {
            let GcValue::Tuple(f) = t else { panic!("expected tok tuple"); };
            let (GcValue::Int(k), GcValue::Int(n)) = (&f[0], &f[1]) else { panic!("expected ints"); };
            (*k as u16, *n as u32)
        }).collect();
        let ds = dyns.iter().map(|d| {
            let GcValue::String(s) = d else { panic!("expected string"); };
            s.clone()
        }).collect();
        (ts, ds)
    };
    let ra = decode_raw(&fields[1]);
    let rb = decode_raw(&fields[3]);
    assert_eq!(
        ra.0,
        vec![(5, 1), (7, 2), (6, 1), (0, 1), (5, 1), (7, 8), (1, 1), (2, 3)]
    );
    assert_eq!(rb.0, vec![(9, 7), (1, 1), (2, 3), (4, 1)]);
    assert_eq!(rb.1, vec!["/* oops"]);

    // Rust parity
    let rust_table = DfaTable::parse(table_bytes).expect("parse TLX2");
    assert_eq!(rust_table.lex_all(s1, 0, 9), ra);
    assert_eq!(rust_table.lex_all(s2, 0, 9), rb);

    // JS parity
    let j = run_js_answer(&src);
    assert_eq!(j[2].as_str().unwrap(), s1);
    assert_eq!(j[4].as_str().unwrap(), s2);
    let decode_js_raw = |v: &serde_json::Value| -> (Vec<(u16, u32)>, Vec<String>) {
        let ts = v[0].as_array().unwrap().iter().map(|p| (p[0].as_u64().unwrap() as u16, p[1].as_u64().unwrap() as u32)).collect();
        let ds = v[1].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        (ts, ds)
    };
    assert_eq!(decode_js_raw(&j[1]), ra);
    assert_eq!(decode_js_raw(&j[3]), rb);
}
