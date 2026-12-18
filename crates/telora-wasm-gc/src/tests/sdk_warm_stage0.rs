use crate::artifact::{GcBundledData, GcPublication, PUBLICATION_VERSION};
use crate::auto_impl::runner::PluginResolver;
use crate::sdk::read_sdk_artifact;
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

fn compile_mir_from_memory(
    crate_name: &str,
    sources: BTreeMap<String, String>,
    data_modules: BTreeMap<String, String>,
) -> telora_core::mir::Mir {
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
    for (name, text) in data_modules {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Data,
            implicit_imports: vec![],
        });
        texts.insert(name, text);
    }
    let mut mir = module_resolve::resolve(inventory, &[crate_name.to_owned()], |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    if !mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        symbol_resolve::resolve(&mut mir);
    }
    if !mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        let resolver = PluginResolver::InMemory(BTreeMap::new());
        let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
        type_resolve::resolve_with_hooks(
            &mut mir,
            CompilerOptions::default(),
            &BTreeSet::new(),
            Some(&mut evaluator),
        );
    }
    mir
}

fn compile_mir_and_build_sdk(
    crate_name: &str,
    sources: BTreeMap<String, String>,
    data_modules: BTreeMap<String, String>,
) -> Vec<u8> {
    let mir = compile_mir_from_memory(crate_name, sources, data_modules.clone());
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "SDK compile failed: {:?}",
        mir.diagnostics
    );
    let mut bundled = Vec::new();
    for (name, text) in data_modules {
        bundled.push(GcBundledData {
            symbol: 0,
            name,
            json_bytes: text.into_bytes(),
        });
    }
    let resolver = PluginResolver::InMemory(BTreeMap::new());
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

#[test]
fn warm_sdk_stage0_reads_initialized_ontology_metadata_without_duplicate_plugins() {
    let onto_source = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

data onto_data = import(json) "./onto_data.json";

pub type OrderId = struct(String);
pub type Table(Row) = struct(Array(Row));

@meta::indexed
pub type Query = struct(Value);

# SECRET_ONTO_STAGE0_AND_RUNTIME_HELPERS
def schema_index: Dict(Array(Value)) = match onto_data {
    Value::Object(root) => match dict::get(root, "schemas") {
        Some(Value::Object(schemas)) => dict::map_values(schemas, fn(cols) {
            match cols { Value::Array(cs) => cs, _ => [] }
        }),
        _ => {},
    },
    _ => {},
};

def rows_index: Dict(Array(Value)) = match onto_data {
    Value::Object(root) => match dict::get(root, "rows") {
        Some(Value::Object(rows)) => dict::map_values(rows, fn(rs) {
            match rs { Value::Array(items) => items, _ => [] }
        }),
        _ => {},
    },
    _ => {},
};

def schema_col_to_type_data: Fn(String) -> Result(meta::TypeData, String) = fn(tname) {
    if tname == "Int" { Ok(meta::TypeData::Int) }
    else if tname == "String" { Ok(meta::TypeData::String) }
    else if tname == "Bool" { Ok(meta::TypeData::Bool) }
    else if tname == "OrderId" {
        Ok(meta::TypeData::Named({ name: "OrderId", type_args: [], index: meta::TypeIndex::Unindexed }))
    } else {
        Err(`unsupported ontology type '\{tname}'`)
    }
};

def make_query_type: Fn(Value) -> meta::TypeData = fn(state) {
    meta::TypeData::Named({
        name: "Query",
        type_args: [],
        index: meta::TypeIndex::Data(state),
    })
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

def type_to_tag: Fn(meta::TypeData) -> Result(String, String) = fn(ty) {
    match ty {
        meta::TypeData::Int => Ok("Int"),
        meta::TypeData::String => Ok("String"),
        meta::TypeData::Bool => Ok("Bool"),
        _ => Err("unsupported literal comparison type"),
    }
};

def infer_onto_row: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Value(Value::String(tname))) => match dict::get(schema_index, tname) {
            None => Err({ message: `OntoRow: unknown table '\{tname}'`, loc: array::get(input.arg_locs, 0) }),
            Some(cols) => {
                let fields_res = array::fold(cols, Ok([]), fn(acc, cval) {
                    match acc {
                        Err(e) => Err(e),
                        Ok(fs) => match cval {
                            Value::Object(cm) => match (dict::get(cm, "name"), dict::get(cm, "ty")) {
                                (Some(Value::String(cname)), Some(Value::String(cty))) => match schema_col_to_type_data(cty) {
                                    Ok(td) => Ok(array::push(fs, (cname, td))),
                                    Err(msg) => Err(msg),
                                },
                                _ => Err("corrupt schema column"),
                            },
                            _ => Err("corrupt schema entry"),
                        },
                    }
                });
                match fields_res {
                    Ok(fields) => Ok(meta::TypeData::Record(fields)),
                    Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
                }
            },
        },
        _ => Err({ message: "OntoRow expects a constant String table name", loc: Some(input.call_loc) }),
    }
};

def stage_from_table: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(arg) => match arg.const_val {
            Some(Value::String(tname)) => match dict::get(schema_index, tname) {
                None => Err({ message: `from_table: unknown table '\{tname}'`, loc: array::get(input.arg_locs, 0) }),
                Some(cols) => {
                    let state = Value::Object({
                        table: Value::String(tname),
                        schema: Value::Array(cols),
                        projected: Value::None,
                    });
                    Ok({
                        result_type: make_query_type(state),
                        plan: Value::String(tname),
                    })
                },
            },
            _ => Err({ message: "from_table expects a constant table name String", loc: array::get(input.arg_locs, 0) }),
        },
        None => Err({ message: "from_table requires 1 argument", loc: Some(input.call_loc) }),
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
                        Some(col) => match (dict::get(col, "ty"), type_to_tag(val_arg.ty)) {
                            (Some(Value::String(expected_tag)), Ok(actual_tag)) => {
                                if expected_tag == actual_tag {
                                    Ok({
                                        result_type: make_query_type(Value::Object(state)),
                                        plan: Value::String(col_name),
                                    })
                                } else {
                                    Err({ message: `filter_gt: type mismatch for column '\{col_name}'`, loc: array::get(input.arg_locs, 2) })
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
        _ => Err({ message: "filter_gt requires 3 arguments", loc: Some(input.call_loc) }),
    }
};

def stage_project: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(cols_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match (dict::get(state, "schema"), cols_arg.const_val) {
                (Some(Value::Array(schema)), Some(Value::Array(col_vals))) => {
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
                                table: match dict::get(state, "table") { Some(t) => t, None => Value::None },
                                schema: Value::Array(schema),
                                projected: Value::Array(proj),
                            });
                            Ok({
                                result_type: make_query_type(next_state),
                                plan: Value::Array(col_vals),
                            })
                        },
                    }
                },
                _ => Err({ message: "project requires a constant array of column names", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "project requires 2 arguments", loc: Some(input.call_loc) }),
    }
};

def stage_execute: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(q_arg) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => {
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
                            Value::Object(col) => match (dict::get(col, "name"), dict::get(col, "ty")) {
                                (Some(Value::String(name)), Some(Value::String(tname))) => match schema_col_to_type_data(tname) {
                                    Ok(td) => Ok(array::push(fields, (name, td))),
                                    Err(msg) => Err(msg),
                                },
                                _ => Err("corrupt column entry"),
                            },
                            _ => Err("corrupt projected column"),
                        },
                    }
                });
                match rec_res {
                    Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
                    Ok(rec_fields) => {
                        let col_names = array::map(rec_fields, fn(p) { Value::String(p.0) });
                        let tbl_ty = meta::TypeData::Named({
                            name: "Table",
                            type_args: [meta::TypeData::Record(rec_fields)],
                            index: meta::TypeIndex::Unindexed,
                        });
                        Ok({
                            result_type: tbl_ty,
                            plan: Value::Object({ cols: Value::Array(col_names) }),
                        })
                    },
                }
            },
        },
        None => Err({ message: "execute requires 1 argument", loc: Some(input.call_loc) }),
    }
};

def from_table_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) {
    Value::Object({
        table: plan,
        filters: Value::Array([]),
        cols: Value::None,
    })
};

def filter_gt_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    let q_state = match array::get(args, 0) { Some(v) => v, None => Value::Object({}) };
    let bound = match array::get(args, 2) { Some(v) => v, None => Value::None };
    match q_state {
        Value::Object(m) => {
            let prev = match dict::get(m, "filters") { Some(Value::Array(fs)) => fs, _ => [] };
            let next_f = array::push(prev, Value::Object({ col: plan, bound }));
            Value::Object({
                table: match dict::get(m, "table") { Some(t) => t, None => Value::None },
                filters: Value::Array(next_f),
                cols: match dict::get(m, "cols") { Some(c) => c, None => Value::None },
            })
        },
        _ => q_state,
    }
};

def project_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    match array::get(args, 0) {
        Some(Value::Object(m)) => Value::Object({
            table: match dict::get(m, "table") { Some(t) => t, None => Value::None },
            filters: match dict::get(m, "filters") { Some(fs) => fs, None => Value::Array([]) },
            cols: plan,
        }),
        _ => Value::None,
    }
};

def execute_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    let tname = match array::get(args, 0) {
        Some(Value::Object(qm)) => match dict::get(qm, "table") { Some(Value::String(s)) => s, _ => "" },
        _ => "",
    };
    let filters = match array::get(args, 0) {
        Some(Value::Object(qm)) => match dict::get(qm, "filters") { Some(Value::Array(fs)) => fs, _ => [] },
        _ => [],
    };
    let cols = match plan {
        Value::Object(pm) => match dict::get(pm, "cols") { Some(Value::Array(cs)) => cs, _ => [] },
        _ => [],
    };
    let rows = match dict::get(rows_index, tname) { Some(rs) => rs, None => [] };
    let filtered = array::filter(rows, fn(r) {
        match r {
            Value::Object(rm) => array::all(filters, fn(f) {
                match f {
                    Value::Object(fm) => match (dict::get(fm, "col"), dict::get(fm, "bound")) {
                        (Some(Value::String(c)), Some(Value::Int(b))) => match dict::get(rm, c) {
                            Some(Value::Int(v)) => v > b,
                            _ => False,
                        },
                        _ => False,
                    },
                    _ => False,
                }
            }),
            _ => False,
        }
    });
    Value::Array(array::map(filtered, fn(r) {
        match r {
            Value::Object(rm) => {
                let entries = array::map(cols, fn(cval) {
                    match cval {
                        Value::String(cname) => (cname, match dict::get(rm, cname) { Some(v) => v, None => Value::None }),
                        _ => ("", Value::None),
                    }
                });
                Value::Object(dict::from_pairs(entries))
            },
            _ => Value::Object({}),
        }
    }))
};

@meta::type_fn(infer_onto_row, { OrderId: OrderId })
pub type OntoRow(TableName) = meta::TypeFn;

@meta::staged_fn(stage_from_table, from_table_rt, { Query: Query })
pub type from_table = meta::StagedFn;

@meta::staged_fn(stage_filter_gt, filter_gt_rt, { Query: Query })
pub type filter_gt = meta::StagedFn;

@meta::staged_fn(stage_project, project_rt, { Query: Query })
pub type project = meta::StagedFn;

@meta::staged_fn(stage_execute, execute_rt, { OrderId: OrderId, Table: Table, Query: Query })
pub type execute = meta::StagedFn;
"#;

    let onto_json = r#"{
  "schemas": {
    "orders": [
      {"name": "order_id", "ty": "OrderId"},
      {"name": "customer", "ty": "String"},
      {"name": "total", "ty": "Int"},
      {"name": "paid", "ty": "Bool"}
    ],
    "customers": [
      {"name": "id", "ty": "String"},
      {"name": "tier", "ty": "String"},
      {"name": "credit", "ty": "Int"}
    ]
  },
  "rows": {
    "orders": [
      {"order_id": "ord-1", "customer": "Alice", "total": 80, "paid": true},
      {"order_id": "ord-2", "customer": "Bob", "total": 150, "paid": true},
      {"order_id": "ord-3", "customer": "Carol", "total": 220, "paid": false}
    ],
    "customers": [
      {"id": "c1", "tier": "gold", "credit": 500}
    ]
  }
}"#;

    let mut sources = BTreeMap::new();
    sources.insert("onto_sdk".into(), onto_source.into());
    let mut data_modules = BTreeMap::new();
    data_modules.insert("onto_sdk/onto_data.json".into(), onto_json.into());

    let sdk_wasm = compile_mir_and_build_sdk("onto_sdk", sources, data_modules);

    // 1. Verify no duplicate Stage 0 .wasm blobs and zero private name/source leaks.
    let artifact = read_sdk_artifact(&sdk_wasm).expect("read artifact");
    assert!(artifact.stage0_wasms.is_empty(), "expected 0 standalone stage0 wasms");
    assert!(artifact.meta.stage0_plugins.is_empty(), "expected 0 standalone stage0 plugins");
    assert_eq!(artifact.meta.stage0_entries.len(), 5);
    assert_eq!(artifact.meta.runtime_ops.len(), 4);
    for secret in [
        b"SECRET_ONTO_STAGE0" as &[u8],
        b"stage_from_table",
        b"infer_onto_row",
        b"schema_index",
        b"rows_index",
        b"execute_rt",
    ] {
        assert!(
            !sdk_wasm.windows(secret.len()).any(|w| w == secret),
            "private symbol/marker {:?} leaked into sdk.wasm",
            String::from_utf8_lossy(secret)
        );
    }

    let mut host = SdkHost::load(&sdk_wasm).expect("SdkHost load");

    // 2. Downstream agent script declares NO Order struct at all: Stage 0 reads warm sdk.wasm ontology!
    let agent_query = r#"
use std::array as array;
use onto_sdk::{ OrderId, Table, from_table, filter_gt, project, execute };

pub def answer: (String, String, Int, Int) = {
    let Table(rows) = from_table("orders")
        |> filter_gt\(_, "total", 100)
        |> project\(_, ["order_id", "customer", "total"])
        |> execute\(_);
    let OrderId(oid) = rows[0].order_id;
    (oid, rows[0].customer, rows[0].total, array::length(rows))
};
"#;
    let out = host
        .eval_export("onto_agent_1", agent_query, "answer")
        .expect("eval onto agent 1");
    assert!(
        out.trap.is_none(),
        "trap={:?} diags={:?}",
        out.trap,
        out.diagnostics
    );
    assert_eq!(
        out.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("ord-2".into()),
            GcValue::String("Bob".into()),
            GcValue::Int(150),
            GcValue::Int(2),
        ]))
    );

    // 3. @meta::type_fn OntoRow reads initialized ontology schema directly from warm sdk.wasm!
    let onto_row_script = r#"
use onto_sdk::{ OntoRow };

type CustomerRow = OntoRow("customers");

pub def pick: Fn(CustomerRow) -> (String, Int) = fn(r) {
    (r.id, r.credit)
};
"#;
    let out2 = host
        .eval_fn_json(
            "onto_agent_2",
            onto_row_script,
            "pick",
            &serde_json::json!({ "id": "c9", "tier": "vip", "credit": 900 }),
        )
        .expect("eval OntoRow");
    assert!(
        out2.trap.is_none(),
        "trap={:?} diags={:?}",
        out2.trap,
        out2.diagnostics
    );
    assert_eq!(out2.json, Some(serde_json::json!(["c9", 900])));

    // 4. Compile-time ontology checks driven by warm sdk.wasm data:
    let bad_table = host.check_source(
        "bad_tbl",
        "use onto_sdk::{ from_table };\npub def x: Unit = { let _ = from_table(\"missing\"); () };\n",
    );
    assert!(!bad_table.success);
    assert!(bad_table.diagnostics.iter().any(|d| d.contains("unknown table 'missing'")));

    let bad_type = host.check_source(
        "bad_ty",
        "use onto_sdk::{ from_table, filter_gt };\npub def x: Unit = { let _ = from_table(\"orders\") |> filter_gt\\(_, \"total\", \"oops\"); () };\n",
    );
    assert!(!bad_type.success);
    assert!(bad_type.diagnostics.iter().any(|d| d.contains("type mismatch for column 'total'")));

    let bad_col = host.check_source(
        "bad_col",
        "use onto_sdk::{ from_table, project };\npub def x: Unit = { let _ = from_table(\"orders\") |> project\\(_, [\"no_col\"]); () };\n",
    );
    assert!(!bad_col.success);
    assert!(bad_col.diagnostics.iter().any(|d| d.contains("unknown column 'no_col'")));

    let bad_type_fn = host.check_source(
        "bad_tf",
        "use onto_sdk::{ OntoRow };\ntype Ghost = OntoRow(\"ghost\");\npub def x: Fn(Ghost) -> Int = fn(_r) { 0 };\n",
    );
    assert!(!bad_type_fn.success);
    assert!(bad_type_fn.diagnostics.iter().any(|d| d.contains("unknown table 'ghost'")));

    // 5. Re-checking hits the warm Stage 0 cache keyed by sdk_sha256.
    let before_hits = host.stage0_stats.cache_hits;
    let recheck = host.check_source("recheck_onto", agent_query);
    assert!(recheck.success, "diags={:?}", recheck.diagnostics);
    assert!(host.stage0_stats.cache_hits >= before_hits + 4);
}

#[test]
fn local_stage0_requires_sdk_build_for_self_call_and_rejects_bad_signature() {
    let mut self_call_sources = BTreeMap::new();
    self_call_sources.insert(
        "app".into(),
        r#"
use std::meta as meta;
use std::value::{ Value };

def s0: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(_in) {
    Ok({ result_type: meta::TypeData::Int, plan: Value::None })
};
def rt: Fn(Value, Array(Value)) -> Value = fn(_p, _a) { Value::Int(1) };

@meta::staged_fn(s0, rt)
pub type f = meta::StagedFn;

pub def run: Int = f(1);
"#
        .into(),
    );
    let mir = compile_mir_from_memory("app", self_call_sources, BTreeMap::new());
    assert!(mir.diagnostics.iter().any(|d| {
        d.severity == Severity::Error && d.message.contains("via a built SDK artifact")
    }));

    let mut bad_sig_sources = BTreeMap::new();
    bad_sig_sources.insert(
        "app".into(),
        r#"
use std::meta as meta;

def bad_s0: Fn(Int) -> Int = fn(x) { x };

@meta::type_fn(bad_s0)
pub type T = meta::TypeFn;
"#
        .into(),
    );
    let bad_mir = compile_mir_from_memory("app", bad_sig_sources, BTreeMap::new());
    assert!(
        bad_mir
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error),
        "expected type mismatch on bad local Stage 0 signature"
    );
}

#[test]
fn transient_compile_prunes_unreachable_types_and_runs_under_fast_engine() {
    let mut sources = BTreeMap::new();
    sources.insert(
        "app".into(),
        r#"
use std::meta as meta;

# Unused std::meta types exist in mir.types; transient output must prune them cleanly.
pub def answer: Int = 40 + 2;
"#
        .into(),
    );
    let mir = compile_mir_from_memory("app", sources, BTreeMap::new());
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let sym = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|id| mir.symbols[id.index()].name == "answer")
        .unwrap();
    let exe = mir.seal_export(sym).unwrap();
    let compiled_mod = crate::compile_transient(&exe).expect("compile_transient");
    assert!(
        compiled_mod.wasm_bytes.len() < 40_000,
        "expected compact pruned transient wasm, got {} bytes",
        compiled_mod.wasm_bytes.len()
    );
    let has_manifest = wasmparser::Parser::new(0)
        .parse_all(&compiled_mod.wasm_bytes)
        .flatten()
        .any(|p| matches!(p, wasmparser::Payload::CustomSection(sec) if sec.name() == "telora.gc.manifest"));
    assert!(!has_manifest, "transient wasm should omit telora.gc.manifest");

    let fast_engine = crate::GcEngine::new_fast(crate::GcRuntimeConfig::default()).unwrap();
    let compiled = crate::GcCompiled::from_compiled(&fast_engine, compiled_mod).unwrap();
    let out = crate::GcSession::eval(&fast_engine, &compiled).unwrap();
    assert!(out.trap.is_none());
    assert_eq!(out.value, Some(GcValue::Int(42)));
}
