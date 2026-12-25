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

pub def answer: (String, (Int, Int), Option(String), Int, Int, Array(String)) = {{
    let s = {sample:?};
    let tree = par::parse_tree(lx, cp, s);
    let full = par::node_text(tree, tree.root);
    let span = par::node_trimmed_span(tree, tree.root);
    let name = par::first_token_text(tree, tree.root, 1);
    let bins = match par::first_child_node(tree.root, 1) {{
        Some(en) => par::child_nodes_of(en, 2),
        None => [].ty!(Array(par::CstNode)),
    }};
    let bin_tok_texts = match array::get(bins, 0) {{
        Some(bn) => array::map(par::all_token_indices(tree, bn), fn(ti) {{ par::token_text(tree, ti) }}),
        None => [].ty!(Array(String)),
    }};
    let non_trivia_cnt = array::length(par::all_token_indices(tree, tree.root));
    (full, span, name, array::length(bins), non_trivia_cnt, bin_tok_texts)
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

    // JS parity
    let j = run_js_answer(&src);
    assert_eq!(j[0].as_str().unwrap(), sample);
    assert_eq!(j[1], serde_json::json!([2, 20]));
    assert_eq!(j[2], serde_json::json!({ "tag": "Some", "value": "foo" }));
    assert_eq!(j[3], serde_json::json!(1));
    assert_eq!(j[4], serde_json::json!(7));
    assert_eq!(j[5], serde_json::json!(["12", "+", "34"]));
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
