use crate::artifact::GcDataFormat;
use crate::auto_impl::runner::{PluginLimits, PluginResolver};
use crate::session::GcDataInput;
use crate::static_eval::{StaticEvalOptions, eval_static_bindings};
use crate::type_fn::WasmGcTypeFnEvaluator;
use crate::{GcCompiled, GcEngine, GcRuntimeConfig, GcSession, GcValue};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{Mir, ModuleKind, ModuleTarget};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{CompilerOptions, symbol_resolve, type_resolve};

fn solve_source(source: &str, data_files: &[(&str, &str)]) -> Result<Mir, String> {
    let mut specs = Vec::new();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for &(name, text) in BUILTINS {
        specs.push(ModuleSpec {
            native: native_module(name),
            name: name.to_owned(),
            kind: ModuleKind::Source,
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        });
        texts.insert(name.to_owned(), text.to_owned());
    }
    for &(name, text) in data_files {
        specs.push(ModuleSpec {
            native: None,
            name: name.to_owned(),
            kind: ModuleKind::Data,
            implicit_imports: vec![],
        });
        texts.insert(name.to_owned(), text.to_owned());
    }
    specs.push(ModuleSpec {
        native: None,
        name: "app/main".to_owned(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    texts.insert("app/main".to_owned(), source.to_owned());

    let mut mir = module_resolve::resolve(specs, &["app/main".to_owned()], |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    symbol_resolve::resolve(&mut mir);
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    type_resolve::resolve(&mut mir);
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    Ok(mir)
}

fn eval_export(mir: &Mir, export_name: &str, data_inputs: &[GcDataInput<'_>]) -> (GcValue, u64, usize) {
    let sealed = mir.seal().expect("seal mir");
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root did not bind");
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == export_name)
        .unwrap_or_else(|| panic!("missing export {export_name}"));
    let exe = sealed.seal_export(sym).expect("seal export");
    let engine = GcEngine::new_fast(GcRuntimeConfig {
        fuel_budget: 200_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 256 << 20,
        linear_memory_limit_bytes: 256 << 20,
    })
    .expect("engine");
    let compiled = GcCompiled::compile(&engine, &exe).expect("compile");
    let wasm_len = compiled.wasm_bytes.len();
    let outcome = GcSession::eval_with_data(&engine, &compiled, data_inputs).expect("eval");
    assert!(
        outcome.trap.is_none(),
        "unexpected trap: {:?} diags={:?}",
        outcome.trap,
        outcome.diagnostics
    );
    (
        outcome.value.expect("expected value"),
        outcome.fuel_consumed,
        wasm_len,
    )
}

#[test]
fn plugin_limits_default_matches_runtime_options_and_enforces_fuel() {
    let defaults = PluginLimits::default();
    assert_eq!(defaults.fuel_budget, 5_000_000_000);
    assert_eq!(defaults.memory_limit, 256 * 1024 * 1024);

    let plugin_src = r#"
use std::meta as meta;

def spin: Fn(Int) -> Int = fn(n) {
    if n <= 0 { 0 } else { spin(n - 1) }
};

pub def heavy_type_fn: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(_input) {
    let _ = spin(500);
    Ok(meta::TypeData::Int)
};
"#;
    let app_src = r#"
use std::meta as meta;

@meta::type_fn("plug/lib:heavy_type_fn")
type T(X) = meta::TypeFn;

pub def main: Int = {
    let x: T(Int) = 42;
    x
};
"#;
    let mut plugins = BTreeMap::new();
    plugins.insert("plug".to_owned(), plugin_src.to_owned());
    let resolver = PluginResolver::InMemory(plugins);

    let run_with = |limits: PluginLimits| -> Result<(), String> {
        let mut specs = Vec::new();
        let mut texts: BTreeMap<String, String> = BTreeMap::new();
        for &(name, text) in BUILTINS {
            specs.push(ModuleSpec {
                native: native_module(name),
                name: name.to_owned(),
                kind: ModuleKind::Source,
                implicit_imports: if name == "std/prelude" {
                    vec![]
                } else {
                    vec!["std/prelude".into()]
                },
            });
            texts.insert(name.to_owned(), text.to_owned());
        }
        specs.push(ModuleSpec {
            native: None,
            name: "app/main".to_owned(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
        texts.insert("app/main".to_owned(), app_src.to_owned());
        let mut mir = module_resolve::resolve(specs, &["app/main".to_owned()], |_, name| {
            texts
                .get(name)
                .cloned()
                .ok_or_else(|| format!("missing {name}"))
        });
        symbol_resolve::resolve(&mut mir);
        let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver).with_limits(limits);
        type_resolve::resolve_with_hooks(
            &mut mir,
            CompilerOptions::default(),
            &BTreeSet::new(),
            Some(&mut evaluator),
        );
        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return Err(mir
                .diagnostics
                .iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n"));
        }
        Ok(())
    };

    // Tiny fuel budget must fail with a fuel trap and helpful buildtimeFuel hint.
    let err = run_with(PluginLimits {
        fuel_budget: 1_000,
        memory_limit: 64 * 1024 * 1024,
    })
    .expect_err("tiny plugin fuel must fail");
    assert!(
        err.contains("buildtimeFuel"),
        "expected buildtimeFuel hint in error, got: {err}"
    );

    // Default / larger fuel budget succeeds.
    run_with(PluginLimits::default()).expect("default plugin fuel must succeed");
}

#[test]
fn static_syntax_is_contextual_and_formats_cleanly() {
    let src = r#"
pub type Meta = struct {
    static: Int,
};

static TABLE: Array(Int) = [1, 2, 3];
pub static ANSWER: Int = {
    let static = 40;
    let m: Meta = { static: 2 };
    static + m.static
};
"#;
    let formatted = telora_core::source_format::format(src, 80).expect("format static source");
    assert!(formatted.contains("static TABLE: Array(Int) = [1, 2, 3];"));
    assert!(formatted.contains("pub static ANSWER: Int ="));

    let mut mir = solve_source(&formatted, &[]).expect("type check formatted static");
    eval_static_bindings(&mut mir, &[], &StaticEvalOptions::default()).expect("eval static");
    let (val, _, _) = eval_export(&mir, "ANSWER", &[]);
    assert_eq!(val, GcValue::Int(42));
}

#[test]
fn static_type_validation_rejects_invalid_types_and_scopes() {
    // Function type rejected
    let err = solve_source("static F: Fn(Int) -> Int = fn(x) { x };\npub def main: Int = 0;", &[])
        .err()
        .expect("Fn static must fail");
    assert!(err.contains("Fn(...)"), "unexpected error: {err}");

    // Type metadata rejected
    let err = solve_source("static T: Type = Int;\npub def main: Int = 0;", &[])
        .err()
        .expect("Type static must fail");
    assert!(err.contains("type metadata"), "unexpected error: {err}");

    // Generic static rejected
    let err = solve_source(
        "static G: for(A) Array(A) = [];\npub def main: Int = 0;",
        &[],
    )
    .err()
    .expect("generic static must fail");
    assert!(err.contains("generic"), "unexpected error: {err}");

    // Non-top-level static rejected (contextual keyword stays an identifier in local blocks)
    let err = solve_source(
        "pub def main: Int = { static X: Int = 1; X };",
        &[],
    )
    .err()
    .expect("local static must fail");
    assert!(
        err.contains("module top level") || err.contains("invalid syntax"),
        "unexpected error: {err}"
    );
}

#[test]
fn static_large_array_from_function_uses_passive_data_and_skips_runtime_eval() {
    let src = r#"
use std::array as array;

def build_table: Fn(Int) -> Array(Int) = fn(n) {
    array::init(n, fn(i) { i * 3 + 1 })
};

static DATA: Array(Int) = build_table(20000);

pub def main: (Int, Int, Int) = (
    array::length(DATA),
    match array::get(DATA, 0) { Some(v) => v, None => -1 },
    match array::get(DATA, 19999) { Some(v) => v, None => -1 },
);
"#;
    let mut mir = solve_source(src, &[]).expect("solve");
    let stats = eval_static_bindings(&mut mir, &[], &StaticEvalOptions::default())
        .expect("eval static");
    assert_eq!(stats.evaluated, 1);

    // Code section + full wasm stays compact (~160KB raw data + small O(1) decoder, no giant bytecode).
    let (val, runtime_fuel, wasm_len) = eval_export(&mir, "main", &[]);
    assert_eq!(
        val,
        GcValue::Tuple(vec![
            GcValue::Int(20000),
            GcValue::Int(1),
            GcValue::Int(19999 * 3 + 1),
        ])
    );
    assert!(
        wasm_len < 512 * 1024,
        "expected compact Wasm with PassiveData, got {wasm_len} bytes"
    );
    // Notice runtime fuel only decodes the array once; it does NOT run build_table's closure calls.
    assert!(
        runtime_fuel < 5_000_000,
        "runtime fuel unexpectedly high: {runtime_fuel}"
    );
}

#[test]
fn static_complex_types_and_chains_and_disk_cache() {
    let src = r#"
use std::array as array;
use std::dict as dict;

type Tag = enum {
    Empty,
    Code(Int),
    Label(String),
};

type Payload = struct {
    nums: Array(Int),
    neg_zero: Float,
    flag: Bool,
    unit_val: (),
    tag: Tag,
    opt: Option(String),
    res: Result(Int, String),
    raw: Bytes,
    meta: Dict(Int),
    pair: (String, Int),
};

static BASE: Array(Int) = [-5, 0, 42];
static PAYLOAD: Payload = {
    nums: array::push(BASE, 99),
    neg_zero: -0.0,
    flag: True,
    unit_val: (),
    tag: Tag::Label("你好🚀"),
    opt: Some("hello"),
    res: Ok(7),
    raw: b"abc\x00\xff",
    meta: dict::from_pairs([("b", 2), ("a", 1)]),
    pair: ("ok", -123),
};

pub def check_payload: (Int, Float, Bool, String, Int) = (
    array::length(PAYLOAD.nums),
    PAYLOAD.neg_zero,
    PAYLOAD.flag,
    match PAYLOAD.tag { Tag::Label(s) => s, _ => "" },
    match dict::get(PAYLOAD.meta, "a") { Some(v) => v, None => -1 },
);
"#;
    let tmp = std::env::temp_dir().join(format!("telora-static-cache-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let opts = StaticEvalOptions {
        limits: PluginLimits::default(),
        disk_dir: Some(tmp.clone()),
    };

    let mut mir1 = solve_source(src, &[]).expect("solve 1");
    let stats1 = eval_static_bindings(&mut mir1, &[], &opts).expect("eval 1");
    assert_eq!(stats1.evaluated, 2);
    assert_eq!(stats1.cache_hits, 0);

    let (val, _, _) = eval_export(&mir1, "check_payload", &[]);
    match val {
        GcValue::Tuple(items) => {
            assert_eq!(items[0], GcValue::Int(4));
            assert!(matches!(items[1], GcValue::Float(f) if f == 0.0 && f.is_sign_negative()));
            assert_eq!(items[2], GcValue::Bool(true));
            assert_eq!(items[3], GcValue::String("你好🚀".into()));
            assert_eq!(items[4], GcValue::Int(1));
        }
        other => panic!("unexpected value: {other:?}"),
    }

    // Second run must hit disk cache for both chained statics.
    let mut mir2 = solve_source(src, &[]).expect("solve 2");
    let stats2 = eval_static_bindings(&mut mir2, &[], &opts).expect("eval 2");
    assert_eq!(stats2.evaluated, 0);
    assert_eq!(stats2.cache_hits, 2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn static_reads_data_import_and_rejects_cycles_and_panics_and_fuel() {
    // Reading data import at build time.
    let data_src = r#"{"scale": 10}"#;
    let src = r#"
use std::dict as dict;
use std::value::{ Value };
data cfg = import(json) "./cfg.json";
static SCALED: Int = match cfg {
    Value::Object(d) => match dict::get(d, "scale") {
        Some(Value::Int(v)) => v * 10,
        _ => 0,
    },
    _ => 0,
};
pub def main: Int = SCALED;
"#;
    let mut mir = solve_source(src, &[("app/cfg.json", data_src)]).expect("solve data static");
    let inputs = [GcDataInput {
        symbol: 0,
        name: "app/cfg.json",
        format: GcDataFormat::Json,
        src_id: None,
        bytes: data_src.as_bytes(),
    }];
    eval_static_bindings(&mut mir, &inputs, &StaticEvalOptions::default())
        .expect("eval static with data");
    let (val, _, _) = eval_export(&mir, "main", &[]);
    assert_eq!(val, GcValue::Int(100));

    // Cycle detection.
    let cyc_src = r#"
static A: Int = B + 1;
static B: Int = A + 1;
pub def main: Int = A;
"#;
    let mut cyc_mir = solve_source(cyc_src, &[]).expect("solve cycle");
    let cyc_err = eval_static_bindings(&mut cyc_mir, &[], &StaticEvalOptions::default())
        .expect_err("cycle must fail");
    assert!(
        cyc_err.contains("cyclic dependency"),
        "unexpected cycle err: {cyc_err}"
    );

    // Build-time panic.
    let panic_src = r#"
static BOOM: Int = panic!("kaboom");
pub def main: Int = BOOM;
"#;
    let mut panic_mir = solve_source(panic_src, &[]).expect("solve panic");
    let panic_err = eval_static_bindings(&mut panic_mir, &[], &StaticEvalOptions::default())
        .expect_err("panic must fail");
    assert!(panic_err.contains("kaboom"), "unexpected panic err: {panic_err}");

    // Build-time fuel exhaustion.
    let loop_src = r#"
def spin: Fn(Int) -> Int = fn(n) { if n <= 0 { 0 } else { spin(n - 1) } };
static SLOW: Int = spin(1000);
pub def main: Int = SLOW;
"#;
    let mut loop_mir = solve_source(loop_src, &[]).expect("solve loop");
    let fuel_err = eval_static_bindings(
        &mut loop_mir,
        &[],
        &StaticEvalOptions {
            limits: PluginLimits {
                fuel_budget: 1_000,
                memory_limit: 64 * 1024 * 1024,
            },
            disk_dir: None,
        },
    )
    .expect_err("fuel exhaustion must fail");
    assert!(
        fuel_err.contains("buildtimeFuel"),
        "expected buildtimeFuel hint, got: {fuel_err}"
    );
}

#[test]
fn large_const_int_array_literal_auto_hoists_to_passive_data() {
    let items: Vec<String> = (0..300).map(|i| if i % 2 == 0 { i.to_string() } else { format!("-{i}") }).collect();
    let src = format!(
        r#"
use std::array as array;
def BIG: Array(Int) = [{}];
pub def main: (Int, Int, Int) = (
    array::length(BIG),
    match array::get(BIG, 0) {{ Some(v) => v, None => 999 }},
    match array::get(BIG, 299) {{ Some(v) => v, None => 999 }},
);
"#,
        items.join(", ")
    );
    let mir = solve_source(&src, &[]).expect("solve");
    let (val, _, wasm_len) = eval_export(&mir, "main", &[]);
    assert_eq!(
        val,
        GcValue::Tuple(vec![
            GcValue::Int(300),
            GcValue::Int(0),
            GcValue::Int(-299),
        ])
    );
    assert!(wasm_len < 128 * 1024, "unexpected wasm size {wasm_len}");
}
