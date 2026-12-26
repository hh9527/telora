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
fn quote_dynamic_splices_try_type_ascription_and_record_parity() {
    let src = r#"
use std::json as json;
use std::meta as meta;

pub def answer: String = {
    let k = "alpha";
    let v = quote!(10);
    let p = "x";
    let ps = ["y", "z"];
    let dyn_fields = [("b", quote!(2)), ("c", quote!(3))];
    let dyn_updates = [("c", quote!(30))];
    let base = quote!({ a: 1, b: 0, c: 0 });
    let rec_ty = meta::TypeRef::Record([("a", meta::TypeRef::Int), ("b", meta::TypeRef::Int), ("c", meta::TypeRef::Int)]);
    let tri_sym: meta::Sym = { module: "", name: "Tri" };
    let tri_ty = meta::TypeRef::Named((tri_sym, [].ty!(Array(meta::TypeRef))));
    let loc0 = meta::loc("mini.dsl", 0, 10);
    let f_a: meta::FieldDecl = { name: "a", ty: meta::TypeRef::Int, attrs: [].ty!(Array(meta::AttrInstance)), loc: loc0 };
    let f_b: meta::FieldDecl = { name: "b", ty: meta::TypeRef::Int, attrs: [].ty!(Array(meta::AttrInstance)), loc: loc0 };
    let f_c: meta::FieldDecl = { name: "c", ty: meta::TypeRef::Int, attrs: [].ty!(Array(meta::AttrInstance)), loc: loc0 };
    let tri_decl: meta::TypeDecl = {
        sym: tri_sym,
        kind: meta::TypeKind::Struct,
        type_params: [].ty!(Array(String)),
        fields: [f_a, f_b, f_c],
        variants: [].ty!(Array(meta::VariantDecl)),
        attrs: [].ty!(Array(meta::AttrInstance)),
        loc: loc0,
    };
    let body = quote!(42);

    let blk = quote!({
        let $(k) = $(v);
        $(body)
    });
    let wrapped_blk = meta::with_span("mini.dsl", 0, 10, quote!({ $(blk) }));
    let lam = quote!(fn($(p), $(...ps)) { x + y + z });
    let dict = quote!(({ a: 1, $(...dyn_fields) }).ty!($(rec_ty)));
    let keyed = quote!({ $(k): 7 });
    let updated = quote!(($(base).ty!($(tri_ty))) <~ { $(...dyn_updates) });
    let static_asc = quote!(ty!(1, Int));
    let try_raw = quote!($(quote!(r))?);
    let try_expr = quote!(fn(r) { Some($(try_raw) + 1) });

    let d1: meta::DefDecl = {
        name: "blk_val",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Int),
        body: wrapped_blk,
        loc: Some(meta::loc("mini.dsl", 0, 10)),
    };
    let d2: meta::DefDecl = {
        name: "sum3",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Fn(([meta::TypeRef::Int, meta::TypeRef::Int, meta::TypeRef::Int], meta::TypeRef::Int))),
        body: lam,
        loc: None,
    };
    let d3: meta::DefDecl = {
        name: "dict_a",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(rec_ty),
        body: dict,
        loc: None,
    };
    let d4: meta::DefDecl = {
        name: "keyed_alpha",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Record([("alpha", meta::TypeRef::Int)])),
        body: keyed,
        loc: None,
    };
    let d5: meta::DefDecl = {
        name: "updated_c",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(tri_ty),
        body: updated,
        loc: None,
    };
    let d6: meta::DefDecl = {
        name: "one",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Int),
        body: static_asc,
        loc: None,
    };
    let d7: meta::DefDecl = {
        name: "inc_opt",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Fn(([meta::TypeRef::Option(meta::TypeRef::Int)], meta::TypeRef::Option(meta::TypeRef::Int)))),
        body: try_expr,
        loc: None,
    };
    let d8: meta::DefDecl = {
        name: "answer",
        is_pub: True,
        type_params: [].ty!(Array(String)),
        ty: Some(meta::TypeRef::Int),
        body: quote!(
            blk_val
            + sum3(1, 2, 3)
            + dict_a.b
            + keyed_alpha.alpha
            + updated_c.c
            + one
            + match inc_opt(Some(5)) { Some(n) => n, None => 0 }
        ),
        loc: None,
    };
    let m: meta::Module = {
        types: [tri_decl],
        defs: [d1, d2, d3, d4, d5, d6, d7, d8],
        inherent_impls: [].ty!(Array(meta::InherentImplDecl)),
        trait_impls: [].ty!(Array(meta::TraitImplDecl)),
    };
    json::encode(m)
};
"#;
    let w = eval_val(src);
    let GcValue::String(w_json) = w else {
        panic!("expected string, got {w:?}");
    };
    let j = run_js_answer(src);
    let j_json = j.as_str().expect("expected JS string");
    assert_eq!(w_json, j_json, "dynamic quote! WasmGC vs JS JSON mismatch");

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
            name: "dynq".into(),
            kind: telora_core::mir::ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        }))
        .collect();
    let mut mir = telora_core::module_resolve::resolve_with_meta_root(
        inv,
        "dynq",
        "mini.dsl",
        "0123456789".to_owned(),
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
        .find(|s| mir.symbols[s.index()].name == "answer")
        .unwrap();
    let sealed = mir.seal_export(export).expect("seal MetaModule export");

    // Compile generated MetaModule to BOTH WasmGC and JS and verify identical answer:
    // 42 + 6 + 2 + 7 + 30 + 1 + 6 = 94
    let engine = crate::GcEngine::new(crate::GcRuntimeConfig::default()).expect("gc engine");
    let compiled = crate::GcCompiled::compile(&engine, &sealed).expect("compile MetaModule wasm");
    let exec = crate::GcSession::eval(&engine, &compiled).expect("eval MetaModule wasm");
    assert!(exec.trap.is_none(), "unexpected trap: {:?}", exec.trap);
    assert_eq!(exec.value, Some(GcValue::Int(94)));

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
        "meta_module": serde_json::from_str::<serde_json::Value>(&w_json).unwrap(),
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
const res = c.compileMetaModuleToJs({{
  root_module: "dynq",
  dsl_source_name: "mini.dsl",
  dsl_source: "0123456789",
  meta_module: cfg.meta_module,
  export: "answer",
}});
if (!res.ok) {{
  console.error(JSON.stringify(res));
  process.exit(1);
}}
const ans = await c.runJs(res.js, "answer");
process.stdout.write(JSON.stringify(ans));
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
        "node JS MetaModule execution failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let js_val: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("parse JS JSON output");
    assert_eq!(js_val, serde_json::json!(94));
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

#[test]
fn telora_cst_style_recovery_and_pending_starts_parity() {
    let s1 = "f([1, 2);";
    let s2 = "def x = ; def y = 2;";
    let s3 = "def a = 1; , def b = 3;";
    let s4 = "  def x = 1;  def y = 2;";

    let source = format!(
        r##"
use std::array as array;
use std::lexer as lex;
use std::parser as par;

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_alnum: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);

def g: par::CompiledGrammar = par::compile_grammar({{
    name: "recovery_test",
    modes: ["Normal"],
    tokens: ["Space", "KwDef", "Eq", "Semi", "Comma", "LParen", "RParen", "LBracket", "RBracket", "Ident", "Int", "Error"],
    error_token: "Error",
    trivia: ["Space"],
    nodes: ["Root", "ErrorNode", "Item", "DefStmt", "Expr", "IdentOrCall", "ArrayExpr"],
    root_node: "Root",
    error_node: "ErrorNode",
    lex_rules: [
        par::lex_rule("Space", lex::plus(lex::byte(32))),
        par::lex_rule("KwDef", lex::lit("def")),
        par::lex_rule("Eq", lex::lit("=")),
        par::lex_rule("Semi", lex::lit(";")),
        par::lex_rule("Comma", lex::lit(",")),
        par::lex_rule("LParen", lex::lit("(")),
        par::lex_rule("RParen", lex::lit(")")),
        par::lex_rule("LBracket", lex::lit("[")),
        par::lex_rule("RBracket", lex::lit("]")),
        par::lex_rule("Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_alnum))])),
        par::lex_rule("Int", lex::plus(lex::class_of(bs_digit))),
    ],
    parser_rules: [
        par::n_rule("Root", par::n_many_until(par::n_ref("Item"), [])),
        par::n_rule("Item", par::n_choice([
            par::n_ref("DefStmt"),
            par::n_seq([par::n_ref("Expr"), par::n_opt(par::n_tok("Semi"))]),
        ])),
        par::n_rule("DefStmt", par::n_seq([
            par::n_tok("KwDef"),
            par::n_expect("Ident"),
            par::n_expect("Eq"),
            par::n_required(par::n_ref("Expr")),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_choice([
            par::n_ref("ArrayExpr"),
            par::n_tok("Int"),
            par::n_ref("IdentOrCall"),
        ])),
        par::n_rule("IdentOrCall", par::n_seq([
            par::n_tok("Ident"),
            par::n_opt(par::n_delimited("LParen", par::n_sep_by(par::n_ref("Expr"), "Comma", True), "RParen")),
        ])),
        par::n_rule("ArrayExpr", par::n_delimited("LBracket", par::n_sep_by(par::n_ref("Expr"), "Comma", True), "RBracket")),
    ],
}});

def def_texts: Fn(par::CstTree) -> Array(String) = fn(tree) {{
    let items = par::child_nodes_named(g, tree.root, "Item");
    array::fold(items, [].ty!(Array(String)), fn(acc, it) {{
        match par::first_child_named(g, it, "DefStmt") {{
            Some(ds) => array::push(acc, par::node_text(tree, ds)),
            None => acc,
        }}
    }})
}};

def err_node_count: Fn(par::CstTree) -> Int = fn(tree) {{
    array::length(par::child_nodes_named(g, tree.root, "ErrorNode"))
}};

pub def answer: (
    Bytes,
    Bytes,
    (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))),
    (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))),
    (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))),
    (Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int))),
    Array(String),
    Int,
    Bool,
    String,
) = {{
    let o1 = par::parse_grammar_output(g, {s1:?});
    let o2 = par::parse_grammar_output(g, {s2:?});
    let o3 = par::parse_grammar_output(g, {s3:?});
    let o4 = par::parse_grammar_output(g, {s4:?});
    let t3 = par::parse_grammar(g, {s3:?});
    let t4 = par::parse_grammar(g, {s4:?});
    let t4_leg = par::build_tree(g.lexer, g.parser, o4);
    let dt4 = def_texts(t4);
    let dt4_leg = def_texts(t4_leg);
    let tree_eq = array::length(dt4) == array::length(dt4_leg)
        && par::node_text(t4, t4.root) == par::node_text(t4_leg, t4_leg.root);
    (
        par::grammar_tlx2(g),
        par::grammar_tpx1(g),
        (o1.events, o1.tokens, o1.dynamic_texts, o1.errors),
        (o2.events, o2.tokens, o2.dynamic_texts, o2.errors),
        (o3.events, o3.tokens, o3.dynamic_texts, o3.errors),
        (o4.events, o4.tokens, o4.dynamic_texts, o4.errors),
        dt4,
        err_node_count(t3),
        tree_eq,
        par::node_text(t4, t4.root),
    )
}};
"##
    );

    let res = eval_val(&source);
    let GcValue::Tuple(f) = &res else { panic!("expected tuple, got {res:?}"); };
    let GcValue::Bytes(lt_bytes) = &f[0] else { panic!("expected TLX2"); };
    let GcValue::Bytes(pt_bytes) = &f[1] else { panic!("expected TPX1"); };
    let o1 = decode_gc_parse_output(&f[2]);
    let o2 = decode_gc_parse_output(&f[3]);
    let o3 = decode_gc_parse_output(&f[4]);
    let o4 = decode_gc_parse_output(&f[5]);
    assert_eq!(f[9], GcValue::String(s4.into()));
    assert_eq!(f[8], GcValue::Bool(true), "parse_grammar CstTree != build_tree");

    // s1: f([1, 2); -> 1 error: expected RBracket(8), got RParen(6); RParen/Semi NOT swallowed
    assert_eq!(o1.3.len(), 1, "s1 errors: {:?}", o1.3);
    assert_eq!(o1.3[0].1, 8); // RBracket
    assert_eq!(o1.3[0].2, 6); // RParen

    // s2: def x = ; def y = 2; -> 1 error: Required(-3) at Semi(3), sibling def y = 2; survives
    assert_eq!(o2.3.len(), 1, "s2 errors: {:?}", o2.3);
    assert_eq!(o2.3[0].1, -3);
    assert_eq!(o2.3[0].2, 3); // Semi

    // s3: def a = 1; , def b = 3; -> 1 ErrorNode wrapping ',', 1 error, sibling def b = 3; survives
    assert_eq!(o3.3.len(), 1, "s3 errors: {:?}", o3.3);
    assert_eq!(o3.3[0].1, -2);
    assert_eq!(o3.3[0].2, 4); // Comma
    assert_eq!(f[7], GcValue::Int(1), "expected 1 ErrorNode for stray comma");

    // s4: leading spaces belong to Root, NOT to DefStmt nodes!
    assert!(o4.3.is_empty(), "s4 unexpected errors: {:?}", o4.3);
    assert_eq!(
        f[6],
        GcValue::Array(vec![
            GcValue::String("def x = 1;".into()),
            GcValue::String("def y = 2;".into()),
        ]),
        "pending_starts should exclude leading trivia from DefStmt nodes"
    );

    // 3-way parity: Rust === WasmGC === JS
    let rust_lt = DfaTable::parse(lt_bytes).expect("parse TLX2");
    let rust_pt = ParserTable::parse(pt_bytes).expect("parse TPX1");
    let js_val = run_js_answer(&source);
    let js_arr = js_val.as_array().expect("js tuple");
    for (idx, (sample, w_out)) in [(s1, &o1), (s2, &o2), (s3, &o3), (s4, &o4)].into_iter().enumerate() {
        let r = telora_core::parser_rt::parse_source(&rust_lt, &rust_pt, sample, 0, 11);
        let r_out = (r.events, r.tokens, r.dynamic_texts, r.errors);
        assert_eq!(w_out, &r_out, "WasmGC vs Rust mismatch on sample {idx}: {sample:?}");
        let j_out = decode_js_parse_output(&js_arr[2 + idx]);
        assert_eq!(&j_out, &r_out, "JS vs Rust mismatch on sample {idx}: {sample:?}");
    }
    assert_eq!(js_arr[6], serde_json::json!(["def x = 1;", "def y = 2;"]));
    assert_eq!(js_arr[7], 1);
    assert_eq!(js_arr[8], true);
    assert_eq!(js_arr[9], s4);
}

#[test]
fn telora_string_modes_unclosed_and_interpolation_parity() {
    // Declarative GrammarSpec modeling Telora's own string handling modes:
    //   - Double-quoted strings with \n, \x41, \u{1F600} and unknown escape \q
    //   - Unclosed double-quoted string at EOF (stays StringExpr, 1 missing StringEnd error)
    //   - Nested concat interpolation: `a \{b + `c \{ { x } }`} e`
    //   - Empty interpolation: `hi \{}` (Required emits -3 at RBrace, keeps RBrace)
    //   - Unclosed interpolation at EOF: `hi \{1 + `
    //   - Raw strings: r##"a "b"# c"## and unclosed r#"oops
    //   - Multiline block strings: """\n  | hello\n  | world\n"""
    //   - Unclosed multiline block string mid-file using OP_POP_REPLAY so sibling `def after = 42;` survives!
    let s_esc = r#"def s = "a\n\x41\u{1F600}\q";"#;
    let s_unclosed_dq = "def a = \"hello\nworld";
    let s_interp = "def s = `a \\{b + `c \\{ { x } }`} e`;";
    let s_empty_interp = "def s = `hi \\{}`;";
    let s_unclosed_interp = "def s = `hi \\{1 + ";
    let s_raw = "def a = r##\"a \"b\"# c\"##; def b = r#\"oops";
    let s_multi_ok = "def s = \"\"\"\n  | hello\n  | world\n  \"\"\";";
    let s_multi_unclosed = "def s = \"\"\"\n  | line1\ndef after = 42;";

    let source = format!(
        r##"
use std::array as array;
use std::lexer as lex;
use std::parser as par;

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_alnum: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);
def bs_hex: lex::ByteSet = lex::bs_union(
    lex::bs_union(bs_digit, lex::bs_range(65, 70)),
    lex::bs_range(97, 102),
);
def bs_hws: lex::ByteSet = lex::bs_union(lex::bs_single(32), lex::bs_single(9));
def bs_str_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(34), lex::bs_single(92)));
def bs_concat_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(96), lex::bs_single(92)));
def bs_raw_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_single(34));
def bs_multi_plain: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(lex::bs_single(92), lex::bs_single(10)));
def bs_after_open_err: lex::ByteSet = lex::diff(lex::bs_any(), lex::bs_union(bs_hws, lex::bs_single(10)));

def esc_chars_dq: lex::Re = lex::alt([lex::lit("0"), lex::lit("n"), lex::lit("r"), lex::lit("t"), lex::lit("\""), lex::lit("\\")]);
def esc_chars_bt: lex::Re = lex::alt([lex::lit("0"), lex::lit("n"), lex::lit("r"), lex::lit("t"), lex::lit("`"), lex::lit("\\")]);
def esc_ascii: lex::Re = lex::seq([lex::lit("\\x"), lex::class_of(bs_hex), lex::class_of(bs_hex)]);
def esc_unicode: lex::Re = lex::seq([lex::lit("\\u{{"), lex::plus(lex::class_of(bs_hex)), lex::lit("}}")]);

def g: par::CompiledGrammar = par::compile_grammar({{
    name: "telora_strings_test",
    modes: ["Normal", "Str", "Concat", "Raw", "MultiAfterOpen", "MultiLineStart", "MultiLineBody"],
    tokens: [
        "Space", "Lf", "KwDef", "Eq", "Semi", "Plus", "LBrace", "RBrace", "Ident", "Int",
        "StrStart", "StrEnd", "ConcatStart", "ConcatEnd", "InterpStart",
        "RawStart", "RawEnd", "MultiStrStart", "MultiStrEnd", "LinePrefix",
        "EscChar", "EscAscii", "EscUnicode", "EscUnknown", "StrText", "Error",
    ],
    error_token: "Error",
    trivia: ["Space", "Lf"],
    nodes: [
        "Root", "ErrorNode", "DefStmt", "Expr", "BinExpr", "BlockExpr",
        "StringExpr", "ConcatExpr", "Interpolation", "RawExpr", "MultiStrExpr",
    ],
    root_node: "Root",
    error_node: "ErrorNode",
    lex_rules: [
        # Normal
        par::lex_rule_action("Normal", "MultiStrStart", lex::lit("\"\"\""), par::act_push("MultiAfterOpen")),
        par::lex_rule_action("Normal", "RawStart", lex::seq([lex::lit("r"), lex::star(lex::byte(35)), lex::lit("\"")]), par::act_push_with_len("Raw", 2)),
        par::lex_rule_action("Normal", "StrStart", lex::byte(34), par::act_push("Str")),
        par::lex_rule_action("Normal", "ConcatStart", lex::byte(96), par::act_push("Concat")),
        par::lex_rule_action("Normal", "LBrace", lex::lit("{{"), par::act_inc_param),
        par::lex_rule_action("Normal", "RBrace", lex::lit("}}"), par::act_dec_or_pop("RBrace")),
        par::lex_rule_in("Normal", "Space", lex::plus(lex::class_of(bs_hws))),
        par::lex_rule_in("Normal", "Lf", lex::plus(lex::byte(10))),
        par::lex_rule_in("Normal", "KwDef", lex::lit("def")),
        par::lex_rule_in("Normal", "Eq", lex::lit("=")),
        par::lex_rule_in("Normal", "Semi", lex::lit(";")),
        par::lex_rule_in("Normal", "Plus", lex::lit("+")),
        par::lex_rule_in("Normal", "Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_alnum))])),
        par::lex_rule_in("Normal", "Int", lex::plus(lex::class_of(bs_digit))),

        # Double-quoted string
        par::lex_rule_action("Str", "StrEnd", lex::byte(34), par::act_pop),
        par::lex_rule_in("Str", "EscUnicode", esc_unicode),
        par::lex_rule_in("Str", "EscAscii", esc_ascii),
        par::lex_rule_in("Str", "EscChar", lex::seq([lex::byte(92), esc_chars_dq])),
        par::lex_rule_in("Str", "EscUnknown", lex::byte(92)),
        par::lex_rule_in("Str", "StrText", lex::plus(lex::class_of(bs_str_plain))),

        # Concat string with nested \{{ ... }} interpolation
        par::lex_rule_action("Concat", "ConcatEnd", lex::byte(96), par::act_pop),
        par::lex_rule_action("Concat", "InterpStart", lex::lit("\\{{"), par::act_push("Normal")),
        par::lex_rule_in("Concat", "EscUnicode", esc_unicode),
        par::lex_rule_in("Concat", "EscAscii", esc_ascii),
        par::lex_rule_in("Concat", "EscChar", lex::seq([lex::byte(92), esc_chars_bt])),
        par::lex_rule_in("Concat", "EscUnknown", lex::byte(92)),
        par::lex_rule_in("Concat", "StrText", lex::plus(lex::class_of(bs_concat_plain))),

        # Raw string r#*"..."#*
        par::lex_rule_action("Raw", "RawEnd", lex::seq([lex::byte(34), lex::star(lex::byte(35))]), par::act_pop_if_len_ge(1, "StrText")),
        par::lex_rule_keep("Raw", "StrText", lex::plus(lex::class_of(bs_raw_plain)), par::act_stay),

        # Multiline block string """\n  | ...\n  """
        par::lex_rule_in("MultiAfterOpen", "Space", lex::plus(lex::class_of(bs_hws))),
        par::lex_rule_action("MultiAfterOpen", "Lf", lex::byte(10), par::act_switch("MultiLineStart")),
        par::lex_rule_in("MultiAfterOpen", "Error", lex::plus(lex::class_of(bs_after_open_err))),

        par::lex_rule_in("MultiLineStart", "Space", lex::plus(lex::class_of(bs_hws))),
        par::lex_rule_action("MultiLineStart", "MultiStrEnd", lex::lit("\"\"\""), par::act_pop),
        par::lex_rule_action("MultiLineStart", "LinePrefix", lex::lit("| "), par::act_switch("MultiLineBody")),
        par::lex_rule_action("MultiLineStart", "LinePrefix", lex::lit("|"), par::act_switch("MultiLineBody")),
        par::lex_rule_action("MultiLineStart", "Error", lex::any(), par::act_pop_replay),

        par::lex_rule_action("MultiLineBody", "Lf", lex::byte(10), par::act_switch("MultiLineStart")),
        par::lex_rule_in("MultiLineBody", "EscUnicode", esc_unicode),
        par::lex_rule_in("MultiLineBody", "EscAscii", esc_ascii),
        par::lex_rule_in("MultiLineBody", "EscChar", lex::seq([lex::byte(92), esc_chars_dq])),
        par::lex_rule_in("MultiLineBody", "EscUnknown", lex::byte(92)),
        par::lex_rule_in("MultiLineBody", "StrText", lex::plus(lex::class_of(bs_multi_plain))),
    ],
    parser_rules: [
        par::n_rule("Root", par::n_many_until(par::n_ref("DefStmt"), [])),
        par::n_rule("DefStmt", par::n_seq([
            par::n_tok("KwDef"),
            par::n_expect("Ident"),
            par::n_expect("Eq"),
            par::n_required(par::n_ref("Expr")),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({{
            atom: par::n_choice([
                par::n_ref("StringExpr"),
                par::n_ref("ConcatExpr"),
                par::n_ref("RawExpr"),
                par::n_ref("MultiStrExpr"),
                par::n_ref("BlockExpr"),
                par::n_tok("Int"),
                par::n_tok("Ident"),
            ]),
            prefix: [],
            infix: [par::n_infix_left(10, "Plus", "BinExpr")],
            postfix: [],
        }})),
        par::n_rule("BlockExpr", par::n_delimited("LBrace", par::n_ref("Expr"), "RBrace")),
        par::n_rule("StringExpr", par::n_delimited(
            "StrStart",
            par::n_many(par::n_choice([
                par::n_tok("StrText"), par::n_tok("EscChar"), par::n_tok("EscAscii"),
                par::n_tok("EscUnicode"), par::n_tok("EscUnknown"),
            ])),
            "StrEnd",
        )),
        par::n_rule("ConcatExpr", par::n_delimited(
            "ConcatStart",
            par::n_many(par::n_choice([
                par::n_tok("StrText"), par::n_tok("EscChar"), par::n_tok("EscAscii"),
                par::n_tok("EscUnicode"), par::n_tok("EscUnknown"),
                par::n_ref("Interpolation"),
            ])),
            "ConcatEnd",
        )),
        par::n_rule("Interpolation", par::n_delimited("InterpStart", par::n_required(par::n_ref("Expr")), "RBrace")),
        par::n_rule("RawExpr", par::n_delimited(
            "RawStart",
            par::n_many(par::n_choice([par::n_tok("StrText"), par::n_tok("Error")])),
            "RawEnd",
        )),
        par::n_rule("MultiStrExpr", par::n_delimited(
            "MultiStrStart",
            par::n_many(par::n_choice([
                par::n_tok("LinePrefix"), par::n_tok("StrText"), par::n_tok("EscChar"),
                par::n_tok("EscAscii"), par::n_tok("EscUnicode"), par::n_tok("EscUnknown"),
            ])),
            "MultiStrEnd",
        )),
    ],
}});

def def_count: Fn(String) -> Int = fn(s) {{
    let t = par::parse_grammar(g, s);
    array::length(par::child_nodes_named(g, t.root, "DefStmt"))
}};

pub def answer: (
    Bytes,
    Bytes,
    Array((Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int)))),
    Array(String),
    Int,
) = {{
    let s0 = {s_esc:?};
    let s1 = {s_unclosed_dq:?};
    let s2 = {s_interp:?};
    let s3 = {s_empty_interp:?};
    let s4 = {s_unclosed_interp:?};
    let s5 = {s_raw:?};
    let s6 = {s_multi_ok:?};
    let s7 = {s_multi_unclosed:?};
    let samples = [s0, s1, s2, s3, s4, s5, s6, s7];
    let outs = array::map(samples, fn(s) {{
        let o = par::parse_grammar_output(g, s);
        (o.events, o.tokens, o.dynamic_texts, o.errors)
    }});
    let recs = array::map(samples, fn(s) {{
        let t = par::parse_grammar(g, s);
        par::node_text(t, t.root)
    }});
    (par::grammar_tlx2(g), par::grammar_tpx1(g), outs, recs, def_count(s7))
}};
"##
    );

    let samples = [
        s_esc,
        s_unclosed_dq,
        s_interp,
        s_empty_interp,
        s_unclosed_interp,
        s_raw,
        s_multi_ok,
        s_multi_unclosed,
    ];
    let res = eval_val(&source);
    let GcValue::Tuple(f) = &res else { panic!("expected tuple, got {res:?}"); };
    let GcValue::Bytes(lt_bytes) = &f[0] else { panic!("expected TLX2"); };
    let GcValue::Bytes(pt_bytes) = &f[1] else { panic!("expected TPX1"); };
    let GcValue::Array(w_outs_raw) = &f[2] else { panic!("expected outs array"); };
    let GcValue::Array(w_recs) = &f[3] else { panic!("expected recs array"); };

    let rust_lt = DfaTable::parse(lt_bytes).expect("parse TLX2");
    let rust_pt = ParserTable::parse(pt_bytes).expect("parse TPX1");
    let js_val = run_js_answer(&source);
    let js_arr = js_val.as_array().expect("js tuple");
    let js_outs = js_arr[2].as_array().expect("js outs");
    let js_recs = js_arr[3].as_array().expect("js recs");

    for (idx, &sample) in samples.iter().enumerate() {
        let w_out = decode_gc_parse_output(&w_outs_raw[idx]);
        let r = telora_core::parser_rt::parse_source(&rust_lt, &rust_pt, sample, 0, 25);
        let r_out = (r.events, r.tokens, r.dynamic_texts, r.errors);
        let j_out = decode_js_parse_output(&js_outs[idx]);

        assert_eq!(w_out, r_out, "WasmGC vs Rust mismatch on sample {idx}: {sample:?}");
        assert_eq!(j_out, r_out, "JS vs Rust mismatch on sample {idx}: {sample:?}");
        assert_eq!(w_recs[idx], GcValue::String(sample.into()), "WasmGC lossless rec failed on {idx}");
        assert_eq!(js_recs[idx].as_str().unwrap(), sample, "JS lossless rec failed on {idx}");
    }

    // Check semantic assertions on each string mode:
    let outs: Vec<_> = w_outs_raw.iter().map(decode_gc_parse_output).collect();
    // 0) Escapes: 0 errors, contains EscChar(20), EscAscii(21), EscUnicode(22), EscUnknown(23)
    assert!(outs[0].3.is_empty(), "esc errors: {:?}", outs[0].3);
    let k0: Vec<u16> = outs[0].1.iter().map(|&(k, _)| k).collect();
    for want in [20u16, 21, 22, 23] {
        assert!(k0.contains(&want), "missing escape token {want} in {k0:?}");
    }
    // 1) Unclosed double-quoted string at EOF: missing StrEnd(11) and Semi(4)
    assert!(outs[1].3.iter().any(|&(_, exp, _)| exp == 11), "expected missing StrEnd: {:?}", outs[1].3);
    // 2) Nested concat interpolation with inner `{ x }`: 0 errors!
    assert!(outs[2].3.is_empty(), "nested interp errors: {:?}", outs[2].3);
    // 3) Empty interpolation `\{}`: 1 error (Required -3 at RBrace 7)
    assert_eq!(outs[3].3.len(), 1, "empty interp errors: {:?}", outs[3].3);
    assert_eq!(outs[3].3[0].1, -3);
    assert_eq!(outs[3].3[0].2, 7);
    // 4) Unclosed interpolation at EOF: missing RBrace(7) and ConcatEnd(13)
    assert!(outs[4].3.iter().any(|&(_, exp, _)| exp == 7), "expected missing RBrace: {:?}", outs[4].3);
    assert!(outs[4].3.iter().any(|&(_, exp, _)| exp == 13), "expected missing ConcatEnd: {:?}", outs[4].3);
    // 5) Raw string + unclosed raw string at EOF: missing RawEnd(16)
    assert!(outs[5].3.iter().any(|&(_, exp, _)| exp == 16), "expected missing RawEnd: {:?}", outs[5].3);
    // 6) Valid multiline block string: 0 errors!
    assert!(outs[6].3.is_empty(), "multi ok errors: {:?}", outs[6].3);
    // 7) Mid-file unclosed multiline block string: missing MultiStrEnd(18) at KwDef(2),
    //    AND sibling `def after = 42;` survives so Root has 2 DefStmt nodes!
    assert!(outs[7].3.iter().any(|&(_, exp, act)| exp == 18 && act == 2), "expected missing MultiStrEnd at KwDef: {:?}", outs[7].3);
    assert_eq!(f[4], GcValue::Int(2), "sibling `def after = 42;` should survive");
    assert_eq!(js_arr[4], 2);
}

#[test]
fn try_and_peek_disambiguation_parity() {
    // Exercises POP_TRY (op 15) and POP_PEEK (op 16) + WithMode("AfterDot"):
    //   1) { a: 1 } -> DictExpr vs { a + 1 } -> Block
    //   2) use std::x; -> UseBinding vs use + 1 -> ExprStmt
    //   3) x.0.1 + 1.5 -> tuple projections lex 0 and 1 as Int while 1.5 stays Float
    let s1 = "{ a: 1 }";
    let s2 = "{ a + 1 }";
    let s3 = "use std::x;";
    let s4 = "use + 1";
    let s5 = "x.0.1 + 1.5";
    let s6 = "x.foo(1.5)";

    let source = format!(
        r##"
use std::array as array;
use std::lexer as lex;
use std::parser as par;

def bs_alpha: lex::ByteSet = lex::bs_union(
    lex::bs_union(lex::bs_range(65, 90), lex::bs_range(97, 122)),
    lex::bs_single(95),
);
def bs_digit: lex::ByteSet = lex::bs_range(48, 57);
def bs_alnum: lex::ByteSet = lex::bs_union(bs_alpha, bs_digit);

def g: par::CompiledGrammar = par::compile_grammar({{
    name: "try_peek_test",
    modes: ["Normal", "AfterDot"],
    tokens: [
        "Space", "KwUse", "ColonColon", "Colon", "Semi", "Comma", "Dot", "Plus",
        "LParen", "RParen", "LBrace", "RBrace", "Ident", "Int", "Float", "Error",
    ],
    error_token: "Error",
    trivia: ["Space"],
    nodes: [
        "Root", "ErrorNode", "UseBinding", "Expr", "BinExpr", "DotExpr",
        "CallExpr", "DictExpr", "Block", "StaticPath",
    ],
    root_node: "Root",
    error_node: "ErrorNode",
    lex_rules: [
        par::lex_rule_in("Normal", "Space", lex::plus(lex::byte(32))),
        par::lex_rule_in("Normal", "KwUse", lex::lit("use")),
        par::lex_rule_in("Normal", "ColonColon", lex::lit("::")),
        par::lex_rule_in("Normal", "Colon", lex::lit(":")),
        par::lex_rule_in("Normal", "Semi", lex::lit(";")),
        par::lex_rule_in("Normal", "Comma", lex::lit(",")),
        par::lex_rule_in("Normal", "Dot", lex::lit(".")),
        par::lex_rule_in("Normal", "Plus", lex::lit("+")),
        par::lex_rule_in("Normal", "LParen", lex::lit("(")),
        par::lex_rule_in("Normal", "RParen", lex::lit(")")),
        par::lex_rule_in("Normal", "LBrace", lex::lit("{{")),
        par::lex_rule_in("Normal", "RBrace", lex::lit("}}")),
        par::lex_rule_in("Normal", "Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_alnum))])),
        par::lex_rule_in("Normal", "Float", lex::seq([lex::plus(lex::class_of(bs_digit)), lex::lit("."), lex::plus(lex::class_of(bs_digit))])),
        par::lex_rule_in("Normal", "Int", lex::plus(lex::class_of(bs_digit))),

        # AfterDot suppresses Float so `x.0.1` lexes `0` and `1` as Int!
        par::lex_rule_in("AfterDot", "Space", lex::plus(lex::byte(32))),
        par::lex_rule_in("AfterDot", "KwUse", lex::lit("use")),
        par::lex_rule_in("AfterDot", "Dot", lex::lit(".")),
        par::lex_rule_in("AfterDot", "Ident", lex::seq([lex::class_of(bs_alpha), lex::star(lex::class_of(bs_alnum))])),
        par::lex_rule_in("AfterDot", "Int", lex::plus(lex::class_of(bs_digit))),
    ],
    parser_rules: [
        par::n_rule("Root", par::n_many_until(par::n_choice([
            par::n_try(par::n_ref("UseBinding")),
            par::n_ref("Expr"),
        ]), [])),
        par::n_rule("UseBinding", par::n_seq([
            par::n_tok("KwUse"),
            par::n_node("StaticPath", par::n_sep_by(par::n_choice([par::n_tok("Ident"), par::n_tok("KwUse")]), "ColonColon", False)),
            par::n_tok("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({{
            atom: par::n_choice([
                par::n_try(par::n_ref("DictExpr")),
                par::n_ref("Block"),
                par::n_tok("Float"),
                par::n_tok("Int"),
                par::n_tok("Ident"),
                par::n_tok("KwUse"),
            ]),
            prefix: [],
            infix: [par::n_infix_left(10, "Plus", "BinExpr")],
            postfix: [
                par::n_postfix(28, par::n_delimited("LParen", par::n_sep_by(par::n_ref("Expr"), "Comma", True), "RParen"), "CallExpr"),
                par::n_postfix(20, par::n_seq([
                    par::n_tok("Dot"),
                    par::n_with_mode("AfterDot", par::n_choice([par::n_tok("Int"), par::n_tok("Ident"), par::n_tok("KwUse")])),
                ]), "DotExpr"),
            ],
        }})),
        par::n_rule("DictExpr", par::n_seq([
            par::n_peek(par::n_seq([par::n_tok("LBrace"), par::n_tok("Ident"), par::n_tok("Colon")])),
            par::n_delimited("LBrace", par::n_sep_by(par::n_seq([par::n_tok("Ident"), par::n_expect("Colon"), par::n_ref("Expr")]), "Comma", True), "RBrace"),
        ])),
        par::n_rule("Block", par::n_delimited("LBrace", par::n_ref("Expr"), "RBrace")),
    ],
}});

def first_kind: Fn(String) -> String = fn(s) {{
    let t = par::parse_grammar(g, s);
    match par::nth_child_node(t.root, 0) {{
        Some(n) => par::node_name(g, n.kind),
        None => "NONE",
    }}
}};

pub def answer: (
    Bytes,
    Bytes,
    Array((Array((Int, Int)), Array((Int, Int)), Array(String), Array((Int, Int, Int)))),
    Array(String),
    Array(String),
) = {{
    let samples = [{s1:?}, {s2:?}, {s3:?}, {s4:?}, {s5:?}, {s6:?}];
    let outs = array::map(samples, fn(s) {{
        let o = par::parse_grammar_output(g, s);
        (o.events, o.tokens, o.dynamic_texts, o.errors)
    }});
    let kinds = array::map(samples, fn(s) {{ first_kind(s) }});
    let recs = array::map(samples, fn(s) {{
        let t = par::parse_grammar(g, s);
        par::node_text(t, t.root)
    }});
    (par::grammar_tlx2(g), par::grammar_tpx1(g), outs, kinds, recs)
}};
"##
    );

    let samples = [s1, s2, s3, s4, s5, s6];
    let res = eval_val(&source);
    let GcValue::Tuple(f) = &res else { panic!("expected tuple, got {res:?}"); };
    let GcValue::Bytes(lt_bytes) = &f[0] else { panic!("expected TLX2"); };
    let GcValue::Bytes(pt_bytes) = &f[1] else { panic!("expected TPX1"); };
    let GcValue::Array(w_outs_raw) = &f[2] else { panic!("expected outs"); };
    let GcValue::Array(w_kinds) = &f[3] else { panic!("expected kinds"); };
    let GcValue::Array(w_recs) = &f[4] else { panic!("expected recs"); };

    let rust_lt = DfaTable::parse(lt_bytes).expect("parse TLX2");
    let rust_pt = ParserTable::parse(pt_bytes).expect("parse TPX1");
    let js_val = run_js_answer(&source);
    let js_arr = js_val.as_array().expect("js tuple");
    let js_outs = js_arr[2].as_array().expect("js outs");

    for (idx, &sample) in samples.iter().enumerate() {
        let w_out = decode_gc_parse_output(&w_outs_raw[idx]);
        assert!(w_out.3.is_empty(), "unexpected errors on {sample:?}: {:?}", w_out.3);
        let r = telora_core::parser_rt::parse_source(&rust_lt, &rust_pt, sample, 0, 15);
        let r_out = (r.events, r.tokens, r.dynamic_texts, r.errors);
        let j_out = decode_js_parse_output(&js_outs[idx]);
        assert_eq!(w_out, r_out, "WasmGC vs Rust mismatch on {sample:?}");
        assert_eq!(j_out, r_out, "JS vs Rust mismatch on {sample:?}");
        assert_eq!(w_recs[idx], GcValue::String(sample.into()));
    }

    // Verify exact disambiguation:
    //   { a: 1 } -> Expr containing DictExpr
    //   { a + 1 } -> Expr containing Block
    //   use std::x; -> UseBinding
    //   use + 1 -> Expr
    let k0: Vec<u8> = decode_gc_parse_output(&w_outs_raw[0]).0.iter().filter(|e| e.0 == 0).map(|e| e.1 as u8).collect();
    let k1: Vec<u8> = decode_gc_parse_output(&w_outs_raw[1]).0.iter().filter(|e| e.0 == 0).map(|e| e.1 as u8).collect();
    assert!(k0.contains(&7), "expected DictExpr(7) in {k0:?}");
    assert!(!k0.contains(&8), "unexpected Block(8) in {k0:?}");
    assert!(k1.contains(&8), "expected Block(8) in {k1:?}");
    assert!(!k1.contains(&7), "unexpected DictExpr(7) in {k1:?}");
    assert_eq!(w_kinds[2], GcValue::String("UseBinding".into()));
    assert_eq!(w_kinds[3], GcValue::String("Expr".into()));

    // Verify x.0.1 lexes 0 and 1 as Int(13) while 1.5 in both s5 and s6 lexes as Float(14)!
    let t5: Vec<u16> = decode_gc_parse_output(&w_outs_raw[4]).1.iter().map(|t| t.0).collect();
    assert_eq!(t5.iter().filter(|&&k| k == 13).count(), 2, "expected two Int tokens in x.0.1 + 1.5: {t5:?}");
    assert_eq!(t5.iter().filter(|&&k| k == 14).count(), 1, "expected one Float token in x.0.1 + 1.5: {t5:?}");
    let t6: Vec<u16> = decode_gc_parse_output(&w_outs_raw[5]).1.iter().map(|t| t.0).collect();
    assert_eq!(t6.iter().filter(|&&k| k == 14).count(), 1, "expected Float(14) in x.foo(1.5): {t6:?}");
}

#[test]
fn ergonomic_dsl_and_define_grammar_auto_collection_parity() {
    let source = r##"
use std::array as array;
use std::lexer as lex;
use std::lexer::{ lit, chars, not_chars, seq as rseq };
use std::parser as par;
use std::parser::{
    n_tok as t, n_expect as exp, n_ref as r,
    n_seq as seq, n_choice as any_of,
    n_rule as rule, n_pratt as pratt,
    n_infix_left as infix_l, n_postfix as postfix,
};
use std::string as string;

def re_digits: lex::Re = chars("0-9").plus();
def re_ident: lex::Re = rseq([chars("A-Za-z_"), chars("A-Za-z0-9_").star()]);
def re_num: lex::Re = re_digits.or(rseq([re_digits, lit("."), re_digits]));

def code_rules: Fn(String) -> Array(par::NamedLexRule) = fn(mode) {
    par::lex_concat([
        par::lex_lits(mode, [
            ("KwLet", "let"),
            ("Equal", "="),
            ("Plus", "+"),
            ("Dot", "."),
            ("Comma", ","),
            ("LParen", "("),
            ("RParen", ")"),
            ("Semi", ";"),
        ]),
        [par::lex_rule_action(mode, "StrStart", lit("\""), par::act_push("Str"))],
        par::lex_rules_in(mode, [
            ("Spaces", lit(" ").plus()),
            ("Num", re_num),
            ("Ident", re_ident),
        ]),
    ])
};

def g: par::CompiledGrammar = par::define_grammar({
    name: "ergonomic_mini",
    error_token: "Error",
    trivia: ["Spaces"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        code_rules("Normal"),
        code_rules("AfterDot"),
        [par::lex_rule_action("Str", "StrEnd", lit("\""), par::act_pop)],
        par::lex_rules_in("Str", [
            ("StrText", not_chars("\"").plus()),
        ]),
    ]),
    parser_rules: [
        rule("Program", r("Stmt").many_until([])),
        rule("Stmt", any_of([r("LetStmt").try(), seq([r("Expr"), t("Semi").opt()])])),
        rule("LetStmt", seq([
            t("KwLet"),
            t("Ident").peek(),
            t("Ident").req(),
            exp("Equal"),
            r("Expr").req(),
            exp("Semi"),
        ])),
        rule("Expr", pratt({
            atom: any_of([
                t("Num"),
                t("Ident"),
                t("StrText").many().delim("StrStart", "StrEnd").node("StrLit"),
                r("Expr").sep_by_trailing("Comma").delim("LParen", "RParen").node("Tuple"),
            ]),
            prefix: [],
            infix: [infix_l(10, "Plus", "BinExpr")],
            postfix: [
                postfix(20, seq([t("Dot"), t("Num").in_mode("AfterDot").node("FieldIdx")]), "DotExpr"),
                postfix(20, r("Expr").sep_by("Comma").delim("LParen", "RParen").node("Args"), "CallExpr"),
            ],
        })),
    ],
});

pub def answer: (Int, Int, Int, Bool, Int, Int, Bool, Int) = {
    let s1 = "let a = \"hi\" + x.0;";
    let s2 = "let = ;";
    let t1 = par::parse_grammar(g, s1);
    let t2 = par::parse_grammar(g, s2);
    let bindings = par::emit_rust_bindings(g, "ErgonomicMini", "", "");
    (
        array::length(g.modes),
        array::length(g.tokens),
        array::length(g.nodes),
        par::node_text(t1, t1.root) == s1,
        array::length(t1.errors),
        array::length(t2.errors),
        par::node_text(t2, t2.root) == s2,
        string::byte_len(bindings),
    )
};
"##;

    let res = eval_val(source);
    let GcValue::Tuple(f) = &res else {
        panic!("expected tuple, got {res:?}");
    };
    let modes = match f[0] { GcValue::Int(n) => n, ref v => panic!("modes: {v:?}") };
    let toks = match f[1] { GcValue::Int(n) => n, ref v => panic!("toks: {v:?}") };
    let nodes = match f[2] { GcValue::Int(n) => n, ref v => panic!("nodes: {v:?}") };
    let lossless1 = match f[3] { GcValue::Bool(b) => b, ref v => panic!("lossless1: {v:?}") };
    let err1 = match f[4] { GcValue::Int(n) => n, ref v => panic!("err1: {v:?}") };
    let err2 = match f[5] { GcValue::Int(n) => n, ref v => panic!("err2: {v:?}") };
    let lossless2 = match f[6] { GcValue::Bool(b) => b, ref v => panic!("lossless2: {v:?}") };
    let bindings_len = match f[7] { GcValue::Int(n) => n, ref v => panic!("bindings_len: {v:?}") };

    assert!(modes >= 3, "expected at least 3 auto-collected modes, got {modes}");
    assert!(toks >= 14, "expected at least 14 auto-collected tokens, got {toks}");
    assert!(nodes >= 10, "expected at least 10 auto-collected nodes, got {nodes}");
    assert!(lossless1, "valid input must round-trip losslessly");
    assert_eq!(err1, 0, "valid input must have 0 errors");
    assert!(err2 > 0, "malformed input must emit recovery error");
    assert!(lossless2, "malformed input must round-trip losslessly");
    assert!(bindings_len > 200, "emit_rust_bindings unexpectedly short: {bindings_len}");

    let js_val = run_js_answer(source);
    let js_arr = js_val.as_array().expect("js tuple");
    assert_eq!(js_arr[0].as_i64(), Some(modes));
    assert_eq!(js_arr[1].as_i64(), Some(toks));
    assert_eq!(js_arr[2].as_i64(), Some(nodes));
    assert_eq!(js_arr[3].as_bool(), Some(lossless1));
    assert_eq!(js_arr[4].as_i64(), Some(err1));
    assert_eq!(js_arr[5].as_i64(), Some(err2));
    assert_eq!(js_arr[6].as_bool(), Some(lossless2));
    assert_eq!(js_arr[7].as_i64(), Some(bindings_len));
}

#[test]
fn precompiled_telora_bindings_and_typed_cst_views_parity() {
    let gen_src = r#"
use std::array as array;
use std::lexer as lex;
use std::meta as meta;
use std::parser as par;

def g: par::CompiledGrammar = par::define_grammar({
    name: "mini_lang",
    error_token: "Error",
    trivia: ["Space", "Nl"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        par::lex_lits("Normal", [
            ("KwLet", "let"),
            ("Eq", "="),
            ("Semi", ";"),
            ("Plus", "+"),
            ("Star", "*"),
        ]),
        [
            par::lex_rule_in("Normal", "Space", lex::chars(" \t").plus()),
            par::lex_rule_in("Normal", "Nl", lex::chars("\n\r").plus()),
            par::lex_rule_in("Normal", "Ident", lex::seq([lex::chars("a-zA-Z_"), lex::chars("a-zA-Z0-9_").star()])),
            par::lex_rule_in("Normal", "Int", lex::chars("0-9").plus()),
        ],
    ]),
    parser_rules: [
        par::n_rule("Program", par::n_ref("LetStmt").many()),
        par::n_rule("LetStmt", par::n_seq([
            par::n_tok("KwLet"),
            par::n_expect("Ident"),
            par::n_expect("Eq"),
            par::n_ref("Expr"),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({
            atom: par::n_choice([par::n_tok("Int"), par::n_tok("Ident")]),
            prefix: [],
            infix: [
                par::n_infix_left(10, "Plus", "BinaryExpr"),
                par::n_infix_left(20, "Star", "BinaryExpr"),
            ],
            postfix: [],
        })),
    ],
});

pub def answer: (String, String, Bool, Bool) = {
    let raw_b = b"\0\x00\x54\x4c\xff";
    let q1 = quote!(b"\0\x54\xff");
    let q2 = quote!($(raw_b));
    let ok_q1 = match q1 { meta::Expr::LitBytes(h) => h == "0054ff", _ => False };
    let ok_q2 = match q2 { meta::Expr::LitBytes(h) => h == "0000544cff", _ => False };
    (par::emit_telora_bindings(g), par::bytes_to_telora_lit(raw_b), ok_q1, ok_q2)
};
"#;
    let w_gen = eval_val(gen_src);
    let GcValue::Tuple(gf) = &w_gen else { panic!("expected tuple, got {w_gen:?}"); };
    let GcValue::String(generated_mod) = &gf[0] else { panic!("expected generated module"); };
    let GcValue::String(raw_lit) = &gf[1] else { panic!("expected bytes lit"); };
    assert_eq!(raw_lit, "b\"\\0\\0TL\\xff\"");
    assert_eq!(gf[2], GcValue::Bool(true), "quote!(b\"...\") mismatch");
    assert_eq!(gf[3], GcValue::Bool(true), "quote!($(bytes)) mismatch");
    assert!(
        !generated_mod.contains("lex::compile") && !generated_mod.contains("par::compile"),
        "generated precompiled module must not call compile:\n{generated_mod}"
    );

    let j_gen = run_js_answer(gen_src);
    let j_arr = j_gen.as_array().expect("js tuple");
    assert_eq!(j_arr[0].as_str(), Some(generated_mod.as_str()), "WasmGC vs JS emit_telora_bindings mismatch");
    assert_eq!(j_arr[1].as_str(), Some(raw_lit.as_str()), "WasmGC vs JS bytes_to_telora_lit mismatch");
    assert_eq!(j_arr[2].as_bool(), Some(true));
    assert_eq!(j_arr[3].as_bool(), Some(true));

    // Compile a standalone consumer that embeds the generated precompiled module directly (NO compile!).
    let consumer = format!(
        r#"
{generated_mod}

pub def answer: (Array(String), Int, Bool, Bool, Bool) = {{
    let src = "let a = 1 + 2 * 3;\nlet b = a + 4;\n";
    let pair = parse_root(src);
    let root = pair.0;
    let tree = pair.1;
    let stmts = root.let_stmts();
    let names = array::fold(stmts, [].ty!(Array(String)), fn(acc, st) {{
        match st.ident_text() {{
            Some(nm) => array::push(acc, nm),
            None => acc,
        }}
    }});
    let bins = root.syntax().descendants_of(node_to_id(NodeKind::BinaryExpr));
    let cast_ok = match array::get(bins, 0) {{
        Some(sn) => match BinaryExprNode::cast(sn) {{
            Some(bn) => BinaryExprNode::can_cast(NodeKind::BinaryExpr)
                && array::length(bn.syntax().elements()) == 3
                && match array::get(stmts, 0) {{
                    Some(st) => match st.expr() {{ Some(_) => True, None => False }},
                    None => False,
                }},
            None => False,
        }},
        None => False,
    }};
    let match_ok = match node_kind_of(root.syntax()) {{
        Some(NodeKind::Program) => True,
        _ => False,
    }};
    let lossless = tree.reconstruct() == src && !tree.has_errors();
    (names, array::length(bins), cast_ok, match_ok, lossless)
}};
"#
    );
    let w_use = eval_val(&consumer);
    let GcValue::Tuple(uf) = &w_use else { panic!("expected tuple, got {w_use:?}"); };
    assert_eq!(uf[0], GcValue::Array(vec![GcValue::String("a".into()), GcValue::String("b".into())]));
    assert_eq!(uf[1], GcValue::Int(3));
    assert_eq!(uf[2], GcValue::Bool(true));
    assert_eq!(uf[3], GcValue::Bool(true));
    assert_eq!(uf[4], GcValue::Bool(true));

    let j_use = run_js_answer(&consumer);
    assert_eq!(
        j_use,
        serde_json::json!([["a", "b"], 3, true, true, true])
    );
}

#[test]
fn tlx2_row_dedup_compact_manifest_and_meta_module_frontend_parity() {
    use std::collections::BTreeMap;
    use telora_core::{
        meta_lower::MetaModule,
        mir::ModuleKind,
        module_resolve::{self, ModuleSpec},
        source::Severity,
        static_sources::BUILTINS,
        symbol_resolve, type_resolve,
    };

    let gen_src = r#"
use std::array as array;
use std::json as json;
use std::lexer as lex;
use std::parser as par;

def g: par::CompiledGrammar = par::define_grammar({
    name: "meta_fe_demo",
    error_token: "Error",
    trivia: ["Space", "Nl"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        par::lex_lits("Normal", [
            ("KwLet", "let"),
            ("Eq", "="),
            ("Semi", ";"),
            ("Plus", "+"),
            ("Star", "*"),
        ]),
        [
            par::lex_rule_in("Normal", "Space", lex::chars(" \t").plus()),
            par::lex_rule_in("Normal", "Nl", lex::chars("\n\r").plus()),
            par::lex_rule_in("Normal", "Ident", lex::seq([lex::chars("a-zA-Z_"), lex::chars("a-zA-Z0-9_").star()])),
            par::lex_rule_in("Normal", "Int", lex::chars("0-9").plus()),
        ],
    ]),
    parser_rules: [
        par::n_rule("Program", par::n_ref("LetStmt").many()),
        par::n_rule("LetStmt", par::n_seq([
            par::n_tok("KwLet"),
            par::n_expect("Ident"),
            par::n_expect("Eq"),
            par::n_ref("Expr"),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({
            atom: par::n_choice([par::n_tok("Int"), par::n_tok("Ident")]),
            prefix: [],
            infix: [
                par::n_infix_left(10, "Plus", "BinaryExpr"),
                par::n_infix_left(20, "Star", "BinaryExpr"),
            ],
            postfix: [],
        })),
    ],
});

pub def answer: (Bytes, String) = {
    let mm = par::emit_precompiled_meta_module(g);
    (par::grammar_tlx2(g), json::encode(mm))
};
"#;
    // 1) Verify TLX2 row-dedup u16 compression + WasmGC === JS byte-for-byte parity + Rust legacy fallback
    let w_res = eval_val(gen_src);
    let GcValue::Tuple(wf) = &w_res else {
        panic!("expected tuple, got {w_res:?}");
    };
    let GcValue::Bytes(tlx2_w) = &wf[0] else {
        panic!("expected TLX2 bytes");
    };
    let GcValue::String(meta_json) = &wf[1] else {
        panic!("expected MetaModule JSON");
    };
    assert_eq!(&tlx2_w[0..4], b"TLX2");
    let flags = u32::from_le_bytes([tlx2_w[36], tlx2_w[37], tlx2_w[38], tlx2_w[39]]);
    assert_eq!(flags & 1, 1, "expected TLX2_FLAG_ROW_DEDUP_U16 to be set");
    let parsed_dedup = DfaTable::parse(tlx2_w).expect("Rust DfaTable::parse compressed TLX2");

    // Rebuild a synthetic legacy flat-u32 TLX2 table from parsed_dedup and verify exact equality
    let off_ms = 296usize;
    let off_tr = off_ms + parsed_dedup.mode_count * 4;
    let off_ac = off_tr + parsed_dedup.trans.len() * 4;
    let off_ra = off_ac + parsed_dedup.num_states * 2;
    let mut legacy = vec![0u8; off_ra + parsed_dedup.rule_count * 8];
    legacy[0..4].copy_from_slice(b"TLX2");
    legacy[4..8].copy_from_slice(&(parsed_dedup.mode_count as u32).to_le_bytes());
    legacy[8..12].copy_from_slice(&(parsed_dedup.num_classes as u32).to_le_bytes());
    legacy[12..16].copy_from_slice(&(parsed_dedup.num_states as u32).to_le_bytes());
    legacy[16..20].copy_from_slice(&(parsed_dedup.rule_count as u32).to_le_bytes());
    legacy[20..24].copy_from_slice(&(off_ms as u32).to_le_bytes());
    legacy[24..28].copy_from_slice(&(off_tr as u32).to_le_bytes());
    legacy[28..32].copy_from_slice(&(off_ac as u32).to_le_bytes());
    legacy[32..36].copy_from_slice(&(off_ra as u32).to_le_bytes());
    legacy[36..40].copy_from_slice(&0u32.to_le_bytes());
    legacy[40..296].copy_from_slice(&parsed_dedup.byte_class);
    for (i, &s) in parsed_dedup.mode_starts.iter().enumerate() {
        legacy[off_ms + i * 4..off_ms + i * 4 + 4].copy_from_slice(&s.to_le_bytes());
    }
    for (i, &s) in parsed_dedup.trans.iter().enumerate() {
        legacy[off_tr + i * 4..off_tr + i * 4 + 4].copy_from_slice(&s.to_le_bytes());
    }
    for (i, &a) in parsed_dedup.accept.iter().enumerate() {
        legacy[off_ac + i * 2..off_ac + i * 2 + 2].copy_from_slice(&a.to_le_bytes());
    }
    for (i, ra) in parsed_dedup.rule_actions.iter().enumerate() {
        let b = off_ra + i * 8;
        legacy[b..b + 2].copy_from_slice(&ra.kind_id.to_le_bytes());
        legacy[b + 2..b + 4].copy_from_slice(&ra.alt_kind_id.to_le_bytes());
        legacy[b + 4] = ra.flags;
        legacy[b + 5] = ra.op;
        legacy[b + 6] = ra.arg_mode;
        legacy[b + 7] = ra.arg_param;
    }
    let parsed_legacy = DfaTable::parse(&legacy).expect("Rust DfaTable::parse legacy TLX2");
    assert_eq!(parsed_dedup, parsed_legacy, "compressed vs legacy TLX2 mismatch");
    assert!(
        tlx2_w.len() < legacy.len(),
        "expected compressed TLX2 ({}) < legacy ({})",
        tlx2_w.len(),
        legacy.len()
    );

    // 2) Import emit_precompiled_meta_module as a zero-source MetaModule
    let meta_mod: MetaModule = serde_json::from_str(meta_json).expect("deserialize MetaModule JSON");
    let consumer_src = r#"
use std::array as array;
use my_fe::{ parse_root, node_to_id, node_kind_of, NodeKind, BinaryExprNode };

pub def answer: (Array(String), Int, Bool, Bool, Bool) = {
    let src = "let a = 1 + 2 * 3;\nlet b = a + 4;\n";
    let pair = parse_root(src);
    let root = pair.0;
    let tree = pair.1;
    let stmts = root.let_stmts();
    let names = array::fold(stmts, [].ty!(Array(String)), fn(acc, st) {
        match st.ident_text() {
            Some(nm) => array::push(acc, nm),
            None => acc,
        }
    });
    let bins = root.syntax().descendants_of(node_to_id(NodeKind::BinaryExpr));
    let cast_ok = match array::get(bins, 0) {
        Some(sn) => match BinaryExprNode::cast(sn) {
            Some(bn) => BinaryExprNode::can_cast(NodeKind::BinaryExpr)
                && array::length(bn.syntax().elements()) == 3
                && match array::get(stmts, 0) {
                    Some(st) => match st.expr() { Some(_) => True, None => False },
                    None => False,
                },
            None => False,
        },
        None => False,
    };
    let match_ok = match node_kind_of(root.syntax()) {
        Some(NodeKind::Program) => True,
        _ => False,
    };
    let lossless = tree.reconstruct() == src && !tree.has_errors();
    (names, array::length(bins), cast_ok, match_ok, lossless)
};
"#;
    let mut inventory: Vec<ModuleSpec> = BUILTINS
        .iter()
        .map(|&(name, _)| ModuleSpec {
            native: telora_core::static_sources::native_module(name),
            name: name.into(),
            kind: ModuleKind::Source,
            implicit_imports: if name == "std/prelude" { vec![] } else { vec!["std/prelude".into()] },
        })
        .collect();
    inventory.push(ModuleSpec {
        native: None,
        name: "my_fe".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    inventory.push(ModuleSpec {
        native: None,
        name: "main".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    let mut meta_map = BTreeMap::new();
    meta_map.insert("my_fe".into(), ("my_fe (meta)".into(), String::new(), &meta_mod));
    let mut mir = module_resolve::resolve_with_meta_modules(
        inventory,
        &["main".into()],
        meta_map,
        |_, name| {
            if name == "main" {
                Ok(consumer_src.into())
            } else {
                BUILTINS
                    .iter()
                    .find(|(b, _)| *b == name)
                    .map(|(_, s)| (*s).to_owned())
                    .ok_or_else(|| format!("missing {name}"))
            }
        },
    );
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "module_resolve errors: {:?}",
        mir.diagnostics
    );
    symbol_resolve::resolve(&mut mir);
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "symbol_resolve errors: {:?}",
        mir.diagnostics
    );
    type_resolve::resolve(&mut mir);
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "type_resolve errors: {:?}",
        mir.diagnostics
    );
    let telora_core::mir::ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root unbound");
    };
    let ans_sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("answer export");
    let exe = mir.seal_export(ans_sym).expect("seal_export");
    let compiled = crate::codegen::compile_export(&exe).expect("compile_export");

    // 3) Verify compact telora.gc.manifest round-trip + legacy array JSON compatibility
    let art = crate::artifact::read_artifact(&compiled.wasm_bytes).expect("read_artifact");
    assert_eq!(art.manifest.types.len(), compiled.manifest.types.len());
    let manifest_val = serde_json::to_value(&compiled.manifest).expect("manifest to_value");
    assert!(
        manifest_val["types"].is_object()
            && manifest_val["types"]["len"].is_u64()
            && manifest_val["types"]["items"].is_array(),
        "expected sparse compact manifest.types"
    );
    let mut legacy_manifest_val = manifest_val.clone();
    let expanded_types = serde_json::to_value(&compiled.manifest.types).expect("types vec");
    legacy_manifest_val["types"] = expanded_types;
    let legacy_decoded: crate::types::Manifest =
        serde_json::from_value(legacy_manifest_val).expect("deserialize legacy array manifest");
    assert_eq!(legacy_decoded.types.len(), compiled.manifest.types.len());

    // Execute compiled WasmGC module in Wasmtime
    let engine = crate::GcEngine::new(crate::GcRuntimeConfig::default()).expect("engine");
    let gc_compiled = crate::GcCompiled::compile(&engine, &exe).expect("gc compile");
    let outcome = crate::GcSession::eval(&engine, &gc_compiled).expect("gc eval");
    assert!(outcome.trap.is_none(), "trap: {:?}, diags: {:?}", outcome.trap, outcome.diagnostics);
    let val = outcome.value.expect("expected value");
    let GcValue::Tuple(uf) = &val else { panic!("expected tuple, got {val:?}"); };
    assert_eq!(uf[0], GcValue::Array(vec![GcValue::String("a".into()), GcValue::String("b".into())]));
    assert_eq!(uf[1], GcValue::Int(3));
    assert_eq!(uf[2], GcValue::Bool(true));
    assert_eq!(uf[3], GcValue::Bool(true));
    assert_eq!(uf[4], GcValue::Bool(true));
}

#[test]
fn lsp_line_index_offset_nav_and_diagnostics_parity() {
    let source = r#"
use std::array as array;
use std::lexer as lex;
use std::parser as par;

def g: par::CompiledGrammar = par::define_grammar({
    name: "lsp_mini",
    error_token: "Error",
    trivia: ["Space", "Nl"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        par::lex_lits("Normal", [
            ("KwLet", "let"),
            ("Eq", "="),
            ("Semi", ";"),
            ("Plus", "+"),
        ]),
        [
            par::lex_rule_in("Normal", "Space", lex::chars(" \t").plus()),
            par::lex_rule_in("Normal", "Nl", lex::chars("\n\r").plus()),
            par::lex_rule_in("Normal", "Ident", lex::seq([lex::chars("a-zA-Z_"), lex::chars("a-zA-Z0-9_").star()])),
            par::lex_rule_in("Normal", "Int", lex::chars("0-9").plus()),
        ],
    ]),
    parser_rules: [
        par::n_rule("Program", par::n_ref("LetStmt").many()),
        par::n_rule("LetStmt", par::n_seq([
            par::n_tok("KwLet"),
            par::n_expect("Ident"),
            par::n_expect("Eq"),
            par::n_ref("Expr").req(),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({
            atom: par::n_choice([par::n_tok("Int"), par::n_tok("Ident")]),
            prefix: [],
            infix: [par::n_infix_left(10, "Plus", "BinaryExpr")],
            postfix: [],
        })),
    ],
});

pub def answer: (Int, String, Int, Int, Int, Int, Int, Int, String, String, String, String, String, Int, String) = {
    # 1) LineIndex with CRLF, CJK (3B, UTF-16=1), and Emoji (4B, UTF-16=2)
    let sample = "let a = 甲😀;\r\nlet b = 1;";
    let li = par::line_index(sample);
    let after_emoji = 15; # "let a = "(8) + "甲"(3) + "😀"(4)
    let lc = li.line_col(after_emoji);
    let lp = li.lsp_pos(after_emoji);
    let inv_exact = li.offset_of(lp);
    let inv_mid = li.offset_of({ line: 0, character: 10 }); # inside surrogate pair -> clamp to byte 11
    let inv_l2 = li.offset_of({ line: 1, character: 4 }); # "let " on line 2 -> byte 14 + 4 = 18

    # 2) Offset navigation
    let ok_src = "let foo = 1 + 2;\n";
    let tree = g.parse(ok_src);
    let tok_inside = match tree.token_at_offset(5) { Some(tk) => tk.text(), None => "" };
    let tok_left_edge = match tree.token_covering_offset(4) { Some(tk) => tk.text(), None => "" };
    let tok_right_edge = match tree.token_covering_offset(7) { Some(tk) => tk.text(), None => "" };
    let tok_eof = match tree.token_covering_offset(17) { Some(tk) => tk.text(), None => "" };
    let anc = tree.ancestors_at_offset(10); # "1" inside BinaryExpr inside Expr inside LetStmt inside Program
    let inner_name = g.node_name(tree.node_at_offset(10).kind());
    let enc_stmt = match tree.enclosing_of(10, g.node_id("LetStmt")) {
        Some(sn) => g.node_name(sn.kind()),
        None => "",
    };
    let cov_name = g.node_name(tree.covering_node(10, 15).kind());

    # 3) Friendly diagnostics & snippet rendering
    let bad_src = "let x = 1\nlet y = ;";
    let bad_tree = g.parse(bad_src);
    let diags = g.diagnostics(bad_tree, bad_src);
    let formatted = g.format_diagnostics("demo.mini", bad_tree, bad_src);
    (
        li.line_count(),
        li.line_text(0),
        lc.line,
        lc.col,
        lp.character,
        inv_exact,
        inv_mid,
        inv_l2,
        tok_inside,
        tok_left_edge,
        tok_right_edge,
        tok_eof,
        enc_stmt,
        array::length(anc),
        formatted,
    )
};
"#;
    let w_val = eval_val(source);
    let GcValue::Tuple(f) = &w_val else {
        panic!("expected tuple, got {w_val:?}");
    };
    assert_eq!(f[0], GcValue::Int(2)); // line_count
    assert_eq!(f[1], GcValue::String("let a = 甲😀;".into())); // line_text(0) strips \r\n
    assert_eq!(f[2], GcValue::Int(1)); // lc.line
    assert_eq!(f[3], GcValue::Int(11)); // lc.col (8 + 1 + 1 + 1)
    assert_eq!(f[4], GcValue::Int(11)); // lsp utf-16 character (8 + 1 + 2)
    assert_eq!(f[5], GcValue::Int(15)); // inv_exact
    assert_eq!(f[6], GcValue::Int(11)); // inv_mid clamps before surrogate pair
    assert_eq!(f[7], GcValue::Int(22)); // "let a = 甲😀;\r\n"(18) + 4 = 22
    assert_eq!(f[8], GcValue::String("foo".into())); // token_at_offset(5)
    assert_eq!(f[9], GcValue::String("foo".into())); // |foo
    assert_eq!(f[10], GcValue::String("foo".into())); // foo| (prefers non-trivia left)
    assert_eq!(f[11], GcValue::String("\n".into())); // EOF covers trailing newline token
    assert_eq!(f[12], GcValue::String("LetStmt".into())); // enclosing_of
    let anc_len = match f[13] { GcValue::Int(n) => n, ref v => panic!("anc_len: {v:?}") };
    assert!(anc_len >= 3, "expected ancestor chain depth >= 3, got {anc_len}");
    let GcValue::String(formatted) = &f[14] else {
        panic!("expected formatted string");
    };
    assert!(formatted.contains("demo.mini:"), "missing filename: {formatted}");
    assert!(formatted.contains("error:"), "missing error header: {formatted}");
    assert!(formatted.contains("';'"), "expected quoted fixed token: {formatted}");
    assert!(formatted.contains("^"), "missing caret underline: {formatted}");

    let j_val = run_js_answer(source);
    let ja = j_val.as_array().expect("js tuple");
    assert_eq!(ja[0].as_i64(), Some(2));
    assert_eq!(ja[1].as_str(), Some("let a = 甲😀;"));
    assert_eq!(ja[2].as_i64(), Some(1));
    assert_eq!(ja[3].as_i64(), Some(11));
    assert_eq!(ja[4].as_i64(), Some(11));
    assert_eq!(ja[5].as_i64(), Some(15));
    assert_eq!(ja[6].as_i64(), Some(11));
    assert_eq!(ja[7].as_i64(), Some(22));
    assert_eq!(ja[8].as_str(), Some("foo"));
    assert_eq!(ja[9].as_str(), Some("foo"));
    assert_eq!(ja[10].as_str(), Some("foo"));
    assert_eq!(ja[11].as_str(), Some("\n"));
    assert_eq!(ja[12].as_str(), Some("LetStmt"));
    assert_eq!(ja[13].as_i64(), Some(anc_len));
    assert_eq!(ja[14].as_str(), Some(formatted.as_str()), "WasmGC vs JS formatted diagnostic mismatch");
}

#[test]
fn named_fields_pratt_helpers_and_precompiled_bindings_parity() {
    use std::collections::BTreeMap;
    use telora_core::{
        cst::{CompiledFrontend, StaticTokenRepr, SyntaxSchema},
        meta_lower::MetaModule,
        mir::ModuleKind,
        module_resolve::{self, ModuleSpec},
        source::Severity,
        static_sources::BUILTINS,
        symbol_resolve, type_resolve,
    };

    let gen_src = r#"
use std::array as array;
use std::json as json;
use std::lexer as lex;
use std::parser as par;

def g: par::CompiledGrammar = par::define_grammar({
    name: "field_demo",
    error_token: "Error",
    trivia: ["Space", "Nl"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        par::lex_lits("Normal", [
            ("KwFor", "for"),
            ("KwAs", "as"),
            ("Semi", ";"),
            ("Path", "::"),
            ("Arrow", "->"),
            ("Plus", "+"),
            ("Minus", "-"),
            ("LParen", "("),
            ("RParen", ")"),
        ]),
        [
            par::lex_rule_in("Normal", "Space", lex::chars(" \t").plus()),
            par::lex_rule_in("Normal", "Nl", lex::chars("\n\r").plus()),
            par::lex_rule_in("Normal", "Ident", lex::seq([lex::chars("a-zA-Z_"), lex::chars("a-zA-Z0-9_").star()])),
            par::lex_rule_in("Normal", "Int", lex::chars("0-9").plus()),
        ],
    ]),
    parser_rules: [
        par::n_rule("Program", par::n_ref("Stmt").many()),
        par::n_rule("PathName", par::n_seq([
            par::n_tok("Ident"),
            par::n_seq([par::n_tok("Path"), par::n_tok("Ident")]).many(),
        ])),
        par::n_rule("Stmt", par::n_seq([
            par::n_tok("KwFor"),
            par::n_ref("Expr").opt().field("init"),
            par::n_expect("Semi"),
            par::n_ref("Expr").req().field("cond"),
            par::n_seq([par::n_tok("KwAs"), par::n_expect("Ident").field("alias")]).opt(),
            par::n_expect("Semi"),
        ])),
        par::n_rule("Expr", par::n_pratt({
            atom: par::n_choice([
                par::n_tok("Int"),
                par::n_ref("PathName"),
                par::n_ref("Expr").delim("LParen", "RParen").node("Paren"),
            ]),
            prefix: [par::n_prefix(30, "Minus", "UnaryExpr")],
            infix: [par::n_infix_left(10, "Plus", "BinaryExpr")],
            postfix: [par::n_postfix(40, par::n_seq([par::n_tok("Arrow"), par::n_expect("Ident").field("role")]), "NavExpr")],
        })),
    ],
});

pub def answer: (Bytes, Bytes, String, String, Array(String)) = (
    par::grammar_tlx2(g),
    par::grammar_tpx1(g),
    par::emit_telora_bindings(g),
    json::encode(par::emit_precompiled_meta_module(g)),
    g.fields,
);
"#;

    let w_gen = eval_val(gen_src);
    let GcValue::Tuple(gf) = &w_gen else { panic!("expected tuple, got {w_gen:?}"); };
    let GcValue::Bytes(tlx2) = &gf[0] else { panic!("expected tlx2 bytes"); };
    let GcValue::Bytes(tpx1) = &gf[1] else { panic!("expected tpx1 bytes"); };
    let GcValue::String(gen_telora) = &gf[2] else { panic!("expected generated telora bindings"); };
    let GcValue::String(meta_json) = &gf[3] else { panic!("expected meta module JSON"); };
    let GcValue::Array(field_vals) = &gf[4] else { panic!("expected fields array"); };
    let field_names: Vec<String> = field_vals
        .iter()
        .map(|v| match v {
            GcValue::String(s) => s.clone(),
            other => panic!("expected field name string, got {other:?}"),
        })
        .collect();
    assert_eq!(field_names, vec!["init", "cond", "alias", "role"]);

    // Verify JS generator matches WasmGC byte-for-byte on emitted Telora bindings
    let j_gen = run_js_answer(gen_src);
    let j_ga = j_gen.as_array().expect("js tuple");
    assert_eq!(j_ga[2].as_str(), Some(gen_telora.as_str()), "emit_telora_bindings WasmGC vs JS mismatch");
    assert_eq!(j_ga[3].as_str(), Some(meta_json.as_str()), "emit_precompiled_meta_module WasmGC vs JS mismatch");

    // 1) Test emit_telora_bindings consumer in BOTH WasmGC and JS
    let consumer_body = r#"
pub def answer: (Bool, Bool, String, String, String, String, String, String, String, String, Int, Int, Bool, Bool, String, String, String) = {
    let ok_src = "for 1; ((foo :: bar)->baz) + -2 as x;\nfor ; 42;\n";
    let pair = parse_root(ok_src);
    let root = pair.0;
    let tree = pair.1;
    let built = par::build_tree(grammar.lexer, grammar.parser, par::parse_grammar_output(grammar, ok_src));
    let same_tree = tree == built;
    let lossless = tree.reconstruct() == ok_src && !tree.has_errors();
    let stmts = root.stmts();
    let s0 = stmts[0];
    let s1 = stmts[1];
    let s0_init = match s0.init() { Some(n) => n.text(), None => "" };
    let s0_cond = match s0.cond() { Some(n) => n.text(), None => "" };
    let s0_alias = match s0.alias_text() { Some(s) => s, None => "" };
    # Optional init is ABSENT in s1; cond() MUST still be "42", init() MUST be None!
    let s1_init = match s1.init() { Some(n) => n.text(), None => "<none>" };
    let s1_cond = match s1.cond() { Some(n) => n.text(), None => "" };
    let s1_alias = match s1.alias_text() { Some(s) => s, None => "<none>" };

    # Leading trivia before alias token stays unlabeled (field_id == 0)
    let alias_unlabeled_ok = match s0.alias_tok() {
        Some(tk) => tk.text() == "x" && !tk.is_trivia(),
        None => False,
    };

    # Pratt Binary / Unary / Nav + unwrap_kinds + non_trivia_text
    let must_sn = fn(o: Option(par::SyntaxNode)) { match o { Some(x) => x, None => fail!("missing SyntaxNode") } };
    let must_expr = fn(o: Option(ExprNode)) { match o { Some(x) => x, None => fail!("missing ExprNode") } };
    let bin = match BinaryExprNode::cast(must_sn(must_expr(s0.cond()).syntax().nth_child(0))) {
        Some(x) => x,
        None => fail!("expected BinaryExprNode"),
    };
    let bin_op = match bin.op_text() { Some(s) => s, None => "" };
    let lhs_unwrapped = must_sn(bin.lhs()).unwrap_kinds([node_to_id(NodeKind::Expr), node_to_id(NodeKind::Paren)]);
    let lhs_compact = lhs_unwrapped.non_trivia_text();
    let rhs_un = match UnaryExprNode::cast(must_sn(bin.rhs()).unwrap_kinds([node_to_id(NodeKind::Expr)])) {
        Some(x) => x,
        None => fail!("expected UnaryExprNode"),
    };
    let un_op = match rhs_un.op_text() { Some(s) => s, None => "" };
    let un_operand = rhs_un.syntax().non_trivia_text();
    let nav = match NavExprNode::cast(lhs_unwrapped) {
        Some(x) => x,
        None => fail!("expected NavExprNode"),
    };
    let nav_base = must_sn(nav.base()).non_trivia_text();
    let nav_role = match nav.role_text() { Some(s) => s, None => "" };

    # Error isolation + diagnostics + field_name
    let bad_src = "for 1; 2;\nfor ; ;\nfor 3; 4;\n";
    let bad_pair = parse_root(bad_src);
    let bad_root = bad_pair.0;
    let bad_tree = bad_pair.1;
    let bad_stmts = bad_root.stmts();
    let clean = bad_tree.clean_children();
    let has_err_flags = !bad_stmts[0].has_error() && bad_stmts[1].has_error() && !bad_stmts[2].has_error();
    let diag_msg = match array::get(diagnostics(bad_tree, bad_src), 0) {
        Some(d) => d.message,
        None => "",
    };
    let fmt_diag = format_diagnostics("demo.fd", bad_tree, bad_src);
    (
        same_tree,
        lossless && alias_unlabeled_ok,
        s0_init,
        s0_cond,
        s0_alias,
        s1_init,
        s1_cond,
        s1_alias,
        bin_op,
        lhs_compact,
        array::length(bad_stmts),
        array::length(clean),
        has_err_flags,
        field_name(1) == "init" && field_name(4) == "role" && field_name(0) == "",
        `\{un_op}:\{un_operand}|\{nav_base}->\{nav_role}`,
        diag_msg,
        fmt_diag,
    )
};
"#;
    let telora_consumer = format!("{gen_telora}\n{consumer_body}");
    let w_val = eval_val(&telora_consumer);
    let GcValue::Tuple(f) = &w_val else { panic!("expected tuple, got {w_val:?}"); };
    assert_eq!(f[0], GcValue::Bool(true), "parse_grammar != build_tree");
    assert_eq!(f[1], GcValue::Bool(true), "lossless or alias token check failed");
    assert_eq!(f[2], GcValue::String("1".into()));
    assert_eq!(f[3], GcValue::String("((foo :: bar)->baz) + -2".into()));
    assert_eq!(f[4], GcValue::String("x".into()));
    assert_eq!(f[5], GcValue::String("<none>".into()), "absent optional field must be None");
    assert_eq!(f[6], GcValue::String("42".into()), "cond() must NOT shift when optional init() is absent");
    assert_eq!(f[7], GcValue::String("<none>".into()));
    assert_eq!(f[8], GcValue::String("+".into()));
    assert_eq!(f[9], GcValue::String("(foo::bar)->baz".into()));
    assert_eq!(f[10], GcValue::Int(3));
    assert_eq!(f[11], GcValue::Int(2));
    assert_eq!(f[12], GcValue::Bool(true));
    assert_eq!(f[13], GcValue::Bool(true));
    assert_eq!(f[14], GcValue::String("-:-2|(foo::bar)->baz".into()));
    let GcValue::String(diag_msg) = &f[15] else { panic!("expected diag_msg"); };
    assert!(diag_msg.contains("expression"), "unexpected diag_msg: {diag_msg}");
    let GcValue::String(fmt_diag) = &f[16] else { panic!("expected fmt_diag"); };
    assert!(fmt_diag.contains("demo.fd:2:"), "unexpected fmt_diag: {fmt_diag}");

    let j_val = run_js_answer(&telora_consumer);
    let ja = j_val.as_array().expect("js tuple");
    assert_eq!(ja[0].as_bool(), Some(true));
    assert_eq!(ja[1].as_bool(), Some(true));
    assert_eq!(ja[2].as_str(), Some("1"));
    assert_eq!(ja[3].as_str(), Some("((foo :: bar)->baz) + -2"));
    assert_eq!(ja[4].as_str(), Some("x"));
    assert_eq!(ja[5].as_str(), Some("<none>"));
    assert_eq!(ja[6].as_str(), Some("42"));
    assert_eq!(ja[7].as_str(), Some("<none>"));
    assert_eq!(ja[8].as_str(), Some("+"));
    assert_eq!(ja[9].as_str(), Some("(foo::bar)->baz"));
    assert_eq!(ja[10].as_i64(), Some(3));
    assert_eq!(ja[11].as_i64(), Some(2));
    assert_eq!(ja[12].as_bool(), Some(true));
    assert_eq!(ja[13].as_bool(), Some(true));
    assert_eq!(ja[14].as_str(), Some("-:-2|(foo::bar)->baz"));
    assert_eq!(ja[15].as_str(), Some(diag_msg.as_str()));
    assert_eq!(ja[16].as_str(), Some(fmt_diag.as_str()));

    // 2) Test emit_precompiled_meta_module consumer in WasmGC
    let meta_mod: MetaModule = serde_json::from_str(meta_json).expect("deserialize MetaModule JSON");
    let meta_consumer = format!(
        r#"
use std::array as array;
use std::parser as par;
use my_fe::{{ grammar, field_name, diagnostics, format_diagnostics, parse_root, node_to_id, NodeKind, ExprNode, BinaryExprNode, UnaryExprNode, NavExprNode }};
{consumer_body}
"#
    );
    let mut inventory: Vec<ModuleSpec> = BUILTINS
        .iter()
        .map(|&(name, _)| ModuleSpec {
            native: telora_core::static_sources::native_module(name),
            name: name.into(),
            kind: ModuleKind::Source,
            implicit_imports: if name == "std/prelude" { vec![] } else { vec!["std/prelude".into()] },
        })
        .collect();
    inventory.push(ModuleSpec {
        native: None,
        name: "my_fe".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    inventory.push(ModuleSpec {
        native: None,
        name: "main".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    let mut meta_map = BTreeMap::new();
    meta_map.insert("my_fe".into(), ("my_fe (meta)".into(), String::new(), &meta_mod));
    let mut mir = module_resolve::resolve_with_meta_modules(
        inventory,
        &["main".into()],
        meta_map,
        |_, name| {
            if name == "main" {
                Ok(meta_consumer.clone())
            } else {
                BUILTINS
                    .iter()
                    .find(|(b, _)| *b == name)
                    .map(|(_, s)| (*s).to_owned())
                    .ok_or_else(|| format!("missing {name}"))
            }
        },
    );
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);
    symbol_resolve::resolve(&mut mir);
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);
    type_resolve::resolve(&mut mir);
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);
    let telora_core::mir::ModuleTarget::Bound(root_id) = mir.roots[0] else { panic!("root unbound"); };
    let ans_sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("answer export");
    let exe = mir.seal_export(ans_sym).expect("seal_export");
    let engine = crate::GcEngine::new(crate::GcRuntimeConfig::default()).expect("engine");
    let gc_compiled = crate::GcCompiled::compile(&engine, &exe).expect("gc compile");
    let outcome = crate::GcSession::eval(&engine, &gc_compiled).expect("gc eval");
    assert!(outcome.trap.is_none(), "trap: {:?}, diags: {:?}", outcome.trap, outcome.diagnostics);
    let GcValue::Tuple(mf) = outcome.value.expect("expected value") else { panic!("expected tuple"); };
    assert_eq!(mf, *f, "emit_precompiled_meta_module vs emit_telora_bindings parity mismatch");

    // 3) Rust telora_core::cst::CstTree parity on the exact same TLX2 + TPX1 bytes
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[repr(u16)]
    enum Rd {
        KwFor = 0, KwAs = 1, Semi = 2, Path = 3, Arrow = 4, Plus = 5, Minus = 6,
        LParen = 7, RParen = 8, Space = 9, Nl = 10, Ident = 11, Int = 12, Error = 13,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[repr(u16)]
    enum Rn {
        Program = 0, ErrorNode = 1, Stmt = 2, PathName = 3, Expr = 4, Paren = 5,
        UnaryExpr = 6, BinaryExpr = 7, NavExpr = 8,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u8)]
    enum Rm { Normal = 0 }
    #[derive(Clone, Copy)]
    struct FieldDemoSchema;
    impl SyntaxSchema for FieldDemoSchema {
        type Token = Rd;
        type Node = Rn;
        type Mode = Rm;
        fn token_from_u16(id: u16) -> Option<Self::Token> {
            Some(match id {
                0 => Rd::KwFor, 1 => Rd::KwAs, 2 => Rd::Semi, 3 => Rd::Path, 4 => Rd::Arrow,
                5 => Rd::Plus, 6 => Rd::Minus, 7 => Rd::LParen, 8 => Rd::RParen, 9 => Rd::Space,
                10 => Rd::Nl, 11 => Rd::Ident, 12 => Rd::Int, 13 => Rd::Error, _ => return None,
            })
        }
        fn token_to_u16(tok: Self::Token) -> u16 { tok as u16 }
        fn token_name(tok: Self::Token) -> &'static str {
            match tok {
                Rd::KwFor => "KwFor", Rd::KwAs => "KwAs", Rd::Semi => "Semi", Rd::Path => "Path",
                Rd::Arrow => "Arrow", Rd::Plus => "Plus", Rd::Minus => "Minus", Rd::LParen => "LParen",
                Rd::RParen => "RParen", Rd::Space => "Space", Rd::Nl => "Nl", Rd::Ident => "Ident",
                Rd::Int => "Int", Rd::Error => "Error",
            }
        }
        fn token_repr(tok: Self::Token) -> StaticTokenRepr {
            match tok {
                Rd::KwFor => StaticTokenRepr::Fixed("for"), Rd::KwAs => StaticTokenRepr::Fixed("as"),
                Rd::Semi => StaticTokenRepr::Fixed(";"), Rd::Path => StaticTokenRepr::Fixed("::"),
                Rd::Arrow => StaticTokenRepr::Fixed("->"), Rd::Plus => StaticTokenRepr::Fixed("+"),
                Rd::Minus => StaticTokenRepr::Fixed("-"), Rd::LParen => StaticTokenRepr::Fixed("("),
                Rd::RParen => StaticTokenRepr::Fixed(")"), _ => StaticTokenRepr::Dynamic,
            }
        }
        fn error_token() -> Self::Token { Rd::Error }
        fn node_from_u16(id: u16) -> Option<Self::Node> {
            Some(match id {
                0 => Rn::Program, 1 => Rn::ErrorNode, 2 => Rn::Stmt, 3 => Rn::PathName, 4 => Rn::Expr,
                5 => Rn::Paren, 6 => Rn::UnaryExpr, 7 => Rn::BinaryExpr, 8 => Rn::NavExpr, _ => return None,
            })
        }
        fn node_to_u16(node: Self::Node) -> u16 { node as u16 }
        fn node_name(node: Self::Node) -> &'static str {
            match node {
                Rn::Program => "Program", Rn::ErrorNode => "ErrorNode", Rn::Stmt => "Stmt",
                Rn::PathName => "PathName", Rn::Expr => "Expr", Rn::Paren => "Paren",
                Rn::UnaryExpr => "UnaryExpr", Rn::BinaryExpr => "BinaryExpr", Rn::NavExpr => "NavExpr",
            }
        }
        fn mode_to_u8(mode: Self::Mode) -> u8 { mode as u8 }
        fn error_node() -> Option<Self::Node> { Some(Rn::ErrorNode) }
        fn field_name(id: u16) -> Option<&'static str> {
            match id { 1 => Some("init"), 2 => Some("cond"), 3 => Some("alias"), 4 => Some("role"), _ => None }
        }
    }

    let fe = CompiledFrontend::<FieldDemoSchema>::from_bytes(tlx2, tpx1).expect("rust CompiledFrontend");
    let r_ok = fe.parse("for 1; ((foo :: bar)->baz) + -2 as x;\nfor ; 42;\n", Rm::Normal).expect("rust parse ok");
    let r_stmts: Vec<_> = r_ok.root().children().collect();
    assert_eq!(r_stmts.len(), 2);
    assert_eq!(r_stmts[0].child_by_field(1).unwrap().text(), "1");
    assert_eq!(r_stmts[0].token_by_field(3).unwrap().text(), "x");
    assert!(r_stmts[1].child_by_field(1).is_none());
    assert_eq!(r_stmts[1].child_by_field(2).unwrap().text(), "42");
    let r_cond0 = r_stmts[0].child_by_field(2).unwrap();
    let r_bin = r_cond0.children().next().unwrap();
    assert_eq!(r_bin.kind(), Rn::BinaryExpr);
    let r_lhs = r_bin.children().next().unwrap().unwrap_kinds(&[Rn::Expr, Rn::Paren]);
    assert_eq!(r_lhs.kind(), Rn::NavExpr);
    assert_eq!(r_lhs.non_trivia_text(), "(foo::bar)->baz");
    assert_eq!(r_lhs.token_by_field(4).unwrap().text(), "baz");

    let r_bad = fe.parse("for 1; 2;\nfor ; ;\nfor 3; 4;\n", Rm::Normal).expect("rust parse bad");
    let r_bad_stmts: Vec<_> = r_bad.root().children().collect();
    assert_eq!(r_bad_stmts.len(), 3);
    assert!(!r_bad_stmts[0].has_error());
    assert!(r_bad_stmts[1].has_error());
    assert!(!r_bad_stmts[2].has_error());
    assert_eq!(r_bad.clean_children().len(), 2);
}
