use crate::{
    GcCompiled, GcEngine, GcEvalOutcome, GcRuntimeConfig, GcSession, GcValue,
    host::{build_engine, build_linker, new_store},
    poc,
    types::Manifest,
};
use std::time::Instant;
use telora_core::{
    mir::Mir,
    module_resolve::{self, ModuleSpec},
    static_sources, symbol_resolve, type_resolve,
};
use wasmtime::{Module, Trap};

mod auto_impl;
mod bench_type_structure;
mod core_lang;
mod host_wasm;
mod json_encode;
mod lexer;
mod node_compiler_wasm;
mod parser;
mod sdk_abi_and_auto_plugins;
mod sdk_host;
mod sdk_warm_stage0;
mod staged_fn;
mod static_data;
mod testing;
mod transform;
mod type_fn;

fn empty_manifest() -> Manifest {
    Manifest::default()
}

pub(crate) fn solve_mir(source: &str) -> Result<Mir, String> {
    let inventory = ["@src/main", "@src/input.json"]
        .into_iter()
        .chain(static_sources::BUILTINS.iter().map(|(name, _)| *name))
        .map(|name| ModuleSpec {
            name: name.into(),
            kind: if name == "@src/input.json" {
                telora_core::mir::ModuleKind::Data
            } else {
                telora_core::mir::ModuleKind::Source
            },
            native: static_sources::native_module(name),
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        })
        .collect();
    let mut mir = module_resolve::resolve(inventory, &["@src/main".into()], |_, name| {
        Ok(if name == "@src/main" {
            source
        } else {
            static_sources::BUILTINS
                .iter()
                .find(|(module, _)| *module == name)
                .unwrap()
                .1
        }
        .into())
    });
    if !mir.diagnostics.is_empty() {
        return Err(mir.dump());
    }
    symbol_resolve::resolve(&mut mir);
    if !mir.diagnostics.is_empty() {
        return Err(mir.dump());
    }
    type_resolve::resolve_with_expanded(&mut mir, Default::default(), &Default::default());
    if !mir.diagnostics.is_empty() {
        return Err(mir.dump());
    }
    Ok(mir)
}

pub(crate) fn compile_export_cfg(
    source: &str,
    export_name: &str,
    cfg: GcRuntimeConfig,
) -> Result<(GcEngine, GcCompiled), String> {
    let mir = solve_mir(source)?;
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|id| mir.symbols[id.index()].name == export_name)
        .ok_or_else(|| format!("missing export {export_name:?}"))?;
    let executable = mir
        .seal_export(export)
        .map_err(|d| format!("seal_export failed: {d:?}"))?;
    let engine = GcEngine::new(cfg)?;
    let compiled = GcCompiled::compile(&engine, &executable)?;
    Ok((engine, compiled))
}

pub(crate) fn eval_export_with_cfg(
    source: &str,
    export_name: &str,
    cfg: GcRuntimeConfig,
) -> Result<GcEvalOutcome, String> {
    let (engine, compiled) = compile_export_cfg(source, export_name, cfg)?;
    GcSession::eval(&engine, &compiled)
}

pub(crate) fn eval_main(source: &str) -> GcEvalOutcome {
    eval_export_with_cfg(source, "answer", GcRuntimeConfig::default())
        .expect("compile/eval answer")
}

pub(crate) fn eval_val(source: &str) -> GcValue {
    let outcome = eval_main(source);
    assert!(
        outcome.trap.is_none(),
        "unexpected trap: {:?}, diags: {:?}",
        outcome.trap,
        outcome.diagnostics
    );
    outcome
        .value
        .unwrap_or_else(|| panic!("expected value, got failure diags={:?}", outcome.diagnostics))
}

#[test]
fn value_enum_record_and_closure_work_under_wasm_gc() {
    let cfg = GcRuntimeConfig::default();
    let engine = build_engine(&cfg).expect("engine");
    let bytes = poc::build_value_and_closure_module();
    let module = Module::new(&engine, &bytes).expect("compile WasmGC value module");
    let mut store = new_store(&engine, &cfg, empty_manifest()).expect("store");
    let linker = build_linker(&engine).expect("linker");
    let instance = linker.instantiate(&mut store, &module).expect("instantiate");
    let eval_all = instance
        .get_typed_func::<i64, i64>(&mut store, "eval_all")
        .expect("typed func");
    assert_eq!(eval_all.call(&mut store, 32).expect("call"), 44);
    assert_eq!(eval_all.call(&mut store, -1).expect("call empty enum"), 10);
}

#[test]
fn tail_calls_cycles_and_fuel_limits_are_deterministic() {
    let cfg = GcRuntimeConfig {
        fuel_budget: 50_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let engine = build_engine(&cfg).expect("engine");
    let bytes = poc::build_tail_call_and_cycle_module();

    let t_compile = Instant::now();
    let module = Module::new(&engine, &bytes).expect("compile tail/cycle module");
    let compile_ms = t_compile.elapsed().as_secs_f64() * 1000.0;

    let serialized = module.serialize().expect("serialize");
    let t_deser = Instant::now();
    let module_aot =
        unsafe { Module::deserialize(&engine, &serialized) }.expect("deserialize AOT");
    let deser_ms = t_deser.elapsed().as_secs_f64() * 1000.0;

    let linker = build_linker(&engine).expect("linker");
    let mut store = new_store(&engine, &cfg, empty_manifest()).expect("store");
    let instance = linker
        .instantiate(&mut store, &module_aot)
        .expect("instantiate");

    let run_tail_sum = instance
        .get_typed_func::<i64, i64>(&mut store, "run_tail_sum")
        .expect("run_tail_sum");
    let t_tail = Instant::now();
    let sum = run_tail_sum.call(&mut store, 50_000).expect("50k tail calls");
    let tail_ms = t_tail.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(sum, 50_000 * 50_001 / 2);

    let alloc_cycles = instance
        .get_typed_func::<i64, i64>(&mut store, "alloc_cycles")
        .expect("alloc_cycles");
    let t_cyc = Instant::now();
    let cyc = alloc_cycles
        .call(&mut store, 20_000)
        .expect("20k cyclic allocations");
    let cyc_ms = t_cyc.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cyc, 20_000);

    let low_fuel_cfg = GcRuntimeConfig {
        fuel_budget: 500,
        ..cfg
    };
    let mut low_store = new_store(&engine, &low_fuel_cfg, empty_manifest()).expect("low fuel store");
    let low_inst = linker
        .instantiate(&mut low_store, &module)
        .expect("instantiate low fuel");
    let low_fn = low_inst
        .get_typed_func::<i64, i64>(&mut low_store, "run_tail_sum")
        .expect("run_tail_sum");
    let err = low_fn.call(&mut low_store, 50_000).unwrap_err();
    assert_eq!(err.downcast_ref::<Trap>(), Some(&Trap::OutOfFuel));

    println!(
        "WasmGC PoC metrics: wasm_bytes={}, compile_ms={compile_ms:.3}, aot_deser_ms={deser_ms:.3}, 50k_tail_gc_ms={tail_ms:.3}, 20k_cycles_ms={cyc_ms:.3}, gc_heap_cap={}",
        bytes.len(),
        store.gc_heap_capacity()
    );
}

#[test]
fn host_abi_json_and_regex_interop_works_with_wasm_gc() {
    let cfg = GcRuntimeConfig::default();
    let engine = build_engine(&cfg).expect("engine");
    let bytes = poc::build_host_interop_module();
    let module = Module::new(&engine, &bytes).expect("compile host interop module");
    let linker = build_linker(&engine).expect("linker");
    let mut store = new_store(&engine, &cfg, empty_manifest()).expect("store");
    let instance = linker.instantiate(&mut store, &module).expect("instantiate");
    let run_interop = instance
        .get_typed_func::<(), i64>(&mut store, "run_interop")
        .expect("run_interop");
    let out = run_interop.call(&mut store, ()).expect("run_interop");
    assert_eq!(out, 101_777);
    assert_eq!(store.data().regexes.len(), 1);
}
