use super::type_fn::{compile_with_type_fn, test_engine};
use crate::type_fn::TypeFnStats;
use crate::{GcEvalOutcome, GcSession, GcValue};
use std::collections::BTreeMap;

const STAGED_QUERY_PLUGIN_SOURCE: &str = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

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

def stage_bad_int_result: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        result_type: meta::TypeData::Int,
        plan: Value::None,
    })
};

pub use self::{
    stage_from,
    stage_filter_gt,
    stage_take,
    stage_project,
    stage_execute,
    stage_bad_int_result,
};
"#;

const QUERY_MODULE_PRELUDE: &str = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

type UserId = struct(String);
type DateTimeUtc = struct(Int);
type Table(Row) = struct(Array(Row));

@meta::indexed
type Query = struct(Value);

def from_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) {
    Value::Object({
        table: plan,
        filters: Value::Array([]),
        limit: Value::None,
        cols: Value::None,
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

@meta::staged_fn("meta_plugins/lib:stage_from", from_rt, { Query: Query })
type from = meta::StagedFn;

@meta::staged_fn("meta_plugins/lib:stage_filter_gt", filter_gt_rt, { Query: Query })
type filter_gt = meta::StagedFn;

@meta::staged_fn("meta_plugins/lib:stage_take", take_rt, { Query: Query })
type take = meta::StagedFn;

@meta::staged_fn("meta_plugins/lib:stage_project", project_rt, { Query: Query })
type project = meta::StagedFn;

@meta::staged_fn("meta_plugins/lib:stage_execute", execute_rt, { DateTimeUtc: DateTimeUtc, Table: Table, Query: Query })
type execute = meta::StagedFn;
"#;

fn eval_staged_source(
    source: &str,
    export_name: &str,
) -> Result<(usize, GcEvalOutcome, TypeFnStats), String> {
    let mut sources = BTreeMap::new();
    sources.insert("app".into(), source.into());
    let mut plugins = BTreeMap::new();
    plugins.insert("meta_plugins".into(), STAGED_QUERY_PLUGIN_SOURCE.into());
    let engine = test_engine();
    let (type_indices_len, compiled, stats) =
        compile_with_type_fn(&engine, sources, "app", export_name, plugins)?;
    let outcome = GcSession::eval(&engine, &compiled).expect("eval");
    Ok((type_indices_len, outcome, stats))
}

#[test]
fn staged_fn_chained_query_pipeline_executes_with_computed_table_record() {
    let src = format!(
        r#"{QUERY_MODULE_PRELUDE}

type User = struct {{
    id: UserId,
    name: String,
    age: Int,
    created_at: DateTimeUtc,
    secret_hash: String,
}};

def run_query: Fn(Int, Array(User)) -> (String, String, Int, Int) = fn(min_age, db_rows) {{
    let Table(rows) = from(User)
        |> filter_gt\(_, "age", min_age)
        |> take\(_, 2)
        |> project\(_, ["id", "name", "created_at"])
        |> execute\(_, db_rows);
    let first = rows[0];
    let UserId(uid) = first.id;
    let DateTimeUtc(ts) = first.created_at;
    (uid, first.name, ts, array::length(rows))
}};

pub def answer: (String, String, Int, Int) = {{
    let db = [
        {{ id: UserId("u1"), name: "Alice", age: 17, created_at: DateTimeUtc(100), secret_hash: "s1" }},
        {{ id: UserId("u2"), name: "Bob", age: 25, created_at: DateTimeUtc(200), secret_hash: "s2" }},
        {{ id: UserId("u3"), name: "Carol", age: 31, created_at: DateTimeUtc(300), secret_hash: "s3" }},
        {{ id: UserId("u4"), name: "Dave", age: 40, created_at: DateTimeUtc(400), secret_hash: "s4" }},
    ];
    run_query(20, db)
}};
"#
    );

    let (_indices, outcome, stats) = eval_staged_source(&src, "answer").expect("compile and run");
    assert!(
        outcome.trap.is_none(),
        "unexpected trap: {:?}; diags={:?}",
        outcome.trap,
        outcome.diagnostics
    );
    assert!(stats.executions >= 5, "expected Stage 0 executions: {stats:?}");
    assert_eq!(
        outcome.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("u2".into()),
            GcValue::String("Bob".into()),
            GcValue::Int(200),
            GcValue::Int(2),
        ]))
    );
}

#[test]
fn staged_fn_rejects_type_mismatch_bounds_missing_col_and_bad_runtime_sig() {
    let base_user = r#"
type User = struct {
    id: UserId,
    name: String,
    age: Int,
    created_at: DateTimeUtc,
};
"#;

    // 1. filter_gt field type mismatch
    let bad_filter = format!(
        r#"{QUERY_MODULE_PRELUDE}
{base_user}
pub def bad: Unit = {{
    let _ = from(User) |> filter_gt\(_, "age", "not-an-int");
    ()
}};
"#
    );
    let err = eval_staged_source(&bad_filter, "bad").expect_err("expected type mismatch");
    assert!(
        err.contains("type mismatch for column 'age'"),
        "unexpected diagnostic: {err}"
    );

    // 2. take out-of-range compile-time bound
    let bad_take_range = format!(
        r#"{QUERY_MODULE_PRELUDE}
{base_user}
pub def bad: Unit = {{
    let _ = from(User) |> take\(_, 999);
    ()
}};
"#
    );
    let err = eval_staged_source(&bad_take_range, "bad").expect_err("expected range error");
    assert!(
        err.contains("0..=100"),
        "unexpected diagnostic: {err}"
    );

    // 3. take runtime variable (non-const)
    let bad_take_var = format!(
        r#"{QUERY_MODULE_PRELUDE}
{base_user}
def helper: Fn(Int) -> Query = fn(limit) {{
    from(User) |> take\(_, limit)
}};
pub def bad: Query = helper(2);
"#
    );
    let err = eval_staged_source(&bad_take_var, "bad").expect_err("expected non-const error");
    assert!(
        err.contains("compile-time constant Int"),
        "unexpected diagnostic: {err}"
    );

    // 4. project unknown column
    let bad_proj = format!(
        r#"{QUERY_MODULE_PRELUDE}
{base_user}
pub def bad: Unit = {{
    let _ = from(User) |> project\(_, ["nonexistent"]);
    ()
}};
"#
    );
    let err = eval_staged_source(&bad_proj, "bad").expect_err("expected unknown column error");
    assert!(
        err.contains("unknown column 'nonexistent'"),
        "unexpected diagnostic: {err}"
    );

    // 5. wrong runtime_fn signature on @meta::staged_fn
    let bad_rt_sig = r#"
use std::meta as meta;
def bad_rt: Fn(Int) -> Int = fn(x) { x };

@meta::staged_fn("meta_plugins/lib:stage_bad_int_result", bad_rt)
type bad_op = meta::StagedFn;

pub def main_val: Int = bad_op(1);
"#;
    let err = eval_staged_source(bad_rt_sig, "main_val").expect_err("expected signature mismatch");
    assert!(
        err.contains("Fn(") || err.contains("conflict") || err.contains("mismatch") || err.contains("expected"),
        "unexpected signature error diagnostic: {err}"
    );
}

#[test]
fn staged_fn_runtime_decode_boundary_catches_buggy_runtime_fn() {
    let src = r#"
use std::meta as meta;
use std::value::{ Value };

def buggy_rt: Fn(Value, Array(Value)) -> Value = fn(_plan, _args) {
    Value::String("not-an-int")
};

@meta::staged_fn("meta_plugins/lib:stage_bad_int_result", buggy_rt)
type expects_int = meta::StagedFn;

pub def answer: Int = expects_int();
"#;
    let (_indices, outcome, _stats) =
        eval_staged_source(src, "answer").expect("should compile cleanly");
    assert!(
        outcome.value.is_none() && (!outcome.diagnostics.is_empty() || outcome.trap.is_some()),
        "expected runtime decode blame diagnostic, got: value={:?} diags={:?} trap={:?}",
        outcome.value,
        outcome.diagnostics,
        outcome.trap
    );
}

#[test]
fn staged_fn_caches_identical_calls_within_module() {
    let src = format!(
        r#"{QUERY_MODULE_PRELUDE}

type User = struct {{
    id: UserId,
    name: String,
    age: Int,
    created_at: DateTimeUtc,
}};

pub def answer: (Int, Int) = {{
    let db1 = [{{ id: UserId("u1"), name: "A", age: 25, created_at: DateTimeUtc(1) }}];
    let db2 = [{{ id: UserId("u2"), name: "B", age: 30, created_at: DateTimeUtc(2) }}, {{ id: UserId("u3"), name: "C", age: 35, created_at: DateTimeUtc(3) }}];
    let Table(r1) = from(User) |> take\(_, 1) |> execute\(_, db1);
    let Table(r2) = from(User) |> take\(_, 1) |> execute\(_, db2);
    (array::length(r1), array::length(r2))
}};
"#
    );
    let (_indices, outcome, stats) = eval_staged_source(&src, "answer").expect("compile and run");
    assert_eq!(outcome.value, Some(GcValue::Tuple(vec![GcValue::Int(1), GcValue::Int(1)])));
    assert_eq!(
        stats.executions, 3,
        "intra-solver memoization should execute only 3 unique Stage 0 calls across 6 sites: {stats:?}"
    );
}
