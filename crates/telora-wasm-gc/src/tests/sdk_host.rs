use crate::artifact::{GcBundledData, GcPublication, PUBLICATION_VERSION};
use crate::auto_impl::runner::PluginResolver;
use crate::sdk_build::{SdkBuildOptions, build_sdk_artifact};
use crate::sdk_host::SdkHost;
use crate::type_fn::WasmGcTypeFnEvaluator;
use crate::GcValue;
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::ModuleKind;
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{CompilerOptions, symbol_resolve, type_resolve};

const SDK_PLUGIN_SOURCE: &str = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

// SECRET_STAGE0_MARKER_SHOULD_NOT_LEAK_AS_SOURCE
def type_to_val: Fn(meta::TypeData) -> Result(Value, String) = fn(ty) {
    match ty {
        meta::TypeData::Int => Ok(Value::Object({ tag: Value::String("Int") })),
        meta::TypeData::String => Ok(Value::Object({ tag: Value::String("String") })),
        meta::TypeData::Bool => Ok(Value::Object({ tag: Value::String("Bool") })),
        meta::TypeData::Named(n) => Ok(Value::Object({
            tag: Value::String("Named"),
            name: Value::String(n.name),
        })),
        meta::TypeData::Opaque(o) => Ok(Value::Object({
            tag: Value::String("Opaque"),
            display_name: Value::String(o.display_name),
        })),
        _ => Err("unsupported column field type in query schema"),
    }
};

def extract_struct_fields: Fn(meta::StagedCallInput, meta::TypeData) -> Result(Array((String, meta::TypeData)), String) = fn(input, target) {
    match target {
        meta::TypeData::Record(fields) => Ok(fields),
        meta::TypeData::Opaque(opaque) => match dict::get(input.decls, `\{opaque.id}`) {
            Some(decl) => match decl.kind {
                meta::TypeKind::Struct => Ok(array::map(decl.fields, fn(f) { (f.name, f.ty) })),
                _ => Err(`expected struct row type '\{decl.name}'`),
            },
            None => Err("missing opaque row type decl"),
        },
        _ => Err("expected struct or record row type"),
    }
};

def extract_query_state: Fn(meta::StagedCallArg) -> Result(Dict(Value), String) = fn(arg) {
    if arg.is_type {
        Err("expected Query value, got type")
    } else {
        match arg.ty {
            meta::TypeData::Named(n) => match n.index {
                meta::TypeIndex::Data(Value::Object(state)) => Ok(state),
                _ => Err("expected indexed Query value"),
            },
            _ => Err("expected Query value"),
        }
    }
};

def find_schema_col: Fn(Array(Value), String) -> Option(Dict(Value)) = fn(schema, col_name) {
    match array::find(schema, fn(item) {
        match item {
            Value::Object(col) => match dict::get(col, "name") {
                Some(Value::String(n)) => n == col_name,
                _ => False,
            },
            _ => False,
        }
    }) {
        Some(Value::Object(col)) => Some(col),
        _ => None,
    }
};

def make_query_type: Fn(Value) -> meta::TypeData = fn(state) {
    meta::TypeData::Named({
        name: "Query",
        type_args: [],
        index: meta::TypeIndex::Data(state),
    })
};

def stage_from: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(arg) => if !arg.is_type {
            Err({ message: "from expects a struct table type argument", loc: array::get(input.arg_locs, 0) })
        } else {
            match arg.ty {
                meta::TypeData::Opaque(opaque) => match dict::get(input.decls, `\{opaque.id}`) {
                    Some(decl) => match decl.kind {
                        meta::TypeKind::Struct => {
                            let schema_res = array::fold(decl.fields, Ok([]), fn(acc, f) {
                                match acc {
                                    Err(e) => Err(e),
                                    Ok(items) => match type_to_val(f.ty) {
                                        Ok(tval) => Ok(array::push(items, Value::Object({
                                            name: Value::String(f.name),
                                            ty: tval,
                                        }))),
                                        Err(e) => Err(e),
                                    },
                                }
                            });
                            match schema_res {
                                Ok(schema) => {
                                    let state = Value::Object({
                                        schema: Value::Array(schema),
                                        projected: Value::None,
                                        limit: Value::None,
                                        filters: Value::Array([]),
                                    });
                                    Ok({
                                        result_type: make_query_type(state),
                                        plan: Value::String(decl.name),
                                    })
                                },
                                Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
                            }
                        },
                        _ => Err({ message: `from: '\{decl.name}' must be a struct type`, loc: array::get(input.arg_locs, 0) }),
                    },
                    None => Err({ message: "from: missing struct declaration", loc: array::get(input.arg_locs, 0) }),
                },
                _ => Err({ message: "from: expected struct type", loc: array::get(input.arg_locs, 0) }),
            }
        },
        None => Err({ message: "from requires 1 type argument", loc: Some(input.call_loc) }),
    }
};

def stage_filter_gt: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1), array::get(input.args, 2)) {
        (Some(q_arg), Some(col_arg), Some(val_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match col_arg.const_val {
                Some(Value::String(col_name)) => match dict::get(state, "schema") {
                    Some(Value::Array(schema)) => match find_schema_col(schema, col_name) {
                        None => Err({ message: `filter_gt: unknown column '\{col_name}'`, loc: array::get(input.arg_locs, 1) }),
                        Some(col) => match (dict::get(col, "ty"), type_to_val(val_arg.ty)) {
                            (Some(expected_tval), Ok(actual_tval)) => {
                                if expected_tval == actual_tval {
                                    let prev_filters = match dict::get(state, "filters") {
                                        Some(Value::Array(fs)) => fs,
                                        _ => [],
                                    };
                                    let next_filters = array::push(prev_filters, Value::String(col_name));
                                    let next_state = Value::Object({
                                        schema: Value::Array(schema),
                                        projected: match dict::get(state, "projected") { Some(p) => p, None => Value::None },
                                        limit: match dict::get(state, "limit") { Some(l) => l, None => Value::None },
                                        filters: Value::Array(next_filters),
                                    });
                                    Ok({
                                        result_type: make_query_type(next_state),
                                        plan: Value::String(col_name),
                                    })
                                } else {
                                    Err({
                                        message: `filter_gt: type mismatch for column '\{col_name}'`,
                                        loc: array::get(input.arg_locs, 2),
                                    })
                                }
                            },
                            _ => Err({ message: "filter_gt: unsupported comparison type", loc: array::get(input.arg_locs, 2) }),
                        },
                    },
                    _ => Err({ message: "corrupt query schema", loc: array::get(input.arg_locs, 0) }),
                },
                _ => Err({ message: "filter_gt requires a constant column name String", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "filter_gt requires 3 arguments (query, col, value)", loc: Some(input.call_loc) }),
    }
};

def stage_take: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(n_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match n_arg.const_val {
                Some(Value::Int(n)) => {
                    if n < 0 || n > 100 {
                        Err({ message: "take limit must be in 0..=100", loc: array::get(input.arg_locs, 1) })
                    } else {
                        let next_state = Value::Object({
                            schema: match dict::get(state, "schema") { Some(s) => s, None => Value::Array([]) },
                            projected: match dict::get(state, "projected") { Some(p) => p, None => Value::None },
                            limit: Value::Int(n),
                            filters: match dict::get(state, "filters") { Some(f) => f, None => Value::Array([]) },
                        });
                        Ok({
                            result_type: make_query_type(next_state),
                            plan: Value::Int(n),
                        })
                    }
                },
                _ => Err({ message: "take requires a compile-time constant Int limit", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "take requires 2 arguments (query, limit)", loc: Some(input.call_loc) }),
    }
};

def stage_project: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(cols_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match (dict::get(state, "schema"), cols_arg.const_val) {
                (Some(Value::Array(schema)), Some(Value::Array(col_vals))) => {
                    if array::length(col_vals) == 0 {
                        Err({ message: "project requires at least one column", loc: array::get(input.arg_locs, 1) })
                    } else {
                        let proj_res = array::fold(col_vals, Ok([]), fn(acc, v) {
                            match acc {
                                Err(e) => Err(e),
                                Ok(out) => match v {
                                    Value::String(cname) => match find_schema_col(schema, cname) {
                                        Some(col) => Ok(array::push(out, Value::Object(col))),
                                        None => Err({ message: `project: unknown column '\{cname}'`, loc: array::get(input.arg_locs, 1) }),
                                    },
                                    _ => Err({ message: "project column names must be constant Strings", loc: array::get(input.arg_locs, 1) }),
                                },
                            }
                        });
                        match proj_res {
                            Err(diag) => Err(diag),
                            Ok(proj) => {
                                let next_state = Value::Object({
                                    schema: Value::Array(schema),
                                    projected: Value::Array(proj),
                                    limit: match dict::get(state, "limit") { Some(l) => l, None => Value::None },
                                    filters: match dict::get(state, "filters") { Some(f) => f, None => Value::Array([]) },
                                });
                                Ok({
                                    result_type: make_query_type(next_state),
                                    plan: Value::Array(col_vals),
                                })
                            },
                        }
                    }
                },
                _ => Err({ message: "project requires a constant array of column names", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "project requires 2 arguments (query, cols)", loc: Some(input.call_loc) }),
    }
};

def stage_execute: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(rows_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match rows_arg.ty {
                meta::TypeData::Array(row_elem_ty) => match extract_struct_fields(input, row_elem_ty) {
                    Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 1) }),
                    Ok(row_fields) => {
                        let cols_val = match dict::get(state, "projected") {
                            Some(Value::Array(p)) => p,
                            _ => match dict::get(state, "schema") {
                                Some(Value::Array(s)) => s,
                                _ => [],
                            },
                        };
                        let rec_res = array::fold(cols_val, Ok([]), fn(acc, cval) {
                            match acc {
                                Err(e) => Err(e),
                                Ok(fields) => match cval {
                                    Value::Object(col) => match dict::get(col, "name") {
                                        Some(Value::String(name)) => match array::find(row_fields, fn(rf) { rf.0 == name }) {
                                            Some(found) => Ok(array::push(fields, found)),
                                            None => Err(`execute: row type lacks column '\{name}'`),
                                        },
                                        _ => Err("corrupt projected column"),
                                    },
                                    _ => Err("corrupt projected entry"),
                                },
                            }
                        });
                        match rec_res {
                            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 1) }),
                            Ok(rec_fields) => {
                                let col_names = array::map(rec_fields, fn(p) { Value::String(p.0) });
                                let row_ty = meta::TypeData::Record(rec_fields);
                                let tbl_ty = meta::TypeData::Named({
                                    name: "Table",
                                    type_args: [row_ty],
                                    index: meta::TypeIndex::Unindexed,
                                });
                                Ok({
                                    result_type: tbl_ty,
                                    plan: Value::Object({
                                        cols: Value::Array(col_names),
                                        limit: match dict::get(state, "limit") { Some(l) => l, None => Value::None },
                                    }),
                                })
                            },
                        }
                    },
                },
                _ => Err({ message: "execute requires an Array of table rows", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "execute requires 2 arguments (query, rows)", loc: Some(input.call_loc) }),
    }
};

def stage_lookup_onto: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(arg) => if arg.ty == meta::TypeData::String {
            Ok({
                result_type: meta::TypeData::Option(meta::TypeData::Record([
                    ("label", meta::TypeData::String),
                    ("score", meta::TypeData::Int),
                ])),
                plan: Value::None,
            })
        } else {
            Err({ message: "lookup_onto expects a String entity key", loc: array::get(input.arg_locs, 0) })
        },
        None => Err({ message: "lookup_onto expects 1 argument", loc: Some(input.call_loc) }),
    }
};

pub use self::{
    stage_from,
    stage_filter_gt,
    stage_take,
    stage_project,
    stage_execute,
    stage_lookup_onto,
};
"#;

const SDK_LIB_SOURCE: &str = r#"
pub mod domain;
pub mod query;
"#;

const SDK_DOMAIN_SOURCE: &str = r#"
use std::meta as meta;
use std::value::{ Value };

pub type UserId = struct(String);
pub type DateTimeUtc = struct(Int);
pub type Table(Row) = struct(Array(Row));

@meta::indexed
pub type Query = struct(Value);
"#;

const SDK_QUERY_SOURCE: &str = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };
use crate::domain::{ DateTimeUtc, Query, Table };

// SECRET_RUNTIME_MARKER_SHOULD_NOT_LEAK
def secret_tag: String = "SECRET_RUNTIME_STRING_CONST_12345";

def from_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) {
    Value::Object({
        table: plan,
        filters: Value::Array([]),
        limit: Value::None,
        cols: Value::None,
        tag: Value::String(secret_tag),
    })
};

def filter_gt_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    let col = plan;
    let q_state = match array::get(args, 0) {
        Some(v) => v,
        None => Value::Object({}),
    };
    let bound = match array::get(args, 2) {
        Some(v) => v,
        None => Value::None,
    };
    match q_state {
        Value::Object(m) => {
            let prev = match dict::get(m, "filters") {
                Some(Value::Array(fs)) => fs,
                _ => [],
            };
            let next_f = array::push(prev, Value::Object({ col, bound }));
            Value::Object({
                table: match dict::get(m, "table") { Some(v) => v, None => Value::None },
                filters: Value::Array(next_f),
                limit: match dict::get(m, "limit") { Some(v) => v, None => Value::None },
                cols: match dict::get(m, "cols") { Some(v) => v, None => Value::None },
            })
        },
        _ => q_state,
    }
};

def take_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    match array::get(args, 0) {
        Some(Value::Object(m)) => Value::Object({
            table: match dict::get(m, "table") { Some(v) => v, None => Value::None },
            filters: match dict::get(m, "filters") { Some(v) => v, None => Value::Array([]) },
            limit: plan,
            cols: match dict::get(m, "cols") { Some(v) => v, None => Value::None },
        }),
        _ => Value::None,
    }
};

def project_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    match array::get(args, 0) {
        Some(Value::Object(m)) => Value::Object({
            table: match dict::get(m, "table") { Some(v) => v, None => Value::None },
            filters: match dict::get(m, "filters") { Some(v) => v, None => Value::Array([]) },
            limit: match dict::get(m, "limit") { Some(v) => v, None => Value::None },
            cols: plan,
        }),
        _ => Value::None,
    }
};

def row_matches_filters: Fn(Dict(Value), Array(Value)) -> Bool = fn(row, filters) {
    array::all(filters, fn(f) {
        match f {
            Value::Object(fm) => match (dict::get(fm, "col"), dict::get(fm, "bound")) {
                (Some(Value::String(col)), Some(Value::Int(bound))) => match dict::get(row, col) {
                    Some(Value::Int(v)) => v > bound,
                    _ => False,
                },
                _ => False,
            },
            _ => False,
        }
    })
};

def project_row: Fn(Dict(Value), Array(Value)) -> Value = fn(row, cols) {
    let entries = array::map(cols, fn(cval) {
        match cval {
            Value::String(cname) => (cname, match dict::get(row, cname) { Some(v) => v, None => Value::None }),
            _ => ("", Value::None),
        }
    });
    Value::Object(dict::from_pairs(entries))
};

def execute_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    let filters = match array::get(args, 0) {
        Some(Value::Object(qm)) => match dict::get(qm, "filters") {
            Some(Value::Array(fs)) => fs,
            _ => [],
        },
        _ => [],
    };
    let rows = match array::get(args, 1) {
        Some(Value::Array(rs)) => rs,
        _ => [],
    };
    let cols = match plan {
        Value::Object(pm) => match dict::get(pm, "cols") {
            Some(Value::Array(cs)) => cs,
            _ => [],
        },
        _ => [],
    };
    let filtered = array::filter(rows, fn(r) {
        match r {
            Value::Object(rm) => row_matches_filters(rm, filters),
            _ => False,
        }
    });
    let limited = match plan {
        Value::Object(pm) => match dict::get(pm, "limit") {
            Some(Value::Int(n)) => array::fold(filtered, [], fn(acc, item) {
                if array::length(acc) < n { array::push(acc, item) } else { acc }
            }),
            _ => filtered,
        },
        _ => filtered,
    };
    Value::Array(array::map(limited, fn(r) {
        match r {
            Value::Object(rm) => project_row(rm, cols),
            _ => Value::Object({}),
        }
    }))
};

@meta::staged_fn("plugins/lib:stage_from", from_rt, { Query: Query })
pub type from = meta::StagedFn;

@meta::staged_fn("plugins/lib:stage_filter_gt", filter_gt_rt, { Query: Query })
pub type filter_gt = meta::StagedFn;

@meta::staged_fn("plugins/lib:stage_take", take_rt, { Query: Query })
pub type take = meta::StagedFn;

@meta::staged_fn("plugins/lib:stage_project", project_rt, { Query: Query })
pub type project = meta::StagedFn;

@meta::staged_fn("plugins/lib:stage_execute", execute_rt, { DateTimeUtc: DateTimeUtc, Table: Table, Query: Query })
pub type execute = meta::StagedFn;
"#;

fn compile_sdk_from_memory(
    crate_name: &str,
    sources: BTreeMap<String, String>,
    data_modules: BTreeMap<String, String>,
    plugins: BTreeMap<String, String>,
) -> Vec<u8> {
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
    for (name, text) in &data_modules {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Data,
            implicit_imports: vec![],
        });
        texts.insert(name.clone(), text.clone());
    }

    let roots = vec![crate_name.to_owned()];
    let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    assert!(
        mir.diagnostics.is_empty(),
        "SDK module resolution failed: {:?}",
        mir.diagnostics
    );
    symbol_resolve::resolve(&mut mir);
    assert!(
        mir.diagnostics.is_empty(),
        "SDK symbol resolution failed: {:?}",
        mir.diagnostics
    );
    let resolver = PluginResolver::InMemory(plugins);
    let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &BTreeSet::new(),
        Some(&mut evaluator),
    );
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "SDK type check failed: {:?}",
        mir.diagnostics
    );

    let mut bundled = Vec::new();
    for (name, text) in data_modules {
        bundled.push(GcBundledData {
            symbol: 0,
            name,
            format: crate::artifact::GcDataFormat::Json,
            bytes: text.into_bytes(),
        });
    }

    build_sdk_artifact(
        &mir,
        &resolver,
        SdkBuildOptions {
            crate_name: crate_name.to_owned(),
            publication: GcPublication {
                version: PUBLICATION_VERSION,
                initialization_fuel: 200_000_000,
                request_fuel: 200_000_000,
                memory_limit: 64 << 20,
            },
            bundled_data: bundled,
        },
    )
    .expect("build SDK artifact")
}

fn build_query_sdk_bytes() -> Vec<u8> {
    let mut sources = BTreeMap::new();
    sources.insert("query_sdk".into(), SDK_LIB_SOURCE.into());
    sources.insert("query_sdk/domain".into(), SDK_DOMAIN_SOURCE.into());
    sources.insert("query_sdk/query".into(), SDK_QUERY_SOURCE.into());
    let mut plugins = BTreeMap::new();
    plugins.insert("plugins".into(), SDK_PLUGIN_SOURCE.into());
    compile_sdk_from_memory("query_sdk", sources, BTreeMap::new(), plugins)
}

#[test]
fn sdk_wasm_strips_source_and_runs_multiple_schemas_in_memory_with_stage0_cache() {
    let sdk_wasm = build_query_sdk_bytes();

    // Verify no upstream Telora comments, runtime helper names, or function bodies leaked into binary.
    assert!(
        !sdk_wasm
            .windows(b"SECRET_STAGE0_MARKER".len())
            .any(|w| w == b"SECRET_STAGE0_MARKER"),
        "Stage 0 source comment leaked into sdk.wasm"
    );
    assert!(
        !sdk_wasm
            .windows(b"SECRET_RUNTIME_MARKER".len())
            .any(|w| w == b"SECRET_RUNTIME_MARKER"),
        "Stage 1 runtime comment leaked into sdk.wasm"
    );
    assert!(
        !sdk_wasm
            .windows(b"filter_gt_rt".len())
            .any(|w| w == b"filter_gt_rt"),
        "Private runtime helper name leaked into sdk.wasm"
    );

    // Load SDK strictly from bytes — zero access to upstream sources!
    let mut host = SdkHost::load(&sdk_wasm).expect("SdkHost load");
    assert_eq!(host.metadata().crate_name, "query_sdk");
    assert_eq!(host.metadata().runtime_ops.len(), 5);

    // Turn 1: User table query script evaluated purely in memory via eval_export.
    let user_script = r#"
use query_sdk::domain::{ DateTimeUtc, Table, UserId };
use query_sdk::query::{ from, filter_gt, take, project, execute };

type User = struct {
    id: UserId,
    name: String,
    age: Int,
    created_at: DateTimeUtc,
    secret_hash: String,
};

pub def answer: (String, String, Int, Int) = {
    let db: Array(User) = [
        { id: UserId("u1"), name: "Alice", age: 17, created_at: DateTimeUtc(100), secret_hash: "h1" },
        { id: UserId("u2"), name: "Bob", age: 25, created_at: DateTimeUtc(200), secret_hash: "h2" },
        { id: UserId("u3"), name: "Carol", age: 31, created_at: DateTimeUtc(300), secret_hash: "h3" },
        { id: UserId("u4"), name: "Dave", age: 40, created_at: DateTimeUtc(400), secret_hash: "h4" },
    ];
    let Table(rows) = from(User)
        |> filter_gt\(_, "age", 20)
        |> take\(_, 2)
        |> project\(_, ["id", "name", "created_at"])
        |> execute\(_, db);
    let UserId(uid) = rows[0].id;
    let DateTimeUtc(ts) = rows[0].created_at;
    (uid, rows[0].name, ts, rows[1].name)
        |> fn(t) { (t.0, t.1, t.2, array::length(rows)) }
};
"#;
    // Wait: use std::array inside user_script cleanly:
    let user_script = user_script.replace(
        "        |> fn(t) { (t.0, t.1, t.2, array::length(rows)) }",
        "",
    );
    let user_script = format!("use std::array as array;\n{user_script}").replace(
        "(uid, rows[0].name, ts, rows[1].name)\n",
        "(uid, rows[0].name, ts, array::length(rows))",
    );

    let out1 = host
        .eval_export("agent_turn_1", &user_script, "answer")
        .expect("eval turn 1");
    assert!(
        out1.trap.is_none(),
        "turn 1 trap={:?} diags={:?}",
        out1.trap,
        out1.diagnostics
    );
    assert_eq!(
        out1.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("u2".into()),
            GcValue::String("Bob".into()),
            GcValue::Int(200),
            GcValue::Int(2),
        ]))
    );
    let execs_after_turn1 = host.stage0_stats.executions;
    assert_eq!(execs_after_turn1, 5);

    // Turn 2: Completely different schema (Product) via eval_fn_json on the SAME hot SdkHost!
    let product_script = r#"
use std::array as array;
use query_sdk::domain::{ Table };
use query_sdk::query::{ from, filter_gt, take, project, execute };

type Product = struct {
    sku: String,
    title: String,
    price: Int,
};

type Req = struct {
    min_price: Int,
};

pub def run: Fn(Req) -> Array((String, Int)) = fn(req) {
    let catalog: Array(Product) = [
        { sku: "p1", title: "Pen", price: 5 },
        { sku: "p2", title: "Book", price: 45 },
        { sku: "p3", title: "Lamp", price: 120 },
    ];
    let Table(rows) = from(Product)
        |> filter_gt\(_, "price", req.min_price)
        |> take\(_, 5)
        |> project\(_, ["sku", "price"])
        |> execute\(_, catalog);
    array::map(rows, fn(r) { (r.sku, r.price) })
};
"#;
    let out2 = host
        .eval_fn_json(
            "agent_turn_2",
            product_script,
            "run",
            &serde_json::json!({ "min_price": 20 }),
        )
        .expect("eval turn 2");
    assert!(
        out2.trap.is_none(),
        "turn 2 trap={:?} diags={:?}",
        out2.trap,
        out2.diagnostics
    );
    assert_eq!(
        out2.json,
        Some(serde_json::json!([["p2", 45], ["p3", 120]]))
    );

    // Turn 3: Re-checking the same query structure hits Stage 0 cache on SdkHost!
    let check3 = host.check_source("agent_turn_3", product_script);
    assert!(check3.success, "diags: {:?}", check3.diagnostics);
    assert!(
        host.stage0_stats.cache_hits >= 5,
        "expected Stage 0 cache hits across turns: {:?}",
        host.stage0_stats
    );
}

#[test]
fn sdk_host_check_returns_diagnostics_and_recovers_after_transient_fuel_trap() {
    let sdk_wasm = build_query_sdk_bytes();
    let mut host = SdkHost::load(&sdk_wasm).expect("SdkHost load");

    // Compile-time error feedback (bad field type + missing projected column)
    let bad_filter_script = r#"
use query_sdk::query::{ from, filter_gt };

type Item = struct { name: String, price: Int };

pub def bad: Unit = {
    let _ = from(Item) |> filter_gt\(_, "price", "oops");
    ()
};
"#;
    let check = host.check_source("bad_agent_filter", bad_filter_script);
    assert!(!check.success);
    assert!(
        check
            .diagnostics
            .iter()
            .any(|d| d.contains("type mismatch for column 'price'")),
        "diags: {:?}",
        check.diagnostics
    );

    let bad_proj_script = r#"
use query_sdk::query::{ from, project };

type Item = struct { name: String, price: Int };

pub def bad: Unit = {
    let _ = from(Item) |> project\(_, ["missing_col"]);
    ()
};
"#;
    let check_proj = host.check_source("bad_agent_proj", bad_proj_script);
    assert!(!check_proj.success);
    assert!(
        check_proj
            .diagnostics
            .iter()
            .any(|d| d.contains("unknown column 'missing_col'")),
        "diags: {:?}",
        check_proj.diagnostics
    );

    // Tight transient fuel budget causes spin script to trap without damaging the hot SDK.
    host.set_transient_limits(50_000, 16 << 20).expect("limits");
    let spin_script = r#"
def spin: Fn(Int) -> Int = fn(n) { spin(n + 1) };
pub def answer: Int = spin(0);
"#;
    let trap_out = host
        .eval_export("spin_agent", spin_script, "answer")
        .expect("run spin");
    assert!(trap_out.trap.is_some(), "expected fuel exhaustion trap");

    host.set_transient_limits(50_000_000, 64 << 20)
        .expect("restore limits");
    let valid_script = r#"
use std::array as array;
use query_sdk::domain::{ Table };
use query_sdk::query::{ from, take, project, execute };

type Row = struct { k: String, v: Int };
pub def answer: Int = {
    let rows: Array(Row) = [{ k: "x", v: 99 }];
    let Table(res) = from(Row) |> take\(_, 1) |> project\(_, ["v"]) |> execute\(_, rows);
    res[0].v + array::length(res)
};
"#;
    let ok_out = host
        .eval_export("ok_agent", valid_script, "answer")
        .expect("ok after trap");
    assert!(ok_out.trap.is_none());
    assert_eq!(ok_out.value, Some(GcValue::Int(100)));
}

#[test]
fn sdk_wasm_initializes_bundled_data_once_and_queries_it_in_memory() {
    let mut sources = BTreeMap::new();
    sources.insert(
        "onto_sdk".into(),
        r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };
data onto_data = import(json) "./onto_data.json";

def onto_index: Dict(Int) = match onto_data {
    Value::Object(m) => dict::map_values(m, fn(v) {
        match v { Value::Int(i) => i, _ => 0 }
    }),
    _ => {},
};

def lookup_onto_rt: Fn(Value, Array(Value)) -> Value = fn(_plan, args) {
    match array::get(args, 0) {
        Some(Value::String(k)) => match dict::get(onto_index, k) {
            Some(score) => Value::Object({ label: Value::String(k), score: Value::Int(score) }),
            None => Value::None,
        },
        _ => Value::None,
    }
};

@meta::staged_fn("plugins/lib:stage_lookup_onto", lookup_onto_rt)
pub type lookup_onto = meta::StagedFn;
"#
        .into(),
    );
    let mut data_modules = BTreeMap::new();
    data_modules.insert(
        "onto_sdk/onto_data.json".into(),
        r#"{"customer_ltv":950,"churn_risk":12}"#.into(),
    );
    let mut plugins = BTreeMap::new();
    plugins.insert("plugins".into(), SDK_PLUGIN_SOURCE.into());

    let sdk_wasm = compile_sdk_from_memory("onto_sdk", sources, data_modules, plugins);
    let mut host = SdkHost::load(&sdk_wasm).expect("load onto SdkHost");

    let script = r#"
use onto_sdk::{ lookup_onto };

pub def answer: (String, Int) = match lookup_onto("customer_ltv") {
    Some(hit) => (hit.label, hit.score),
    None => ("missing", 0),
};
"#;
    let out = host
        .eval_export("onto_agent", script, "answer")
        .expect("eval onto lookup");
    assert!(out.trap.is_none(), "trap: {:?} diags: {:?}", out.trap, out.diagnostics);
    assert_eq!(
        out.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("customer_ltv".into()),
            GcValue::Int(950),
        ]))
    );
}
