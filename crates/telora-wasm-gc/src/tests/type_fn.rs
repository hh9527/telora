use crate::auto_impl::runner::PluginResolver;
use crate::type_fn::{TypeFnStats, WasmGcTypeFnEvaluator};
use crate::{GcCompiled, GcEngine, GcEvalOutcome, GcRuntimeConfig, GcSession, GcValue};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{ModuleKind, ModuleTarget};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{CompilerOptions, symbol_resolve, type_resolve};

const TYPE_FN_PLUGIN_SOURCE: &str = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

def extract_fields: Fn(meta::TypeEvalInput, meta::TypeData) -> Result(Array((String, meta::TypeData)), String) =
    fn(input, target) {
        match target {
            meta::TypeData::Record(fields) => Ok(fields),
            meta::TypeData::Opaque(opaque) => match dict::get(input.decls, `\{opaque.id}`) {
                Some(decl) => match decl.kind {
                    meta::TypeKind::Struct => Ok(array::map(decl.fields, fn(f) { (f.name, f.ty) })),
                    _ => Err(`expected struct type '\{decl.name}'`),
                },
                None => Err("missing opaque type decl"),
            },
            _ => Err("expected struct or record type"),
        }
    };

def pick: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Type(target)) => match array::get(input.args, 1) {
            Some(meta::TypeEvalArg::Value(Value::Array(field_names_val))) => {
                match extract_fields(input, target) {
                    Ok(all_fields) => {
                        let res = array::fold(field_names_val, Ok([]), fn(acc, item) {
                            match acc {
                                Err(e) => Err(e),
                                Ok(picked) => match item {
                                    Value::String(fname) => match array::find(all_fields, fn(pair) { pair.0 == fname }) {
                                        Some(found) => Ok(array::push(picked, found)),
                                        None => Err({ message: `Pick: unknown field '\{fname}'`, loc: array::get(input.arg_locs, 1) }),
                                    },
                                    _ => Err({ message: "Pick field names must be Strings", loc: array::get(input.arg_locs, 1) }),
                                },
                            }
                        });
                        match res {
                            Ok(picked) => Ok(meta::TypeData::Record(picked)),
                            Err(diag) => Err(diag),
                        }
                    },
                    Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
                }
            },
            _ => Err({ message: "Pick expects a constant array of field names", loc: array::get(input.arg_locs, 1) }),
        },
        _ => Err({ message: "Pick expects a target type as first argument", loc: array::get(input.arg_locs, 0) }),
    }
};

def option_field: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Type(target)) => match extract_fields(input, target) {
            Ok(all_fields) => {
                let mapped = array::map(all_fields, fn(pair) {
                    match pair.1 {
                        meta::TypeData::Option(_) => (pair.0, pair.1),
                        other => (pair.0, meta::TypeData::Option(other)),
                    }
                });
                Ok(meta::TypeData::Record(mapped))
            },
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
        },
        _ => Err({ message: "OptionField expects a target type", loc: array::get(input.arg_locs, 0) }),
    }
};

def bad_dup_record: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(_input) {
    Ok(meta::TypeData::Record([
        ("id", meta::TypeData::Int),
        ("id", meta::TypeData::String),
    ]))
};

def bad_unknown_named: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(_input) {
    Ok(meta::TypeData::Named({
        name: "SecretInternal",
        type_args: [],
        index: meta::TypeIndex::Unindexed,
    }))
};

def infer_query: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    let q_res = match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Type(meta::TypeData::Named(n))) => match n.index {
            meta::TypeIndex::Data(v) => Ok(v),
            meta::TypeIndex::Unindexed => Ok(Value::Object({})),
        },
        Some(meta::TypeEvalArg::Value(v)) => Ok(v),
        _ => Err({ message: "InferQuery expects a query index Value or Intent", loc: array::get(input.arg_locs, 0) }),
    };
    match q_res {
        Err(diag) => Err(diag),
        Ok(q_val) => {
            let row = meta::TypeData::Record([
                ("at", meta::TypeData::Named({ name: "DateTimeUtc", type_args: [], index: meta::TypeIndex::Unindexed })),
                ("name", meta::TypeData::String),
            ]);
            let table_ty = meta::TypeData::Named({
                name: "Table",
                type_args: [row],
                index: meta::TypeIndex::Unindexed,
            });
            let next_intent = meta::TypeData::Named({
                name: "Intent",
                type_args: [],
                index: meta::TypeIndex::Data(q_val),
            });
            Ok(meta::TypeData::Record([
                ("intent", next_intent),
                ("table", table_ty),
            ]))
        },
    }
};

def infer_table: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(_input) {
    let row = meta::TypeData::Record([
        ("at", meta::TypeData::Named({ name: "DateTimeUtc", type_args: [], index: meta::TypeIndex::Unindexed })),
        ("name", meta::TypeData::String),
    ]);
    Ok(meta::TypeData::Named({
        name: "Table",
        type_args: [row],
        index: meta::TypeIndex::Unindexed,
    }))
};

pub use self::{ pick, option_field, bad_dup_record, bad_unknown_named, infer_query, infer_table };
"#;

pub(super) fn test_engine() -> GcEngine {
    GcEngine::new(GcRuntimeConfig::default()).expect("engine")
}

pub(super) fn compile_with_type_fn(
    engine: &GcEngine,
    sources: BTreeMap<String, String>,
    root_module: &str,
    export_name: &str,
    plugins: BTreeMap<String, String>,
) -> Result<(usize, GcCompiled, TypeFnStats), String> {
    let mut inventory = Vec::new();
    let mut texts = BTreeMap::new();
    for &(name, text) in BUILTINS {
        inventory.push(ModuleSpec {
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
    for (name, text) in sources {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
        texts.insert(name, text);
    }

    let roots = vec![root_module.to_owned()];
    let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    if !mir.diagnostics.is_empty() {
        let msg = mir.diagnostics.iter().map(|d| mir.sources.render(d)).collect::<Vec<_>>().join("\n");
        return Err(msg);
    }
    symbol_resolve::resolve(&mut mir);
    if !mir.diagnostics.is_empty() {
        let msg = mir.diagnostics.iter().map(|d| mir.sources.render(d)).collect::<Vec<_>>().join("\n");
        return Err(msg);
    }
    let resolver = PluginResolver::InMemory(plugins);
    let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &BTreeSet::new(),
        Some(&mut evaluator),
    );
    let stats = evaluator.stats.clone();
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        let msg = mir.diagnostics.iter().map(|d| mir.sources.render(d)).collect::<Vec<_>>().join("\n");
        return Err(msg);
    }
    let type_indices_len = mir.type_indices.len();
    let sealed = match mir.seal() {
        Ok(s) => s,
        Err(ds) => {
            let msg = ds.iter().map(|d| mir.sources.render(d)).collect::<Vec<_>>().join("\n");
            return Err(msg);
        }
    };
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("unbound root");
    };
    let symbol = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == export_name)
        .expect("export symbol");
    let exe = match sealed.seal_export(symbol) {
        Ok(e) => e,
        Err(ds) => {
            let msg = ds.iter().map(|d| mir.sources.render(d)).collect::<Vec<_>>().join("\n");
            return Err(msg);
        }
    };
    let compiled = GcCompiled::compile(engine, &exe).expect("compile WasmGC");
    Ok((type_indices_len, compiled, stats))
}

fn eval_source(source: &str, export_name: &str) -> Result<(usize, GcEvalOutcome, TypeFnStats), String> {
    let mut sources = BTreeMap::new();
    sources.insert("app".into(), source.into());
    let mut plugins = BTreeMap::new();
    plugins.insert("meta_plugins".into(), TYPE_FN_PLUGIN_SOURCE.into());
    let engine = test_engine();
    let (type_indices_len, compiled, stats) =
        compile_with_type_fn(&engine, sources, "app", export_name, plugins)?;
    let outcome = GcSession::eval(&engine, &compiled).expect("eval");
    Ok((type_indices_len, outcome, stats))
}

#[test]
fn pick_and_option_field_execute_with_computed_record_and_cache() {
    let src = r#"
use std::codec as codec;
use std::json as json;
use std::meta as meta;

@meta::type_fn("meta_plugins/lib:pick")
type Pick(Row, Fields) = meta::TypeFn;

@meta::type_fn("meta_plugins/lib:option_field")
type OptionField(Row) = meta::TypeFn;

type UserId = struct(String);

type User = struct {
    id: UserId,
    name: String,
    age: Int,
    secret: String,
};

type PublicUser = Pick(User, ["id", "name"]);
type PatchUser = OptionField(PublicUser);

def build_public: Fn(UserId, String) -> PublicUser = fn(id, name) {
    { id, name }
};

// Pure-type type_fn calls also work directly inside Fn(...) contracts!
def patch_name: Fn(OptionField(PublicUser)) -> Option(String) = fn(p) {
    p.name
};

pub def main: (String, String, Option(String), Int) = {
    let u1: Pick(User, ["id", "name"]) = build_public(UserId("u-42"), "Ada");
    let UserId(raw_id) = u1.id;
    let patch: PatchUser = { id: None, name: Some("Grace") };
    let v = codec::encode(u1);
    let back = codec::decode@[Pick(User, ["id", "name"])](v).unwrap!();
    (raw_id, back.name, patch_name(patch), if json::stringify(v) != "" { 1 } else { 0 })
};
"#;
    let (_mir, outcome, stats) = eval_source(src, "main").expect("pick and option_field");
    assert!(outcome.trap.is_none(), "trap: {:?}", outcome.trap);
    assert_eq!(
        outcome.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("u-42".into()),
            GcValue::String("Ada".into()),
            GcValue::Enum("Some".into(), Some(Box::new(GcValue::String("Grace".into())))),
            GcValue::Int(1),
        ]))
    );
    // Pick(User, ["id", "name"]) appears 3 times and OptionField 2 times:
    // solver's type_fn_memo deduplicates repeats so only 2 Stage 0 executions occur.
    assert_eq!(stats.compiled_plugins, 2);
    assert_eq!(stats.executions, 2);
}

#[test]
fn closed_vocabulary_returns_plain_library_types_and_executes() {
    let time_src = r#"
pub type DateTimeUtc = struct(Int);
pub type Table(Row) = struct(Array(Row));
"#;
    let app_src = r#"
use std::meta as meta;
use time::{ DateTimeUtc, Table };

@meta::type_fn("meta_plugins/lib:infer_table", { DateTimeUtc: DateTimeUtc, Table: Table })
type InferTable(Tag) = meta::TypeFn;

pub def main: (Int, String) = {
    let tbl: InferTable("v1") = Table([{ at: DateTimeUtc(1700), name: "ok" }]);
    let Table(rows) = tbl;
    let DateTimeUtc(ms) = rows[0].at;
    (ms, rows[0].name)
};
"#;
    let mut sources = BTreeMap::new();
    sources.insert("time".into(), time_src.into());
    sources.insert("app".into(), app_src.into());
    let mut plugins = BTreeMap::new();
    plugins.insert("meta_plugins".into(), TYPE_FN_PLUGIN_SOURCE.into());
    let engine = test_engine();
    let (_mir, compiled, _stats) =
        compile_with_type_fn(&engine, sources, "app", "main", plugins).expect("closed vocab compile");
    let outcome = GcSession::eval(&engine, &compiled).expect("eval");
    assert!(outcome.trap.is_none(), "trap: {:?}", outcome.trap);
    assert_eq!(
        outcome.value,
        Some(GcValue::Tuple(vec![
            GcValue::Int(1700),
            GcValue::String("ok".into()),
        ]))
    );
}

#[test]
fn l2_indexed_types_unify_on_canonical_json_and_reject_mismatched_index() {
    let mut sources = BTreeMap::new();
    sources.insert(
        "time".into(),
        r#"
pub type DateTimeUtc = struct(Int);
pub type Table(Row) = struct(Array(Row));
"#
        .into(),
    );
    sources.insert(
        "app".into(),
        r#"
use std::meta as meta;
use std::value::{ Value };
use time::{ DateTimeUtc, Table };

@meta::indexed
type Intent = struct(Array(Value));

@meta::type_fn("meta_plugins/lib:infer_query", { DateTimeUtc: DateTimeUtc, Table: Table, Intent: Intent })
type InferQuery(Q) = meta::TypeFn;

type Q1 = InferQuery({ z: 2, a: "hi" });
type Q2 = InferQuery({ a: "hi", z: 2 });

def roundtrip_q1: Fn(Q1) -> Q2 = fn(q) { q };

def extract_ms: Fn(Q2) -> Int = fn(bundle) {
    let Table(rows) = bundle.table;
    let DateTimeUtc(ms) = rows[0].at;
    ms
};

pub def run_with: Fn(Q1) -> Int = fn(q) {
    extract_ms(roundtrip_q1(q))
};
"#
        .into(),
    );
    let mut plugins = BTreeMap::new();
    plugins.insert("meta_plugins".into(), TYPE_FN_PLUGIN_SOURCE.into());
    let engine = test_engine();
    let (type_indices_len, compiled, _stats) =
        compile_with_type_fn(&engine, sources.clone(), "app", "run_with", plugins.clone())
            .expect("canonical unify");
    assert_eq!(type_indices_len, 1, "canonical JSON should deduplicate TypeIndex");
    assert!(compiled.wasm_bytes.len() > 0);

    // Mismatched TypeIndex values must fail unification!
    let mut bad_sources = sources;
    bad_sources.insert(
        "app".into(),
        r#"
use std::meta as meta;
use std::value::{ Value };
use time::{ DateTimeUtc, Table };

@meta::indexed
type Intent = struct(Array(Value));

@meta::type_fn("meta_plugins/lib:infer_query", { DateTimeUtc: DateTimeUtc, Table: Table, Intent: Intent })
type InferQuery(Q) = meta::TypeFn;

type Q1 = InferQuery({ a: "hi", z: 2 });
type Q3 = InferQuery({ a: "other", z: 2 });

pub def bad: Fn(Q1) -> Q3 = fn(q) { q };
"#
        .into(),
    );
    let bad_err = match compile_with_type_fn(&engine, bad_sources, "app", "bad", plugins) {
        Ok(_) => panic!("expected TypeIndex mismatch error"),
        Err(err) => err,
    };
    assert!(!bad_err.is_empty(), "expected TypeIndex mismatch error");
}

#[test]
fn abi_diagnostics_and_guards_reject_invalid_uses() {
    // 1. Unknown field reports Stage 0 diagnostic at arg_locs[1]
    let unknown_field = r#"
use std::meta as meta;
@meta::type_fn("meta_plugins/lib:pick")
type Pick(Row, Fields) = meta::TypeFn;
type User = struct { id: Int };
type Missing = Pick(User, ["missing"]);
pub def main: Missing = { id: 1 };
"#;
    let err = eval_source(unknown_field, "main").unwrap_err();
    assert!(err.contains("unknown field 'missing'"), "unexpected err: {err}");

    // 2. Duplicate Record field returned by St0 is rejected at ABI boundary
    let dup_record = r#"
use std::meta as meta;
@meta::type_fn("meta_plugins/lib:bad_dup_record")
type BadDup(Row) = meta::TypeFn;
type User = struct { id: Int };
pub def main: BadDup(User) = { id: 1 };
"#;
    let err = eval_source(dup_record, "main").unwrap_err();
    assert!(err.contains("duplicate field"), "unexpected err: {err}");

    // 3. Undeclared Named type returned by St0 is rejected at ABI boundary
    let bad_named = r#"
use std::meta as meta;
@meta::type_fn("meta_plugins/lib:bad_unknown_named")
type BadNamed(Row) = meta::TypeFn;
type User = struct { id: Int };
pub def main: Int = {
    let x: Option(BadNamed(User)) = None;
    1
};
"#;
    let err = eval_source(bad_named, "main").unwrap_err();
    assert!(err.contains("not declared in @meta::type_fn vocabulary"), "unexpected err: {err}");

    // 4. Plain unannotated record literal must STILL be rejected!
    let plain_anon = r#"
pub def main: Int = {
    let r = { a: 1 };
    r.a
};
"#;
    let err = eval_source(plain_anon, "main").unwrap_err();
    assert!(
        err.contains("record construction requires a Dict or named-field struct type"),
        "unexpected err: {err}"
    );
}
