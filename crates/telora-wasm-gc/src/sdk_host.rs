//! Pure in-memory SDK host: loads `sdk.wasm` once and checks/runs transient scripts in memory.
use crate::{
    artifact::GcBundledData,
    auto_impl::{
        AutoImplCache, AutoImplHost, AutoImplStats, expand_auto_impls,
        runner::{
            CompiledPlugin, PluginLimits, PluginResolver,
            compiled_plugin_from_wasm_bytes_with_limits, sha256_hex,
        },
    },
    host::{GcRuntimeConfig, StoreState, read_bytes_slice},
    host_encode::{TypePres, encode_json_to_anyref},
    host_json::parse_json_bytes_to_value_ref,
    output::{decode_anyref, decode_diagnostics, gc_value_to_serde_json},
    sdk::{SdkMetadata, read_sdk_artifact},
    session::{GcCompiled, GcDataInput, GcEngine, GcEvalOutcome, GcJsonCallOutcome, GcSession, inject_data_inputs, instantiate_store},
    type_fn::{PluginStagedFnResult, PluginTypeFnResult, TypeFnStats, WasmGcTypeFnEvaluator},
    types::Manifest,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use telora_core::{
    CompilerOptions,
    mir::{
        AutoImplId, MetaStagedCallOutput, MetaTypeData, MetaTypeDiagnostic, Mir, ModuleKind,
        ModuleTarget, SealedMir, StagedFnEvalRequest, SymbolKind, TypeFnEvalRequest,
        TypeFnEvaluator,
    },
    module_resolve::{self, ModuleSpec},
    source::{Diagnostic, Severity},
    static_sources::{BUILTINS, native_module},
    symbol_resolve,
    syntax::kinds::BindingKind,
    type_resolve,
};
use wasmtime::{Caller, Instance, Module, RootScope, Rooted, Store, StructRef, Val};

#[derive(Clone, Debug)]
pub struct SdkCallError {
    pub message: String,
}

pub trait SdkCallBridge: Send + Sync {
    fn call_op(
        &self,
        op_name: &str,
        plan_json: &[u8],
        args_json: &[u8],
    ) -> Result<Vec<u8>, SdkCallError>;
}

pub fn bind_sdk_host_import(linker: &mut wasmtime::Linker<StoreState>) -> wasmtime::Result<()> {
    linker.func_wrap(
        "telora_host",
        "sdk_staged_call",
        |mut caller: Caller<'_, StoreState>,
         op_arr: Rooted<wasmtime::ArrayRef>,
         op_start: i32,
         op_len: i32,
         plan_arr: Rooted<wasmtime::ArrayRef>,
         plan_start: i32,
         plan_len: i32,
         args_arr: Rooted<wasmtime::ArrayRef>,
         args_start: i32,
         args_len: i32,
         loc_val: i64|
         -> wasmtime::Result<Option<Rooted<StructRef>>> {
            let op_bytes = read_bytes_slice(&mut caller, &op_arr, op_start, op_start + op_len)?;
            let Ok(op_name) = core::str::from_utf8(&op_bytes) else {
                caller
                    .data_mut()
                    .push_error("sdk_staged_call: invalid UTF-8 op name", loc_val);
                return Ok(None);
            };
            let plan_json =
                read_bytes_slice(&mut caller, &plan_arr, plan_start, plan_start + plan_len)?;
            let args_json =
                read_bytes_slice(&mut caller, &args_arr, args_start, args_start + args_len)?;
            let Some(bridge) = caller.data().sdk_bridge.clone() else {
                caller
                    .data_mut()
                    .push_error("sdk_staged_call invoked without an attached SdkHost", loc_val);
                return Ok(None);
            };
            let ret_json = match bridge.call_op(op_name, &plan_json, &args_json) {
                Ok(bytes) => bytes,
                Err(err) => {
                    caller.data_mut().push_error(err.message, loc_val);
                    return Ok(None);
                }
            };
            match parse_json_bytes_to_value_ref(&mut caller, &ret_json, "sdk:return", None, loc_val)? {
                Ok(vref) => Ok(Some(vref)),
                Err(msg) => {
                    caller
                        .data_mut()
                        .push_error(format!("sdk_staged_call decode return: {msg}"), loc_val);
                    Ok(None)
                }
            }
        },
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
struct WarmStage0Meta {
    idx: i32,
    arg_type: u32,
    ret_type: u32,
}

struct WarmSdkRuntime {
    engine: GcEngine,
    module: Module,
    manifest: Manifest,
    bundled_data: Vec<GcBundledData>,
    op_index: BTreeMap<String, i32>,
    stage0_index: BTreeMap<String, WarmStage0Meta>,
    type_pres: TypePres,
    store: Store<StoreState>,
    instance: Instance,
    init_fuel: u64,
    request_fuel: u64,
}

impl WarmSdkRuntime {
    fn boot(
        engine: &GcEngine,
        module: &Module,
        manifest: &Manifest,
        bundled_data: &[GcBundledData],
    ) -> Result<(Store<StoreState>, Instance, TypePres), String> {
        let (mut store, instance) = instantiate_store(engine, module, manifest)?;
        let type_pres =
            if let Some(witness) = instance.get_func(&mut store, "__telora_arg_witness") {
                TypePres::extract(&mut store, manifest, &witness)
                    .map_err(|e| format!("SDK arg witness extract: {e}"))?
            } else {
                TypePres::default()
            };
        if !bundled_data.is_empty() {
            let inputs: Vec<GcDataInput<'_>> = bundled_data
                .iter()
                .map(|d| GcDataInput {
                    symbol: d.symbol,
                    name: &d.name,
                    format: d.format,
                    src_id: None,
                    bytes: &d.bytes,
                })
                .collect();
            inject_data_inputs(&mut store, &instance, &inputs)?;
        }
        let init_fn = instance
            .get_func(&mut store, "__telora_sdk_init")
            .ok_or("SDK artifact missing __telora_sdk_init export")?;
        let mut res = [Val::I32(0)];
        init_fn
            .call(&mut store, &[], &mut res)
            .map_err(|e| format!("SDK init trapped: {e:?}"))?;
        if res[0].i32() != Some(1) {
            let msg = decode_diagnostics(store.data())
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(if msg.is_empty() {
                "SDK initialization failed".into()
            } else {
                format!("SDK initialization failed: {msg}")
            });
        }
        Ok((store, instance, type_pres))
    }

    fn reboot(&mut self) -> Result<(), String> {
        let _ = self.store.set_fuel(self.init_fuel);
        let (store, instance, type_pres) = Self::boot(
            &self.engine,
            &self.module,
            &self.manifest,
            &self.bundled_data,
        )?;
        self.store = store;
        self.instance = instance;
        self.type_pres = type_pres;
        Ok(())
    }

    fn invoke(&mut self, op_name: &str, plan_json: &[u8], args_json: &[u8]) -> Result<Vec<u8>, SdkCallError> {
        let Some(&op_idx) = self.op_index.get(op_name) else {
            return Err(SdkCallError {
                message: format!("unknown SDK operation `{op_name}`"),
            });
        };
        let vty = self.manifest.value_type.ok_or_else(|| SdkCallError {
            message: "SDK manifest missing std::value::Value".into(),
        })?;
        self.store.data_mut().diagnostics.clear();
        self.store.data_mut().debug_events.clear();
        if self.store.set_fuel(self.request_fuel).is_err() {
            let _ = self.reboot();
            return Err(SdkCallError {
                message: "SDK fuel reset failed".into(),
            });
        }

        let call_fn = match self.instance.get_func(&mut self.store, "__telora_sdk_call") {
            Some(f) => f,
            None => {
                return Err(SdkCallError {
                    message: "SDK artifact missing __telora_sdk_call export".into(),
                });
            }
        };

        let mut trap_or_err: Option<String> = None;
        let out_bytes: Option<Vec<u8>> = {
            let mut scope = RootScope::new(&mut self.store);
            let plan_ref =
                parse_json_bytes_to_value_ref(&mut scope, plan_json, "sdk:plan", None, 0)
                    .map_err(|e| SdkCallError {
                        message: format!("SDK plan parse: {e}"),
                    })?
                    .map_err(|msg| SdkCallError {
                        message: format!("SDK plan parse: {msg}"),
                    })?;
            let args_ref =
                parse_json_bytes_to_value_ref(&mut scope, args_json, "sdk:args", None, 0)
                    .map_err(|e| SdkCallError {
                        message: format!("SDK args parse: {e}"),
                    })?
                    .map_err(|msg| SdkCallError {
                        message: format!("SDK args parse: {msg}"),
                    })?;
            let mut results = [Val::I32(0)];
            match call_fn.call(
                &mut scope,
                &[
                    Val::I32(op_idx),
                    Val::AnyRef(Some(plan_ref.to_anyref())),
                    Val::AnyRef(Some(args_ref.to_anyref())),
                    Val::I64(0),
                ],
                &mut results,
            ) {
                Ok(()) => match results[0].anyref() {
                    Some(Some(any_ref)) => {
                        match decode_anyref(&mut scope, &self.manifest, vty, *any_ref) {
                            Ok(gc_val) => match gc_value_to_serde_json(&gc_val, &self.manifest, vty) {
                                Ok(json) => match serde_json::to_vec(&json) {
                                    Ok(bytes) => Some(bytes),
                                    Err(e) => {
                                        trap_or_err = Some(format!("SDK return encode: {e}"));
                                        None
                                    }
                                },
                                Err(e) => {
                                    trap_or_err = Some(format!("SDK return json: {e}"));
                                    None
                                }
                            },
                            Err(e) => {
                                trap_or_err = Some(format!("SDK return decode: {e}"));
                                None
                            }
                        }
                    }
                    _ => None,
                },
                Err(err) => {
                    trap_or_err = Some(format!("SDK operation `{op_name}` trapped: {err:?}"));
                    None
                }
            }
        };

        if let Some(bytes) = out_bytes {
            return Ok(bytes);
        }
        let diags = decode_diagnostics(self.store.data())
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
            .join("; ");
        let msg = trap_or_err.unwrap_or_else(|| {
            if diags.is_empty() {
                format!("SDK operation `{op_name}` failed")
            } else {
                format!("SDK operation `{op_name}` failed: {diags}")
            }
        });
        // Recover warm SDK runtime cleanly if a trap left state partially evaluated.
        if msg.contains("trapped") {
            let _ = self.reboot();
        }
        Err(SdkCallError { message: msg })
    }

    fn invoke_stage0(
        &mut self,
        entry_name: &str,
        input_json: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let Some(&meta) = self.stage0_index.get(entry_name) else {
            return Err(format!("unknown SDK Stage 0 entry `{entry_name}`"));
        };
        self.store.data_mut().diagnostics.clear();
        self.store.data_mut().debug_events.clear();
        if self.store.set_fuel(self.request_fuel).is_err() {
            let _ = self.reboot();
            return Err("SDK fuel reset failed".into());
        }
        let stage0_fn = self
            .instance
            .get_func(&mut self.store, "__telora_sdk_stage0_call")
            .ok_or("SDK artifact missing __telora_sdk_stage0_call export")?;

        let mut trap_or_err: Option<String> = None;
        let out_json: Option<serde_json::Value> = {
            let mut scope = RootScope::new(&mut self.store);
            let arg_ref = encode_json_to_anyref(
                &mut scope,
                &self.type_pres,
                &self.manifest,
                meta.arg_type,
                input_json,
                0,
            )?;
            let mut results = [Val::I32(0)];
            match stage0_fn.call(
                &mut scope,
                &[Val::I32(meta.idx), Val::AnyRef(Some(arg_ref))],
                &mut results,
            ) {
                Ok(()) => match results[0].anyref() {
                    Some(Some(any_ref)) => {
                        match decode_anyref(&mut scope, &self.manifest, meta.ret_type, *any_ref) {
                            Ok(gc_val) => {
                                match gc_value_to_serde_json(&gc_val, &self.manifest, meta.ret_type)
                                {
                                    Ok(json) => Some(json),
                                    Err(e) => {
                                        trap_or_err = Some(format!("SDK Stage 0 return json: {e}"));
                                        None
                                    }
                                }
                            }
                            Err(e) => {
                                trap_or_err = Some(format!("SDK Stage 0 return decode: {e}"));
                                None
                            }
                        }
                    }
                    _ => None,
                },
                Err(err) => {
                    trap_or_err = Some(format!("SDK Stage 0 `{entry_name}` trapped: {err:?}"));
                    None
                }
            }
        };

        if let Some(json) = out_json {
            return Ok(json);
        }
        let diags = decode_diagnostics(self.store.data())
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
            .join("; ");
        let msg = trap_or_err.unwrap_or_else(|| {
            if diags.is_empty() {
                format!("SDK Stage 0 `{entry_name}` failed")
            } else {
                format!("SDK Stage 0 `{entry_name}` failed: {diags}")
            }
        });
        if msg.contains("trapped") {
            let _ = self.reboot();
        }
        Err(msg)
    }
}

struct SharedWarmSdk(Mutex<WarmSdkRuntime>);

impl SharedWarmSdk {
    fn call_stage0(
        &self,
        entry_name: &str,
        input_json: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| "SDK runtime lock poisoned".to_owned())?;
        guard.invoke_stage0(entry_name, input_json)
    }
}

impl SdkCallBridge for SharedWarmSdk {
    fn call_op(
        &self,
        op_name: &str,
        plan_json: &[u8],
        args_json: &[u8],
    ) -> Result<Vec<u8>, SdkCallError> {
        let mut guard = self.0.lock().map_err(|_| SdkCallError {
            message: "SDK runtime lock poisoned".into(),
        })?;
        guard.invoke(op_name, plan_json, args_json)
    }
}

#[derive(Clone, Debug)]
pub struct SdkCheckOutcome {
    pub success: bool,
    pub diagnostics: Vec<String>,
}

struct SdkTypeFnEvaluator<'a> {
    sdk_sha256: &'a str,
    warm_sdk: &'a Arc<SharedWarmSdk>,
    fallback: WasmGcTypeFnEvaluator<'a>,
}

impl SdkTypeFnEvaluator<'_> {
    fn diag(message: impl Into<String>) -> MetaTypeDiagnostic {
        MetaTypeDiagnostic {
            message: message.into(),
            loc: None,
        }
    }

    fn call_warm_stage0<I: serde::Serialize, P: serde::de::DeserializeOwned>(
        &mut self,
        entry_name: &str,
        kind_label: &str,
        plugin_entry: &str,
        expected_desc: &str,
        input: &I,
    ) -> Result<P, MetaTypeDiagnostic> {
        let input_json = serde_json::to_value(input)
            .map_err(|e| Self::diag(format!("failed to serialize {kind_label} input: {e}")))?;
        let result_json = self
            .warm_sdk
            .call_stage0(entry_name, &input_json)
            .map_err(Self::diag)?;
        self.fallback.stats.executions += 1;
        serde_json::from_value::<P>(result_json).map_err(|e| {
            Self::diag(format!(
                "Stage 0 {kind_label} `{plugin_entry}` returned incompatible {expected_desc}: {e}"
            ))
        })
    }
}

impl TypeFnEvaluator for SdkTypeFnEvaluator<'_> {
    fn eval_type_fn(
        &mut self,
        request: &TypeFnEvalRequest,
    ) -> Result<MetaTypeData, MetaTypeDiagnostic> {
        let Some(entry_name) = request.plugin_entry.strip_prefix("sdk_stage0:") else {
            return self.fallback.eval_type_fn(request);
        };
        let cache_key = sha256_hex(&[
            b"telora.sdk.stage0.type_fn.v1",
            self.sdk_sha256.as_bytes(),
            request.cache_key.as_bytes(),
        ]);
        if let Some(cached) = self.fallback.outputs.get(&cache_key) {
            self.fallback.stats.cache_hits += 1;
            return Ok(cached.clone());
        }
        let parsed: PluginTypeFnResult = self.call_warm_stage0(
            entry_name,
            "type_fn",
            &request.plugin_entry,
            "Result(TypeData, Diagnostic)",
            &request.input,
        )?;
        match parsed {
            PluginTypeFnResult::Ok(data) => {
                self.fallback.outputs.insert(cache_key, data.clone());
                Ok(data)
            }
            PluginTypeFnResult::Err(diag) => Err(diag),
        }
    }

    fn eval_staged_fn(
        &mut self,
        request: &StagedFnEvalRequest,
    ) -> Result<MetaStagedCallOutput, MetaTypeDiagnostic> {
        let Some(entry_name) = request.plugin_entry.strip_prefix("sdk_stage0:") else {
            return self.fallback.eval_staged_fn(request);
        };
        let cache_key = sha256_hex(&[
            b"telora.sdk.stage0.staged_fn.v1",
            self.sdk_sha256.as_bytes(),
            request.cache_key.as_bytes(),
        ]);
        if let Some(cached) = self.fallback.staged_outputs.get(&cache_key) {
            self.fallback.stats.cache_hits += 1;
            return Ok(cached.clone());
        }
        let parsed: PluginStagedFnResult = self.call_warm_stage0(
            entry_name,
            "staged_fn",
            &request.plugin_entry,
            "Result(StagedCallOutput, Diagnostic)",
            &request.input,
        )?;
        match parsed {
            PluginStagedFnResult::Ok(output) => {
                self.fallback.staged_outputs.insert(cache_key, output.clone());
                Ok(output)
            }
            PluginStagedFnResult::Err(diag) => Err(diag),
        }
    }
}

pub struct SdkHost {
    meta: SdkMetadata,
    sdk_sha256: String,
    stage0_wasms: BTreeMap<String, Vec<u8>>,
    stage0_plugins: BTreeMap<String, CompiledPlugin>,
    stage0_outputs: BTreeMap<String, MetaTypeData>,
    stage0_staged_outputs: BTreeMap<String, MetaStagedCallOutput>,
    pub stage0_stats: TypeFnStats,
    plugin_limits: PluginLimits,
    auto_impl_cache: AutoImplCache,
    warm_sdk: Arc<SharedWarmSdk>,
    transient_engine: GcEngine,
}

impl SdkHost {
    pub fn load(sdk_wasm_bytes: &[u8]) -> Result<Self, String> {
        let artifact = read_sdk_artifact(sdk_wasm_bytes)?;
        let (init_fuel, request_fuel, memory_limit) = if let Some(ref pub_meta) = artifact.gc.publication
        {
            (
                pub_meta.initialization_fuel,
                pub_meta.request_fuel,
                pub_meta.memory_limit as usize,
            )
        } else {
            (200_000_000, 200_000_000, 64 << 20)
        };
        Self::load_with_limits(sdk_wasm_bytes, init_fuel, request_fuel, memory_limit)
    }

    pub fn load_with_limits(
        sdk_wasm_bytes: &[u8],
        init_fuel: u64,
        request_fuel: u64,
        memory_limit: usize,
    ) -> Result<Self, String> {
        let artifact = read_sdk_artifact(sdk_wasm_bytes)?;
        let sdk_sha256 = sha256_hex(&[b"telora.sdk.wasm.v1", sdk_wasm_bytes]);
        let plugin_limits = PluginLimits {
            fuel_budget: request_fuel,
            memory_limit,
        };
        let stage0_wasms = artifact.stage0_wasms;
        let mut stage0_plugins = BTreeMap::new();
        for (entry, bytes) in &stage0_wasms {
            let compiled =
                compiled_plugin_from_wasm_bytes_with_limits(bytes.clone(), plugin_limits)?;
            stage0_plugins.insert(entry.clone(), compiled);
        }
        let sdk_config = GcRuntimeConfig {
            fuel_budget: init_fuel,
            gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
            gc_heap_limit_bytes: memory_limit as u64,
            linear_memory_limit_bytes: memory_limit,
        };
        let sdk_engine = GcEngine::new(sdk_config)?;
        let sdk_module = Module::new(&sdk_engine.engine, sdk_wasm_bytes)
            .map_err(|e| format!("SDK module compile: {e}"))?;
        let (store, instance, type_pres) = WarmSdkRuntime::boot(
            &sdk_engine,
            &sdk_module,
            &artifact.gc.manifest,
            &artifact.gc.bundled_data,
        )?;
        let op_index = artifact
            .meta
            .runtime_ops
            .iter()
            .enumerate()
            .map(|(i, op)| (op.op_name.clone(), i as i32))
            .collect();
        let stage0_index = artifact
            .meta
            .stage0_entries
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                (
                    entry.entry_name.clone(),
                    WarmStage0Meta {
                        idx: i as i32,
                        arg_type: entry.arg_type,
                        ret_type: entry.ret_type,
                    },
                )
            })
            .collect();
        let warm_sdk = Arc::new(SharedWarmSdk(Mutex::new(WarmSdkRuntime {
            engine: sdk_engine,
            module: sdk_module,
            manifest: artifact.gc.manifest,
            bundled_data: artifact.gc.bundled_data,
            op_index,
            stage0_index,
            type_pres,
            store,
            instance,
            init_fuel,
            request_fuel,
        })));
        let transient_engine = GcEngine::new_fast(GcRuntimeConfig {
            fuel_budget: request_fuel,
            gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
            gc_heap_limit_bytes: memory_limit as u64,
            linear_memory_limit_bytes: memory_limit,
        })?;
        Ok(Self {
            meta: artifact.meta,
            sdk_sha256,
            stage0_wasms,
            stage0_plugins,
            stage0_outputs: BTreeMap::new(),
            stage0_staged_outputs: BTreeMap::new(),
            stage0_stats: TypeFnStats::default(),
            plugin_limits,
            auto_impl_cache: AutoImplCache::default().with_limits(plugin_limits),
            warm_sdk,
            transient_engine,
        })
    }

    pub fn metadata(&self) -> &SdkMetadata {
        &self.meta
    }

    pub fn auto_impl_stats(&self) -> &AutoImplStats {
        &self.auto_impl_cache.stats
    }

    pub fn call_op_json(
        &self,
        op_name: &str,
        plan_json: &[u8],
        args_json: &[u8],
    ) -> Result<Vec<u8>, SdkCallError> {
        self.warm_sdk.call_op(op_name, plan_json, args_json)
    }

    pub fn set_transient_limits(&mut self, fuel: u64, memory_limit: usize) -> Result<(), String> {
        self.transient_engine = GcEngine::new_fast(GcRuntimeConfig {
            fuel_budget: fuel,
            gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
            gc_heap_limit_bytes: memory_limit as u64,
            linear_memory_limit_bytes: memory_limit,
        })?;
        Ok(())
    }

    pub fn set_plugin_limits(&mut self, limits: PluginLimits) -> Result<(), String> {
        if self.plugin_limits.memory_limit != limits.memory_limit {
            let mut recompiled = BTreeMap::new();
            for (entry, bytes) in &self.stage0_wasms {
                let compiled =
                    compiled_plugin_from_wasm_bytes_with_limits(bytes.clone(), limits)?;
                recompiled.insert(entry.clone(), compiled);
            }
            self.stage0_plugins = recompiled;
        }
        self.plugin_limits = limits;
        self.auto_impl_cache.set_limits(limits);
        Ok(())
    }

    pub fn plugin_limits(&self) -> PluginLimits {
        self.plugin_limits
    }

    fn resolve_transient_mir(&mut self, root_module: &str, source: &str) -> Result<Mir, Vec<String>> {
        let script_crate = root_module.split('/').next().unwrap_or(root_module);
        if script_crate == self.meta.crate_name
            || self.meta.modules.iter().any(|m| {
                m.name.split('/').next().unwrap_or(&m.name) == script_crate
            })
        {
            return Err(vec![format!(
                "script module name {:?} conflicts with bundled SDK crate {:?}",
                root_module, script_crate
            )]);
        }
        let resolver = PluginResolver::Prebuilt(self.stage0_plugins.clone());
        let mut stage0_outputs = std::mem::take(&mut self.stage0_outputs);
        let mut stage0_staged_outputs = std::mem::take(&mut self.stage0_staged_outputs);
        let mut stage0_stats = self.stage0_stats.clone();

        struct SdkTransientHost<'a> {
            sdk_meta: &'a SdkMetadata,
            sdk_sha256: &'a str,
            warm_sdk: &'a Arc<SharedWarmSdk>,
            resolver: &'a PluginResolver<'a>,
            plugin_limits: PluginLimits,
            root_module: String,
            root_source: String,
            stage0_outputs: &'a mut BTreeMap<String, MetaTypeData>,
            stage0_staged_outputs: &'a mut BTreeMap<String, MetaStagedCallOutput>,
            stage0_stats: &'a mut TypeFnStats,
        }

        impl AutoImplHost for SdkTransientHost<'_> {
            fn solve(&mut self, expanded: &BTreeSet<(String, String)>) -> Mir {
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
                for iface in &self.sdk_meta.modules {
                    inventory.push(ModuleSpec {
                        native: None,
                        name: iface.name.clone(),
                        kind: ModuleKind::Source,
                        implicit_imports: vec!["std/prelude".into()],
                    });
                    texts.insert(iface.name.clone(), iface.source.clone());
                }
                inventory.push(ModuleSpec {
                    native: None,
                    name: self.root_module.clone(),
                    kind: ModuleKind::Source,
                    implicit_imports: vec!["std/prelude".into()],
                });
                texts.insert(self.root_module.clone(), self.root_source.clone());

                let roots = vec![self.root_module.clone()];
                let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
                    texts
                        .get(name)
                        .cloned()
                        .ok_or_else(|| format!("missing module {name:?}"))
                });
                if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                    return mir;
                }
                symbol_resolve::resolve(&mut mir);
                if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                    return mir;
                }

                let mut fallback = WasmGcTypeFnEvaluator::new(self.resolver)
                    .with_limits(self.plugin_limits);
                fallback.outputs = std::mem::take(self.stage0_outputs);
                fallback.staged_outputs = std::mem::take(self.stage0_staged_outputs);
                fallback.stats = self.stage0_stats.clone();
                let mut evaluator = SdkTypeFnEvaluator {
                    sdk_sha256: self.sdk_sha256,
                    warm_sdk: self.warm_sdk,
                    fallback,
                };
                type_resolve::resolve_with_hooks(
                    &mut mir,
                    CompilerOptions::default(),
                    expanded,
                    Some(&mut evaluator),
                );
                *self.stage0_outputs = std::mem::take(&mut evaluator.fallback.outputs);
                *self.stage0_staged_outputs =
                    std::mem::take(&mut evaluator.fallback.staged_outputs);
                *self.stage0_stats = evaluator.fallback.stats.clone();
                mir
            }

            fn select_auto_impls(
                &self,
                mir: &Mir,
                sealed: SealedMir<'_>,
            ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
                let ModuleTarget::Bound(root_id) = mir.roots[0] else {
                    return Err(vec![Diagnostic {
                        severity: Severity::Error,
                        message: format!("unresolved transient root module {:?}", self.root_module),
                        locs: vec![],
                    }]);
                };
                sealed.auto_impls_in_modules(&[root_id])
            }

            fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
                if target_module != self.root_module {
                    return Err(format!(
                        "SDK interface module `{target_module}` is read-only; Stage 0 plugins can only expand `{}`",
                        self.root_module
                    ));
                }
                self.root_source.push_str(snippet);
                Ok(())
            }
        }

        let mut host = SdkTransientHost {
            sdk_meta: &self.meta,
            sdk_sha256: &self.sdk_sha256,
            warm_sdk: &self.warm_sdk,
            resolver: &resolver,
            plugin_limits: self.plugin_limits,
            root_module: root_module.to_owned(),
            root_source: source.to_owned(),
            stage0_outputs: &mut stage0_outputs,
            stage0_staged_outputs: &mut stage0_staged_outputs,
            stage0_stats: &mut stage0_stats,
        };
        let expand_res = expand_auto_impls(&resolver, &mut self.auto_impl_cache, &mut host);
        self.stage0_outputs = stage0_outputs;
        self.stage0_staged_outputs = stage0_staged_outputs;
        self.stage0_stats = stage0_stats;

        match expand_res {
            Ok(mir) => {
                if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                    Err(mir.diagnostics.iter().map(|d| mir.sources.render(d)).collect())
                } else {
                    Ok(mir)
                }
            }
            Err((Some(mir), msg)) => {
                if !mir.diagnostics.is_empty() {
                    Err(mir.diagnostics.iter().map(|d| mir.sources.render(d)).collect())
                } else {
                    Err(vec![msg])
                }
            }
            Err((None, msg)) => Err(vec![msg]),
        }
    }

    pub fn compile_transient_with<T, F>(
        &mut self,
        root_module: &str,
        source: &str,
        export_name: &str,
        f: F,
    ) -> Result<T, String>
    where
        F: FnOnce(&telora_core::mir::SealedExecutable<'_>) -> Result<T, String>,
    {
        self.compile_transient_exports_with(
            root_module,
            source,
            &[export_name.to_owned()],
            |exes| f(&exes[0].1),
        )
    }

    pub fn compile_transient_exports_with<T, F>(
        &mut self,
        root_module: &str,
        source: &str,
        export_names: &[String],
        f: F,
    ) -> Result<T, String>
    where
        F: FnOnce(&[(&str, telora_core::mir::SealedExecutable<'_>)]) -> Result<T, String>,
    {
        let mut mir = self
            .resolve_transient_mir(root_module, source)
            .map_err(|ds| ds.join("\n"))?;
        if !mir.static_bindings.is_empty() {
            crate::static_eval::eval_static_bindings(
                &mut mir,
                &[],
                &crate::static_eval::StaticEvalOptions {
                    limits: self.plugin_limits,
                    disk_dir: None,
                },
            )?;
        }
        let ModuleTarget::Bound(root_id) = mir.roots[0] else {
            return Err("transient script root did not bind".into());
        };
        let root_exports = &mir.exports[root_id.index()];
        let target_of = |sym: telora_core::mir::SymbolId| -> Option<telora_core::mir::SymbolId> {
            match mir.symbols.get(sym.index())?.resolution {
                telora_core::mir::ResolveState::Bound(target) => Some(target),
                _ => Some(sym),
            }
        };
        let is_value_target = |target: telora_core::mir::SymbolId| -> bool {
            matches!(
                mir.symbols[target.index()].kind,
                SymbolKind::Declaration(BindingKind::Def | BindingKind::Let)
            )
        };
        let mut selected = Vec::new();
        if export_names.is_empty() {
            let mut seen = std::collections::BTreeSet::new();
            for &sym in root_exports {
                let symbol = &mir.symbols[sym.index()];
                let Some(target) = target_of(sym) else {
                    continue;
                };
                if !is_value_target(target) || !mir.symbol_generics[target.index()].is_empty() {
                    continue;
                }
                if seen.insert(symbol.name.as_str()) {
                    selected.push((symbol.name.as_str(), sym));
                }
            }
            if selected.is_empty() {
                return Err(
                    "transient script exports no concrete value or function definitions".into(),
                );
            }
        } else {
            let mut seen = std::collections::BTreeSet::new();
            for name in export_names {
                if !seen.insert(name.as_str()) {
                    return Err(format!("duplicate requested export `{name}`"));
                }
                let sym = *root_exports
                    .iter()
                    .find(|s| mir.symbols[s.index()].name == *name)
                    .ok_or_else(|| format!("transient script does not export `{name}`"))?;
                let target = target_of(sym).unwrap_or(sym);
                if !is_value_target(target) {
                    return Err(format!("export `{name}` is not a value or function binding"));
                }
                if !mir.symbol_generics[target.index()].is_empty() {
                    return Err(format!("export `{name}` is generic and cannot be sealed directly"));
                }
                selected.push((mir.symbols[sym.index()].name.as_str(), sym));
            }
        }
        let mut executables = Vec::with_capacity(selected.len());
        for (name, sym) in selected {
            let exe = mir.seal_export(sym).map_err(|ds| {
                ds.iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
            executables.push((name, exe));
        }
        f(&executables)
    }

    fn compile_transient_export(
        &mut self,
        root_module: &str,
        source: &str,
        export_name: &str,
    ) -> Result<GcCompiled, String> {
        let mut mir = self
            .resolve_transient_mir(root_module, source)
            .map_err(|ds| ds.join("\n"))?;
        if !mir.static_bindings.is_empty() {
            crate::static_eval::eval_static_bindings(
                &mut mir,
                &[],
                &crate::static_eval::StaticEvalOptions {
                    limits: self.plugin_limits,
                    disk_dir: None,
                },
            )?;
        }
        let exe = seal_mir_export(&mir, export_name)?;
        GcCompiled::compile_transient(&self.transient_engine, &exe)
    }

    pub fn check_source(&mut self, root_module: &str, source: &str) -> SdkCheckOutcome {
        match self.resolve_transient_mir(root_module, source) {
            Ok(mir) => match mir.seal() {
                Ok(_) => SdkCheckOutcome {
                    success: true,
                    diagnostics: mir
                        .diagnostics
                        .iter()
                        .map(|d| mir.sources.render(d))
                        .collect(),
                },
                Err(ds) => SdkCheckOutcome {
                    success: false,
                    diagnostics: ds.iter().map(|d| mir.sources.render(d)).collect(),
                },
            },
            Err(diagnostics) => SdkCheckOutcome {
                success: false,
                diagnostics,
            },
        }
    }

    pub fn eval_export(
        &mut self,
        root_module: &str,
        source: &str,
        export_name: &str,
    ) -> Result<GcEvalOutcome, String> {
        let compiled = self.compile_transient_export(root_module, source, export_name)?;
        GcSession::eval_with_bridge(&self.transient_engine, &compiled, Some(self.warm_sdk.clone()))
    }

    pub fn eval_fn_json(
        &mut self,
        root_module: &str,
        source: &str,
        export_name: &str,
        input_json: &serde_json::Value,
    ) -> Result<GcJsonCallOutcome, String> {
        let compiled = self.compile_transient_export(root_module, source, export_name)?;
        GcSession::call_root_json_with_bridge(
            &self.transient_engine,
            &compiled,
            input_json,
            Some(self.warm_sdk.clone()),
        )
    }
}

fn seal_mir_export<'a>(
    mir: &'a Mir,
    export_name: &str,
) -> Result<telora_core::mir::SealedExecutable<'a>, String> {
    let sealed = mir.seal().map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        return Err("transient script root did not bind".into());
    };
    let symbol = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == export_name)
        .ok_or_else(|| format!("transient script does not export `{export_name}`"))?;
    sealed.seal_export(symbol).map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })
}
