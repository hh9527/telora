//! Opt-in steady-state benchmark runner: compiles `.telora` fixtures with both
//! `telora-wasm-gc` (`OptLevel::Speed`) and `telora-js`, printing JSONL metrics.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use telora_core::mir::{ModuleKind, ModuleTarget};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::options::CompilerOptions;
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{symbol_resolve, type_resolve};
use telora_js::compile_export;
use telora_wasm_gc::auto_impl::runner::PluginResolver;
use telora_wasm_gc::type_fn::WasmGcTypeFnEvaluator;
use telora_wasm_gc::{GcCompiled, GcEngine, GcRuntimeConfig, GcSession, GcValue};

const DEFAULT_CASES: [&str; 8] = [
    "scalar_loop",
    "adt_records",
    "checked_ctor",
    "collections_pipeline",
    "json_codec",
    "json_stringify",
    "json_encode",
    "text_regex",
];

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

fn compile_source(name: &str, source: &str) -> Result<telora_core::mir::Mir, String> {
    let mut inventory = Vec::new();
    let mut texts = BTreeMap::new();
    for &(bname, text) in BUILTINS {
        inventory.push(ModuleSpec {
            native: native_module(bname),
            name: bname.to_owned(),
            kind: ModuleKind::Source,
            implicit_imports: if bname == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        });
        texts.insert(bname.to_owned(), text.to_owned());
    }
    inventory.push(ModuleSpec {
        native: None,
        name: name.to_owned(),
        kind: ModuleKind::Source,
        implicit_imports: vec!["std/prelude".into()],
    });
    texts.insert(name.to_owned(), source.to_owned());

    let mut mir = module_resolve::resolve(inventory, &[name.to_owned()], |_, mod_name| {
        texts
            .get(mod_name)
            .cloned()
            .ok_or_else(|| format!("missing module {mod_name:?}"))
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
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        let msgs: Vec<_> = mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect();
        return Err(format!("{name}: frontend errors:\n{}", msgs.join("\n")));
    }
    Ok(mir)
}

fn main() -> Result<(), String> {
    let mut src_dir = PathBuf::from("crates/telora/tests/fixtures/performance/vs_python/src");
    let mut emit_js_dir: Option<PathBuf> = None;
    let mut samples = 7usize;
    let mut warmup = 2usize;
    let mut selected: Vec<String> = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--src-dir" => {
                src_dir = PathBuf::from(args.next().ok_or("missing value for --src-dir")?);
            }
            "--emit-js-dir" => {
                emit_js_dir = Some(PathBuf::from(
                    args.next().ok_or("missing value for --emit-js-dir")?,
                ));
            }
            "--samples" => {
                samples = args
                    .next()
                    .ok_or("missing value for --samples")?
                    .parse()
                    .map_err(|e| format!("invalid --samples: {e}"))?;
            }
            "--warmup" => {
                warmup = args
                    .next()
                    .ok_or("missing value for --warmup")?
                    .parse()
                    .map_err(|e| format!("invalid --warmup: {e}"))?;
            }
            "--case" => {
                selected.push(args.next().ok_or("missing value for --case")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if samples == 0 {
        return Err("--samples must be >= 1".into());
    }
    if selected.is_empty() {
        selected = DEFAULT_CASES.iter().map(|s| (*s).to_owned()).collect();
    }
    if let Some(dir) = &emit_js_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("create emit-js-dir: {e}"))?;
    }

    let speed_cfg = GcRuntimeConfig {
        fuel_budget: 500_000_000,
        gc_heap_initial_bytes: 1 << 20,
        gc_heap_limit_bytes: 64 << 20,
        linear_memory_limit_bytes: 64 << 20,
    };
    let speed_engine = GcEngine::new(speed_cfg)?;

    for case in &selected {
        let path: PathBuf = src_dir.join(format!("{case}.telora"));
        let source = std::fs::read_to_string(&path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;

        let t_fe = Instant::now();
        let mir = compile_source(case, &source)?;
        let sealed = mir.seal().map_err(|ds| {
            ds.iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        let ModuleTarget::Bound(root_id) = mir.roots[0] else {
            return Err(format!("{case}: root module did not bind"));
        };
        let sym = *mir.exports[root_id.index()]
            .iter()
            .find(|s| mir.symbols[s.index()].name == "result")
            .ok_or_else(|| format!("{case}: missing export `result`"))?;
        let exe = sealed.seal_export(sym).map_err(|ds| {
            ds.iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        let frontend_ms = t_fe.elapsed().as_secs_f64() * 1000.0;

        let t_wc = Instant::now();
        let compiled = GcCompiled::compile_transient(&speed_engine, &exe)?;
        let wasm_compile_ms = t_wc.elapsed().as_secs_f64() * 1000.0;
        let wasm_bytes = compiled.wasm_bytes.len();

        let mut last_result = 0i64;
        let mut last_fuel = 0u64;
        for _ in 0..warmup {
            let outcome = GcSession::eval(&speed_engine, &compiled)?;
            if outcome.trap.is_some() {
                return Err(format!("{case}: wasm trap: {:?}", outcome.trap));
            }
            let Some(GcValue::Enum(tag, Some(inner))) = outcome.value else {
                return Err(format!("{case}: unexpected value {:?}", outcome.value));
            };
            if tag != "Int" {
                return Err(format!("{case}: expected Value::Int, got {tag}"));
            }
            let GcValue::Int(v) = *inner else {
                return Err(format!("{case}: expected Int payload"));
            };
            last_result = v;
            last_fuel = outcome.fuel_consumed;
        }

        let mut eval_samples = Vec::with_capacity(samples);
        for _ in 0..samples {
            let t = Instant::now();
            let outcome = GcSession::eval(&speed_engine, &compiled)?;
            let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
            if outcome.trap.is_some() {
                return Err(format!("{case}: wasm trap: {:?}", outcome.trap));
            }
            let Some(GcValue::Enum(tag, Some(inner))) = outcome.value else {
                return Err(format!("{case}: unexpected value {:?}", outcome.value));
            };
            if tag != "Int" {
                return Err(format!("{case}: expected Value::Int, got {tag}"));
            }
            let GcValue::Int(v) = *inner else {
                return Err(format!("{case}: expected Int payload"));
            };
            if warmup > 0 && v != last_result {
                return Err(format!("{case}: non-deterministic result {v} != {last_result}"));
            }
            last_result = v;
            last_fuel = outcome.fuel_consumed;
            eval_samples.push(elapsed_ms);
        }
        let wasm_eval_ms = median(&mut eval_samples);

        let t_jc = Instant::now();
        let js = compile_export(&exe)?;
        let js_compile_ms = t_jc.elapsed().as_secs_f64() * 1000.0;
        let js_bytes = js.source.len();
        if let Some(dir) = &emit_js_dir {
            let out = Path::new(dir).join(format!("{case}.mjs"));
            std::fs::write(&out, &js.source)
                .map_err(|e| format!("write {}: {e}", out.display()))?;
        }

        let rec = serde_json::json!({
            "case": case,
            "result": last_result,
            "frontend_ms": frontend_ms,
            "wasm_compile_ms": wasm_compile_ms,
            "wasm_bytes": wasm_bytes,
            "wasm_eval_ms": wasm_eval_ms,
            "fuel": last_fuel,
            "js_compile_ms": js_compile_ms,
            "js_bytes": js_bytes,
        });
        println!("{rec}");
    }
    Ok(())
}
