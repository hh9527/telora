//! 3-way parity tests for unified `"TLX2" + "TPX1"` declarative Lexer + CST Parser:
//!   WasmGC (pure, zero host imports) === JS (telora-js) === Rust (`telora_core::parser_rt`)
//! Includes Parser-driven `WithMode` contextual lexing (`'a` Lifetime vs `'a'` CharLit).
use super::eval_val;
use crate::GcValue;
use std::path::PathBuf;
use std::process::Command;
use telora_core::{lexer_rt::DfaTable, parser_rt::ParserTable};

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

fn decode_gc_parse_output(val: &GcValue) -> (Vec<(u8, u32)>, Vec<(u16, u32)>, Vec<String>, Vec<(u32, i32, i32)>) {
    let GcValue::Tuple(f) = val else { panic!("expected 4-tuple, got {val:?}"); };
    let GcValue::Array(evs) = &f[0] else { panic!("expected events"); };
    let GcValue::Array(toks) = &f[1] else { panic!("expected tokens"); };
    let GcValue::Array(dyns) = &f[2] else { panic!("expected dyns"); };
    let GcValue::Array(errs) = &f[3] else { panic!("expected errs"); };
    let ev_out = evs.iter().map(|e| {
        let GcValue::Tuple(p) = e else { panic!("ev pair"); };
        let (GcValue::Int(k), GcValue::Int(v)) = (&p[0], &p[1]) else { panic!("ev ints"); };
        (*k as u8, *v as u32)
    }).collect();
    let tok_out = toks.iter().map(|t| {
        let GcValue::Tuple(p) = t else { panic!("tok pair"); };
        let (GcValue::Int(k), GcValue::Int(n)) = (&p[0], &p[1]) else { panic!("tok ints"); };
        (*k as u16, *n as u32)
    }).collect();
    let dyn_out = dyns.iter().map(|d| {
        let GcValue::String(s) = d else { panic!("dyn str"); };
        s.clone()
    }).collect();
    let err_out = errs.iter().map(|e| {
        let GcValue::Tuple(p) = e else { panic!("err triple"); };
        let (GcValue::Int(pos), GcValue::Int(exp), GcValue::Int(act)) = (&p[0], &p[1], &p[2]) else { panic!("err ints"); };
        (*pos as u32, *exp as i32, *act as i32)
    }).collect();
    (ev_out, tok_out, dyn_out, err_out)
}

fn decode_js_parse_output(v: &serde_json::Value) -> (Vec<(u8, u32)>, Vec<(u16, u32)>, Vec<String>, Vec<(u32, i32, i32)>) {
    let evs = v[0].as_array().unwrap().iter().map(|p| (p[0].as_u64().unwrap() as u8, p[1].as_u64().unwrap() as u32)).collect();
    let toks = v[1].as_array().unwrap().iter().map(|p| (p[0].as_u64().unwrap() as u16, p[1].as_u64().unwrap() as u32)).collect();
    let dyns = v[2].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
    let errs = v[3].as_array().unwrap().iter().map(|p| (p[0].as_i64().unwrap() as u32, p[1].as_i64().unwrap() as i32, p[2].as_i64().unwrap() as i32)).collect();
    (evs, toks, dyns, errs)
}

#[test]
fn with_mode_contextual_lifetime_vs_char_parity() {
    // Mini Rust-like grammar demonstrating Parser-driven `WithMode`:
    //   Mode 0 (Normal):  'a' -> CharLit(6)
    //   Mode 1 (TypePos): 'a  -> Lifetime(7)
    //   Grammar: let <Ident> : WithMode(TypePos, opt(Lifetime) Ident) = Expr ;
    //            where Expr has Pratt `+` (bp=10) and atoms (CharLit, Ident, Int).
    let sample = "let x: 'a Foo = 'a' + 1;";
    let src = format!(
        r#"
use std::lexer as lex;
use std::parser as par;

# Tokens:
#   0: KwLet  1: Ident  2: Colon  3: Eq  4: Semi  5: Plus
#   6: CharLit  7: Lifetime  8: Int  9: Spaces  10: Error
type K = enum {{ KwLet, Ident, Colon, Eq, Semi, Plus, CharLit, Lifetime, Int, Spaces, Error }};
def k_from_id: Fn(Int) -> K = fn(i) {{
    match i {{
        0 => K::KwLet, 1 => K::Ident, 2 => K::Colon, 3 => K::Eq,
        4 => K::Semi, 5 => K::Plus, 6 => K::CharLit, 7 => K::Lifetime,
        8 => K::Int, 9 => K::Spaces, _ => K::Error,
    }}
}};

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_ident: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);
def bs_char_inner: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_single(39));

def l_rules: Array(lex::RuleSpec) = [
    lex::rule(0, lex::lit("let")),
    lex::rule(2, lex::lit(":")),
    lex::rule(3, lex::lit("=")),
    lex::rule(4, lex::lit(";")),
    lex::rule(5, lex::lit("+")),
    lex::rule(9, lex::plus(lex::lit(" "))),
    # Mode 0: 'a' -> CharLit(6)
    lex::rule(6, lex::seq([lex::byte(39), lex::class_of(bs_char_inner), lex::byte(39)])),
    # Mode 1: 'ident -> Lifetime(7)
    lex::rule_in(1, 7, lex::seq([lex::byte(39), lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
    # Also share trivia/ident in Mode 1
    lex::rule_in(1, 9, lex::plus(lex::lit(" "))),
    lex::rule_in(1, 1, lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
    # Mode 0 ident & int
    lex::rule(1, lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
    lex::rule(8, lex::plus(lex::class_of(bs_digit))),
];

def lx: lex::Lexer(K) = lex::compile(11, l_rules, k_from_id, 10);

# Rules:
#   0: LetStmt  1: TypeAnn  2: Expr  3: BinaryExpr  4: ErrorNode
def p_rules: Array(par::RuleDef) = [
    par::define_rule(0, par::seq([
        par::tok(0),
        par::expect(1),
        par::expect(2),
        par::with_mode(1, par::node(1, par::seq([
            par::opt(par::tok(7)),
            par::expect(1),
        ]))),
        par::expect(3),
        par::ref(2),
        par::expect(4),
    ])),
    par::define_rule(2, par::pratt({{
        atom: par::choice([par::tok(6), par::tok(8), par::tok(1)]),
        prefix: [],
        infix: [par::infix_left(10, 5, 3)],
        postfix: [],
    }})),
];

def cp: par::CompiledParser = par::compile(11, 5, 0, 4, [9], p_rules);

pub def answer: (
    Bytes,
    Bytes,
    (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))),
    String,
) = {{
    let s = {sample:?};
    let out = par::parse_with_lexer(lx, cp, s);
    let rec = par::reconstruct_from_events(lx, out.events, out.tokens, out.dynamic_texts);
    (lex::table_bytes(lx), par::table_bytes(cp), (out.events, out.tokens, out.dynamic_texts, out.errors), rec)
}};
"#
    );

    let w = eval_val(&src);
    let GcValue::Tuple(fields) = w else { panic!("expected tuple"); };
    let GcValue::Bytes(lt_bytes) = &fields[0] else { panic!("expected TLX2 bytes"); };
    let GcValue::Bytes(pt_bytes) = &fields[1] else { panic!("expected TPX1 bytes"); };
    assert_eq!(&lt_bytes[0..4], b"TLX2");
    assert_eq!(&pt_bytes[0..4], b"TPX1");
    assert_eq!(fields[3], GcValue::String(sample.into()));

    let w_out = decode_gc_parse_output(&fields[2]);
    assert!(w_out.3.is_empty(), "unexpected errors: {:?}", w_out.3);
    // Verify `'a` in TypePos became Lifetime(7) and `'a'` in Normal became CharLit(6)!
    let kinds: Vec<u16> = w_out.1.iter().map(|&(k, _)| k).collect();
    assert!(kinds.contains(&7), "missing Lifetime(7) in {kinds:?}");
    assert!(kinds.contains(&6), "missing CharLit(6) in {kinds:?}");
    // Verify BinaryExpr(3) wrapped `'a' + 1` via forward_parent!
    assert!(w_out.0.iter().any(|&(ek, ev)| ek == 0 && ev == 3), "missing BinaryExpr(3) in {:?}", w_out.0);
    assert!(w_out.0.iter().any(|&(ek, ev)| ek == 0 && ev == 1), "missing TypeAnn(1) in {:?}", w_out.0);

    // Rust 3-way parity!
    let rust_lt = DfaTable::parse(lt_bytes).expect("parse TLX2");
    let rust_pt = ParserTable::parse(pt_bytes).expect("parse TPX1");
    let r_out = telora_core::parser_rt::parse_source(&rust_lt, &rust_pt, sample, 0, 10);
    assert_eq!((r_out.events, r_out.tokens, r_out.dynamic_texts, r_out.errors), w_out);

    // JS 3-way parity!
    let j = run_js_answer(&src);
    let j_out = decode_js_parse_output(&j[2]);
    assert_eq!(j[3].as_str().unwrap(), sample);
    assert_eq!(j_out, w_out);
}

#[test]
fn cst_tree_builder_and_queries_parity() {
    let sample = "  let foo = 12 + 34;  ";
    let src = format!(
        r#"
use std::array as array;
use std::lexer as lex;
use std::parser as par;

type K = enum {{ KwLet, Ident, Eq, Plus, Semi, Int, Spaces, Error }};
def k_from_id: Fn(Int) -> K = fn(i) {{
    match i {{
        0 => K::KwLet, 1 => K::Ident, 2 => K::Eq, 3 => K::Plus,
        4 => K::Semi, 5 => K::Int, 6 => K::Spaces, _ => K::Error,
    }}
}};

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_ident: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);

def l_rules: Array(lex::RuleSpec) = [
    lex::rule(0, lex::lit("let")),
    lex::rule(2, lex::lit("=")),
    lex::rule(3, lex::lit("+")),
    lex::rule(4, lex::lit(";")),
    lex::rule(6, lex::plus(lex::lit(" "))),
    lex::rule(1, lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
    lex::rule(5, lex::plus(lex::class_of(bs_digit))),
];

def lx: lex::Lexer(K) = lex::compile(8, l_rules, k_from_id, 7);

# Rules: 0: Stmt, 1: Expr, 2: BinExpr, 3: ErrNode
def p_rules: Array(par::RuleDef) = [
    par::define_rule(0, par::seq([
        par::tok(0),
        par::expect(1),
        par::expect(2),
        par::ref(1),
        par::expect(4),
    ])),
    par::define_rule(1, par::pratt({{
        atom: par::choice([par::tok(5), par::tok(1)]),
        prefix: [],
        infix: [par::infix_left(10, 3, 2)],
        postfix: [],
    }})),
];

def cp: par::CompiledParser = par::compile(8, 4, 0, 3, [6], p_rules);

pub def answer: (String, (Int, Int), Option(String), Int, Int, Array(String), Bool, Int) = {{
    let s = {sample:?};
    let tree = par::parse_tree(lx, cp, s);
    let legacy = par::build_tree(lx, cp, par::parse_with_lexer(lx, cp, s));
    let full = par::node_text(tree, tree.root);
    let legacy_full = par::node_text(legacy, legacy.root);
    let span = par::node_trimmed_span(tree, tree.root);
    let legacy_span = par::node_trimmed_span(legacy, legacy.root);
    let name = par::first_token_text(tree, tree.root, 1);
    let legacy_name = par::first_token_text(legacy, legacy.root, 1);
    let bins = match par::first_child_node(tree.root, 1) {{
        Some(en) => par::child_nodes_of(en, 2),
        None => [].ty!(Array(par::CstNode)),
    }};
    let bin_tok_texts = match array::get(bins, 0) {{
        Some(bn) => array::map(par::all_token_indices(tree, bn), fn(ti) {{ par::token_text(tree, ti) }}),
        None => [].ty!(Array(String)),
    }};
    let non_trivia_cnt = array::length(par::all_token_indices(tree, tree.root));
    # Zero-alloc traversal helpers parity
    let el_cnt = par::fold_elements(tree, tree.root, 0, fn(a, _ch) {{ a + 1 }});
    let ch_cnt = par::fold_child_nodes(tree.root, 0, fn(a, _nd) {{ a + 1 }});
    let expr_cnt = par::fold_child_nodes_of(tree.root, 1, 0, fn(a, _nd) {{ a + 1 }});
    let nth_ok = match (par::nth_element(tree, tree.root, 1), par::nth_child_node(tree.root, 0), par::nth_child_node_of(tree.root, 1, 0)) {{
        (Some(par::CstChild::Token(t1)), Some(cn0), Some(en0)) =>
            par::token_text(tree, t1) == "foo" && cn0.kind == 1 && en0.kind == 1,
        _ => False,
    }};
    let eq_legacy = full == legacy_full
        && span.0 == legacy_span.0 && span.1 == legacy_span.1
        && tree.root.start == legacy.root.start && tree.root.end == legacy.root.end
        && array::length(tree.tokens) == array::length(legacy.tokens)
        && array::length(tree.errors) == array::length(legacy.errors)
        && match (name, legacy_name) {{
            (Some(a), Some(b)) => a == b,
            (None, None) => True,
            _ => False,
        }}
        && nth_ok && ch_cnt == 1 && expr_cnt == 1;
    (full, span, name, array::length(bins), non_trivia_cnt, bin_tok_texts, eq_legacy, el_cnt)
}};
"#
    );

    let w = eval_val(&src);
    let GcValue::Tuple(f) = &w else { panic!("expected tuple, got {w:?}"); };
    assert_eq!(f[0], GcValue::String(sample.into()));
    // "  let foo = 12 + 34;  ": trimmed span starts at byte 2 ('l') and ends at byte 20 (after ';')
    assert_eq!(f[1], GcValue::Tuple(vec![GcValue::Int(2), GcValue::Int(20)]));
    assert_eq!(f[2], GcValue::Enum("Some".into(), Some(Box::new(GcValue::String("foo".into())))));
    assert_eq!(f[3], GcValue::Int(1));
    assert_eq!(f[4], GcValue::Int(7)); // let, foo, =, 12, +, 34, ;
    assert_eq!(
        f[5],
        GcValue::Array(vec![
            GcValue::String("12".into()),
            GcValue::String("+".into()),
            GcValue::String("34".into()),
        ])
    );
    assert_eq!(f[6], GcValue::Bool(true), "parse_cst_native vs build_tree mismatch or zero-alloc helper failure");
    assert_eq!(f[7], GcValue::Int(5)); // let, foo, =, Expr, ;

    // JS parity
    let j = run_js_answer(&src);
    assert_eq!(j[0].as_str().unwrap(), sample);
    assert_eq!(j[1], serde_json::json!([2, 20]));
    assert_eq!(j[2], serde_json::json!({ "tag": "Some", "value": "foo" }));
    assert_eq!(j[3], serde_json::json!(1));
    assert_eq!(j[4], serde_json::json!(7));
    assert_eq!(j[5], serde_json::json!(["12", "+", "34"]));
    assert_eq!(j[6], serde_json::json!(true));
    assert_eq!(j[7], serde_json::json!(5));
}

#[test]
fn quote_full_forms_wasm_gc_matches_js() {
    let src = r#"
use std::fmt as fmt;
use std::json as json;
use std::meta as meta;
use std::value as value;

pub def answer: String = {
    let k = 41;
    let body = quote!({
        let s = fmt::render(fmt::write_int(fmt::empty(), $(k)));
        let xs = [1, 2];
        let v = value::Value::Int(xs[0]);
        let pair = (10, 20);
        let neg = -pair.0;
        let flag = !False;
        let n = match v {
            value::Value::Int(i) => i,
            value::Value::None => fail!("none", v),
            _ => 0,
        };
        if flag { n + (-neg) } else { 0 }
    });
    let d: meta::DefDecl = {
        name: "computed",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Int),
        body: body,
        loc: None,
    };
    let m: meta::Module = {
        types: [].ty!(Array(meta::TypeDecl)),
        defs: [d],
        inherent_impls: [].ty!(Array(meta::InherentImplDecl)),
        trait_impls: [].ty!(Array(meta::TraitImplDecl)),
    };
    json::encode(m)
};
"#;
    let w = eval_val(src);
    let GcValue::String(w_json) = w else { panic!("expected string, got {w:?}"); };
    let j = run_js_answer(src);
    let j_json = j.as_str().expect("expected JS string");
    assert_eq!(w_json, j_json, "quote! WasmGC vs JS JSON mismatch");

    // Verify generated MetaModule JSON lowers & typechecks cleanly in telora-core!
    let meta: telora_core::meta_lower::MetaModule =
        serde_json::from_str(&w_json).expect("deserialize MetaModule");
    let inv: Vec<telora_core::module_resolve::ModuleSpec> = telora_core::static_sources::BUILTINS
        .iter()
        .map(|&(name, _)| telora_core::module_resolve::ModuleSpec {
            native: telora_core::static_sources::native_module(name),
            name: name.to_owned(),
            kind: telora_core::mir::ModuleKind::Source,
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        })
        .chain(std::iter::once(telora_core::module_resolve::ModuleSpec {
            native: None,
            name: "qmod".into(),
            kind: telora_core::mir::ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        }))
        .collect();
    let mut mir = telora_core::module_resolve::resolve_with_meta_root(
        inv,
        "qmod",
        "q.dsl",
        String::new(),
        &meta,
        |_, name| {
            telora_core::static_sources::BUILTINS
                .iter()
                .find(|&&(n, _)| n == name)
                .map(|&(_, t)| t.to_owned())
                .ok_or_else(|| format!("missing builtin {name}"))
        },
    );
    assert!(mir.diagnostics.is_empty(), "module diags: {:?}", mir.diagnostics);
    telora_core::symbol_resolve::resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "symbol diags: {:?}", mir.diagnostics);
    telora_core::type_resolve::resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "type diags: {:?}", mir.diagnostics);
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|s| mir.symbols[s.index()].name == "computed")
        .unwrap();
    assert!(mir.seal_export(export).is_ok());
}

#[test]
fn named_grammar_aot_and_rust_typed_cst_parity() {
    let sample = "  let x: 'a Foo = 'a' + 1;  ";
    let src = format!(
        r#"
use std::lexer as lex;
use std::parser as par;

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_ident: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);
def bs_char_inner: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_single(39));

def g: par::CompiledGrammar = par::compile_grammar({{
    name: "mini_rust",
    modes: ["Normal", "TypePos"],
    tokens: ["KwLet", "Ident", "Colon", "Eq", "Semi", "Plus", "CharLit", "Lifetime", "Int", "Spaces", "Error"],
    error_token: "Error",
    trivia: ["Spaces"],
    nodes: ["LetStmt", "TypeAnn", "Expr", "BinaryExpr", "ErrorNode"],
    root_node: "LetStmt",
    error_node: "ErrorNode",
    lex_rules: [
        par::lex_rule("KwLet", lex::lit("let")),
        par::lex_rule("Colon", lex::lit(":")),
        par::lex_rule("Eq", lex::lit("=")),
        par::lex_rule("Semi", lex::lit(";")),
        par::lex_rule("Plus", lex::lit("+")),
        par::lex_rule("Spaces", lex::plus(lex::lit(" "))),
        par::lex_rule("CharLit", lex::seq([lex::byte(39), lex::class_of(bs_char_inner), lex::byte(39)])),
        par::lex_rule_in("TypePos", "Lifetime", lex::seq([lex::byte(39), lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
        par::lex_rule_in("TypePos", "Spaces", lex::plus(lex::lit(" "))),
        par::lex_rule_in("TypePos", "Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
        par::lex_rule("Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_ident))])),
        par::lex_rule("Int", lex::plus(lex::class_of(bs_digit))),
    ],
    parser_rules: [
        par::n_rule("LetStmt", par::n_seq([
            par::n_tok("KwLet"),
            par::n_expect("Ident"),
            par::n_expect("Colon"),
            par::n_with_mode("TypePos", par::n_node("TypeAnn", par::n_seq([
                par::n_opt(par::n_tok("Lifetime")),
                par::n_expect("Ident"),
            ]))),
            par::n_expect("Eq"),
            par::n_ref("Expr"),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({{
            atom: par::n_choice([par::n_tok("CharLit"), par::n_tok("Int"), par::n_tok("Ident")]),
            prefix: [],
            infix: [par::n_infix_left(10, "Plus", "BinaryExpr")],
            postfix: [],
        }})),
    ],
}});

pub def answer: (Bytes, Bytes, String, String, String, Option(String), Option(String)) = {{
    let s = {sample:?};
    let out = par::parse_grammar_output(g, s);
    let tree = par::build_tree(g.lexer, g.parser, out);
    let rendered = par::render_grammar_events(g, out);
    let rec = par::node_text(tree, tree.root);
    let name = par::first_token_text_named(g, tree, tree.root, "Ident");
    let lt = match par::first_child_named(g, tree.root, "TypeAnn") {{
        Some(ta) => par::first_token_text_named(g, tree, ta, "Lifetime"),
        None => None,
    }};
    let rs = par::emit_rust_bindings(g, "MiniRustSchema", "mini_rust.tlx2", "mini_rust.tpx1");
    (par::grammar_tlx2(g), par::grammar_tpx1(g), rendered, rec, rs, name, lt)
}};
"#
    );

    let w = eval_val(&src);
    let GcValue::Tuple(f) = w else { panic!("expected tuple"); };
    let GcValue::Bytes(tlx2) = &f[0] else { panic!("expected TLX2 bytes"); };
    let GcValue::Bytes(tpx1) = &f[1] else { panic!("expected TPX1 bytes"); };
    let GcValue::String(w_rendered) = &f[2] else { panic!("expected rendered"); };
    let GcValue::String(w_rec) = &f[3] else { panic!("expected rec"); };
    let GcValue::String(w_rs) = &f[4] else { panic!("expected rs bindings"); };
    assert_eq!(w_rec, sample);
    assert_eq!(f[5], GcValue::Enum("Some".into(), Some(Box::new(GcValue::String("x".into())))));
    assert_eq!(f[6], GcValue::Enum("Some".into(), Some(Box::new(GcValue::String("'a".into())))));

    // Verify generated Rust bindings structure
    assert!(w_rs.contains("pub enum TokenKind"));
    assert!(w_rs.contains("pub enum NodeKind"));
    assert!(w_rs.contains("pub enum LexMode"));
    assert!(w_rs.contains("impl telora_core::cst::SyntaxSchema for MiniRustSchema"));
    assert!(w_rs.contains("StaticTokenRepr::Fixed(\"let\")"));
    assert!(w_rs.contains("StaticTokenRepr::Repeat(\" \")"));
    assert!(w_rs.contains("include_bytes!(\"mini_rust.tlx2\")"));
    assert!(w_rs.contains("include_bytes!(\"mini_rust.tpx1\")"));

    // JS parity check
    let j = run_js_answer(&src);
    assert_eq!(j[2].as_str().unwrap(), w_rendered);
    assert_eq!(j[3].as_str().unwrap(), sample);
    assert_eq!(j[4].as_str().unwrap(), w_rs);
    assert_eq!(j[5], serde_json::json!({ "tag": "Some", "value": "x" }));
    assert_eq!(j[6], serde_json::json!({ "tag": "Some", "value": "'a" }));

    // Rust typed `CompiledFrontend<MiniRustSchema>` + `AstNode` consumer check!
    use telora_core::cst::{AstNode, CompiledFrontend, CstNodeRef, StaticTokenRepr, SyntaxSchema};

    #[repr(u16)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum TokenKind {
        KwLet = 0, Ident = 1, Colon = 2, Eq = 3, Semi = 4, Plus = 5,
        CharLit = 6, Lifetime = 7, Int = 8, Spaces = 9, Error = 10,
    }
    #[repr(u16)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum NodeKind {
        LetStmt = 0, TypeAnn = 1, Expr = 2, BinaryExpr = 3, ErrorNode = 4,
    }
    #[repr(u8)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[allow(dead_code)]
    enum LexMode { Normal = 0, TypePos = 1 }
    #[derive(Clone, Copy, Debug)]
    struct MiniRustSchema;
    impl SyntaxSchema for MiniRustSchema {
        type Token = TokenKind;
        type Node = NodeKind;
        type Mode = LexMode;
        fn token_from_u16(id: u16) -> Option<Self::Token> {
            match id {
                0 => Some(TokenKind::KwLet), 1 => Some(TokenKind::Ident), 2 => Some(TokenKind::Colon),
                3 => Some(TokenKind::Eq), 4 => Some(TokenKind::Semi), 5 => Some(TokenKind::Plus),
                6 => Some(TokenKind::CharLit), 7 => Some(TokenKind::Lifetime), 8 => Some(TokenKind::Int),
                9 => Some(TokenKind::Spaces), 10 => Some(TokenKind::Error), _ => None,
            }
        }
        fn token_to_u16(tok: Self::Token) -> u16 { tok as u16 }
        fn token_name(tok: Self::Token) -> &'static str {
            match tok {
                TokenKind::KwLet => "KwLet", TokenKind::Ident => "Ident", TokenKind::Colon => "Colon",
                TokenKind::Eq => "Eq", TokenKind::Semi => "Semi", TokenKind::Plus => "Plus",
                TokenKind::CharLit => "CharLit", TokenKind::Lifetime => "Lifetime", TokenKind::Int => "Int",
                TokenKind::Spaces => "Spaces", TokenKind::Error => "Error",
            }
        }
        fn token_repr(tok: Self::Token) -> StaticTokenRepr {
            match tok {
                TokenKind::KwLet => StaticTokenRepr::Fixed("let"),
                TokenKind::Colon => StaticTokenRepr::Fixed(":"),
                TokenKind::Eq => StaticTokenRepr::Fixed("="),
                TokenKind::Semi => StaticTokenRepr::Fixed(";"),
                TokenKind::Plus => StaticTokenRepr::Fixed("+"),
                TokenKind::Spaces => StaticTokenRepr::Repeat(" "),
                _ => StaticTokenRepr::Dynamic,
            }
        }
        fn error_token() -> Self::Token { TokenKind::Error }
        fn node_from_u16(id: u16) -> Option<Self::Node> {
            match id {
                0 => Some(NodeKind::LetStmt), 1 => Some(NodeKind::TypeAnn), 2 => Some(NodeKind::Expr),
                3 => Some(NodeKind::BinaryExpr), 4 => Some(NodeKind::ErrorNode), _ => None,
            }
        }
        fn node_to_u16(node: Self::Node) -> u16 { node as u16 }
        fn node_name(node: Self::Node) -> &'static str {
            match node {
                NodeKind::LetStmt => "LetStmt", NodeKind::TypeAnn => "TypeAnn", NodeKind::Expr => "Expr",
                NodeKind::BinaryExpr => "BinaryExpr", NodeKind::ErrorNode => "ErrorNode",
            }
        }
        fn mode_to_u8(mode: Self::Mode) -> u8 { mode as u8 }
    }

    struct LetStmt<'a>(CstNodeRef<'a, MiniRustSchema>);
    impl<'a> AstNode<'a, MiniRustSchema> for LetStmt<'a> {
        fn can_cast(kind: NodeKind) -> bool { kind == NodeKind::LetStmt }
        fn cast(node: CstNodeRef<'a, MiniRustSchema>) -> Option<Self> { Self::can_cast(node.kind()).then_some(Self(node)) }
        fn syntax(&self) -> CstNodeRef<'a, MiniRustSchema> { self.0 }
    }
    impl<'a> LetStmt<'a> {
        fn name(&self) -> Option<String> { self.0.first_token(TokenKind::Ident).map(|t| t.text()) }
        fn type_ann(&self) -> Option<TypeAnn<'a>> { self.0.first_child_as::<TypeAnn>() }
        fn expr(&self) -> Option<CstNodeRef<'a, MiniRustSchema>> { self.0.first_child(NodeKind::Expr) }
    }
    struct TypeAnn<'a>(CstNodeRef<'a, MiniRustSchema>);
    impl<'a> AstNode<'a, MiniRustSchema> for TypeAnn<'a> {
        fn can_cast(kind: NodeKind) -> bool { kind == NodeKind::TypeAnn }
        fn cast(node: CstNodeRef<'a, MiniRustSchema>) -> Option<Self> { Self::can_cast(node.kind()).then_some(Self(node)) }
        fn syntax(&self) -> CstNodeRef<'a, MiniRustSchema> { self.0 }
    }
    impl<'a> TypeAnn<'a> {
        fn lifetime(&self) -> Option<String> { self.0.first_token(TokenKind::Lifetime).map(|t| t.text()) }
        fn ty_name(&self) -> Option<String> { self.0.first_token(TokenKind::Ident).map(|t| t.text()) }
    }
    struct BinaryExpr<'a>(CstNodeRef<'a, MiniRustSchema>);
    impl<'a> AstNode<'a, MiniRustSchema> for BinaryExpr<'a> {
        fn can_cast(kind: NodeKind) -> bool { kind == NodeKind::BinaryExpr }
        fn cast(node: CstNodeRef<'a, MiniRustSchema>) -> Option<Self> { Self::can_cast(node.kind()).then_some(Self(node)) }
        fn syntax(&self) -> CstNodeRef<'a, MiniRustSchema> { self.0 }
    }
    impl<'a> BinaryExpr<'a> {
        fn op(&self) -> Option<String> { self.0.first_token(TokenKind::Plus).map(|t| t.text()) }
    }

    let frontend = CompiledFrontend::<MiniRustSchema>::from_bytes(tlx2, tpx1).expect("load AOT frontend");
    let tree = frontend.parse(sample, LexMode::Normal).expect("parse typed CST");
    assert!(tree.errors().is_empty(), "errors: {:?}", tree.errors());
    assert_eq!(tree.reconstruct(), sample);
    assert_eq!(tree.root().trimmed_range(), (2, (sample.len() - 2) as u32));
    assert_eq!(tree.render(), *w_rendered);
    let stmt = tree.root().cast::<LetStmt>().expect("cast LetStmt");
    assert_eq!(stmt.name().as_deref(), Some("x"));
    let ta = stmt.type_ann().expect("TypeAnn");
    assert_eq!(ta.lifetime().as_deref(), Some("'a"));
    assert_eq!(ta.ty_name().as_deref(), Some("Foo"));
    let bin = stmt.expr().expect("Expr").first_child_as::<BinaryExpr>().expect("BinaryExpr");
    assert_eq!(bin.op().as_deref(), Some("+"));
}

#[test]
fn dispatch_tables_and_ambiguous_choice_parity() {
    let source = r#"
use std::lexer as lex;
use std::parser as par;

def bs_alpha: lex::ByteSet = lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122));
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_alnum: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);

def g: par::CompiledGrammar = par::compile_grammar({
    name: "dispatch_test",
    modes: ["Normal", "Alt"],
    tokens: ["Space", "Semi", "LParen", "RParen", "Plus", "Bang", "Colon", "Ident", "Int", "AltWord", "Error"],
    error_token: "Error",
    trivia: ["Space"],
    nodes: ["Root", "ErrorNode", "Item", "Expr", "Call", "AltItem", "Unary", "Binary", "PostBang"],
    root_node: "Root",
    error_node: "ErrorNode",
    lex_rules: [
        par::lex_rule("Space", lex::plus(lex::byte(32))),
        par::lex_rule("Semi", lex::lit(";")),
        par::lex_rule("LParen", lex::lit("(")),
        par::lex_rule("RParen", lex::lit(")")),
        par::lex_rule("Plus", lex::lit("+")),
        par::lex_rule("Bang", lex::lit("!")),
        par::lex_rule("Colon", lex::lit(":")),
        par::lex_rule("Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_alnum))])),
        par::lex_rule("Int", lex::plus(lex::class_of(bs_digit))),
        par::lex_rule_in("Alt", "Space", lex::plus(lex::byte(32))),
        par::lex_rule_in("Alt", "Colon", lex::lit(":")),
        par::lex_rule_in("Alt", "AltWord", lex::plus(lex::class_of(bs_alpha))),
    ],
    parser_rules: [
        par::n_rule("Root", par::n_many(par::n_ref("Item"))),
        par::n_rule("Item", par::n_seq([
            par::n_choice([
                par::n_with_mode("Alt", par::n_node("AltItem", par::n_seq([par::n_tok("Colon"), par::n_tok("AltWord")]))),
                par::n_node("Call", par::n_seq([par::n_tok("Ident"), par::n_opt(par::n_delimited("LParen", par::n_ref("Expr"), "RParen"))])),
                par::n_ref("Expr"),
            ]),
            par::n_opt(par::n_tok("Semi")),
        ])),
        par::n_rule("Expr", par::n_pratt({
            atom: par::n_choice([
                par::n_tok("Int"),
                par::n_delimited("LParen", par::n_ref("Expr"), "RParen"),
            ]),
            prefix: [par::n_prefix(30, "Bang", "Unary")],
            infix: [par::n_infix_left(10, "Plus", "Binary")],
            postfix: [par::n_postfix(40, par::n_tok("Bang"), "PostBang")],
        })),
    ],
});

pub def answer: (Bytes, Bytes, (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))), String) = {
    let src = "foo(1 + !2!) bar; :hi 3! + 4;";
    let out = par::parse_grammar_output(g, src);
    let rec = lex::reconstruct_raw(g.lexer, out.tokens, out.dynamic_texts);
    (par::grammar_tlx2(g), par::grammar_tpx1(g), (out.events, out.tokens, out.dynamic_texts, out.errors), rec)
};
"#;

    let res = eval_val(source);
    let GcValue::Tuple(fields) = &res else { panic!("expected tuple, got {res:?}"); };
    let GcValue::Bytes(lt_bytes) = &fields[0] else { panic!("expected TLX2 bytes"); };
    let GcValue::Bytes(pt_bytes) = &fields[1] else { panic!("expected TPX1 bytes"); };
    let wasm_out = decode_gc_parse_output(&fields[2]);
    let GcValue::String(wasm_rec) = &fields[3] else { panic!("expected reconstructed string"); };
    let sample = "foo(1 + !2!) bar; :hi 3! + 4;";
    assert_eq!(wasm_rec, sample);
    assert!(wasm_out.3.is_empty(), "unexpected errors: {:?}", wasm_out.3);

    // Verify TPX1 dispatch flags were attached by compile-time FIRST analysis.
    let rust_lt = DfaTable::parse(lt_bytes).expect("parse TLX2");
    let rust_pt = ParserTable::parse(pt_bytes).expect("parse TPX1");
    let choice_nodes: Vec<_> = rust_pt.nodes.iter().filter(|n| n.op == 5).collect();
    assert!(!choice_nodes.is_empty() && choice_nodes.iter().all(|n| (n.flags & 1) != 0),
        "expected Choice nodes to have FIRST dispatch table flag: {choice_nodes:?}");
    let mut saw_direct = false;
    let mut saw_ambig = false;
    for cn in &choice_nodes {
        let off = cn.b as usize + cn.c as usize;
        for &entry in &rust_pt.pool[off..off + rust_pt.tok_count] {
            if entry >= 0x8000_0000 {
                saw_ambig = true;
            } else if entry >= 1 && (entry as usize) <= cn.c as usize {
                saw_direct = true;
            }
        }
    }
    assert!(saw_direct, "expected at least one direct Choice dispatch entry");
    assert!(saw_ambig, "expected at least one ambiguous (bit-31) Choice dispatch entry from WithMode");
    let pratt_nodes: Vec<_> = rust_pt.nodes.iter().filter(|n| n.op == 10).collect();
    assert!(!pratt_nodes.is_empty() && pratt_nodes.iter().all(|n| (n.flags & 1) != 0),
        "expected Pratt nodes to have LUT dispatch flag: {pratt_nodes:?}");
    let opt_nodes: Vec<_> = rust_pt.nodes.iter().filter(|n| n.op == 6).collect();
    assert!(opt_nodes.iter().any(|n| (n.flags & 2) != 0),
        "expected single-token Opt node to have FIRST guard flag: {opt_nodes:?}");

    // 3-way parity: Rust === WasmGC === JS
    let r = telora_core::parser_rt::parse_source(&rust_lt, &rust_pt, sample, 0, 10);
    let rust_out = (r.events, r.tokens, r.dynamic_texts, r.errors);
    assert_eq!(wasm_out, rust_out, "WasmGC vs Rust mismatch");

    let js_val = run_js_answer(source);
    let js_arr = js_val.as_array().expect("js tuple array");
    let js_out = decode_js_parse_output(&js_arr[2]);
    assert_eq!(js_out, rust_out, "JS vs Rust mismatch");
    assert_eq!(js_arr[3].as_str().unwrap(), sample);
}
