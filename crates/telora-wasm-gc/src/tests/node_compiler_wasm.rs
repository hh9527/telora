//! End-to-end test driving unified `telora_host.wasm` (`telora-host-wasm`) + `telora-node.mjs`
//! inside real Node.js (v22+/24+ V8 WasmGC) covering:
//! - Step 1: Transient Telora -> JS & WasmGC -> live execution against prebuilt `sdk.wasm`
//! - Step 2: Handwritten JSON-HIR `MetaModule` -> direct MIR HIR (happy path, static DSL error span,
//!   and WasmGC runtime `fail!` DSL provenance)
//! - Step 3: Full Stage 0 (`@meta::auto_inherent`, `@meta::type_fn`, `@meta::staged_fn`,
//!   `@meta::abi_export`) via synchronous V8 WasmGC callbacks & thin JSON-bytes trampolines,
//!   plus `.wasm` size and cold/warm latency measurements.
use crate::artifact::{GcDataFormat, GcPublication, PUBLICATION_VERSION};
use crate::auto_impl::runner::PluginResolver;
use crate::sdk_build::{SdkBuildOptions, build_sdk_artifact_with_data_loader};
use crate::type_fn::WasmGcTypeFnEvaluator;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use telora_core::mir::ModuleKind;
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{CompilerOptions, symbol_resolve, type_resolve};

fn build_sdk_bytes(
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
    let mut mir = module_resolve::resolve(inventory, &[crate_name.to_owned()], |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "SDK module resolve failed: {:?}",
        mir.diagnostics
    );
    symbol_resolve::resolve(&mut mir);
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "SDK symbol resolve failed: {:?}",
        mir.diagnostics
    );
    let resolver = PluginResolver::InMemory(plugins);
    let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &Default::default(),
        Some(&mut evaluator),
    );
    assert!(
        !mir.diagnostics.iter().any(|d| d.severity == Severity::Error),
        "SDK type resolve failed: {:?}",
        mir.diagnostics
    );
    build_sdk_artifact_with_data_loader(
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
            bundled_data: Vec::new(),
        },
        |name| {
            let text = data_modules
                .get(name)
                .ok_or_else(|| format!("missing data module {name:?}"))?;
            Ok((GcDataFormat::Json, text.as_bytes().to_vec()))
        },
    )
    .expect("build SDK artifact")
}

#[test]
fn node_compiler_wasm_e2e_steps_1_2_3() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_wasm = manifest_dir.join("../../target/wasm32-unknown-unknown/release");
    let host_wasm = target_wasm.join("telora_host.wasm");
    let driver_mjs = manifest_dir.join("../telora-host-wasm/js/telora-node.mjs");

    assert!(
        host_wasm.is_file(),
        "missing {}; build with `cargo build -p telora-host-wasm --target wasm32-unknown-unknown --release`",
        host_wasm.display()
    );

    let plugin_src = r#"
use std::meta as meta;
use std::array as array;

def find_table: Fn(Array(meta::AttrInstance)) -> Result(String, meta::Diagnostic) = fn(attrs) {
    array::fold(attrs, Err({ message: "missing @Entity::table(\"...\")", loc: None }), fn(acc, attr) {
        if attr.attr.name == "table" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => Ok(s),
                _ => Err({ message: "table expects a string literal", loc: Some(attr.loc) }),
            }
        } else {
            acc
        }
    })
};

pub def expand_entity: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    match find_table(input.target.attrs) {
        Err(d) => Err(d),
        Ok(table_name) => Ok({
            bounds: [],
            methods: [
                {
                    name: "table_name",
                    is_pub: True,
                    type_params: [],
                    type_param_bounds: [],
                    signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                    body: meta::Expr::Lambda((["self"], meta::Expr::LitString(table_name))),
                },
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
        }),
    }
};
"#;

    let sdk_src = r#"
use std::array as array;
use std::meta as meta;
use std::value::{ Value };

pub type Policy = struct {
    min_amount: Int,
};

impl Policy {
    @meta::abi_export
    pub def is_strict: Fn(Self) -> Bool = fn(p) { p.min_amount >= 100 };
};

@meta::abi_export
pub def default_policy: Fn() -> Policy = fn() { { min_amount: 120 } };

@meta::abi_export
pub def qualify_table: Fn(String) -> String = fn(name) { `prod.\{name}` };

@meta::auto_inherent("acme_plugin/lib:expand_entity")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait Entity {
    @meta::attr(Type) decl table: Fn(String);
    @meta::attr(Field) decl primary_key;
};

def type_fn_pair: Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(meta::TypeEvalArg::Value(Value::String(label))) => Ok(meta::TypeData::Record([
            (label, meta::TypeData::Int),
            ("ok", meta::TypeData::Bool),
        ])),
        _ => Err({ message: "NamedFlag expects a String literal", loc: Some(input.call_loc) }),
    }
};

@meta::type_fn(type_fn_pair)
pub type NamedFlag(label) = meta::TypeFn;

def plan_score: Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic) = fn(input) {
    match array::get(input.args, 0) {
        Some(arg) => match arg.const_val {
            Some(Value::Int(weight)) => Ok({
                result_type: meta::TypeData::Int,
                plan: Value::Int(weight),
            }),
            _ => Err({ message: "weighted_score weight must be an Int literal", loc: Some(input.call_loc) }),
        },
        None => Err({ message: "weighted_score expects (weight, x)", loc: Some(input.call_loc) }),
    }
};

def rt_score: Fn(Value, Array(Value)) -> Value = fn(plan, args) {
    let w = match plan { Value::Int(n) => n, _ => 0 };
    let x = match array::get(args, 1) { Some(Value::Int(n)) => n, _ => 0 };
    Value::Int(w * x + 1)
};

@meta::staged_fn(plan_score, rt_score)
pub type weighted_score = meta::StagedFn;
"#;

    let sdk_bytes = build_sdk_bytes(
        "acme",
        BTreeMap::from([("acme".into(), sdk_src.into())]),
        BTreeMap::new(),
        BTreeMap::from([("acme_plugin".into(), plugin_src.into())]),
    );

    let dir = std::env::temp_dir().join(format!("telora-node-compiler-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sdk_path = dir.join("acme.sdk.wasm");
    std::fs::write(&sdk_path, &sdk_bytes).unwrap();

    let script = r#"
import fs from "node:fs";
import zlib from "node:zlib";
import assert from "node:assert/strict";
import { performance } from "node:perf_hooks";
import { pathToFileURL } from "node:url";

const [hostPath, sdkPath, driverPath] = process.argv.slice(2);
const { createTeloraNodeCompiler } = await import(pathToFileURL(driverPath).href);

const hostWasm = fs.readFileSync(hostPath);
const sdkWasm = fs.readFileSync(sdkPath);

const sizes = {
  host_raw: hostWasm.length,
  host_gzip: zlib.gzipSync(hostWasm).length,
  sdk_raw: sdkWasm.length,
};

const tBoot0 = performance.now();
const compiler = createTeloraNodeCompiler({ hostWasm });
const sdkSummary = compiler.loadSdk(sdkWasm);
const bootMs = performance.now() - tBoot0;

assert.equal(sdkSummary.crate_name, "acme");
assert.ok(sdkSummary.runtime_ops.length >= 4, "expected abi_export + staged_fn ops");
assert.ok(sdkSummary.stage0_plugins.length >= 1, "expected auto_inherent plugin");
assert.ok(sdkSummary.stage0_entries.length >= 2, "expected warm stage0 entries");

// =========================================================================
// Step 1: Transient Telora -> JS & WasmGC -> live execution against sdk.wasm
// =========================================================================
const step1Src = `
use acme::{ Policy, default_policy };

pub def answer: (Int, Bool) = {
    let p: Policy = default_policy();
    (p.min_amount, p.is_strict())
};
`;
const tS1Js0 = performance.now();
const s1Js = compiler.compileTeloraToJs({ root_module: "s1_app", source: step1Src });
const s1JsCompileMs = performance.now() - tS1Js0;
assert.equal(s1Js.ok, true, JSON.stringify(s1Js));
const s1JsVal = await compiler.runJs(s1Js.js);
assert.deepEqual(s1JsVal, [120, true]);

const tS1Wasm0 = performance.now();
const s1Wasm = compiler.compileTeloraToWasm({ root_module: "s1_app", source: step1Src });
const s1WasmCompileMs = performance.now() - tS1Wasm0;
assert.equal(s1Wasm.ok, true, JSON.stringify(s1Wasm));
const tS1Run0 = performance.now();
const s1WasmExec = compiler.runWasmEvalJson(s1Wasm.wasm, s1Wasm.manifest);
const s1WasmExecMs = performance.now() - tS1Run0;
assert.equal(s1WasmExec.ok, true, JSON.stringify(s1WasmExec));
assert.deepEqual(s1WasmExec.value, [120, true]);

// =========================================================================
// Step 2: Handwritten JSON-HIR MetaModule -> direct MIR HIR (zero Telora text)
// =========================================================================
const dslOk = "rule price_check\n  bonus = 10\n  target = acme.default_policy()\n";
const bonusStart = dslOk.indexOf("10");
const metaOk = {
  defs: [
    {
      name: "answer",
      is_pub: true,
      ty: { Tuple: ["Int", "Bool"] },
      body: {
        Let: [
          "p",
          { Call: [{ SymRef: [{ module: "acme", name: "default_policy" }, []] }, []] },
          {
            TupleLit: [
              {
                Binary: [
                  "+",
                  { FieldAccess: [{ Var: "p" }, "min_amount"] },
                  {
                    Spanned: [
                      { source: "pricing.dsl", start: bonusStart, end: bonusStart + 2 },
                      { LitInt: 10 },
                    ],
                  },
                ],
              },
              { MethodCall: [{ Var: "p" }, "is_strict", []] },
            ],
          },
        ],
      },
    },
  ],
};

const s2Js = compiler.compileMetaModuleToJs({
  root_module: "dsl_ok",
  dsl_source_name: "pricing.dsl",
  dsl_source: dslOk,
  meta_module: metaOk,
});
assert.equal(s2Js.ok, true, JSON.stringify(s2Js));
assert.deepEqual(await compiler.runJs(s2Js.js), [130, true]);

const s2Wasm = compiler.compileMetaModuleToWasm({
  root_module: "dsl_ok",
  dsl_source_name: "pricing.dsl",
  dsl_source: dslOk,
  meta_module: metaOk,
});
assert.equal(s2Wasm.ok, true, JSON.stringify(s2Wasm));
const s2WasmExec = compiler.runWasmEvalJson(s2Wasm.wasm, s2Wasm.manifest);
assert.equal(s2WasmExec.ok, true, JSON.stringify(s2WasmExec));
assert.deepEqual(s2WasmExec.value, [130, true]);

// Step 2b: Static DSL type error points directly to pricing.dsl:2:11
const dslBad = "rule bad_sum\n  value = \"oops\"\n";
const badStart = dslBad.indexOf('"oops"');
const metaBad = {
  defs: [
    {
      name: "answer",
      is_pub: true,
      ty: "Int",
      body: {
        Spanned: [
          { source: "pricing.dsl", start: badStart, end: badStart + 6 },
          { LitString: "oops" },
        ],
      },
    },
  ],
};
const s2Err = compiler.compileMetaModuleToWasm({
  root_module: "dsl_bad",
  dsl_source_name: "pricing.dsl",
  dsl_source: dslBad,
  meta_module: metaBad,
});
assert.equal(s2Err.ok, false, "expected static type error");
assert.ok(s2Err.error.includes("pricing.dsl:2:"), "expected pricing.dsl:2 in " + s2Err.error);

// Step 2c: Runtime fail! provenance points directly to pricing.dsl line 2
const dslFail = "rule limit_check\n  assert amount <= 100\n  amount = 250\n";
const ruleStart = dslFail.indexOf("assert");
const subjStart = dslFail.indexOf("250");
const metaFail = {
  defs: [
    {
      name: "answer",
      is_pub: true,
      ty: "Int",
      body: {
        Spanned: [
          { source: "pricing.dsl", start: ruleStart, end: ruleStart + 19 },
          {
            Fail: [
              "amount exceeds limit",
              [
                {
                  Spanned: [
                    { source: "pricing.dsl", start: subjStart, end: subjStart + 3 },
                    { LitInt: 250 },
                  ],
                },
              ],
            ],
          },
        ],
      },
    },
  ],
};
const s2Fail = compiler.compileMetaModuleToWasm({
  root_module: "dsl_fail",
  dsl_source_name: "pricing.dsl",
  dsl_source: dslFail,
  meta_module: metaFail,
});
assert.equal(s2Fail.ok, true, JSON.stringify(s2Fail));
const s2FailExec = compiler.runWasmEvalJson(s2Fail.wasm, s2Fail.manifest);
assert.equal(s2FailExec.ok, false, "expected runtime fail");
const dslLocs = s2FailExec.diagnostics.flatMap((d) => d.locs).filter((l) => l.source === "pricing.dsl");
assert.ok(dslLocs.length >= 1, "expected pricing.dsl provenance in " + JSON.stringify(s2FailExec.diagnostics));
assert.ok(dslLocs.some((l) => l.start.line === 1), "expected 0-based line 1 in " + JSON.stringify(dslLocs));

// =========================================================================
// Step 3: Full Stage 0 in Node via synchronous V8 WasmGC callbacks
// (@meta::auto_inherent + @meta::type_fn + @meta::staged_fn + @meta::abi_export)
// =========================================================================
const step3Src = `
use acme::{ Entity, NamedFlag, weighted_score, default_policy };

@Entity::table("orders")
type Order = struct {
    @Entity::primary_key
    id: Int,
};

type MyFlag = NamedFlag("score");

pub def answer: (String, String, Int, Int, Bool) = {
    let o: Order = { id: 7 };
    let f: MyFlag = { score: weighted_score(10, o.id), ok: True };
    let p = default_policy();
    (o.table_name(), o.qualified_name(), f.score, p.min_amount, p.is_strict())
};
`;
const s3Js = compiler.compileTeloraToJs({ root_module: "s3_app", source: step3Src });
assert.equal(s3Js.ok, true, JSON.stringify(s3Js));
assert.deepEqual(await compiler.runJs(s3Js.js), ["orders", "prod.orders", 71, 120, true]);

const s3Wasm = compiler.compileTeloraToWasm({ root_module: "s3_app", source: step3Src });
assert.equal(s3Wasm.ok, true, JSON.stringify(s3Wasm));
const s3WasmExec = compiler.runWasmEvalJson(s3Wasm.wasm, s3Wasm.manifest);
assert.equal(s3WasmExec.ok, true, JSON.stringify(s3WasmExec));
assert.deepEqual(s3WasmExec.value, ["orders", "prod.orders", 71, 120, true]);

// Warm latency benchmark (10 iterations each)
const N = 10;
const bench = (fn) => {
  const t0 = performance.now();
  for (let i = 0; i < N; i++) {
    const r = fn();
    assert.equal(r.ok, true);
  }
  return (performance.now() - t0) / N;
};
const warmJsMs = bench(() => compiler.compileTeloraToJs({ root_module: "s1_app", source: step1Src }));
const warmWasmMs = bench(() => compiler.compileTeloraToWasm({ root_module: "s1_app", source: step1Src }));
const warmMetaWasmMs = bench(() =>
  compiler.compileMetaModuleToWasm({
    root_module: "dsl_ok",
    dsl_source_name: "pricing.dsl",
    dsl_source: dslOk,
    meta_module: metaOk,
  })
);
const warmS3WasmMs = bench(() => compiler.compileTeloraToWasm({ root_module: "s3_app", source: step3Src }));

console.log(JSON.stringify({
  status: "node_compiler_wasm_e2e_ok",
  sizes,
  boot_ms: Number(bootMs.toFixed(2)),
  cold_ms: {
    s1_js_compile: Number(s1JsCompileMs.toFixed(2)),
    s1_wasm_compile: Number(s1WasmCompileMs.toFixed(2)),
    s1_wasm_exec: Number(s1WasmExecMs.toFixed(2)),
  },
  warm_avg_ms: {
    telora_to_js: Number(warmJsMs.toFixed(2)),
    telora_to_wasm: Number(warmWasmMs.toFixed(2)),
    meta_module_to_wasm: Number(warmMetaWasmMs.toFixed(2)),
    stage0_full_to_wasm: Number(warmS3WasmMs.toFixed(2)),
  },
}, null, 2));
"#;
    std::fs::write(dir.join("run.mjs"), script).unwrap();

    let output = Command::new("node")
        .arg(dir.join("run.mjs"))
        .arg(&host_wasm)
        .arg(&sdk_path)
        .arg(&driver_mjs)
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("NODE E2E STDOUT:\n{stdout}");
    if !stderr.is_empty() {
        println!("NODE E2E STDERR:\n{stderr}");
    }
    assert!(
        output.status.success(),
        "node compiler wasm E2E failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("node_compiler_wasm_e2e_ok"));
}

#[test]
fn meta_module_js_sourcemap_and_dual_side_runtime_blame() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let host_wasm = repo_root.join("target/wasm32-unknown-unknown/release/telora_host.wasm");
    let driver_mjs = repo_root.join("crates/telora-host-wasm/js/telora-node.mjs");
    assert!(
        host_wasm.exists(),
        "missing {}; run cargo build --release --target wasm32-unknown-unknown -p telora-host-wasm",
        host_wasm.display()
    );

    let dsl_source = "let rec = { price: -5 }\nlet ratio = 10 / 0\nfail!(\"invalid price\", rec)\n";
    let line1_start = 0;
    let line1_end = dsl_source.find('\n').unwrap() as i64;
    let line2_start = line1_end + 1;
    let line2_end = dsl_source[line2_start as usize..]
        .find('\n')
        .map(|i| line2_start + i as i64)
        .unwrap();
    let line3_start = line2_end + 1;
    let line3_end = dsl_source.trim_end().len() as i64;

    let meta_div = serde_json::json!({
        "defs": [{
            "name": "answer",
            "is_pub": true,
            "ty": { "Fn": [["Int"], "Int"] },
            "body": {
                "Lambda": [
                    ["d"],
                    {
                        "Spanned": [
                            { "source": "pricing.dari", "start": line2_start, "end": line2_end },
                            { "Binary": ["/", { "LitInt": 10 }, { "Var": "d" }] }
                        ]
                    }
                ]
            }
        }]
    });
    let meta_blame = serde_json::json!({
        "defs": [{
            "name": "answer",
            "is_pub": true,
            "ty": "Int",
            "body": {
                "Let": [
                    "rec",
                    {
                        "Spanned": [
                            { "source": "pricing.dari", "start": line1_start, "end": line1_end },
                            {
                                "TypeAscription": [
                                    { "DictLit": [["price", { "LitInt": -5 }]] },
                                    { "Record": [["price", "Int"]] }
                                ]
                            }
                        ]
                    },
                    {
                        "Spanned": [
                            { "source": "pricing.dari", "start": line3_start, "end": line3_end },
                            { "Fail": ["invalid price", [{ "Var": "rec" }]] }
                        ]
                    }
                ]
            }
        }]
    });

    let dir = std::env::temp_dir().join(format!(
        "telora-meta-js-prov-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = serde_json::json!({
        "host": host_wasm.to_string_lossy(),
        "driver": driver_mjs.to_string_lossy(),
        "dir": dir.to_string_lossy(),
        "dsl_source": dsl_source,
        "meta_div": meta_div,
        "meta_blame": meta_blame,
    });
    let script = format!(
        r#"
import fs from "node:fs";
import path from "node:path";
import {{ pathToFileURL }} from "node:url";
import {{ createTeloraNodeCompiler }} from {driver_url:?};
const cfg = {cfg};
const c = createTeloraNodeCompiler({{
  hostWasm: fs.readFileSync(cfg.host),
}});

const divRes = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_div,
  export: "answer",
  source_map: "inline",
  provenance: true,
}});
if (!divRes.ok) throw new Error("div compile failed: " + JSON.stringify(divRes));
const divMap = JSON.parse(divRes.source_map);
if (!divMap.sources.includes("pricing.dari")) {{
  throw new Error("missing pricing.dari in source map sources: " + JSON.stringify(divMap.sources));
}}
if (!divMap.sourcesContent.some((s) => s.includes("10 / 0"))) {{
  throw new Error("missing DSL content in source map");
}}
const divExec = await c.runJsDetailed(divRes.js, "answer", {{ args: [0] }});
if (divExec.ok) throw new Error("expected div-by-zero error");
if (divExec.loc?.source !== "pricing.dari" || divExec.loc?.line !== 2) {{
  throw new Error("bad div loc: " + JSON.stringify(divExec));
}}

// Also verify Node --enable-source-maps stack frame mapping from a file-backed inline mjs.
const mjsPath = path.join(cfg.dir, "div.mjs");
fs.writeFileSync(mjsPath, divRes.js);
const fileMod = await import(pathToFileURL(mjsPath).href);
let fileStack = "";
try {{ fileMod.createModule({{}}).answer(0); }} catch (e) {{ fileStack = String(e.stack || ""); }}

const blameRes = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_blame,
  export: "answer",
  source_map: "inline",
  provenance: true,
}});
if (!blameRes.ok) throw new Error("blame compile failed: " + JSON.stringify(blameRes));
const blameExec = await c.runJsDetailed(blameRes.js, "answer");
if (blameExec.ok) throw new Error("expected blame error");
if (blameExec.error !== "invalid price") {{
  throw new Error("unexpected blame error: " + JSON.stringify(blameExec));
}}
if (blameExec.locs.length !== 2) {{
  throw new Error("expected 2 dual-side locs: " + JSON.stringify(blameExec));
}}
if (blameExec.locs[0].source !== "pricing.dari" || blameExec.locs[0].line !== 3) {{
  throw new Error("bad primary blame loc: " + JSON.stringify(blameExec.locs));
}}
if (blameExec.locs[1].source !== "pricing.dari" || blameExec.locs[1].line !== 1) {{
  throw new Error("bad subject blame loc: " + JSON.stringify(blameExec.locs));
}}
console.log(JSON.stringify({{ ok: true, fileStack, divLoc: divExec.loc, blameLocs: blameExec.locs }}));
"#,
        driver_url = format!("file://{}", driver_mjs.display()),
        cfg = serde_json::to_string(&cfg).unwrap(),
    );
    let output = Command::new("node")
        .args(["--enable-source-maps", "--input-type=module", "-e", &script])
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "meta_module_js_sourcemap_and_dual_side_runtime_blame failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).expect("parse JSON");
    assert!(
        parsed["fileStack"]
            .as_str()
            .unwrap()
            .contains("pricing.dari:2:"),
        "expected pricing.dari:2: in Node stack trace, got:\n{}",
        parsed["fileStack"]
    );
}

#[test]
fn check_meta_module_multi_file_dsl_sources_and_lsp_diagnostics() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let host_wasm = repo_root.join("target/wasm32-unknown-unknown/release/telora_host.wasm");
    let driver_mjs = repo_root.join("crates/telora-host-wasm/js/telora-node.mjs");
    assert!(
        host_wasm.exists(),
        "missing {}; run cargo build --release --target wasm32-unknown-unknown -p telora-host-wasm",
        host_wasm.display()
    );

    let schema_src = "// 价格定义\nlet rec = { price: -5 }\n";
    let schema_l2_start = schema_src.find("let rec").unwrap() as i64;
    let schema_l2_end = schema_src.trim_end().len() as i64;

    // UTF-8 prefix: "// 中文 😀 " -> LSP UTF-16 chars: 3 ("// ") + 2 ("中文") + 1 (" ") + 2 ("😀") + 1 (" ") = 9!
    let query_prefix = "// 中文 😀 ";
    let query_err_src = format!("{query_prefix}\"oops\"\n");
    let oops_start = query_prefix.len() as i64;
    let oops_end = oops_start + 6;
    let expected_utf16_start = query_prefix.encode_utf16().count() as u32;
    let expected_utf16_end = expected_utf16_start + 6;

    let query_ok_src = "check(rec)\n";
    let q_ok_end = query_ok_src.trim_end().len() as i64;

    let valid_meta = serde_json::json!({
        "defs": [{
            "name": "answer",
            "is_pub": true,
            "ty": "Int",
            "body": {
                "Let": [
                    "rec",
                    {
                        "Spanned": [
                            { "source": "schema.dari", "start": schema_l2_start, "end": schema_l2_end },
                            {
                                "TypeAscription": [
                                    { "DictLit": [["price", { "LitInt": -5 }]] },
                                    { "Record": [["price", "Int"]] }
                                ]
                            }
                        ]
                    },
                    {
                        "Spanned": [
                            { "source": "query.dari", "start": 0, "end": q_ok_end },
                            { "Fail": ["bad price", [{ "Var": "rec" }]] }
                        ]
                    }
                ]
            }
        }]
    });
    let invalid_meta = serde_json::json!({
        "defs": [{
            "name": "answer",
            "is_pub": true,
            "ty": "Int",
            "body": {
                "Spanned": [
                    { "source": "query.dari", "start": oops_start, "end": oops_end },
                    { "LitString": "oops" }
                ]
            }
        }]
    });

    let cfg = serde_json::json!({
        "host": host_wasm.to_string_lossy(),
        "valid_sources": { "schema.dari": schema_src, "query.dari": query_ok_src },
        "invalid_sources": { "schema.dari": schema_src, "query.dari": query_err_src },
        "valid_meta": valid_meta,
        "invalid_meta": invalid_meta,
        "expected_utf16_start": expected_utf16_start,
        "expected_utf16_end": expected_utf16_end,
    });
    let script = format!(
        r#"
import fs from "node:fs";
import {{ createTeloraNodeCompiler }} from {driver_url:?};
const cfg = {cfg};
const c = createTeloraNodeCompiler({{
  hostWasm: fs.readFileSync(cfg.host),
}});

// 1. Pure checkMetaModule on valid multi-file MetaModule returns export signatures.
const okCheck = c.checkMetaModule({{
  root_module: "pricing",
  dsl_sources: cfg.valid_sources,
  meta_module: cfg.valid_meta,
}});
if (!okCheck.ok) throw new Error("okCheck failed: " + JSON.stringify(okCheck));
const ansExp = okCheck.exports.find((e) => e.name === "answer");
if (!ansExp || ansExp.kind !== "def" || ansExp.signature !== "Int") {{
  throw new Error("unexpected checkMetaModule exports: " + JSON.stringify(okCheck.exports));
}}

// 2. Pure checkMetaModule on invalid multi-file MetaModule reports exact LSP UTF-16 range.
const badCheck = c.checkMetaModule({{
  root_module: "pricing",
  dsl_sources: cfg.invalid_sources,
  meta_module: cfg.invalid_meta,
}});
if (badCheck.ok) throw new Error("expected badCheck failure");
const loc0 = badCheck.diagnostics[0]?.locs?.[0];
if (!loc0 || loc0.source !== "query.dari") {{
  throw new Error("expected query.dari loc: " + JSON.stringify(badCheck));
}}
if (loc0.line !== 1 || loc0.end_line !== 1 || loc0.lsp_start_line !== 0 || loc0.lsp_end_line !== 0) {{
  throw new Error("unexpected line/end_line: " + JSON.stringify(loc0));
}}
if (loc0.lsp_start_char !== cfg.expected_utf16_start || loc0.lsp_end_char !== cfg.expected_utf16_end) {{
  throw new Error(`expected utf16 range ${{cfg.expected_utf16_start}}..${{cfg.expected_utf16_end}}, got ` + JSON.stringify(loc0));
}}

// 3. checkTelora on valid and invalid source.
const tOk = c.checkTelora({{ root_module: "app", source: "pub def answer: Int = 42;" }});
if (!tOk.ok || tOk.exports.find((e) => e.name === "answer")?.signature !== "Int") {{
  throw new Error("checkTelora valid failed: " + JSON.stringify(tOk));
}}
const tBad = c.checkTelora({{ root_module: "app", source: "pub def answer: Int = \"x\";" }});
if (tBad.ok || !tBad.diagnostics.length) {{
  throw new Error("checkTelora invalid should fail: " + JSON.stringify(tBad));
}}

// 4. Cross-file compileMetaModuleToJs + source_map + runJsDetailed dual-side blame.
const jsRes = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_sources: cfg.valid_sources,
  meta_module: cfg.valid_meta,
  export: "answer",
  source_map: "inline",
  provenance: true,
}});
if (!jsRes.ok) throw new Error("cross-file compile failed: " + JSON.stringify(jsRes));
const map = JSON.parse(jsRes.source_map);
if (!map.sources.includes("schema.dari") || !map.sources.includes("query.dari")) {{
  throw new Error("source_map missing DSL files: " + JSON.stringify(map.sources));
}}
const runRes = await c.runJsDetailed(jsRes.js, "answer");
if (runRes.ok || runRes.locs.length !== 2) {{
  throw new Error("expected 2 cross-file locs: " + JSON.stringify(runRes));
}}
if (runRes.locs[0].source !== "query.dari" || runRes.locs[0].line !== 1) {{
  throw new Error("bad primary cross-file loc: " + JSON.stringify(runRes.locs));
}}
if (runRes.locs[1].source !== "schema.dari" || runRes.locs[1].line !== 2) {{
  throw new Error("bad subject cross-file loc: " + JSON.stringify(runRes.locs));
}}
console.log("check_multi_file_ok");
"#,
        driver_url = format!("file://{}", driver_mjs.display()),
        cfg = serde_json::to_string(&cfg).unwrap(),
    );
    let output = Command::new("node")
        .args(["--input-type=module", "-e", &script])
        .output()
        .expect("spawn node");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "check_meta_module_multi_file_dsl_sources_and_lsp_diagnostics failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("check_multi_file_ok"));
}

#[test]
fn multi_export_meta_module_js_bundle_and_sdk_e2e() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let host_wasm = repo_root.join("target/wasm32-unknown-unknown/release/telora_host.wasm");
    let driver_mjs = repo_root.join("crates/telora-host-wasm/js/telora-node.mjs");
    assert!(
        host_wasm.exists(),
        "missing {}; build with `cargo build --release --target wasm32-unknown-unknown -p telora-host-wasm`",
        host_wasm.display()
    );

    // Build a real SDK artifact containing bundled data + abi_export so sdk_reader.rs is tested end-to-end.
    let sdk_bytes = build_sdk_bytes(
        "mini_sdk",
        BTreeMap::from([(
            "mini_sdk".to_owned(),
            r#"
use std::meta as meta;
use std::value::{ Value };
data rates = import(json) "./rates.json";
@meta::abi_export
pub def tax_pct: Fn() -> Int = fn() { 10 };
@meta::abi_export
pub def get_rates: Fn() -> Value = fn() { rates };
pub use self::{ rates };
"#
            .to_owned(),
        )]),
        BTreeMap::from([("mini_sdk/rates.json".to_owned(), r#"{"base": 100}"#.to_owned())]),
        BTreeMap::new(),
    );
    let dir = std::env::temp_dir().join(format!(
        "telora-unified-host-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let sdk_path = dir.join("mini_sdk.wasm");
    std::fs::write(&sdk_path, &sdk_bytes).unwrap();

    let dsl_source = "let rec = { price: -5 }\ndef helper(x) = x * 2\ndef rule_a(x) = helper(x) + 1\ndef rule_b(x) = helper(x) + 2\ndef bad_rule() = fail!(\"invalid price\", rec)\n";
    let l1_end = dsl_source.find('\n').unwrap() as i64;
    let l2_s = l1_end + 1;
    let l2_e = l2_s + dsl_source[l2_s as usize..].find('\n').unwrap() as i64;
    let l3_s = l2_e + 1;
    let l3_e = l3_s + dsl_source[l3_s as usize..].find('\n').unwrap() as i64;
    let l4_s = l3_e + 1;
    let l4_e = l4_s + dsl_source[l4_s as usize..].find('\n').unwrap() as i64;
    let l5_s = l4_e + 1;
    let l5_e = dsl_source.trim_end().len() as i64;

    let meta_module = serde_json::json!({
        "defs": [
            {
                "name": "helper",
                "is_pub": false,
                "ty": { "Fn": [["Int"], "Int"] },
                "body": {
                    "Lambda": [
                        ["x"],
                        { "Binary": ["*", { "Var": "x" }, { "LitInt": 2 }] }
                    ]
                }
            },
            {
                "name": "rule_a",
                "is_pub": true,
                "ty": { "Fn": [["Int"], "Int"] },
                "body": {
                    "Lambda": [
                        ["x"],
                        {
                            "Spanned": [
                                { "source": "pricing.dari", "start": l3_s, "end": l3_e },
                                { "Binary": ["+", { "Call": [{ "Var": "helper" }, [{ "Var": "x" }]] }, { "LitInt": 1 }] }
                            ]
                        }
                    ]
                }
            },
            {
                "name": "rule_b",
                "is_pub": true,
                "ty": { "Fn": [["Int"], "Int"] },
                "body": {
                    "Lambda": [
                        ["x"],
                        {
                            "Spanned": [
                                { "source": "pricing.dari", "start": l4_s, "end": l4_e },
                                { "Binary": ["+", { "Call": [{ "Var": "helper" }, [{ "Var": "x" }]] }, { "LitInt": 2 }] }
                            ]
                        }
                    ]
                }
            },
            {
                "name": "bad_rule",
                "is_pub": true,
                "ty": { "Fn": [[], "Int"] },
                "body": {
                    "Lambda": [
                        [],
                        {
                            "Let": [
                                "rec",
                                {
                                    "Spanned": [
                                        { "source": "pricing.dari", "start": 0, "end": l1_end },
                                        {
                                            "TypeAscription": [
                                                { "DictLit": [["price", { "LitInt": -5 }]] },
                                                { "Record": [["price", "Int"]] }
                                            ]
                                        }
                                    ]
                                },
                                {
                                    "Spanned": [
                                        { "source": "pricing.dari", "start": l5_s, "end": l5_e },
                                        { "Fail": ["invalid price", [{ "Var": "rec" }]] }
                                    ]
                                }
                            ]
                        }
                    ]
                }
            }
        ]
    });

    let cfg = serde_json::json!({
        "host": host_wasm.to_string_lossy(),
        "sdk": sdk_path.to_string_lossy(),
        "dsl_source": dsl_source,
        "meta_module": meta_module,
    });
    let script = format!(
        r#"
import fs from "node:fs";
import {{ createTeloraNodeCompiler }} from {driver_url:?};
const cfg = {cfg};

const c = createTeloraNodeCompiler({{
  hostWasm: fs.readFileSync(cfg.host),
}});
const sdkSummary = c.loadSdk(fs.readFileSync(cfg.sdk));
if (!sdkSummary.ok || sdkSummary.crate_name !== "mini_sdk" || sdkSummary.bundled_data_count !== 1) {{
  throw new Error("bad sdk summary: " + JSON.stringify(sdkSummary));
}}

const chk = c.checkMetaModule({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_module,
}});
if (!chk.ok) throw new Error("checkMetaModule failed: " + JSON.stringify(chk));
const ruleExp = chk.exports.find((e) => e.name === "rule_a");
if (!ruleExp || ruleExp.kind !== "def") {{
  throw new Error("missing rule_a export signature: " + JSON.stringify(chk.exports));
}}

const res = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_module,
  exports: ["rule_a", "rule_b", "bad_rule"],
  source_map: "inline",
  provenance: true,
}});
if (!res.ok) throw new Error("multi-export compile failed: " + JSON.stringify(res));
if (JSON.stringify(res.exports) !== JSON.stringify(["rule_a", "rule_b", "bad_rule"])) {{
  throw new Error("unexpected exports: " + JSON.stringify(res.exports));
}}
const mod = await c.instantiateJs(res.js);
const a = mod.call("rule_a", 10);
const b = mod.call("rule_b", 10);
if (!a.ok || a.value !== 21 || !b.ok || b.value !== 22) {{
  throw new Error("unexpected call results: " + JSON.stringify({{ a, b }}));
}}
const bad = mod.call("bad_rule");
if (bad.ok || bad.error !== "invalid price" || bad.locs.length !== 2) {{
  throw new Error("expected 2 dual-side locs: " + JSON.stringify(bad));
}}
if (bad.locs[0].source !== "pricing.dari" || bad.locs[0].line !== 5 ||
    bad.locs[1].source !== "pricing.dari" || bad.locs[1].line !== 1) {{
  throw new Error("unexpected dual-side locs: " + JSON.stringify(bad.locs));
}}

// Verify format: "iife" works directly with new Function("return " + js)() and instantiateJs.
const iifeRes = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_module,
  exports: ["rule_a", "rule_b", "bad_rule"],
  format: "iife",
  provenance: true,
}});
if (!iifeRes.ok) throw new Error("iife compile failed: " + JSON.stringify(iifeRes));
if (!iifeRes.js.startsWith("(function createModule(ctx = {{}}) {{")) {{
  throw new Error("expected iife header, got: " + iifeRes.js.slice(0, 80));
}}
if (iifeRes.js.includes("export ")) {{
  throw new Error("iife output should not contain export keyword");
}}
const rawFactory = new Function("return " + iifeRes.js)();
const rawMod = rawFactory({{}});
if (rawMod.rule_a(10) !== 21 || rawMod.rule_b(10) !== 22) {{
  throw new Error("unexpected raw iife results");
}}
const iifeMod = c.instantiateJs(iifeRes.js);
const iifeBad = iifeMod.call("bad_rule");
if (iifeBad.ok || iifeBad.error !== "invalid price" || iifeBad.locs.length !== 2 ||
    iifeBad.locs[0].line !== 5 || iifeBad.locs[1].line !== 1) {{
  throw new Error("unexpected iife dual-side blame: " + JSON.stringify(iifeBad));
}}
const badFmt = c.compileMetaModuleToJs({{
  root_module: "pricing",
  dsl_source_name: "pricing.dari",
  dsl_source: cfg.dsl_source,
  meta_module: cfg.meta_module,
  format: "cjs",
}});
if (badFmt.ok) throw new Error("expected invalid format error");

// Also verify Telora snippet calling SDK abi_export works in both JS and WasmGC.
const sdkTeloraSrc = "use mini_sdk::{{ tax_pct }};\npub def answer: Int = tax_pct();";
const sdkJs = c.compileTeloraToJs({{ root_module: "use_sdk", source: sdkTeloraSrc }});
if (!sdkJs.ok) throw new Error("sdk telora js compile failed: " + JSON.stringify(sdkJs));
if (await c.runJs(sdkJs.js) !== 10) {{
  throw new Error("unexpected sdk tax_pct() js value");
}}

const sdkWasm = c.compileTeloraToWasm({{ root_module: "use_sdk", source: sdkTeloraSrc }});
if (!sdkWasm.ok) throw new Error("default telora_host.wasm should include WasmGC codegen: " + JSON.stringify(sdkWasm));
const sdkWasmExec = c.runWasmEvalJson(sdkWasm.wasm, sdkWasm.manifest);
if (!sdkWasmExec.ok || sdkWasmExec.value !== 10) {{
  throw new Error("unexpected sdk tax_pct() wasm result: " + JSON.stringify(sdkWasmExec));
}}
console.log("multi_export_and_sdk_ok");
"#,
        driver_url = format!("file://{}", driver_mjs.display()),
        cfg = serde_json::to_string(&cfg).unwrap(),
    );
    let output = Command::new("node")
        .args(["--input-type=module", "-e", &script])
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "multi_export_meta_module_js_bundle_and_sdk_e2e failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("multi_export_and_sdk_ok"));
}
