//! Wasmtime engine, AOT serialization, and deterministic WasmGC evaluation session.
use crate::{
    codegen::compile_export,
    host::{GcRuntimeConfig, StoreState, build_engine, build_linker, new_store},
    host_json::extract_value_pres,
    output::{GcDiagnostic, GcValue, decode_anyref, decode_diagnostics},
    types::Manifest,
};
use telora_core::mir::SealedExecutable;
use wasmtime::{Engine, Module, RootScope, Val};

pub struct GcEngine {
    pub engine: Engine,
    pub config: GcRuntimeConfig,
}

impl GcEngine {
    pub fn new(config: GcRuntimeConfig) -> Result<Self, String> {
        let engine = build_engine(&config).map_err(|e| format!("WasmGC engine init: {e}"))?;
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
        let compiled = compile_export(executable)?;
        let module = Module::new(&engine.engine, &compiled.wasm_bytes)
            .map_err(|e| format!("WasmGC module compile: {e}"))?;
        Ok(Self {
            module,
            wasm_bytes: compiled.wasm_bytes,
            manifest: compiled.manifest,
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
    pub debug_events: Vec<String>,
    pub fuel_consumed: u64,
    pub trap: Option<String>,
}

pub struct GcSession;

impl GcSession {
    pub fn eval(engine: &GcEngine, compiled: &GcCompiled) -> Result<GcEvalOutcome, String> {
        let linker = build_linker(&engine.engine).map_err(|e| format!("WasmGC linker: {e}"))?;
        let mut store = new_store(&engine.engine, &engine.config, compiled.manifest.clone())
            .map_err(|e| format!("WasmGC store: {e}"))?;

        let instance = linker
            .instantiate(&mut store, &compiled.module)
            .map_err(|e| format!("WasmGC instantiate: {e}"))?;

        if let Some(witness) = instance.get_func(&mut store, "__telora_val_witness") {
            let vpres = extract_value_pres(&mut store, &witness)
                .map_err(|e| format!("WasmGC witness extract: {e}"))?;
            store.data_mut().value_pres = Some(vpres);
        }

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

        let end_fuel = store.get_fuel().unwrap_or(0);
        let fuel_consumed = start_fuel.saturating_sub(end_fuel);
        let diagnostics = decode_diagnostics(store.data());
        let debug_events = std::mem::take(&mut store.data_mut().debug_events);

        Ok(GcEvalOutcome {
            value,
            diagnostics,
            debug_events,
            fuel_consumed,
            trap,
        })
    }

    pub fn eval_store_state<'a>(
        engine: &GcEngine,
        compiled: &GcCompiled,
    ) -> Result<(GcEvalOutcome, StoreState), String> {
        let linker = build_linker(&engine.engine).map_err(|e| format!("WasmGC linker: {e}"))?;
        let mut store = new_store(&engine.engine, &engine.config, compiled.manifest.clone())
            .map_err(|e| format!("WasmGC store: {e}"))?;
        let instance = linker
            .instantiate(&mut store, &compiled.module)
            .map_err(|e| format!("WasmGC instantiate: {e}"))?;
        if let Some(witness) = instance.get_func(&mut store, "__telora_val_witness") {
            let vpres = extract_value_pres(&mut store, &witness)
                .map_err(|e| format!("WasmGC witness extract: {e}"))?;
            store.data_mut().value_pres = Some(vpres);
        }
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
}
