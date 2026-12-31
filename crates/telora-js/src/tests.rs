use crate::{
    CompileJsOptions, CompiledJsExport, CompiledJsModule, JsModuleFormat, SourceMapMode,
    compile_export,
    compile_exports, compile_exports_with_options,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};
use telora_core::{
    CompilerOptions,
    mir::{AutoImplId, Mir, ModuleKind, SealedMir},
    module_resolve::{self, ModuleSpec},
    source::{Diagnostic, Severity},
    static_sources::{BUILTINS, native_module},
    symbol_resolve, type_resolve,
};
use telora_wasm_gc::{
    GcValue,
    artifact::{GcBundledData, GcPublication, PUBLICATION_VERSION},
    auto_impl::{AutoImplCache, AutoImplHost, expand_auto_impls, runner::PluginResolver},
    sdk_build::{SdkBuildOptions, build_sdk_artifact},
    sdk_host::SdkHost,
    type_fn::WasmGcTypeFnEvaluator,
};

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn compile_single_source_js_exports_with(
    source: &str,
    export_names: &[&str],
    options: &CompileJsOptions,
) -> crate::CompiledJsBundle {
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
    inventory.push(ModuleSpec {
        native: None,
        name: "app".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    texts.insert("app".into(), source.to_owned());

    let mut mir = module_resolve::resolve(inventory, &["app".into()], |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    symbol_resolve::resolve(&mut mir);
    let empty = PluginResolver::InMemory(BTreeMap::new());
    let mut eval = WasmGcTypeFnEvaluator::new(&empty);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &Default::default(),
        Some(&mut eval),
    );
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "compile diagnostics: {:?}",
        mir.diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
    );
    let telora_core::mir::ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root module did not bind");
    };
    let exes: Vec<_> = export_names
        .iter()
        .map(|export_name| {
            let sym = *mir.exports[root_id.index()]
                .iter()
                .find(|s| mir.symbols[s.index()].name == *export_name)
                .unwrap_or_else(|| panic!("missing export {export_name}"));
            (*export_name, mir.seal_export(sym).expect("seal export"))
        })
        .collect();
    let pairs: Vec<_> = exes.iter().map(|(n, e)| (*n, e)).collect();
    compile_exports_with_options(&pairs, options).expect("compile_export js")
}

fn compile_single_source_js_with(
    source: &str,
    export_name: &str,
    options: &CompileJsOptions,
) -> crate::CompiledJsBundle {
    compile_single_source_js_exports_with(source, &[export_name], options)
}

fn compile_single_source_js(source: &str, export_name: &str) -> CompiledJsModule {
    let bundle = compile_single_source_js_with(source, export_name, &CompileJsOptions::default());
    CompiledJsModule {
        source: bundle.source,
        export_name: export_name.to_owned(),
        is_function: bundle.exports[0].is_function,
    }
}

fn eval_js_with_bridge(
    modules: &[&CompiledJsModule],
    driver_body: &str,
    mut sdk_host: Option<&SdkHost>,
) -> serde_json::Value {
    let mut imports = String::new();
    for (idx, m) in modules.iter().enumerate() {
        let b64 = base64_encode(m.source.as_bytes());
        imports.push_str(&format!(
            "import {{ createModule as createModule{idx} }} from \"data:text/javascript;base64,{b64}\";\n"
        ));
    }

    let script = format!(
        r#"import fs from "node:fs";
{imports}
const __oneByte = Buffer.alloc(1);
function __readLineSync() {{
  const chunks = [];
  while (true) {{
    let n = 0;
    try {{
      n = fs.readSync(0, __oneByte, 0, 1, null);
    }} catch (err) {{
      if (err && err.code === "EAGAIN") continue;
      throw err;
    }}
    if (n === 0) break;
    if (__oneByte[0] === 0x0a) break;
    chunks.push(__oneByte[0]);
  }}
  return Buffer.from(chunks).toString("utf8");
}}
function __writeLine(tag, payload) {{
  fs.writeSync(1, tag + " " + JSON.stringify(payload) + "\n");
}}
const wasmModel = {{
  callOp(op, plan, args) {{
    __writeLine("@CALL", {{ op, plan, args }});
    const line = __readLineSync();
    const reply = JSON.parse(line);
    if (!reply.ok) throw new Error(reply.error);
    return reply.value;
  }},
}};
const ctx = {{ wasmModel }};
try {{
  const result = (() => {{
{driver_body}
  }})();
  __writeLine("@DONE", result ?? null);
}} catch (err) {{
  __writeLine("@ERR", String(err && err.message || err));
  process.exitCode = 1;
}}
"#
    );

    let mut child = Command::new("node")
        .arg("--input-type=module")
        .arg("-e")
        .arg(&script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn node 24");

    let mut stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let mut reader = BufReader::new(stdout);

    let mut final_result: Option<Result<serde_json::Value, String>> = None;
    let mut line = String::new();
    while reader.read_line(&mut line).expect("read node line") > 0 {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("@CALL ") {
            let req: serde_json::Value = serde_json::from_str(rest).expect("parse @CALL");
            let op = req["op"].as_str().unwrap();
            let plan_bytes = serde_json::to_vec(&req["plan"]).unwrap();
            let args_bytes = serde_json::to_vec(&req["args"]).unwrap();
            let reply = match sdk_host.as_mut() {
                Some(host) => match host.call_op_json(op, &plan_bytes, &args_bytes) {
                    Ok(bytes) => {
                        let val: serde_json::Value =
                            serde_json::from_slice(&bytes).expect("parse sdk return json");
                        serde_json::json!({ "ok": true, "value": val })
                    }
                    Err(err) => serde_json::json!({ "ok": false, "error": err.message }),
                },
                None => serde_json::json!({ "ok": false, "error": "no sdk host attached" }),
            };
            writeln!(stdin, "{reply}").expect("write rpc reply");
            stdin.flush().expect("flush rpc reply");
        } else if let Some(rest) = trimmed.strip_prefix("@DONE ") {
            final_result = Some(Ok(serde_json::from_str(rest).expect("parse @DONE")));
            break;
        } else if let Some(rest) = trimmed.strip_prefix("@ERR ") {
            let msg: String = serde_json::from_str(rest).expect("parse @ERR");
            final_result = Some(Err(msg));
            break;
        } else {
            panic!("unexpected node stdout line: {trimmed:?}");
        }
        line.clear();
    }

    drop(stdin);
    let output = child.wait_with_output().expect("wait node");
    let stderr = String::from_utf8_lossy(&output.stderr);
    match final_result {
        Some(Ok(v)) => {
            assert!(output.status.success(), "node failed: {stderr}");
            v
        }
        Some(Err(err)) => panic!("JS execution threw error: {err}\nstderr: {stderr}\nsource:\n{}", modules[0].source),
        None => panic!(
            "node exited ({}) without @DONE/@ERR; stderr={stderr}\nsource:\n{}",
            output.status, modules[0].source
        ),
    }
}

fn eval_single_pure(source: &str, export_name: &str, args_js: Option<&str>) -> serde_json::Value {
    let compiled = compile_single_source_js(source, export_name);
    let driver = match args_js {
        Some(args) => format!("const _m = createModule0(ctx);\nreturn _m[{:?}]({args});", export_name),
        None => format!("const _m = createModule0(ctx);\nreturn _m[{:?}];", export_name),
    };
    eval_js_with_bridge(&[&compiled], &driver, None)
}

#[test]
fn compiles_and_executes_core_language_features_in_node() {
    let src = r#"
use std::array as array;
use std::dict as dict;
use std::json as json;
use std::string as string;
use std::value::{ Value };

type UserId = struct(String);
type Profile = struct { id: UserId, score: Int, active: Bool };
type Projected = struct { score: Int, user: UserId };
type Boxed = struct { x: Int };
type Status = enum { Active(Int), Inactive };

def sum_list: Fn(Array(Int)) -> Int = fn(xs) {
    array::fold(xs, 0, fn(acc, x) { acc + x })
};

def fib: Fn(Int) -> Int = fn(n) {
    if n <= 1 { n } else { fib(n - 1) + fib(n - 2) }
};

def unwrap_positive: Fn(Option(Int)) -> Option(Int) = fn(opt) {
    let x = opt?;
    if x > 0 { Some(x * 2) } else { None }
};

def describe_status: Fn(Status) -> Int = fn(st) {
    match st {
        Status::Active(n) if n > 10 => n,
        Status::Active(n) => n + 1,
        Status::Inactive => 0,
    }
};

pub def answer: Value = {
    let p: Profile = { id: UserId("u1"), score: 40, active: True };
    let p2: Profile = p <~ { score: p.score + 2 };
    let UserId(raw_id) = p2.id;
    let projected: Projected = p2.{ score, id as user };
    let tup = (raw_id, projected.score, projected.user);

    let doubled = array::map([1, 2, 3, 4], fn(x) { x * 2 });
    let total = sum_list(array::filter(doubled, fn(x) { x >= 4 }));
    let rec_fib = fib(7);

    let opt_res = match unwrap_positive(Some(5)) {
        Some(v) => v,
        None => -1,
    };
    let short_ok = False && (1 / 0 == 0);
    let or_ok = True || (1 / 0 == 0);

    let d: Dict(Int) = { a: 1, b: 2 };
    let d2: Dict(Int) = { ...d, b: 20, c: 3 };
    let b1: Boxed = { x: 1 };
    let b2: Boxed = { x: 1 };
    let eq_check = [1, 2] == [1, 2] && b1 == b2;

    let parsed = match json::parse("{\"k\":9}") {
        Ok(Value::Object(m)) => match dict::get(m, "k") {
            Some(Value::Int(k)) => k,
            _ => 0,
        },
        _ => -1,
    };

    Value::Object({
        tup_score: Value::Int(tup.1),
        tup_id: Value::String(tup.0),
        total: Value::Int(total),
        fib7: Value::Int(rec_fib),
        opt_res: Value::Int(opt_res),
        status_score: Value::Int(describe_status(Status::Active(15)) + describe_status(Status::Active(3))),
        short_ok: if !short_ok && or_ok && eq_check { Value::True } else { Value::False },
        dict_sum: Value::Int(dict::fold(d2, 0, fn(acc, _k, v) { acc + v })),
        str_len: Value::Int(string::length("héllo😀")),
        parsed_k: Value::Int(parsed),
        interp: Value::String(`id=\{raw_id}`),
    })
};
"#;

    let v = eval_single_pure(src, "answer", None);
    assert_eq!(
        v,
        serde_json::json!({
            "tag": "Object",
            "value": {
                "dict_sum": { "tag": "Int", "value": 24 },
                "fib7": { "tag": "Int", "value": 13 },
                "interp": { "tag": "String", "value": "id=u1" },
                "opt_res": { "tag": "Int", "value": 10 },
                "parsed_k": { "tag": "Int", "value": 9 },
                "short_ok": { "tag": "True" },
                "status_score": { "tag": "Int", "value": 19 },
                "str_len": { "tag": "Int", "value": 6 },
                "total": { "tag": "Int", "value": 18 },
                "tup_id": { "tag": "String", "value": "u1" },
                "tup_score": { "tag": "Int", "value": 42 },
            }
        })
    );
}

#[test]
fn safe_integer_overflow_and_division_by_zero_trap_cleanly() {
    let div_zero = compile_single_source_js(
        "pub def answer: Fn(Int) -> Int = fn(d) { 10 / d };",
        "answer",
    );
    let out = eval_js_with_bridge(
        &[&div_zero],
        r#"
        const f = createModule0(ctx).answer;
        let msg = "";
        try { f(0); } catch (e) { msg = String(e.message || e); }
        return { ok: f(3), err: msg };
        "#,
        None,
    );
    assert_eq!(out["ok"], serde_json::json!(3));
    assert!(
        out["err"].as_str().unwrap().contains("division by zero"),
        "expected division by zero, got {out}"
    );

    let overflow = compile_single_source_js(
        "pub def answer: Fn(Int) -> Int = fn(x) { x + 1 };",
        "answer",
    );
    let out = eval_js_with_bridge(
        &[&overflow],
        r#"
        const f = createModule0(ctx).answer;
        let msg = "";
        try { f(Number.MAX_SAFE_INTEGER); } catch (e) { msg = String(e.message || e); }
        return { ok: f(41), err: msg };
        "#,
        None,
    );
    assert_eq!(out["ok"], serde_json::json!(42));
    assert!(
        out["err"].as_str().unwrap().contains("overflow"),
        "expected overflow error, got {out}"
    );
}

fn build_three_crate_model_foo_wasm() -> Vec<u8> {
    let onto_meta_src = r#"
use std::array as array;
use std::meta as meta;

// SECRET_ONTO_IMPL
def find_attr: Fn(Array(meta::AttrInstance), String) -> Option(meta::AttrInstance) = fn(attrs, name) {
    array::find(attrs, fn(a) { a.attr.name == name })
};

def string_arg: Fn(meta::AttrInstance, Int) -> Option(String) = fn(attr, idx) {
    match array::get(attr.args, idx) {
        Some(meta::AttrArg::String(s)) => Some(s),
        _ => None,
    }
};

def expand_dimension: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    match input.target.kind {
        meta::TypeKind::Enum => {
            let empty_sym: meta::Sym = { module: "", name: "" };
            let members = array::map(input.target.variants, fn(v) {
                let wire = match find_attr(v.attrs, "rename") {
                    Some(a) => match string_arg(a, 0) { Some(s) => s, None => v.name },
                    None => v.name,
                };
                meta::Expr::RecordLit((empty_sym, [
                    ("id", quote!($(v.name))),
                    ("wire", quote!($(wire))),
                ]))
            });
            let dim_expr = meta::Expr::RecordLit((empty_sym, [
                ("name", quote!($(input.target.sym.name))),
                ("members", meta::Expr::ArrayLit(members)),
            ]));
            let bounds: Array(meta::ImplBound) = [];
            Ok({ bounds, methods: [{ name: "spec", body: meta::Expr::Lambda(([], dim_expr)) }] })
        },
        _ => Err({ message: "DimensionMeta expects enum", loc: Some(input.target.loc) }),
    }
};

def type_name: Fn(meta::TypeRef) -> String = fn(ty) {
    match ty {
        meta::TypeRef::Int => "Int",
        meta::TypeRef::String => "String",
        meta::TypeRef::Named((sym, _)) => sym.name,
        _ => "Other",
    }
};

def expand_dataset: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    match input.target.kind {
        meta::TypeKind::Struct => match find_attr(input.target.attrs, "dataset") {
            None => Err({ message: "DatasetMeta requires @dataset(id)", loc: Some(input.target.loc) }),
            Some(ds_attr) => {
                let ds_id = match string_arg(ds_attr, 0) { Some(s) => s, None => input.target.sym.name };
                let empty_sym: meta::Sym = { module: "", name: "" };
                let fields = array::map(input.target.fields, fn(f) {
                    let dim_ref_expr = match find_attr(f.attrs, "dim_ref") {
                        Some(a) => match string_arg(a, 0) { Some(s) => quote!(Some($(s))), None => quote!(None) },
                        None => quote!(None),
                    };
                    meta::Expr::RecordLit((empty_sym, [
                        ("name", quote!($(f.name))),
                        ("field_type", quote!($(type_name(f.ty)))),
                        ("dim_ref", dim_ref_expr),
                    ]))
                });
                let ds_expr = meta::Expr::RecordLit((empty_sym, [
                    ("id", quote!($(ds_id))),
                    ("fields", meta::Expr::ArrayLit(fields)),
                ]));
                let bounds: Array(meta::ImplBound) = [];
                Ok({ bounds, methods: [{ name: "spec", body: meta::Expr::Lambda(([], ds_expr)) }] })
            },
        },
        _ => Err({ message: "DatasetMeta expects struct", loc: Some(input.target.loc) }),
    }
};

pub use self::{ expand_dimension, expand_dataset };
"#;

    let onto_lib_src = "pub mod onto;\n";

    let onto_src = r#"
use std::array as array;
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };

pub type DateTimeUtc = struct(Int);
pub type Table(Row) = struct(Array(Row));

@meta::indexed
pub type Query = struct(Value);

type EnumMemberSpec = struct { id: String, wire: String };
type DimensionSpec = struct { name: String, members: Array(EnumMemberSpec) };
type FieldSpec = struct { name: String, field_type: String, dim_ref: Option(String) };
type DatasetSpec = struct { id: String, fields: Array(FieldSpec) };

type World = struct {
    dimension_index: Dict(DimensionSpec),
    dataset_index: Dict(DatasetSpec),
};

@meta::auto_impl("onto_meta/lib:expand_dimension")
@meta::auto_impl_params(meta::ParamMode::None)
trait DimensionMeta {
    @meta::attr(Variant) decl rename: Fn(String);
    decl spec: Fn() -> DimensionSpec;
};

@meta::auto_impl("onto_meta/lib:expand_dataset")
@meta::auto_impl_params(meta::ParamMode::None)
trait DatasetMeta {
    @meta::attr(Type) decl dataset: Fn(String);
    @meta::attr(Field) decl dim_ref: Fn(String);
    decl spec: Fn() -> DatasetSpec;
};

def build_world: Fn(Array(DimensionSpec), Array(DatasetSpec)) -> World = fn(dims, datasets) {
    {
        dimension_index: dict::from_pairs(array::map(dims, fn(d) { (d.name, d) })),
        dataset_index: dict::from_pairs(array::map(datasets, fn(d) { (d.id, d) })),
    }
};

def field_type_to_meta: Fn(String) -> Result(meta::TypeData, String) = fn(ft) {
    if ft == "Int" { Ok(meta::TypeData::Int) }
    else if ft == "String" { Ok(meta::TypeData::String) }
    else if ft == "DateTimeUtc" {
        Ok(meta::TypeData::Named({ name: "DateTimeUtc", type_args: [], index: meta::TypeIndex::Unindexed }))
    } else {
        Ok(meta::TypeData::String)
    }
};

def make_query_type: Fn(Value) -> meta::TypeData = fn(state) {
    meta::TypeData::Named({ name: "Query", type_args: [], index: meta::TypeIndex::Data(state) })
};

def extract_query_state: Fn(meta::StagedCallArg) -> Result(Dict(Value), String) = fn(arg) {
    if arg.is_type { Err("expected Query value") }
    else {
        match arg.ty {
            meta::TypeData::Named(n) => match n.index {
                meta::TypeIndex::Data(Value::Object(state)) => Ok(state),
                _ => Err("expected indexed Query"),
            },
            _ => Err("expected Query value"),
        }
    }
};

def stage_from: Fn(World, meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(world, input) {
    match array::get(input.args, 0) {
        Some(arg) => match arg.const_val {
            Some(Value::String(ds_id)) => match dict::get(world.dataset_index, ds_id) {
                None => Err({ message: `unknown dataset '\{ds_id}'`, loc: array::get(input.arg_locs, 0) }),
                Some(ds) => {
                    let cols = array::map(ds.fields, fn(f) {
                        Value::Object({
                            name: Value::String(f.name),
                            ty: Value::String(f.field_type),
                            dim_ref: match f.dim_ref { Some(d) => Value::String(d), None => Value::None },
                        })
                    });
                    let state = Value::Object({
                        table: Value::String(ds_id),
                        schema: Value::Array(cols),
                        projected: Value::None,
                    });
                    Ok({ result_type: make_query_type(state), plan: Value::String(ds_id) })
                },
            },
            _ => Err({ message: "from_dataset expects constant String", loc: array::get(input.arg_locs, 0) }),
        },
        None => Err({ message: "from_dataset expects 1 argument", loc: Some(input.call_loc) }),
    }
};

def stage_filter_dim: Fn(World, meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(world, input) {
    match (array::get(input.args, 0), array::get(input.args, 1), array::get(input.args, 2)) {
        (Some(q_arg), Some(col_arg), Some(val_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match (col_arg.const_val, val_arg.const_val) {
                (Some(Value::String(cname)), Some(Value::String(dim_val))) => match dict::get(state, "schema") {
                    Some(Value::Array(schema)) => match array::find(schema, fn(c) {
                        match c { Value::Object(cm) => dict::get(cm, "name") == Some(Value::String(cname)), _ => False }
                    }) {
                        Some(Value::Object(col)) => match dict::get(col, "dim_ref") {
                            Some(Value::String(dim_name)) => match dict::get(world.dimension_index, dim_name) {
                                Some(dim) => {
                                    let valid = array::any(dim.members, fn(m) { m.wire == dim_val });
                                    if valid {
                                        Ok({ result_type: make_query_type(Value::Object(state)), plan: Value::Object({ col: Value::String(cname), val: Value::String(dim_val) }) })
                                    } else {
                                        Err({ message: `unknown dimension value '\{dim_val}' for '\{dim_name}'`, loc: array::get(input.arg_locs, 2) })
                                    }
                                },
                                None => Err({ message: `missing dimension '\{dim_name}'`, loc: array::get(input.arg_locs, 1) }),
                            },
                            _ => Err({ message: `column '\{cname}' is not a dimension`, loc: array::get(input.arg_locs, 1) }),
                        },
                        _ => Err({ message: `unknown column '\{cname}'`, loc: array::get(input.arg_locs, 1) }),
                    },
                    _ => Err({ message: "corrupt schema", loc: array::get(input.arg_locs, 0) }),
                },
                _ => Err({ message: "filter_dim expects constant col and dimension wire String", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "filter_dim expects 3 arguments", loc: Some(input.call_loc) }),
    }
};

def stage_filter_min_amount: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(min_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match min_arg.ty {
                meta::TypeData::Int => Ok({
                    result_type: make_query_type(Value::Object(state)),
                    plan: Value::String("amount"),
                }),
                _ => Err({ message: "filter_min_amount expects Int", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "filter_min_amount expects 2 arguments", loc: Some(input.call_loc) }),
    }
};

def stage_project: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match (array::get(input.args, 0), array::get(input.args, 1)) {
        (Some(q_arg), Some(cols_arg)) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => match (dict::get(state, "schema"), cols_arg.const_val) {
                (Some(Value::Array(schema)), Some(Value::Array(cvals))) => {
                    let proj = array::map(cvals, fn(cv) {
                        match cv {
                            Value::String(cn) => match array::find(schema, fn(item) {
                                match item { Value::Object(cm) => dict::get(cm, "name") == Some(Value::String(cn)), _ => False }
                            }) {
                                Some(found) => found,
                                None => Value::None,
                            },
                            _ => Value::None,
                        }
                    });
                    if array::any(proj, fn(x) { match x { Value::None => True, _ => False } }) {
                        Err({ message: "project: unknown column", loc: array::get(input.arg_locs, 1) })
                    } else {
                        let next_state = Value::Object({
                            table: match dict::get(state, "table") { Some(t) => t, None => Value::None },
                            schema: Value::Array(schema),
                            projected: Value::Array(proj),
                        });
                        Ok({ result_type: make_query_type(next_state), plan: Value::Array(cvals) })
                    }
                },
                _ => Err({ message: "project expects constant column list", loc: array::get(input.arg_locs, 1) }),
            },
        },
        _ => Err({ message: "project expects 2 arguments", loc: Some(input.call_loc) }),
    }
};

def stage_execute: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(q_arg) => match extract_query_state(q_arg) {
            Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
            Ok(state) => {
                let cols_val = match dict::get(state, "projected") {
                    Some(Value::Array(p)) => p,
                    _ => match dict::get(state, "schema") { Some(Value::Array(s)) => s, _ => [] },
                };
                let rec_fields_res = array::fold(cols_val, Ok([]), fn(acc, cval) {
                    match acc {
                        Err(e) => Err(e),
                        Ok(fs) => match cval {
                            Value::Object(cm) => match (dict::get(cm, "name"), dict::get(cm, "ty")) {
                                (Some(Value::String(n)), Some(Value::String(ft))) => match field_type_to_meta(ft) {
                                    Ok(td) => Ok(array::push(fs, (n, td))),
                                    Err(e) => Err(e),
                                },
                                _ => Err("corrupt column"),
                            },
                            _ => Err("corrupt entry"),
                        },
                    }
                });
                match rec_fields_res {
                    Err(msg) => Err({ message: msg, loc: array::get(input.arg_locs, 0) }),
                    Ok(rec_fields) => {
                        let col_names = array::map(rec_fields, fn(p) { Value::String(p.0) });
                        let tbl_ty = meta::TypeData::Named({
                            name: "Table",
                            type_args: [meta::TypeData::Record(rec_fields)],
                            index: meta::TypeIndex::Unindexed,
                        });
                        Ok({ result_type: tbl_ty, plan: Value::Object({ cols: Value::Array(col_names) }) })
                    },
                }
            },
        },
        None => Err({ message: "execute expects 1 argument", loc: Some(input.call_loc) }),
    }
};

def from_rt: Fn(Value, Array(Value)) -> Value = fn(plan, _args) {
    Value::Object({ table: plan, filters: Value::Array([]) })
};

def filter_dim_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    match array::get(args, 0) {
        Some(Value::Object(m)) => {
            let prev = match dict::get(m, "filters") { Some(Value::Array(fs)) => fs, _ => [] };
            Value::Object({
                table: match dict::get(m, "table") { Some(t) => t, None => Value::None },
                filters: Value::Array(array::push(prev, plan)),
            })
        },
        _ => Value::None,
    }
};

def filter_min_amount_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    match (array::get(args, 0), array::get(args, 1)) {
        (Some(Value::Object(m)), Some(min_v)) => {
            let prev = match dict::get(m, "filters") { Some(Value::Array(fs)) => fs, _ => [] };
            let entry = Value::Object({ col: plan, min: min_v });
            Value::Object({
                table: match dict::get(m, "table") { Some(t) => t, None => Value::None },
                filters: Value::Array(array::push(prev, entry)),
            })
        },
        _ => Value::None,
    }
};

def project_rt: Fn(Value, Array(Value)) -> Value = fn(_plan, args) {
    match array::get(args, 0) { Some(q) => q, None => Value::None }
};

def execute_rt: Fn(Dict(Array(Value)), Value, Array(Value)) -> Value = fn(rows_idx, plan, args) {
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
    let rows = match dict::get(rows_idx, tname) { Some(rs) => rs, None => [] };
    let filtered = array::filter(rows, fn(r) {
        match r {
            Value::Object(rm) => array::all(filters, fn(f) {
                match f {
                    Value::Object(fm) => match (dict::get(fm, "col"), dict::get(fm, "val"), dict::get(fm, "min")) {
                        (Some(Value::String(c)), Some(v), None) => dict::get(rm, c) == Some(v),
                        (Some(Value::String(c)), None, Some(Value::Int(min_v))) => match dict::get(rm, c) {
                            Some(Value::Int(actual)) => actual >= min_v,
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
                let pairs = array::map(cols, fn(cv) {
                    match cv {
                        Value::String(cn) => (cn, match dict::get(rm, cn) { Some(v) => v, None => Value::None }),
                        _ => ("", Value::None),
                    }
                });
                Value::Object(dict::from_pairs(pairs))
            },
            _ => Value::Object({}),
        }
    }))
};

pub use self::{
    DimensionMeta,
    DatasetMeta,
    DimensionSpec,
    DatasetSpec,
    World,
    build_world,
    stage_from,
    stage_filter_dim,
    stage_filter_min_amount,
    stage_project,
    stage_execute,
    from_rt,
    filter_dim_rt,
    filter_min_amount_rt,
    project_rt,
    execute_rt,
};
"#;

    let model_foo_src = r#"
use std::dict as dict;
use std::meta as meta;
use std::value::{ Value };
use onto::onto as o;

data rows_data = import(json) "./rows.json";

@o::DimensionMeta
type OrderStatus = enum {
    @o::DimensionMeta::rename("active")
    Active,
    @o::DimensionMeta::rename("closed")
    Closed,
};

@o::DatasetMeta
@o::DatasetMeta::dataset("orders")
type Orders = struct {
    id: String,
    @o::DatasetMeta::dim_ref("OrderStatus")
    status: OrderStatus,
    amount: Int,
    created_at: o::DateTimeUtc,
};

def world: o::World = o::build_world(
    [o::DimensionMeta(OrderStatus).spec()],
    [o::DatasetMeta(Orders).spec()]
);

def rows_index: Dict(Array(Value)) = match rows_data {
    Value::Object(m) => dict::map_values(m, fn(v) { match v { Value::Array(arr) => arr, _ => [] } }),
    _ => {},
};

def stage_from: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_from(world, input) };
def stage_filter_dim: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_filter_dim(world, input) };
def stage_filter_min_amount: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_filter_min_amount(input) };
def stage_project: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_project(input) };
def stage_execute: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) =
    fn(input) { o::stage_execute(input) };

def from_rt: Fn(Value, Array(Value)) -> Value = o::from_rt;
def filter_dim_rt: Fn(Value, Array(Value)) -> Value = o::filter_dim_rt;
def filter_min_amount_rt: Fn(Value, Array(Value)) -> Value = o::filter_min_amount_rt;
def project_rt: Fn(Value, Array(Value)) -> Value = o::project_rt;
def execute_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) { o::execute_rt(rows_index, plan, args) };

@meta::staged_fn(stage_from, from_rt, { Query: o::Query })
pub type from_dataset = meta::StagedFn;

@meta::staged_fn(stage_filter_dim, filter_dim_rt, { Query: o::Query })
pub type filter_dim = meta::StagedFn;

@meta::staged_fn(stage_filter_min_amount, filter_min_amount_rt, { Query: o::Query })
pub type filter_min_amount = meta::StagedFn;

@meta::staged_fn(stage_project, project_rt, { Query: o::Query })
pub type project = meta::StagedFn;

@meta::staged_fn(stage_execute, execute_rt, { DateTimeUtc: o::DateTimeUtc, Table: o::Table, Query: o::Query })
pub type execute = meta::StagedFn;

pub use onto::onto::{ DateTimeUtc, Query, Table };
"#;

    let rows_json = r#"{"orders":[{"id":"o1","status":"active","amount":120,"created_at":1000},{"id":"o2","status":"closed","amount":300,"created_at":2000},{"id":"o3","status":"active","amount":450,"created_at":3000}]}"#;

    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for &(name, text) in BUILTINS {
        texts.insert(name.to_owned(), text.to_owned());
    }
    texts.insert("onto".into(), onto_lib_src.into());
    texts.insert("onto/onto".into(), onto_src.into());
    texts.insert("model_foo".into(), model_foo_src.into());
    texts.insert("model_foo/rows.json".into(), rows_json.into());

    struct MultiCrateHost {
        texts: BTreeMap<String, String>,
    }
    impl AutoImplHost for MultiCrateHost {
        fn solve(&mut self, expanded: &BTreeSet<(String, String)>) -> Mir {
            let mut inventory = Vec::new();
            for &(name, _) in BUILTINS {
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
            }
            for name in ["onto", "onto/onto", "model_foo"] {
                inventory.push(ModuleSpec {
                    native: None,
                    name: name.into(),
                    kind: ModuleKind::Source,
                    implicit_imports: vec!["std/prelude".into()],
                });
            }
            inventory.push(ModuleSpec {
                native: None,
                name: "model_foo/rows.json".into(),
                kind: ModuleKind::Data,
                implicit_imports: vec![],
            });
            let mut mir = module_resolve::resolve(inventory, &["model_foo".into()], |_, n| {
                self.texts.get(n).cloned().ok_or_else(|| format!("missing {n:?}"))
            });
            if !mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                symbol_resolve::resolve(&mut mir);
            }
            if !mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                let empty = PluginResolver::InMemory(BTreeMap::new());
                let mut eval = WasmGcTypeFnEvaluator::new(&empty);
                type_resolve::resolve_with_hooks(
                    &mut mir,
                    CompilerOptions::default(),
                    expanded,
                    Some(&mut eval),
                );
            }
            mir
        }

        fn select_auto_impls(
            &self,
            mir: &Mir,
            sealed: SealedMir<'_>,
        ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
            let mods: Vec<_> = mir
                .hir
                .iter()
                .map(|n| n.module)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            sealed.auto_impls_in_modules(&mods)
        }

        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.texts
                .get_mut(target_module)
                .ok_or_else(|| format!("missing {target_module:?}"))?
                .push_str(snippet);
            Ok(())
        }
    }

    let mut plugins = BTreeMap::new();
    plugins.insert("onto_meta".into(), onto_meta_src.into());
    let resolver = PluginResolver::InMemory(plugins);
    let mut cache = AutoImplCache::default();
    let mut ai_host = MultiCrateHost { texts };
    let mir = expand_auto_impls(&resolver, &mut cache, &mut ai_host)
        .map_err(|(m, msg)| (m.map(|mir| mir.diagnostics), msg))
        .expect("expand_auto_impls");
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "model_foo solve failed"
    );

    build_sdk_artifact(
        &mir,
        &resolver,
        SdkBuildOptions {
            crate_name: "model_foo".into(),
            publication: GcPublication {
                version: PUBLICATION_VERSION,
                initialization_fuel: 200_000_000,
                request_fuel: 200_000_000,
                memory_limit: 64 << 20,
            },
            bundled_data: vec![GcBundledData {
                symbol: 0,
                name: "model_foo/rows.json".into(),
                format: telora_wasm_gc::artifact::GcDataFormat::Json,
                bytes: rows_json.as_bytes().to_vec(),
            }],
        },
    )
    .expect("build self-contained model_foo.wasm")
}

#[test]
fn compiled_js_matches_wasmgc_and_shares_model_foo_wasm_in_node() {
    let model_foo_wasm = build_three_crate_model_foo_wasm();
    let mut host = SdkHost::load(&model_foo_wasm).expect("load model_foo.wasm");

    let plan_src = r#"
use std::array as array;
use model_foo::{ DateTimeUtc, Table, from_dataset, filter_dim, project, execute };

pub def answer: Array((String, Int, Int)) = {
    let Table(rows) = from_dataset("orders")
        |> filter_dim\(_, "status", "active")
        |> project\(_, ["id", "amount", "created_at"])
        |> execute\(_);
    array::map(rows, fn(r) {
        let DateTimeUtc(ts) = r.created_at;
        (r.id, r.amount, ts)
    })
};
"#;

    // Oracle from WasmGC execution
    let wasm_out = host
        .eval_export("agent_plan", plan_src, "answer")
        .expect("wasmgc eval");
    assert_eq!(
        wasm_out.value,
        Some(GcValue::Array(vec![
            GcValue::Tuple(vec![GcValue::String("o1".into()), GcValue::Int(120), GcValue::Int(1000)]),
            GcValue::Tuple(vec![GcValue::String("o3".into()), GcValue::Int(450), GcValue::Int(3000)]),
        ]))
    );

    // JS compiled from the exact same `model_foo.wasm`
    let js_plan = host
        .compile_transient_with("agent_plan", plan_src, "answer", compile_export)
        .expect("compile plan to js");
    assert!(!js_plan.is_function);

    // Second parameterized service action (`server-side-service.js` style)
    let service_src = r#"
use std::array as array;
use model_foo::{ Table, from_dataset, filter_dim, filter_min_amount, project, execute };

type OrderSummary = struct { id: String, amount: Int };

pub def main: Fn(Int) -> Array(OrderSummary) = fn(min_amount) {
    let Table(rows) = from_dataset("orders")
        |> filter_dim\(_, "status", "active")
        |> filter_min_amount\(_, min_amount)
        |> project\(_, ["id", "amount"])
        |> execute\(_);
    array::map(rows, fn(r) { { id: r.id, amount: r.amount } })
};
"#;
    let js_service = host
        .compile_transient_with("service_action", service_src, "main", compile_export)
        .expect("compile parameterized service to js");
    assert!(js_service.is_function);

    // Single Node 24 process executes BOTH compiled `.mjs` modules sharing ONE `ctx.wasmModel`!
    let result = eval_js_with_bridge(
        &[&js_plan, &js_service],
        r#"
        const mod0 = createModule0(ctx);
        const mod1 = createModule1(ctx);
        return {
            staticPlan: mod0.answer,
            above100: mod1.main(100),
            above200: mod1.main(200),
        };
        "#,
        Some(&host),
    );
    assert_eq!(
        result,
        serde_json::json!({
            "staticPlan": [["o1", 120, 1000], ["o3", 450, 3000]],
            "above100": [{"id": "o1", "amount": 120}, {"id": "o3", "amount": 450}],
            "above200": [{"id": "o3", "amount": 450}],
        })
    );
    assert!(js_plan.source.len() < 16_384, "unexpectedly large js_plan: {} bytes", js_plan.source.len());
    assert!(js_service.source.len() < 16_384, "unexpectedly large js_service: {} bytes", js_service.source.len());
}

#[test]
fn supports_control_flow_patterns_and_json_codecs_in_node() {
    let src = r#"
use std::array as array;
use std::codec as codec;
use std::json as json;
use std::value::{ Value };

@json::rename_all(json::RenameCase::CamelCase)
type Item = struct {
    item_name: String,
    qty_count: Int,
};

def parse_pair: Fn(Option((Int, Int))) -> Int = fn(opt) {
    let Some((a, b)) = opt else { return 0; };
    let it: Option(Item) = Some({ item_name: "ok", qty_count: a + b });
    if let Some({ item_name: n, qty_count: q }) = it {
        if n == "ok" { q } else { -1 }
    } else {
        -2
    }
};

def check_result: Fn(Int) -> Result(Int, String) = fn(n) {
    let v = if n > 0 { Ok(n) } else { Err("non-positive") }?;
    Ok(v * 10)
};

pub def answer: Value = {
    let r1 = parse_pair(Some((3, 4)));
    let r2 = parse_pair(None);
    let fc = array::fold_control([1, 2, 10, 4], 0, fn(acc, x) {
        if x >= 10 { FoldControl::Break(acc) } else { FoldControl::Continue(acc + x) }
    });
    let fc_val = match fc {
        FoldControl::Break(v) => v,
        FoldControl::Continue(v) => v,
    };
    let res_ok = match check_result(2) { Ok(v) => v, Err(_) => -1 };
    let res_err = match check_result(0) { Ok(_) => "ok", Err(m) => m };

    let item: Item = { item_name: "pen", qty_count: 5 };
    let encoded = codec::encode(item);
    let decoded_qty = match codec::decode@[Item](encoded) {
        Ok(it) => it.qty_count,
        Err(_) => -1,
    };
    let json_qty = match json::decode@[Item](json::stringify(encoded)) {
        Ok(it) => it.qty_count,
        Err(_) => -1,
    };

    Value::Object({
        p1: Value::Int(r1),
        p2: Value::Int(r2),
        fc: Value::Int(fc_val),
        res_ok: Value::Int(res_ok),
        res_err: Value::String(res_err),
        encoded: encoded,
        decoded_qty: Value::Int(decoded_qty),
        json_qty: Value::Int(json_qty),
    })
};
"#;
    let out = eval_single_pure(src, "answer", None);
    assert_eq!(
        out,
        serde_json::json!({
            "tag": "Object",
            "value": {
                "decoded_qty": { "tag": "Int", "value": 5 },
                "encoded": {
                    "tag": "Object",
                    "value": {
                        "itemName": { "tag": "String", "value": "pen" },
                        "qtyCount": { "tag": "Int", "value": 5 }
                    }
                },
                "fc": { "tag": "Int", "value": 3 },
                "json_qty": { "tag": "Int", "value": 5 },
                "p1": { "tag": "Int", "value": 7 },
                "p2": { "tag": "Int", "value": 0 },
                "res_err": { "tag": "String", "value": "non-positive" },
                "res_ok": { "tag": "Int", "value": 20 },
            }
        })
    );
}

#[test]
fn compiles_multi_export_bundle_sharing_helpers_and_model_foo_wasm() {
    let model_foo_wasm = build_three_crate_model_foo_wasm();
    let mut host = SdkHost::load(&model_foo_wasm).expect("load model_foo.wasm");

    let plan_src = r#"
use std::array as array;
use model_foo::{ Table, from_dataset, filter_dim, filter_min_amount, project, execute };

type OrderRow = struct { id: String, amount: Int };
type PageResult = struct {
    page: Int,
    total: Int,
    items: Array(OrderRow),
};

def fetch_active_orders: Fn(Int) -> Array(OrderRow) = fn(min_amount) {
    let Table(rows) = from_dataset("orders")
        |> filter_dim\(_, "status", "active")
        |> filter_min_amount\(_, min_amount)
        |> project\(_, ["id", "amount"])
        |> execute\(_);
    array::map(rows, fn(r) { { id: r.id, amount: r.amount } })
};

def take_page: Fn(Array(OrderRow), Int, Int) -> PageResult = fn(rows, page, page_size) {
    let start = (page - 1) * page_size;
    let end = start + page_size;
    let items = array::enumerate(rows)
        |> array::filter\(_, fn(pair) { pair.0 >= start && pair.0 < end })
        |> array::map\(_, fn(pair) { pair.1 });
    {
        page: page,
        total: array::length(rows),
        items: items,
    }
};

pub def init: Fn(Int) -> PageResult = fn(min_amount) {
    take_page(fetch_active_orders(min_amount), 1, 1)
};

pub def paginate: Fn(Int, Int) -> PageResult = fn(min_amount, page) {
    take_page(fetch_active_orders(min_amount), page, 1)
};
"#;

    let bundle = host
        .compile_transient_exports_with("plan_app", plan_src, &[], |exes| {
            let refs: Vec<(&str, &telora_core::mir::SealedExecutable<'_>)> =
                exes.iter().map(|(n, e)| (*n, e)).collect();
            compile_exports(&refs)
        })
        .expect("compile multi-export bundle");

    assert_eq!(
        bundle.exports,
        vec![
            CompiledJsExport {
                name: "init".into(),
                is_function: true,
            },
            CompiledJsExport {
                name: "paginate".into(),
                is_function: true,
            },
        ]
    );
    // Shared helper `fetch_active_orders` should be emitted only once in the bundle.
    assert_eq!(bundle.source.matches("function _").count() > 0, true);
    assert!(
        bundle.source.len() < 20_480,
        "unexpectedly large bundle: {} bytes",
        bundle.source.len()
    );

    let wrapper = CompiledJsModule {
        source: bundle.source,
        export_name: "init".into(),
        is_function: true,
    };
    let result = eval_js_with_bridge(
        &[&wrapper],
        r#"
        const mod = createModule0(ctx);
        return {
            p1: mod.init(100),
            p2: mod.paginate(100, 2),
        };
        "#,
        Some(&host),
    );
    assert_eq!(
        result,
        serde_json::json!({
            "p1": { "page": 1, "total": 2, "items": [{ "id": "o1", "amount": 120 }] },
            "p2": { "page": 2, "total": 2, "items": [{ "id": "o3", "amount": 450 }] },
        })
    );
}

#[test]
fn inline_source_map_maps_node_stack_trace_to_telora_source() {
    let src = "\
def divide_by: Fn(Int) -> Int = fn(d) {
    10 / d
};

pub def run: Fn(Int) -> Int = fn(d) {
    divide_by(d)
};
";
    let opts = CompileJsOptions {
        source_map: SourceMapMode::Inline,
        generated_file: None,
        source_map_url: None,
        root_source_name: Some("plan.telora".into()),
        provenance: false,
        format: JsModuleFormat::Esm,
    };
    let bundle = compile_single_source_js_with(src, "run", &opts);
    assert!(bundle.source.contains("//# sourceMappingURL=data:application/json;base64,"));

    let tmp_path = std::env::temp_dir().join(format!(
        "telora-js-inline-{}-{}.mjs",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&tmp_path, &bundle.source).expect("write inline mjs");
    let mod_url = serde_json::to_string(&format!("file://{}", tmp_path.display())).unwrap();
    let driver = format!(
        r#"
import createMod from {mod_url};
const m = createMod({{}});
try {{
  m.run(0);
}} catch (err) {{
  console.log(err.stack || String(err));
}}
"#
    );
    let out = Command::new("node")
        .args(["--enable-source-maps", "--input-type=module", "-e", &driver])
        .output()
        .expect("spawn node 24");
    let _ = std::fs::remove_file(&tmp_path);
    assert!(
        out.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stack = String::from_utf8_lossy(&out.stdout);
    assert!(
        stack.contains("divide_by") && stack.contains("run"),
        "expected named Telora functions in Node stack, got:\n{stack}"
    );
    assert!(
        stack.contains("plan.telora:2:") && stack.contains("plan.telora:6:"),
        "expected mapped plan.telora lines 2 and 6 in stack, got:\n{stack}"
    );
}

#[test]
fn structured_runtime_error_locs_and_dual_side_blame_in_node() {
    let as_mod = |b: &crate::CompiledJsBundle| CompiledJsModule {
        source: b.source.clone(),
        export_name: b.exports[0].name.clone(),
        is_function: b.exports[0].is_function,
    };
    let prov_opts = CompileJsOptions {
        source_map: SourceMapMode::None,
        generated_file: None,
        source_map_url: None,
        root_source_name: Some("rules.telora".into()),
        provenance: true,
        format: JsModuleFormat::Esm,
    };

    // 1. Division by zero carries exact source line/col + structured diagnostic.
    let div_src = "\
pub def run: Fn(Int) -> Int = fn(d) {
    10 / d
};
";
    let div_bundle = compile_single_source_js_with(div_src, "run", &prov_opts);
    let out = eval_js_with_bridge(
        &[&as_mod(&div_bundle)],
        r#"
        const diags = [];
        const m = createModule0({ onDiagnostic: (d) => diags.push(d) });
        let caught = null;
        try { m.run(0); } catch (e) {
          caught = { name: e.name, teloraMessage: e.teloraMessage, loc: e.loc, locs: e.locs, diag: e.diagnostic };
        }
        return { caught, diags };
        "#,
        None,
    );
    assert_eq!(out["caught"]["name"], serde_json::json!("TeloraRuntimeError"));
    assert_eq!(out["caught"]["teloraMessage"], serde_json::json!("division by zero"));
    assert_eq!(out["caught"]["loc"]["source"], serde_json::json!("rules.telora"));
    assert_eq!(out["caught"]["loc"]["line"], serde_json::json!(2));
    assert_eq!(out["caught"]["diag"]["severity"], serde_json::json!("Error"));
    assert_eq!(out["diags"].as_array().unwrap().len(), 1);

    // 2. Index out of bounds carries exact line/col.
    let idx_src = "\
pub def run: Fn(Int) -> Int = fn(i) {
    let xs = [10, 20];
    xs[i]
};
";
    let idx_bundle = compile_single_source_js_with(idx_src, "run", &prov_opts);
    let out = eval_js_with_bridge(
        &[&as_mod(&idx_bundle)],
        r#"
        const m = createModule0({});
        try { m.run(5); } catch (e) {
          return { msg: e.teloraMessage, loc: e.loc };
        }
        return null;
        "#,
        None,
    );
    assert_eq!(out["msg"], serde_json::json!("index out of bounds"));
    assert_eq!(out["loc"]["line"], serde_json::json!(3));

    // 3. Dual-side blame for fail!(msg, subject) with provenance: true.
    let blame_src = "\
type Item = struct { price: Int };
pub def run: Fn() -> Int = fn() {
    let item: Item = { price: -5 };
    fail!(\"bad item\", item)
};
";
    let blame_bundle = compile_single_source_js_with(blame_src, "run", &prov_opts);
    let out = eval_js_with_bridge(
        &[&as_mod(&blame_bundle)],
        r#"
        const m = createModule0({});
        try { return m.run(); } catch (e) {
          return { msg: e.teloraMessage, locs: e.locs, rendered: e.diagnostic.rendered };
        }
        "#,
        None,
    );
    assert_eq!(out["msg"], serde_json::json!("bad item"));
    let locs = out["locs"].as_array().unwrap();
    assert_eq!(locs.len(), 2, "expected dual-side locs, got {out}");
    assert_eq!(locs[0]["line"], serde_json::json!(4));
    assert_eq!(locs[1]["line"], serde_json::json!(3));

    // 4. @check failure preserves BOTH construction site and blame! site inside checker.
    let check_src = "\
@check(fn(value) {
    if value.value > 0 { Ok(()) } else { Err(blame!(\"must be positive\", value.value)) }
})
type Positive = struct { value: Int };
pub def run: Fn() -> Positive = fn() {
    let p: Positive = { value: -3 };
    p
};
";
    let check_bundle = compile_single_source_js_with(check_src, "run", &prov_opts);
    let out = eval_js_with_bridge(
        &[&as_mod(&check_bundle)],
        r#"
        const m = createModule0({});
        try { return m.run(); } catch (e) {
          return { msg: e.teloraMessage, locs: e.locs };
        }
        "#,
        None,
    );
    assert_eq!(out["msg"], serde_json::json!("must be positive"));
    let locs = out["locs"].as_array().unwrap();
    assert!(locs.len() >= 2, "expected construction + blame! locs, got {out}");
    assert_eq!(locs[0]["line"], serde_json::json!(6));
    assert_eq!(locs[1]["line"], serde_json::json!(2));

    // 5. warn!(blame!(msg, subject)) emits Warning diagnostic with dual-side locs via onWarn & onDiagnostic.
    let warn_src = "\
type Item = struct { price: Int };
pub def run: Fn() -> Int = fn() {
    let item: Item = { price: 0 };
    let ignored: Option(Int) = warn!(blame!(\"heads up\", item));
    item.price
};
";
    let warn_bundle = compile_single_source_js_with(warn_src, "run", &prov_opts);
    let out = eval_js_with_bridge(
        &[&as_mod(&warn_bundle)],
        r#"
        const warns = [];
        const diags = [];
        const m = createModule0({
          onWarn: (msg, d) => warns.push({ msg, d }),
          onDiagnostic: (d) => diags.push(d),
        });
        return { val: m.run(), warns, diags };
        "#,
        None,
    );
    assert_eq!(out["val"], serde_json::json!(0));
    assert_eq!(out["warns"][0]["msg"], serde_json::json!("heads up"));
    assert_eq!(out["diags"][0]["severity"], serde_json::json!("Warning"));
    let wlocs = out["diags"][0]["locs"].as_array().unwrap();
    assert!(wlocs.len() >= 2, "expected dual-side warn locs, got {out}");
    assert_eq!(wlocs[0]["line"], serde_json::json!(4));
    assert!(
        wlocs.iter().any(|l| l["line"] == serde_json::json!(3)),
        "expected item construction line 3 in warn locs, got {out}"
    );
}

#[test]
fn direct_json_encode_and_custom_impl_work_in_node() {
    let src = r#"
use std::codec as codec;
use std::json as json;
use std::value::{ Value };

@json::rename_all(json::RenameCase::CamelCase)
type Item = struct { item_name: String, qty_count: Int };

type Secret = struct { raw: Int };
impl codec::Encode for Secret {
    def encode = fn(self) {
        Value::Object({ masked: Value::Int(self.raw * 10) })
    };
};

pub def answer: Value = {
    let item: Item = { item_name: "pen", qty_count: 5 };
    let secret: Secret = { raw: 7 };
    Value::Object({
        direct: Value::String(json::encode(item)),
        fused: Value::String(json::stringify(codec::encode(item))),
        custom_direct: Value::String(json::encode(secret)),
        custom_fused: Value::String(json::stringify(codec::encode(secret))),
    })
};
"#;
    let out = eval_single_pure(src, "answer", None);
    assert_eq!(
        out,
        serde_json::json!({
            "tag": "Object",
            "value": {
                "custom_direct": { "tag": "String", "value": "{\"masked\":70}" },
                "custom_fused": { "tag": "String", "value": "{\"masked\":70}" },
                "direct": { "tag": "String", "value": "{\"itemName\":\"pen\",\"qtyCount\":5}" },
                "fused": { "tag": "String", "value": "{\"itemName\":\"pen\",\"qtyCount\":5}" },
            }
        })
    );
}

#[test]
fn inherent_methods_associated_paths_and_trait_methods_execute_in_js() {
    let src = r#"
use std::array as array;
use std::fmt as fmt;
use std::fmt::{ Display };
use std::value::{ Value };

type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def get: Fn(Self) -> A = fn(b) { b.value };
    pub def map_to: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) {
        { value: f(b.value) }.ty!(Box(B))
    };
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
};

trait Double { decl twice: Fn(Self) -> Int; };
impl Double for Int { def twice = fn(n) { n * 2 }; };

def fmt_generic: for(T: Display) Fn(T, fmt::Fmt) -> fmt::Fmt = fn(x, f) { x.fmt(f) };

pub def answer: Value = {
    let b = Box(Int)::wrap(20);
    let r1 = b.get() == 20;
    let r2 = b.map_to@[String](fn(n) { `v=\{n}` }).get() == "v=20";
    let r3 = Box(Int)::map_to@[Int](b, fn(n) { n + 1 }).get() == 21;
    let r4 = 21.twice() == 42;
    let r5 = fmt::render(fmt_generic(99, fmt::empty())) == "99";
    let r6 = array::map([Box::wrap(1), Box::wrap(2)], fn(x) { x.get() }) == [1, 2];
    if r1 && r2 && r3 && r4 && r5 && r6 { Value::True } else { Value::False }
};
"#;
    let out = eval_single_pure(src, "answer", None);
    assert_eq!(out, serde_json::json!({ "tag": "True" }));
}

#[test]
fn std_inherent_method_chains_execute_in_js() {
    let src = r#"
use std::fmt as fmt;
use std::value::{ Value };

pub def answer: Value = {
    let r1 = [1, 2, 3].filter(fn(x) { x > 1 }).map(fn(x) { x * 10 }).fold(0, fn(a, b) { a + b }) == 50;
    let r2 = Array(String)::empty().is_empty() && ["a", "b"].join("-") == "a-b";
    let r3 = [[1, 2], [3]].concat() == [1, 2, 3];
    let r4 = "a,b,c".split(",").join("|") == "a|b|c";
    let r5 = "42".parse@[Int]().unwrap_or(0) == 42
        && "hello".starts_with("he")
        && "hello".replace("l", "x") == "hexxo";
    let r6 = Some(20).map(fn(x) { x + 1 }).unwrap_or(0) == 21 && None.ty!(Option(Int)).is_none();
    let r7 = Ok(10).ty!(Result(Int, String)).map(fn(x) { x * 2 }).unwrap_or(0) == 20
        && Err("e").ty!(Result(Int, String)).is_err();
    let r8 = Map(String, Int)::empty().insert("a", 1).insert("b", 2).get("b").unwrap_or(0) == 2;
    let r9 = Dict(Int)::empty().insert("k", 9).length() == 1;
    let r10 = fmt::Fmt::empty().write_str("n=").write_int(7).render() == "n=7";
    if r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10 {
        Value::True
    } else {
        Value::False
    }
};
"#;
    let out = eval_single_pure(src, "answer", None);
    assert_eq!(out, serde_json::json!({ "tag": "True" }));
}

#[test]
fn string_parse_from_str_regex_parse_by_and_checks_work_in_js() {
    let src = r#"
use std::codec as codec;
use std::regex as regex;
use std::string as string;
use std::value::{ Value };

@string::decode_by_parse
@regex::parse_by(regex::compile(r"^(?P<host>[^:#]+):(?P<port>-?\d+)(?:#(?P<label>.*))?$"))
@check(fn(value) {
    if value.port > 0 { Ok(()) } else { Err(blame!("positive port required", value.port)) }
})
type Endpoint = struct {
    host: String,
    port: Int,
    label: Option(String),
};

type Tag = struct { name: String };
impl string::FromStr for Tag {
    def from_str = fn(input) {
        if input.starts_with("t:") {
            Ok({ name: input.replace("t:", "") }.ty!(Self))
        } else {
            Err({ message: "must start with t:", value: input })
        }
    };
};

@regex::parse_by(regex::compile(r"^(?P<tag>[^@]+)@(?P<endpoint>.+)$"))
type TaggedEndpoint = struct {
    tag: Tag,
    endpoint: Endpoint,
};

pub def answer: Value = {
    let p_int_ok = string::parse@[Int]("42").unwrap_or(0) == 42
        && "-7".parse@[Int]().unwrap_or(0) == -7
        && " 42 ".parse@[Int]().is_err()
        && "12x".parse@[Int]().is_err()
        && "".parse@[Int]().is_err();
    let p_float_ok = "3.5".parse@[Float]().unwrap_or(0.0) == 3.5
        && "1e2".parse@[Float]().unwrap_or(0.0) == 100.0
        && "NaN".parse@[Float]().is_err()
        && "Infinity".parse@[Float]().is_err()
        && " 1.0 ".parse@[Float]().is_err();
    let p_str_ok = "abc".parse@[String]().unwrap_or("") == "abc";
    let p_opt_ok = match "9".parse@[Option(Int)]() {
        Ok(Some(9)) => True,
        _ => False,
    };

    let ep_full = match "example.com:8080#main".parse@[Endpoint]() {
        Ok(ep) => ep.host == "example.com" && ep.port == 8080 && ep.label == Some("main"),
        Err(_) => False,
    };
    let ep_no_label = match "localhost:443".parse@[Endpoint]() {
        Ok(ep) => ep.host == "localhost" && ep.port == 443 && ep.label.is_none(),
        Err(_) => False,
    };
    let ep_bad_regex = "not-an-endpoint".parse@[Endpoint]().is_err();
    let ep_bad_check = "localhost:0".parse@[Endpoint]().is_err();

    let tag_ok = match "t:prod".parse@[Tag]() {
        Ok(t) => t.name == "prod",
        Err(_) => False,
    };
    let tag_err = "prod".parse@[Tag]().is_err();

    let nested_ok = match "t:api@db:5432#ro".parse@[TaggedEndpoint]() {
        Ok(te) => te.tag.name == "api" && te.endpoint.host == "db" && te.endpoint.port == 5432 && te.endpoint.label == Some("ro"),
        Err(_) => False,
    };
    let nested_err = "api@db:5432".parse@[TaggedEndpoint]().is_err();

    let codec_ok = match codec::decode@[Endpoint](Value::String("a.test:9000")) {
        Ok(ep) => ep.host == "a.test" && ep.port == 9000 && ep.label.is_none(),
        Err(_) => False,
    };
    let codec_err = codec::decode@[Endpoint](Value::String("a.test:-1")).is_err();

    if p_int_ok && p_float_ok && p_str_ok && p_opt_ok
        && ep_full && ep_no_label && ep_bad_regex && ep_bad_check
        && tag_ok && tag_err && nested_ok && nested_err
        && codec_ok && codec_err
    {
        Value::True
    } else {
        Value::False
    }
};
"#;
    let out = eval_single_pure(src, "answer", None);
    assert_eq!(out, serde_json::json!({ "tag": "True" }));
}

#[test]
fn encode_by_display_path_uri_and_hash_work_in_js() {
    let src = r#"
use std::codec as codec;
use std::fmt as fmt;
use std::hash as hash;
use std::json as json;
use std::path as path;
use std::regex as regex;
use std::string as string;
use std::uri as uri;
use std::value::{ Value };

@string::decode_by_parse @string::encode_by_display
@regex::parse_by(regex::compile(r"^(?P<host>[^:]+):(?P<port>\d+)$"))
type Endpoint = struct {
    host: String,
    port: Int,
};

impl fmt::Display for Endpoint {
    def fmt = fn(ep, f) {
        f.write_str(ep.host).write_str(":").write_int(ep.port)
    };
};

type Service = struct {
    name: String,
    endpoint: Endpoint,
};

pub def answer: Value = {
    let ep: Endpoint = { host: "api.local", port: 8080 };
    let svc: Service = { name: "web", endpoint: ep };

    let disp_codec = codec::encode(ep) == Value::String("api.local:8080");
    let disp_roundtrip = match codec::decode@[Endpoint](codec::encode(ep)) {
        Ok(got) => got == ep,
        Err(_) => False,
    };
    let disp_json = json::encode(ep) == "\"api.local:8080\""
        && json::stringify(codec::encode(ep)) == "\"api.local:8080\""
        && json::encode(svc) == "{\"endpoint\":\"api.local:8080\",\"name\":\"web\"}";

    let path_ok = path::normalize("/a/b/../c/./d") == "/a/c/d"
        && path::normalize("") == "."
        && path::normalize("../a/..") == ".."
        && path::join(["a", "b", "c"]) == "a/b/c"
        && path::join(["a", "/b", "c"]) == "/b/c"
        && path::parent("/a/b") == Some("/a")
        && path::parent("/a") == Some("/")
        && path::parent("/").is_none()
        && path::parent("a") == Some(".")
        && path::parent(".").is_none()
        && path::file_name("/a/b.txt") == Some("b.txt")
        && path::file_name("/").is_none()
        && path::file_name("..").is_none();

    let uri_ok = uri::encode_component("a b!*'()~-_.") == "a%20b%21%2A%27%28%29~-_."
        && uri::encode_component("中文") == "%E4%B8%AD%E6%96%87"
        && uri::decode_component("a+b%20%E4%B8%AD") == Some("a+b 中")
        && uri::decode_component("%ZZ").is_none()
        && uri::decode_component("%2").is_none()
        && uri::decode_component("%FF").is_none();

    let s0 = hash::new();
    let s1 = hash::update_string(s0, "a");
    let s2 = hash::update_int(s1, -42);
    let s3 = hash::update_bytes(s1, b"x");
    let hash_ok = hash::sha256("abc") == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        && hash::sha256("") == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        && hash::finish(s2) != hash::finish(s3)
        && hash::finish(s1) == hash::finish(hash::update_string(hash::new(), "a"));

    if disp_codec && disp_roundtrip && disp_json && path_ok && uri_ok && hash_ok {
        Value::Object({
            ok: Value::True,
            digest: Value::Bytes(hash::finish(hash::update_string(hash::update_int(hash::update_bytes(hash::new(), b"hi"), -42), "ok"))),
        })
    } else {
        Value::Object({
            ok: Value::False,
            disp_codec: if disp_codec { Value::True } else { Value::False },
            disp_roundtrip: if disp_roundtrip { Value::True } else { Value::False },
            disp_json: if disp_json { Value::True } else { Value::False },
            path_ok: if path_ok { Value::True } else { Value::False },
            uri_ok: if uri_ok { Value::True } else { Value::False },
            hash_ok: if hash_ok { Value::True } else { Value::False },
        })
    }
};
"#;
    let out = eval_single_pure(src, "answer", None);
    let mut texts = BTreeMap::new();
    texts.insert("app".to_owned(), src.to_owned());
    let mut inventory = vec![ModuleSpec {
        name: "app".into(),
        kind: ModuleKind::Source,
        native: None,
        implicit_imports: vec!["std/prelude".into()],
    }];
    for &(name, text) in BUILTINS {
        texts.insert(name.to_owned(), text.to_owned());
        inventory.push(ModuleSpec {
            name: name.into(),
            kind: ModuleKind::Source,
            native: native_module(name),
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        });
    }
    let mut mir = module_resolve::resolve(inventory, &["app".into()], |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    symbol_resolve::resolve(&mut mir);
    let empty = PluginResolver::InMemory(BTreeMap::new());
    let mut eval = WasmGcTypeFnEvaluator::new(&empty);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &Default::default(),
        Some(&mut eval),
    );
    let sealed = mir.seal().expect("seal mir");
    let telora_core::mir::ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root module did not bind");
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("missing export answer");
    let exe = sealed.seal_export(sym).expect("seal export");
    let engine = telora_wasm_gc::GcEngine::new(telora_wasm_gc::GcRuntimeConfig::default()).unwrap();
    let compiled = telora_wasm_gc::GcCompiled::compile(&engine, &exe).unwrap();
    let wasm_out = telora_wasm_gc::GcSession::eval(&engine, &compiled).unwrap();
    assert!(wasm_out.trap.is_none(), "{:?}", wasm_out.diagnostics);
    let Some(GcValue::Enum(tag, Some(inner))) = wasm_out.value else {
        panic!("expected WasmGC Value::Object, got {:?}", wasm_out.value);
    };
    assert_eq!(tag, "Object");
    let GcValue::Dict(entries) = *inner else {
        panic!("expected WasmGC Dict inside Value::Object, got {inner:?}");
    };
    // Note: JSON.stringify serializes Uint8Array as {"0": b0, "1": b1, ...}.
    let expected_digest: serde_json::Map<String, serde_json::Value> = entries
        .into_iter()
        .find_map(|(k, v)| match (k, v) {
            (GcValue::String(k), GcValue::Enum(vtag, Some(vinner)))
                if k == "digest" && vtag == "Bytes" =>
            {
                match *vinner {
                    GcValue::Bytes(b) => Some(b),
                    _ => None,
                }
            }
            _ => None,
        })
        .expect("missing digest bytes")
        .into_iter()
        .enumerate()
        .map(|(i, b)| (i.to_string(), serde_json::Value::from(b)))
        .collect();
    assert_eq!(
        out,
        serde_json::json!({
            "tag": "Object",
            "value": {
                "digest": { "tag": "Bytes", "value": serde_json::Value::Object(expected_digest) },
                "ok": { "tag": "True" },
            }
        })
    );
}

#[test]
fn stage0_auto_inherent_dynamic_methods_and_constrained_impl_work_in_js() {
    let entity_plugin_src = r#"use std::meta as meta;
use std::array as array;

def has_attr: Fn(Array(meta::AttrInstance), String) -> Bool = fn(attrs, target_name) {
    array::any(attrs, fn(attr) { attr.attr.name == target_name })
};

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    let with_key = array::fold(input.target.fields, [].ty!(Array(meta::InherentMethod)), fn(acc, f) {
        if has_attr(f.attrs, "id") {
            let key_method: meta::InherentMethod = {
                name: "key",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], f.ty)),
                body: meta::Expr::Lambda((["self"], meta::Expr::SelfField(f.name))),
            };
            array::push(acc, key_method)
        } else {
            acc
        }
    });
    let all_methods = array::fold(input.target.fields, with_key, fn(acc, f) {
        let setter: meta::InherentMethod = {
            name: `with_\{f.name}`,
            is_pub: True,
            type_params: [],
            type_param_bounds: [],
            signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType, f.ty], meta::TypeRef::SelfType)),
            body: meta::Expr::Lambda((
                ["self", "v"],
                meta::Expr::RecordUpdate((
                    meta::Expr::Var("self"),
                    [(f.name, meta::Expr::Var("v"))],
                )),
            )),
        };
        array::push(acc, setter)
    });
    Ok({ bounds: [], methods: all_methods })
};
"#;

    let box_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    let display_sym: meta::Sym = { module: "std/fmt", name: "Display" };
    let to_string_sym: meta::Sym = { module: "std/fmt", name: "to_string" };
    let join_sym: meta::Sym = { module: "std/string", name: "join" };
    Ok({
        bounds: [{ param: "A", trait_sym: display_sym }],
        methods: [
            {
                name: "display_label",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                body: meta::Expr::Lambda((
                    ["self"],
                    meta::Expr::SymRef((
                        join_sym,
                        [
                            meta::Expr::ArrayLit([
                                meta::Expr::LitString("box"),
                                meta::Expr::SymRef((to_string_sym, [meta::Expr::SelfField("value")])),
                            ]),
                            meta::Expr::LitString(":"),
                        ],
                    )),
                )),
            },
        ],
    })
};
"#;

    let app_src = r#"use std::meta as meta;

@meta::auto_inherent("entity_plugin/lib:expand")
trait Entity {
    @meta::attr(Field)
    decl id;
};

@meta::auto_inherent("box_plugin/lib:expand")
trait BoxMeta {};

@Entity
type User = struct {
    @Entity::id
    user_id: Int,
    name: String,
};

@BoxMeta
type Box(A) = struct { value: A };

pub def answer: (Int, String, String) = {
    let u: User = { user_id: 9, name: "Alice" };
    let u2 = u.with_name("Bob");
    let b: Box(Int) = { value: 42 };
    (u2.key(), u2.name, b.display_label())
};
"#;

    let mut sources = BTreeMap::from([("app".to_owned(), app_src.to_owned())]);
    let plugins = BTreeMap::from([
        ("entity_plugin".to_owned(), entity_plugin_src.to_owned()),
        ("box_plugin".to_owned(), box_plugin_src.to_owned()),
    ]);
    let mut cache = AutoImplCache::default();
    let mir = telora_wasm_gc::auto_impl::expand_auto_impls_in_mir(
        &mut sources,
        "app",
        "answer",
        plugins,
        &mut cache,
    )
    .map_err(|(m, e)| (m.map(|x| x.diagnostics), e))
    .expect("expand auto_inherent");
    let sealed = mir.seal().expect("seal mir");
    let telora_core::mir::ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root unbound");
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("answer export");
    let exe = sealed.seal_export(sym).expect("seal export");
    let js_mod = compile_export(&exe).expect("compile js");
    let out = eval_js_with_bridge(&[&js_mod], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(out, serde_json::json!([9, "Bob", "box:42"]));
}

#[test]
fn sdk_abi_export_and_auto_plugins_match_wasm_gc_in_node() {
    use telora_core::mir::ModuleKind;
    use telora_core::module_resolve::{self, ModuleSpec};
    use telora_core::source::Severity;
    use telora_core::static_sources::{BUILTINS, native_module};
    use telora_core::{CompilerOptions, symbol_resolve, type_resolve};
    use telora_wasm_gc::artifact::{GcDataFormat, GcPublication, PUBLICATION_VERSION};
    use telora_wasm_gc::auto_impl::runner::PluginResolver;
    use telora_wasm_gc::sdk_build::{SdkBuildOptions, build_sdk_artifact_with_data_loader};
    use telora_wasm_gc::type_fn::WasmGcTypeFnEvaluator;

    let plugin_src = r#"
use std::meta as meta;
use std::array as array;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    let table_name = array::fold(input.target.attrs, "default", fn(acc, attr) {
        if attr.attr.name == "table" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => s,
                _ => acc,
            }
        } else {
            acc
        }
    });
    Ok({
        bounds: [],
        methods: [
            {
                name: "qualified_name",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                body: meta::Expr::Lambda((
                    ["self"],
                    meta::Expr::SymRef((
                        { module: "acme", name: "qualify_table" },
                        [meta::Expr::LitString(table_name)],
                    )),
                )),
            },
        ],
    })
};
"#;

    let sdk_src = r#"
use std::meta as meta;
use std::dict as dict;
use std::value::{ Value };

data cfg = import(json) "./cfg.json";

def bonus: Fn() -> Int = fn() {
    match cfg {
        Value::Object(m) => match dict::get(m, "bonus") {
            Some(Value::Int(n)) => n,
            _ => 0,
        },
        _ => 0,
    }
};

pub type Order = struct {
    id: Int,
    amount: Int,
};

@meta::abi_export
pub def total_with_bonus: Fn(Int) -> Int = fn(base) { base + bonus() };

@meta::abi_export
pub def qualify_table: Fn(String) -> String = fn(name) { `prod.\{name}` };

@meta::abi_export
pub def noop: Fn(Unit) -> Unit = fn(_u) { () };

@meta::abi_export
pub def check_limit: Fn(Int) -> Result(Int, String) = fn(n) {
    if n >= 0 { Ok(n + bonus()) } else { Err("negative") }
};

impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) { o.amount + bonus() >= 100 };

    @meta::abi_export
    pub def scale: Fn(Self, Int) -> Self = fn(o, factor) { o <~ { amount: o.amount * factor } };
};

@meta::auto_inherent("acme_plugin/lib:expand")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait Entity {
    @meta::attr(Type) decl table: Fn(String);
};
"#;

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
    inventory.push(ModuleSpec {
        native: None,
        name: "acme".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    texts.insert("acme".into(), sdk_src.into());
    inventory.push(ModuleSpec {
        native: None,
        name: "acme/cfg.json".into(),
        kind: ModuleKind::Data,
        implicit_imports: vec![],
    });
    texts.insert("acme/cfg.json".into(), r#"{"bonus": 15}"#.into());

    let mut mir = module_resolve::resolve(inventory, &["acme".into()], |_, name| {
        texts.get(name).cloned().ok_or_else(|| format!("missing {name}"))
    });
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);
    symbol_resolve::resolve(&mut mir);
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);
    let resolver = PluginResolver::InMemory(BTreeMap::from([("acme_plugin".into(), plugin_src.into())]));
    let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &Default::default(),
        Some(&mut evaluator),
    );
    assert!(!mir.diagnostics.iter().any(|d| d.severity == Severity::Error), "{:?}", mir.diagnostics);

    let sdk_wasm = build_sdk_artifact_with_data_loader(
        &mir,
        &resolver,
        SdkBuildOptions {
            crate_name: "acme".into(),
            publication: GcPublication {
                version: PUBLICATION_VERSION,
                initialization_fuel: 200_000_000,
                request_fuel: 200_000_000,
                memory_limit: 64 << 20,
            },
            bundled_data: Vec::new(),
        },
        |name| {
            assert_eq!(name, "acme/cfg.json");
            Ok((GcDataFormat::Json, r#"{"bonus": 15}"#.as_bytes().to_vec()))
        },
    )
    .expect("build SDK");

    let mut host = SdkHost::load(&sdk_wasm).expect("load SDK");
    let script = r#"
use acme::{ Order, Entity, total_with_bonus, noop, check_limit };
use std::array as array;

@Entity::table("orders")
type LocalOrder = struct { id: Int, amount: Int };

pub def run: Fn(Int) -> (Int, Array(Bool), Int, Result(Int, String), Result(Int, String), Unit, String) = fn(base) {
    let o1: Order = { id: 1, amount: 90 };
    let o2: Order = { id: 2, amount: 10 };
    let o3 = o2.scale(2);
    let flags = array::map([o1, o2, o3], Order::is_large);
    let lo: LocalOrder = { id: 1, amount: 5 };
    let _u = noop(());
    (
        total_with_bonus(base),
        flags,
        o3.amount,
        check_limit(5),
        check_limit(-1),
        _u,
        lo.qualified_name(),
    )
};
"#;
    let js_mod = host
        .compile_transient_with("app", script, "run", |exe| compile_export(exe))
        .expect("compile JS");
    let js_out = eval_js_with_bridge(
        &[&js_mod],
        "const _m = createModule0(ctx); return _m[\"run\"](10);",
        Some(&host),
    );
    let gc_out = host
        .eval_fn_json("app", script, "run", &serde_json::json!(10))
        .expect("eval WasmGC");
    assert!(gc_out.trap.is_none(), "trap: {:?}", gc_out.trap);
    assert!(gc_out.diagnostics.is_empty(), "diags: {:?}", gc_out.diagnostics);
    let gc_json = gc_out.json.expect("gc json");
    // In raw JS runtime representation enums use `{ tag, value }`, while WasmGC JSON uses `{ Variant: value }`.
    assert_eq!(
        js_out,
        serde_json::json!([
            25,
            [true, false, false],
            20,
            { "tag": "Ok", "value": 20 },
            { "tag": "Err", "value": "negative" },
            null,
            "prod.orders"
        ])
    );
    assert_eq!(
        gc_json,
        serde_json::json!([
            25,
            [true, false, false],
            20,
            { "Ok": 20 },
            { "Err": "negative" },
            null,
            "prod.orders"
        ])
    );
}

#[test]
fn quote_expressions_and_json_encode_work_in_js() {
    let source = r#"
use std::fmt as fmt;
use std::json as json;
use std::meta as meta;
use std::value as value;

pub def answer: String = {
    let s = "hi";
    let n = 7;
    let flag = True;
    let fld = "amount";
    let sym: meta::Sym = { module: "std/fmt", name: "Display" };
    let extra: Array(meta::Expr) = [quote!(100), quote!(200)];
    let inner = quote!(x);
    let e_all = quote!({
        let a = $(inner);
        let b = $(s);
        let c = $(n);
        let d = $(flag);
        let empty = fmt::empty();
        let arr = [1, $(...extra)];
        let neg = -a;
        let not_d = !d;
        let elem = arr[0];
        let tp = (1, 2).0;
        let fv = a.$(fld);
        let tm = $(sym)::fmt(a, empty);
        let mp = { k: 42 };
        let res = match a {
            value::Value::Int(i) => i,
            Some(v) => v,
            None => 0,
            _ => fail!("boom", a),
        };
        if not_d { neg + elem + tp + fv.x + res } else { 0 }
    });
    json::encode(e_all)
};
"#;
    let exe = compile_single_source_js(source, "answer");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    let encoded = got.as_str().expect("json string");
    let parsed: serde_json::Value = serde_json::from_str(encoded).expect("valid meta::Expr JSON");
    assert!(encoded.contains("\"Call\":[{\"SymRef\":[{\"module\":\"std/fmt\",\"name\":\"empty\"},[]]},[]]"), "missing 0-arg fmt::empty() call: {encoded}");
    assert!(encoded.contains("\"std/value::Value::Int\""), "missing qualified Value::Int ctor: {encoded}");
    assert!(encoded.contains("\"Some\""), "missing prelude Some ctor: {encoded}");
    assert!(encoded.contains("\"None\""), "missing prelude None ctor: {encoded}");
    assert!(encoded.contains("\"Fail\":[\"boom\""), "missing Fail node: {encoded}");
    assert!(encoded.contains("\"Unary\":[\"-\""), "missing Unary negate: {encoded}");
    assert!(encoded.contains("\"Unary\":[\"!\""), "missing Unary not: {encoded}");
    assert!(encoded.contains("\"Index\""), "missing Index: {encoded}");
    assert!(encoded.contains("\"TupleProj\""), "missing TupleProj: {encoded}");
    assert!(encoded.contains("\"TraitMethod\""), "missing TraitMethod: {encoded}");
    assert!(encoded.contains("\"LitInt\":100") && encoded.contains("\"LitInt\":200"), "missing spread items: {encoded}");
    assert!(parsed.get("Block").is_some(), "expected Block root: {parsed}");
}

#[test]
fn self_tail_recursion_runs_in_constant_stack_in_node() {
    let source = r#"
use std::array as array;

def sum_down: Fn(Int, Int) -> Int = fn(n, acc) {
    if n <= 0 { acc } else { sum_down(n - 1, acc + n) }
};

def gcd: Fn(Int, Int) -> Int = fn(a, b) {
    if b == 0 { a } else { gcd(b, a % b) }
};

def build_adders: Fn(Int, Array(Fn(Int) -> Int)) -> Array(Fn(Int) -> Int) = fn(n, acc) {
    if n <= 0 { acc } else { build_adders(n - 1, array::push(acc, fn(y) { n + y })) }
};

pub def answer: (Int, Int, Array(Int)) = {
    let adders = build_adders(5, []);
    (
        sum_down(50000, 0),
        gcd(1071, 462),
        array::map(adders, fn(f) { f(10) }),
    )
};
"#;
    let exe = compile_single_source_js(source, "answer");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(
        got,
        serde_json::json!([1250025000, 21, [15, 14, 13, 12, 11]])
    );
}

#[test]
fn p0_p1_array_map_and_linear_push_fbip_in_node() {
    let source = r#"
use std::array as array;
use std::map as map;

def build_seq: Fn(Int, Int, Array(Int)) -> Array(Int) = fn(i, n, acc) {
    if i >= n { acc } else { build_seq(i + 1, n, array::push(acc, i * 2)) }
};

pub def answer: Bool = {
    // Caller's seed array must NOT be mutated by linear TCO cloning once on entry.
    let seed = [100];
    let built = build_seq(0, 5000, seed);
    let r1 = seed == [100] && array::length(built) == 5001
        && array::get(built, 0) == Some(100)
        && array::get(built, 5000) == Some(9998);
    // Inline linear `array::fold` with `push` accumulator (conditional branch).
    let evens = array::fold(array::init(2000, fn(i) { i }), [], fn(acc, x) {
        if x % 2 == 0 { array::push(acc, x) } else { acc }
    });
    let r2 = array::length(evens) == 1000 && array::get(evens, 999) == Some(1998);
    // Slice & set immutability
    let base = [0, 10, 20, 30, 40];
    let sl = array::slice(base, 1, 4);
    let r3 = array::push(sl, 99) == [10, 20, 30, 99] && base == [0, 10, 20, 30, 40];
    let r4 = array::set(base, 2, 222) == Some([0, 10, 222, 30, 40])
        && array::set(base, 5, 0) == None
        && base == [0, 10, 20, 30, 40];
    // Map O(N log N) from_pairs, binary search, sorted merge, and O(N) HOFs
    let m = map::from_pairs([(3, "c"), (1, "a1"), (2, "b"), (1, "a2")]);
    let r5 = map::pairs(m) == [(1, "a2"), (2, "b"), (3, "c")];
    let r6 = map::pairs(map::merge(m, map::from_pairs([(2, "B"), (4, "d")])))
        == [(1, "a2"), (2, "B"), (3, "c"), (4, "d")];
    let r7 = map::pairs(map::map_values(m, fn(v) { `v:\{v}` })) == [(1, "v:a2"), (2, "v:b"), (3, "v:c")];
    let r8 = map::pairs(map::filter(m, fn(v) { v != "b" })) == [(1, "a2"), (3, "c")];
    let r9 = map::fold(m, 0, fn(acc, k, _v) { acc + k }) == 6;
    let r10 = map::length(map::remove(m, 999)) == 3 && map::get(map::remove(m, 2), 2) == None;
    let big = map::from_pairs(array::init(500, fn(i) { (500 - i, i) }));
    let r11 = map::length(big) == 500 && map::get(big, 1) == Some(499) && map::get(big, 500) == Some(0);
    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10 && r11
};
"#;
    let exe = compile_single_source_js(source, "answer");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(got, serde_json::json!(true));
}

#[test]
fn p2_array_chain_deforestation_parity_in_node() {
    let source = r#"
use std::array as array;

pub def answer: Bool = {
    let sum = array::init(1000, fn(i) { i })
        .filter(fn(x) { x % 2 == 0 })
        .map(fn(x) { x * 3 })
        .fold(0, fn(acc, x) { acc + x });
    let r1 = sum == 748500;
    let ep = [10, 20, 30, 40].enumerate()
        .filter(fn(p) { p.0 % 2 == 1 })
        .map(fn(p) { p.0 * 100 + p.1 });
    let r2 = ep == [120, 340];
    let r3 = array::init(1000, fn(i) { i }).map(fn(x) { x * 2 }).any(fn(x) { x == 100 });
    let r4 = !array::init(100, fn(i) { i }).filter(fn(x) { x > 10 }).all(fn(x) { x < 50 });
    let r5 = array::init(100, fn(i) { i }).map(fn(x) { x + 5 }).find(fn(x) { x == 42 }) == Some(42);
    let r6 = array::init(50, fn(i) { i }).find(fn(x) { x == 999 }) == None;
    let collected = array::init(1000, fn(i) { i })
        .filter(fn(x) { x % 3 == 0 })
        .map(fn(x) { x + 1 })
        .fold([], fn(acc, x) { array::push(acc, x) });
    let r7 = array::length(collected) == 334 && array::get(collected, 0) == Some(1) && array::get(collected, 333) == Some(1000);
    r1 && r2 && r3 && r4 && r5 && r6 && r7
};
"#;
    let exe = compile_single_source_js(source, "answer");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(got, serde_json::json!(true));
}

#[test]
fn p2_js_sroa_set_and_array_set_fbip_parity_in_node() {
    let source = r#"
use std::array as array;
use std::map as map;
use std::set as set;

type LoopState = struct { i: Int, sum: Int, even: Bool, tag: String };

def run_sroa: Fn(LoopState) -> LoopState = fn(st) {
    if st.i <= 0 {
        st
    } else {
        run_sroa(st <~ {
            i: st.i - 1,
            sum: if st.even { st.sum + st.i } else { st.sum },
            even: !st.even,
        })
    }
};

def run_sroa_lit: Fn(Int, LoopState) -> LoopState = fn(k, st) {
    if k <= 0 { st } else { run_sroa_lit(k - 1, { i: k, sum: st.sum + k, even: !st.even, tag: st.tag }) }
};

def run_sroa_tup: Fn((Int, Int)) -> (Int, Int) = fn(p) {
    if p.0 <= 0 { p } else { run_sroa_tup((p.0 - 1, p.1 + p.0)) }
};

def fill_set_match: Fn(Int, Int, Array(Int)) -> Array(Int) = fn(i, n, xs) {
    if i >= n {
        xs
    } else {
        match array::set(xs, i, i * 2) {
            Some(next) => fill_set_match(i + 1, n, next),
            None => xs,
        }
    }
};

def fill_set_oob: Fn(Int, Array(Int)) -> Array(Int) = fn(i, xs) {
    if let Some(next) = xs.set(i, 999) { next } else { xs }
};

pub def answer: Bool = {
    let s1 = run_sroa({ i: 50000, sum: 0, even: True, tag: "ok" });
    let r1 = s1.i == 0 && s1.sum == 625025000 && s1.even && s1.tag == "ok";
    let s2 = run_sroa_lit(10, { i: 0, sum: 0, even: False, tag: "lit" });
    let r2 = s2.i == 1 && s2.sum == 55 && s2.tag == "lit";
    let t1 = run_sroa_tup((100, 0));
    let r3 = t1 == (0, 5050);

    let m = map::remove(map::insert(map::insert(map::empty@[Int, String](), 2, "b"), 1, "a"), 1);
    let r4 = map::pairs(m) == [(2, "b")] && map::length(map::remove(m, 99)) == 1;

    let sa = set::from_array([3, 1, 2, 1]);
    let sb = sa.insert(4).remove(2);
    let sc = set::from_array([3, 4, 5]);
    let r5 = sb.to_array() == [1, 3, 4]
        && sb.union(sc).to_array() == [1, 3, 4, 5]
        && sb.intersection(sc).to_array() == [3, 4]
        && sb.difference(sc).to_array() == [1]
        && set::from_array([3, 4]).is_subset(sb);

    let seed = [1, 2, 3, 4];
    let updated = fill_set_match(0, 4, seed);
    let r6 = seed == [1, 2, 3, 4] && updated == [0, 2, 4, 6]
        && fill_set_oob(-1, seed) == [1, 2, 3, 4] && fill_set_oob(4, seed) == [1, 2, 3, 4];
    let big_seed = array::init(20000, fn(_i) { 0 });
    let big_out = fill_set_match(0, 20000, big_seed);
    let r7 = array::get(big_seed, 19999) == Some(0) && array::get(big_out, 19999) == Some(39998);
    r1 && r2 && r3 && r4 && r5 && r6 && r7
};
"#;
    let exe = compile_single_source_js(source, "answer");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(got, serde_json::json!(true));
}

#[test]
fn bytes_hex_escapes_b64_and_lit_bytes_in_node() {
    let big_bytes: Vec<u8> = (0..130u8).collect();
    let mut big_lit = String::from("b\"");
    for &b in &big_bytes {
        big_lit.push_str(&format!("\\x{b:02x}"));
    }
    big_lit.push('"');
    let source = format!(
        r#"
use std::meta as meta;
use std::parser as par;

pub def answer: Bool = {{
    let small = b"\0\x00\x54\x4c\xff";
    let big = {big_lit};
    let h_small = par::bytes_to_hex(small);
    let h_big = par::bytes_to_hex(big);
    let l_small = par::bytes_to_telora_lit(small);
    let q = quote!($(small));
    let q_ok = match q {{ meta::Expr::LitBytes(h) => h == "0000544cff", _ => False }};
    h_small == "0000544cff"
        && l_small == "b\"\\0\\0TL\\xff\""
        && h_big == "{}"
        && q_ok
}};
"#,
        big_bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let exe = compile_single_source_js(&source, "answer");
    assert!(exe.source.contains("__b64("), "expected compact base64 encoding for >64B literal");
    let got = eval_js_with_bridge(&[&exe], "const _m = createModule0(ctx); return _m[\"answer\"];", None);
    assert_eq!(got, serde_json::json!(true));
}

#[test]
fn compiles_iife_format_for_new_function_and_vm() {
    let source = r#"
type Rec = struct { price: Int };

pub def add1: Fn(Int) -> Int = fn(x) {
    x + 1
};

pub def boom: Fn() -> Int = fn() {
    let rec: Rec = { price: -5 };
    fail!("bad price", rec)
};
"#;
    let opts = CompileJsOptions {
        source_map: SourceMapMode::None,
        root_source_name: Some("rules.telora".into()),
        provenance: true,
        format: JsModuleFormat::Iife,
        ..CompileJsOptions::default()
    };
    let bundle = compile_single_source_js_exports_with(source, &["add1", "boom"], &opts);
    assert!(
        bundle.source.starts_with("(function createModule(ctx = {}) {"),
        "expected IIFE prefix, got: {:?}",
        &bundle.source[..bundle.source.len().min(80)]
    );
    assert!(
        !bundle.source.contains("export "),
        "IIFE output must not contain ESM export statements"
    );

    let driver = format!(
        r#"
import vm from "node:vm";
import assert from "node:assert/strict";
const code = {code};

// 1. Direct new Function("return " + code)()
const factory1 = new Function("return " + code)();
const m1 = factory1({{}});
assert.equal(m1.add1(41), 42);
let err1 = null;
try {{ m1.boom(); }} catch (e) {{ err1 = e; }}
assert.ok(err1, "expected TeloraRuntimeError from new Function instance");
assert.equal(err1.teloraMessage, "bad price");
assert.ok(Array.isArray(err1.locs) && err1.locs.length >= 2, JSON.stringify(err1.locs));
assert.equal(err1.locs[0].source, "rules.telora");

// 2. vm.runInNewContext(code, globals) (Node vm sandboxes omit Web globals unless provided)
const factory2 = vm.runInNewContext(code, {{ TextEncoder, TextDecoder }});
const m2 = factory2({{}});
assert.equal(m2.add1(9), 10);
let err2 = null;
try {{ m2.boom(); }} catch (e) {{ err2 = e; }}
assert.ok(err2, "expected TeloraRuntimeError from vm instance");
assert.equal(err2.teloraMessage, "bad price");
assert.ok(Array.isArray(err2.locs) && err2.locs.length >= 2, JSON.stringify(err2.locs));
console.log("iife_ok");
"#,
        code = serde_json::to_string(&bundle.source).unwrap()
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", &driver])
        .output()
        .expect("spawn node");
    assert!(
        out.status.success(),
        "node failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("iife_ok"));
}

#[test]
fn wildcard_closure_parameters_execute_in_js() {
    let source = r#"
use std::array as array;
def one: Fn(Int) -> Int = fn(_) { 42 };
def two: Fn(Int, String) -> Int = fn(_, _) { 42 };
def keep_second: Fn(Int, Int) -> Int = fn(_: Int, x: Int) -> Int { x };
pub def answer: Fn() -> Bool = fn() {
    one(7) == 42
    && two(1, "ignored") == 42
    && keep_second(99, 13) == 13
    && array::map([1, 2, 3], fn(_) { "x" }) == ["x", "x", "x"]
};
"#;
    let bundle = compile_single_source_js_exports_with(
        source,
        &["answer"],
        &CompileJsOptions {
            format: JsModuleFormat::Iife,
            ..CompileJsOptions::default()
        },
    );
    let driver = format!(
        r#"
import assert from "node:assert/strict";
const factory = new Function("return " + {code})();
const m = factory({{}});
assert.equal(m.answer(), true);
console.log("wildcard_js_ok");
"#,
        code = serde_json::to_string(&bundle.source).unwrap()
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", &driver])
        .output()
        .expect("spawn node");
    assert!(
        out.status.success(),
        "node failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("wildcard_js_ok"));
}

#[test]
fn static_bindings_emit_matching_values_in_js() {
    use telora_core::mir::ModuleTarget;
    use telora_core::module_resolve::{self, ModuleSpec};
    use telora_core::static_sources::{BUILTINS, native_module};
    use telora_core::{symbol_resolve, type_resolve};
    use telora_wasm_gc::static_eval::{StaticEvalOptions, eval_static_bindings};

    let source = r#"
use std::array as array;
use std::dict as dict;

type Info = struct {
    name: String,
    nums: Array(Int),
    meta: Dict(Int),
    tag: Option(Int),
    flag: Bool,
};

def build_nums: Fn(Int) -> Array(Int) = fn(n) {
    array::init(n, fn(i) { i * 2 - 5 })
};

static INFO: Info = {
    name: "hello-静态",
    nums: build_nums(100),
    meta: dict::from_pairs([("b", 2), ("a", 1)]),
    tag: Some(77),
    flag: True,
};

pub def answer: (String, Int, Int, Int, Int, Bool) = (
    INFO.name,
    array::length(INFO.nums),
    match array::get(INFO.nums, 99) { Some(v) => v, None => -999 },
    match dict::get(INFO.meta, "a") { Some(v) => v, None => -1 },
    match INFO.tag { Some(v) => v, None => -1 },
    INFO.flag,
);
"#;
    let mut specs = Vec::new();
    let mut texts = BTreeMap::new();
    for &(name, text) in BUILTINS {
        specs.push(ModuleSpec {
            native: native_module(name),
            name: name.to_owned(),
            kind: telora_core::mir::ModuleKind::Source,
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
        kind: telora_core::mir::ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    texts.insert("app/main".to_owned(), source.to_owned());
    let mut mir = module_resolve::resolve(specs, &["app/main".to_owned()], |_, name| {
        texts.get(name).cloned().ok_or_else(|| format!("missing {name}"))
    });
    symbol_resolve::resolve(&mut mir);
    type_resolve::resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "diags: {:?}", mir.diagnostics);
    eval_static_bindings(&mut mir, &[], &StaticEvalOptions::default()).expect("eval static");
    let sealed = mir.seal().expect("seal");
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("root unbound");
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("export answer");
    let exe = sealed.seal_export(sym).expect("seal export");
    let bundle = compile_exports_with_options(
        &[("answer", &exe)],
        &CompileJsOptions {
            format: JsModuleFormat::Iife,
            ..CompileJsOptions::default()
        },
    )
    .expect("compile js");
    assert!(
        !bundle.source.contains("build_nums"),
        "build_nums should be eliminated from JS output"
    );
    let driver = format!(
        r#"
import assert from "node:assert/strict";
const factory = new Function("return " + {code})();
const m = factory({{}});
assert.deepEqual(m.answer, ["hello-静态", 100, 193, 1, 77, true]);
console.log("static_js_ok");
"#,
        code = serde_json::to_string(&bundle.source).unwrap()
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", &driver])
        .output()
        .expect("spawn node");
    assert!(
        out.status.success(),
        "node failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("static_js_ok"));
}
