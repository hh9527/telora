//! Wasmtime engine, AOT serialization, and deterministic WasmGC evaluation session.
use crate::{
    artifact::GcDataFormat,
    codegen::{compile_check, compile_export, compile_service, compile_tests, compile_transient},
    host::{GcDebugEvent, GcRuntimeConfig, StoreState, build_engine, build_linker, new_store},
    host_encode::{TypePres, encode_json_to_anyref},
    host_json::{extract_value_pres, parse_data_bytes_to_value_ref},
    host_util::SourceLines,
    output::{
        GcDiagnostic, GcValue, decode_anyref, decode_diagnostics, gc_value_to_serde_json,
    },
    types::{Manifest, SourceInfo},
};
use telora_core::mir::SealedExecutable;
use telora_data::source::LineIndex;
use wasmtime::{Engine, Instance, Module, RootScope, Store, Val};

pub struct GcEngine {
    pub engine: Engine,
    pub config: GcRuntimeConfig,
}

impl GcEngine {
    pub fn new(config: GcRuntimeConfig) -> Result<Self, String> {
        let engine = build_engine(&config).map_err(|e| format!("WasmGC engine init: {e}"))?;
        Ok(Self { engine, config })
    }

    pub fn new_fast(config: GcRuntimeConfig) -> Result<Self, String> {
        let mut cfg = wasmtime::Config::new();
        cfg.wasm_gc(true)
            .wasm_function_references(true)
            .wasm_tail_call(true)
            .consume_fuel(true)
            .collector(wasmtime::Collector::Copying)
            .gc_heap_initial_size(config.gc_heap_initial_bytes)
            .gc_heap_reservation(config.gc_heap_limit_bytes)
            .gc_heap_reservation_for_growth(0)
            .gc_heap_may_move(false)
            .cranelift_opt_level(wasmtime::OptLevel::None);
        let engine = Engine::new(&cfg).map_err(|e| format!("WasmGC fast engine init: {e}"))?;
        Ok(Self { engine, config })
    }

    pub fn with_default_config() -> Result<Self, String> {
        Self::new(GcRuntimeConfig::default())
    }
}

pub struct GcCompiled {
    pub module: Module,
    pub wasm_bytes: Vec<u8>,
    pub manifest: Manifest,
}

impl GcCompiled {
    pub fn compile(engine: &GcEngine, executable: &SealedExecutable<'_>) -> Result<Self, String> {
        Self::from_compiled(engine, compile_export(executable)?)
    }

    pub fn compile_transient(
        engine: &GcEngine,
        executable: &SealedExecutable<'_>,
    ) -> Result<Self, String> {
        Self::from_compiled(engine, compile_transient(executable)?)
    }

    pub fn compile_check(
        engine: &GcEngine,
        executable: &SealedExecutable<'_>,
    ) -> Result<Self, String> {
        Self::from_compiled(engine, compile_check(executable)?)
    }

    pub fn compile_tests(
        engine: &GcEngine,
        executable: &SealedExecutable<'_>,
    ) -> Result<Self, String> {
        Self::from_compiled(engine, compile_tests(executable)?)
    }

    pub fn compile_service(
        engine: &GcEngine,
        executable: &SealedExecutable<'_>,
    ) -> Result<Self, String> {
        Self::from_compiled(engine, compile_service(executable)?)
    }

    pub fn from_compiled(
        engine: &GcEngine,
        compiled: crate::codegen::CompiledGcModule,
    ) -> Result<Self, String> {
        let module = Module::new(&engine.engine, &compiled.wasm_bytes)
            .map_err(|e| format!("WasmGC module compile: {e}"))?;
        Ok(Self {
            module,
            wasm_bytes: compiled.wasm_bytes,
            manifest: compiled.manifest,
        })
    }

    pub fn from_wasm_bytes(engine: &GcEngine, wasm_bytes: Vec<u8>) -> Result<Self, String> {
        let artifact = crate::artifact::read_artifact(&wasm_bytes)?;
        let module = Module::new(&engine.engine, &wasm_bytes)
            .map_err(|e| format!("WasmGC prebuilt compile: {e}"))?;
        Ok(Self {
            module,
            wasm_bytes,
            manifest: artifact.manifest,
        })
    }

    pub fn to_aot_bytes(&self) -> Result<Vec<u8>, String> {
        self.module
            .serialize()
            .map_err(|e| format!("WasmGC AOT serialize: {e}"))
    }

    /// # Safety
    /// Caller trusts precompiled AOT bytes produced by `to_aot_bytes` on the same target architecture.
    pub unsafe fn from_aot_bytes(
        engine: &GcEngine,
        bytes: &[u8],
        manifest: Manifest,
    ) -> Result<Self, String> {
        let module = unsafe { Module::deserialize(&engine.engine, bytes) }
            .map_err(|e| format!("WasmGC AOT deserialize: {e}"))?;
        Ok(Self {
            module,
            wasm_bytes: Vec::new(),
            manifest,
        })
    }
}

#[derive(Clone, Debug)]
pub struct GcEvalOutcome {
    pub value: Option<GcValue>,
    pub diagnostics: Vec<GcDiagnostic>,
    pub debug_events: Vec<GcDebugEvent>,
    pub fuel_consumed: u64,
    pub trap: Option<String>,
}

#[derive(Clone, Debug)]
pub struct GcJsonCallOutcome {
    pub json: Option<serde_json::Value>,
    pub diagnostics: Vec<GcDiagnostic>,
    pub debug_events: Vec<GcDebugEvent>,
    pub fuel_consumed: u64,
    pub trap: Option<String>,
}

pub struct GcDataInput<'a> {
    pub symbol: u32,
    pub name: &'a str,
    pub format: GcDataFormat,
    pub src_id: Option<u32>,
    pub bytes: &'a [u8],
}

pub fn instantiate_store(
    engine: &GcEngine,
    module: &Module,
    manifest: &Manifest,
) -> Result<(Store<StoreState>, Instance), String> {
    let linker = build_linker(&engine.engine).map_err(|e| format!("WasmGC linker: {e}"))?;
    let mut store = new_store(&engine.engine, &engine.config, manifest.clone())
        .map_err(|e| format!("WasmGC store: {e}"))?;
    let instance = linker
        .instantiate(&mut store, module)
        .map_err(|e| format!("WasmGC instantiate: {e}"))?;
    if let Some(witness) = instance.get_func(&mut store, "__telora_val_witness") {
        let vpres = extract_value_pres(&mut store, &witness)
            .map_err(|e| format!("WasmGC witness extract: {e}"))?;
        store.data_mut().value_pres = Some(vpres);
    }
    Ok((store, instance))
}

pub fn inject_data_inputs(
    store: &mut Store<StoreState>,
    instance: &Instance,
    inputs: &[GcDataInput<'_>],
) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let inject_fn = instance
        .get_func(&mut *store, "__telora_inject_data")
        .ok_or("WasmGC module missing __telora_inject_data export")?;
    for input in inputs {
        if let Some(id) = input.src_id
            && !store.data().manifest.sources.iter().any(|s| s.id == id)
            && let Ok(text) = core::str::from_utf8(input.bytes)
        {
            let lines = LineIndex::new(text)
                .map(|idx| idx.ranges().collect())
                .unwrap_or_default();
            if let Ok(idx) = LineIndex::new(text) {
                store.data_mut().line_indices.push((id, SourceLines::Text(idx)));
            }
            store.data_mut().manifest.sources.push(SourceInfo {
                id,
                name: input.name.to_owned(),
                lines,
                module: None,
            });
        }
        let mut scope = RootScope::new(&mut *store);
        let parsed = parse_data_bytes_to_value_ref(
            &mut scope,
            input.format.to_data_plan(),
            input.bytes,
            input.name,
            input.src_id,
            0,
        )
        .map_err(|e| format!("WasmGC parse data {:?}: {e}", input.name))?;
        let val = match parsed {
            Ok(v) => v,
            Err(msg) => {
                return Err(format!(
                    "invalid {} data source {:?}: {msg}",
                    input.format.label(),
                    input.name
                ));
            }
        };
        let mut res = [Val::I32(0)];
        inject_fn
            .call(
                &mut scope,
                &[Val::I32(input.symbol as i32), Val::AnyRef(Some(val.to_anyref()))],
                &mut res,
            )
            .map_err(|e| format!("WasmGC inject_data call: {e}"))?;
        if res[0].i32() != Some(1) {
            return Err(format!(
                "WasmGC data module {:?} rejected by __telora_inject_data",
                input.name
            ));
        }
    }
    Ok(())
}

pub struct GcSession;

impl GcSession {
    pub fn eval(engine: &GcEngine, compiled: &GcCompiled) -> Result<GcEvalOutcome, String> {
        Self::eval_with_data(engine, compiled, &[])
    }

    pub fn eval_with_data(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
    ) -> Result<GcEvalOutcome, String> {
        let (outcome, _) = Self::eval_store_state_with_data(engine, compiled, data_inputs)?;
        Ok(outcome)
    }

    pub fn eval_with_data_and_fuel(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
        fuel_budget: u64,
    ) -> Result<GcEvalOutcome, String> {
        let (outcome, _) = Self::eval_store_state_with_data_and_options(
            engine,
            compiled,
            data_inputs,
            Some(fuel_budget),
            None,
        )?;
        Ok(outcome)
    }

    pub fn eval_store_state(
        engine: &GcEngine,
        compiled: &GcCompiled,
    ) -> Result<(GcEvalOutcome, StoreState), String> {
        Self::eval_store_state_with_data(engine, compiled, &[])
    }

    pub fn eval_store_state_with_data(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
    ) -> Result<(GcEvalOutcome, StoreState), String> {
        Self::eval_store_state_with_data_and_bridge(engine, compiled, data_inputs, None)
    }

    pub fn eval_with_bridge(
        engine: &GcEngine,
        compiled: &GcCompiled,
        bridge: Option<std::sync::Arc<dyn crate::sdk_host::SdkCallBridge>>,
    ) -> Result<GcEvalOutcome, String> {
        let (outcome, _) = Self::eval_store_state_with_data_and_bridge(engine, compiled, &[], bridge)?;
        Ok(outcome)
    }

    pub(crate) fn eval_store_state_with_data_and_bridge(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
        bridge: Option<std::sync::Arc<dyn crate::sdk_host::SdkCallBridge>>,
    ) -> Result<(GcEvalOutcome, StoreState), String> {
        Self::eval_store_state_with_data_and_options(engine, compiled, data_inputs, None, bridge)
    }

    pub(crate) fn eval_store_state_with_data_and_options(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
        fuel_budget: Option<u64>,
        bridge: Option<std::sync::Arc<dyn crate::sdk_host::SdkCallBridge>>,
    ) -> Result<(GcEvalOutcome, StoreState), String> {
        let (mut store, instance) = instantiate_store(engine, &compiled.module, &compiled.manifest)?;
        if let Some(fuel) = fuel_budget {
            store
                .set_fuel(fuel)
                .map_err(|e| format!("WasmGC set_fuel: {e}"))?;
        }
        store.data_mut().sdk_bridge = bridge;
        inject_data_inputs(&mut store, &instance, data_inputs)?;
        let root_fn = instance
            .get_func(&mut store, "__telora_root")
            .ok_or("WasmGC module missing __telora_root export")?;
        let start_fuel = store.get_fuel().unwrap_or(0);
        let mut results = [Val::I32(0)];
        let (value, trap) = {
            let mut scope = RootScope::new(&mut store);
            match root_fn.call(&mut scope, &[], &mut results) {
                Ok(()) => {
                    let v = match results[0].anyref() {
                        Some(Some(any_ref)) => Some(
                            decode_anyref(
                                &mut scope,
                                &compiled.manifest,
                                compiled.manifest.root_type,
                                *any_ref,
                            )
                            .map_err(|e| format!("WasmGC decode output: {e}"))?,
                        ),
                        _ => None,
                    };
                    (v, None)
                }
                Err(err) => (None, Some(format!("{err:?}"))),
            }
        };
        let fuel_consumed = start_fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let diagnostics = decode_diagnostics(store.data());
        let debug_events = std::mem::take(&mut store.data_mut().debug_events);
        Ok((
            GcEvalOutcome {
                value,
                diagnostics,
                debug_events,
                fuel_consumed,
                trap,
            },
            store.into_data(),
        ))
    }

    pub fn call_root_json(
        engine: &GcEngine,
        compiled: &GcCompiled,
        input_json: &serde_json::Value,
    ) -> Result<GcJsonCallOutcome, String> {
        Self::call_root_json_with_bridge(engine, compiled, input_json, None)
    }

    pub fn call_root_json_with_bridge(
        engine: &GcEngine,
        compiled: &GcCompiled,
        input_json: &serde_json::Value,
        bridge: Option<std::sync::Arc<dyn crate::sdk_host::SdkCallBridge>>,
    ) -> Result<GcJsonCallOutcome, String> {
        Self::call_root_json_with_limits(engine, compiled, input_json, None, bridge)
    }

    pub fn call_root_json_with_limits(
        engine: &GcEngine,
        compiled: &GcCompiled,
        input_json: &serde_json::Value,
        fuel_budget: Option<u64>,
        bridge: Option<std::sync::Arc<dyn crate::sdk_host::SdkCallBridge>>,
    ) -> Result<GcJsonCallOutcome, String> {
        let root_info = &compiled.manifest.types[compiled.manifest.root_type as usize];
        if root_info.fn_params.len() != 1 {
            return Err("WasmGC call_root_json requires 1-argument root function".into());
        }
        let arg_ty = root_info.fn_params[0];
        let ret_ty = root_info.fn_ret.ok_or("WasmGC root function missing return type")?;

        let (mut store, instance) = instantiate_store(engine, &compiled.module, &compiled.manifest)?;
        if let Some(fuel) = fuel_budget {
            store
                .set_fuel(fuel)
                .map_err(|e| format!("WasmGC set_fuel: {e}"))?;
        }
        store.data_mut().sdk_bridge = bridge;
        let type_pres = if let Some(witness) = instance.get_func(&mut store, "__telora_arg_witness")
        {
            TypePres::extract(&mut store, &compiled.manifest, &witness)
                .map_err(|e| format!("WasmGC arg witness extract: {e}"))?
        } else {
            TypePres::default()
        };
        let apply_fn = instance
            .get_func(&mut store, "__telora_apply_root")
            .ok_or("WasmGC module missing __telora_apply_root export")?;

        let start_fuel = store.get_fuel().unwrap_or(0);
        let mut results = [Val::I32(0)];
        let (json, trap) = {
            let mut scope = RootScope::new(&mut store);
            let arg_ref = encode_json_to_anyref(
                &mut scope,
                &type_pres,
                &compiled.manifest,
                arg_ty,
                input_json,
                0,
            )?;
            match apply_fn.call(&mut scope, &[Val::AnyRef(Some(arg_ref))], &mut results) {
                Ok(()) => {
                    let j = match results[0].anyref() {
                        Some(Some(any_ref)) => {
                            let gc_val = decode_anyref(
                                &mut scope,
                                &compiled.manifest,
                                ret_ty,
                                *any_ref,
                            )
                            .map_err(|e| format!("WasmGC decode return value: {e}"))?;
                            Some(gc_value_to_serde_json(&gc_val, &compiled.manifest, ret_ty)?)
                        }
                        _ => None,
                    };
                    (j, None)
                }
                Err(err) => (None, Some(format!("{err:?}"))),
            }
        };
        let fuel_consumed = start_fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let diagnostics = decode_diagnostics(store.data());
        let debug_events = std::mem::take(&mut store.data_mut().debug_events);
        Ok(GcJsonCallOutcome {
            json,
            diagnostics,
            debug_events,
            fuel_consumed,
            trap,
        })
    }

    pub fn run_check(
        engine: &GcEngine,
        compiled: &GcCompiled,
        data_inputs: &[GcDataInput<'_>],
    ) -> Result<GcEvalOutcome, String> {
        let (mut store, instance) = instantiate_store(engine, &compiled.module, &compiled.manifest)?;
        inject_data_inputs(&mut store, &instance, data_inputs)?;
        let check_fn = instance
            .get_func(&mut store, "__telora_check")
            .ok_or("WasmGC module missing __telora_check export")?;
        let start_fuel = store.get_fuel().unwrap_or(0);
        let mut results = [Val::I32(0)];
        let trap = match check_fn.call(&mut store, &[], &mut results) {
            Ok(()) => None,
            Err(err) => Some(format!("{err:?}")),
        };
        let fuel_consumed = start_fuel.saturating_sub(store.get_fuel().unwrap_or(0));
        let diagnostics = decode_diagnostics(store.data());
        let debug_events = std::mem::take(&mut store.data_mut().debug_events);
        Ok(GcEvalOutcome {
            value: None,
            diagnostics,
            debug_events,
            fuel_consumed,
            trap,
        })
    }
}
