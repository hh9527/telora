use crate::{GcRuntimeConfig, build_engine, build_linker, new_store, poc};
use std::time::Instant;
use wasmtime::{Module, Trap};

#[test]
fn value_enum_record_and_closure_work_under_wasm_gc() {
    let cfg = GcRuntimeConfig::default();
    let engine = build_engine(&cfg).expect("engine");
    let bytes = poc::build_value_and_closure_module();
    let module = Module::new(&engine, &bytes).expect("compile WasmGC value module");
    let mut store = new_store(&engine, &cfg).expect("store");
    let linker = build_linker(&engine).expect("linker");
    let instance = linker.instantiate(&mut store, &module).expect("instantiate");
    let eval_all = instance
        .get_typed_func::<i64, i64>(&mut store, "eval_all")
        .expect("typed func");
    // n=32 -> EnumInt(32) + len("hi")=2 -> 34; closure env=10 -> 10 + 34 = 44
    assert_eq!(eval_all.call(&mut store, 32).expect("call"), 44);
    // n=-1 -> EnumEmpty -> 0; closure env=10 -> 10 + 0 = 10
    assert_eq!(eval_all.call(&mut store, -1).expect("call empty enum"), 10);
}

#[test]
fn tail_calls_cycles_and_fuel_limits_are_deterministic() {
    // Tight 2 MiB GC heap reservation + Copying GC
    // Note: in Wasmtime 51, StoreLimits::memory_size also caps GC heap backing growth.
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
    let mut store = new_store(&engine, &cfg).expect("store");
    let instance = linker
        .instantiate(&mut store, &module_aot)
        .expect("instantiate");

    let run_tail_sum = instance
        .get_typed_func::<i64, i64>(&mut store, "run_tail_sum")
        .expect("run_tail_sum");
    let t_tail = Instant::now();
    // 50,000 tail-call iterations each allocating a WasmGC struct under 2 MiB Copying GC heap!
    let sum = run_tail_sum.call(&mut store, 50_000).expect("50k tail calls");
    let tail_ms = t_tail.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(sum, 50_000 * 50_001 / 2);

    // 20,000 two-node cycles under the same 2 MiB Copying GC heap (proves cycles don't leak)
    let alloc_cycles = instance
        .get_typed_func::<i64, i64>(&mut store, "alloc_cycles")
        .expect("alloc_cycles");
    let t_cyc = Instant::now();
    let cyc = alloc_cycles
        .call(&mut store, 20_000)
        .expect("20k cyclic allocations");
    let cyc_ms = t_cyc.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(cyc, 20_000);

    // Verify deterministic OutOfFuel trap
    let low_fuel_cfg = GcRuntimeConfig {
        fuel_budget: 500,
        ..cfg
    };
    let mut low_store = new_store(&engine, &low_fuel_cfg).expect("low fuel store");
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
    let mut store = new_store(&engine, &cfg).expect("store");
    let instance = linker.instantiate(&mut store, &module).expect("instantiate");
    let run_interop = instance
        .get_typed_func::<(), i64>(&mut store, "run_interop")
        .expect("run_interop");
    // 1000 (regex match) + 777 (json_parse_int("777")) + 100_000 (json_parse_int("bad") -> null)
    let out = run_interop.call(&mut store, ()).expect("run_interop");
    assert_eq!(out, 101_777);
    assert_eq!(store.data().regexes.len(), 1);
    assert_eq!(store.data().diagnostics.len(), 1);
}
