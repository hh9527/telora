//! End-to-end test driving `telora-compiler-wasm` + `telora-host-wasm` + `telora-node.mjs`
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
    let compiler_wasm = target_wasm.join("telora_compiler_wasm.wasm");
    let host_wasm = target_wasm.join("telora_host_wasm.wasm");
    let driver_mjs = manifest_dir.join("../telora-compiler-wasm/js/telora-node.mjs");

    assert!(
        compiler_wasm.is_file(),
        "missing {}; build with `cargo build -p telora-compiler-wasm --target wasm32-unknown-unknown --release`",
        compiler_wasm.display()
    );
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

const [compilerPath, hostPath, sdkPath, driverPath] = process.argv.slice(2);
const { createTeloraNodeCompiler } = await import(pathToFileURL(driverPath).href);

const compilerWasm = fs.readFileSync(compilerPath);
const hostWasm = fs.readFileSync(hostPath);
const sdkWasm = fs.readFileSync(sdkPath);

const sizes = {
  compiler_raw: compilerWasm.length,
  compiler_gzip: zlib.gzipSync(compilerWasm).length,
  host_raw: hostWasm.length,
  host_gzip: zlib.gzipSync(hostWasm).length,
  sdk_raw: sdkWasm.length,
};

const tBoot0 = performance.now();
const compiler = createTeloraNodeCompiler({ compilerWasm, hostWasm });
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
        .arg(&compiler_wasm)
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
