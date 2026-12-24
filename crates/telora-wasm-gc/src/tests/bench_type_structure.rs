//! Runs all 7 runtime fixtures in `crates/telora/tests/fixtures/performance/type_structure`.
use super::{compile_export_cfg, eval_export_with_cfg};
use crate::{GcRuntimeConfig, GcSession, GcValue};
use std::time::Instant;

const FIXTURES: [(&str, i64); 7] = [
    ("runtime-integer", 2_001_000),
    ("runtime-plain", 2_001_000),
    ("runtime-generic", 2_001_000),
    ("runtime-checked", 2_001_000),
    ("runtime-codec", 2_000),
    ("runtime-plain-long", 200_010_000),
    ("runtime-generic-long", 200_010_000),
];

#[test]
#[ignore = "opt-in performance benchmark; run with cargo test --release -- --ignored"]
fn type_structure_runtime_fixtures_pass_and_report_timing() {
    let base = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../crates/telora/tests/fixtures/performance/type_structure/src/"
    );
    let cfg = GcRuntimeConfig::default();

    for (name, expected_int) in FIXTURES {
        let path = format!("{base}{name}.telora");
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {path}: {e}"));

        let t_compile = Instant::now();
        let (engine, compiled) = compile_export_cfg(&source, "result", cfg)
            .unwrap_or_else(|e| panic!("{name} compile failed: {e}"));
        let compile_ms = t_compile.elapsed().as_secs_f64() * 1000.0;

        let t_eval = Instant::now();
        let outcome =
            GcSession::eval(&engine, &compiled).unwrap_or_else(|e| panic!("{name} eval failed: {e}"));
        let eval_ms = t_eval.elapsed().as_secs_f64() * 1000.0;

        assert!(
            outcome.trap.is_none(),
            "{name} trapped: {:?}, diags={:?}",
            outcome.trap,
            outcome.diagnostics
        );
        assert_eq!(
            outcome.value,
            Some(GcValue::Enum(
                "Int".into(),
                Some(Box::new(GcValue::Int(expected_int)))
            )),
            "{name} output mismatch"
        );
        println!(
            "WasmGC type_structure/{name}: value=Value::Int({expected_int}), wasm_bytes={}, compile_ms={compile_ms:.3}, eval_ms={eval_ms:.3}, fuel={}",
            compiled.wasm_bytes.len(),
            outcome.fuel_consumed
        );
    }

    // Re-verify runtime-plain-long under a tight 2 MiB Copying GC heap!
    let long_src = std::fs::read_to_string(format!("{base}runtime-plain-long.telora"))
        .expect("read runtime-plain-long");
    let tight = GcRuntimeConfig {
        fuel_budget: 200_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let out = eval_export_with_cfg(&long_src, "result", tight).expect("eval tight heap");
    assert_eq!(
        out.value,
        Some(GcValue::Enum(
            "Int".into(),
            Some(Box::new(GcValue::Int(200_010_000)))
        ))
    );
}
