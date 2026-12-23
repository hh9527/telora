//! Host-managed TransformService / ServiceCollection WasmGC lifecycle and trap recovery.
use crate::{
    artifact::{GcBundledData, GcDataFormat, GcPublication, read_artifact},
    host::{GcDebugEvent, GcRuntimeConfig, StoreState},
    host_json::{parse_data_bytes_to_value_ref, parse_json_bytes_to_value_ref},
    host_util::SourceLines,
    output::{GcDiagnostic, GcValue, decode_anyref, decode_diagnostics},
    session::{GcDataInput, GcEngine, inject_data_inputs, instantiate_store},
    types::Manifest,
};
use telora_data::source::LineIndex;
use wasmtime::{ArrayRef, Module, RootScope, Store, StructRef, Val};

#[derive(Clone, Debug)]
pub struct GcInitOutcome {
    pub success: bool,
    pub diagnostics: Vec<serde_json::Value>,
}

#[derive(Clone, Copy, Debug)]
pub struct GcTransformUsage {
    pub fuel_limit: u64,
    pub fuel_consumed: u64,
    pub memory_limit_bytes: usize,
}

pub struct GcTransformSession {
    engine: GcEngine,
    module: Module,
    manifest: Manifest,
    publication: Option<GcPublication>,
    bundled_data: Vec<GcBundledData>,
    store: Store<StoreState>,
    instance: wasmtime::Instance,
    sources: Vec<String>,
    saved_sources: Vec<(String, GcDataFormat, Vec<u8>)>,
    input_src_id: u32,
    init_fuel: u64,
    request_fuel: u64,
    memory_limit: usize,
    ready: bool,
    poisoned: bool,
    init_blames_len: usize,
    last_fuel_consumed: u64,
}

impl GcTransformSession {
    pub fn load(
        wasm_bytes: &[u8],
        init_fuel: u64,
        request_fuel: u64,
        memory_limit: usize,
    ) -> Result<Self, String> {
        let artifact = read_artifact(wasm_bytes)?;
        let config = GcRuntimeConfig {
            fuel_budget: init_fuel,
            gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
            gc_heap_limit_bytes: memory_limit as u64,
            linear_memory_limit_bytes: memory_limit,
        };
        let engine = GcEngine::new(config)?;
        let module = Module::new(&engine.engine, wasm_bytes)
            .map_err(|e| format!("WasmGC service compile: {e}"))?;
        let (mut store, instance) = Self::boot_instance(
            &engine,
            &module,
            &artifact.manifest,
            &artifact.bundled_data,
        )?;
        let sources = Self::read_declared_sources(&mut store, &instance, &artifact.manifest)?;
        let input_src_id = artifact
            .manifest
            .sources
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            + 1
            + sources.len() as u32;
        Ok(Self {
            engine,
            module,
            manifest: artifact.manifest,
            publication: artifact.publication,
            bundled_data: artifact.bundled_data,
            store,
            instance,
            sources,
            saved_sources: Vec::new(),
            input_src_id,
            init_fuel,
            request_fuel,
            memory_limit,
            ready: false,
            poisoned: false,
            init_blames_len: 0,
            last_fuel_consumed: 0,
        })
    }

    fn boot_instance(
        engine: &GcEngine,
        module: &Module,
        manifest: &Manifest,
        bundled_data: &[GcBundledData],
    ) -> Result<(Store<StoreState>, wasmtime::Instance), String> {
        let (mut store, instance) = instantiate_store(engine, module, manifest)?;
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
        Ok((store, instance))
    }

    fn read_declared_sources(
        store: &mut Store<StoreState>,
        instance: &wasmtime::Instance,
        manifest: &Manifest,
    ) -> Result<Vec<String>, String> {
        let root_fn = instance
            .get_func(&mut *store, "__telora_root")
            .ok_or("WasmGC service missing __telora_root")?;
        let mut results = [Val::I32(0)];
        let mut scope = RootScope::new(&mut *store);
        root_fn
            .call(&mut scope, &[], &mut results)
            .map_err(|e| format!("WasmGC service plan evaluation failed: {e}"))?;
        let plan_ref = results[0]
            .anyref()
            .flatten()
            .copied()
            .ok_or("WasmGC service plan evaluated to null")?;
        let GcValue::Tuple(items) = decode_anyref(&mut scope, manifest, manifest.root_type, plan_ref)
            .map_err(|e| format!("WasmGC decode service plan: {e}"))?
        else {
            return Err("WasmGC service plan must be a 2-tuple".into());
        };
        let GcValue::Array(names) = items.into_iter().next().ok_or("missing plan names")? else {
            return Err("WasmGC service sources must be Array(String)".into());
        };
        names
            .into_iter()
            .map(|item| match item {
                GcValue::String(s) => Ok(s),
                _ => Err("WasmGC service source name must be String".into()),
            })
            .collect()
    }

    pub fn inject_data(&mut self, inputs: &[GcDataInput<'_>]) -> Result<(), String> {
        inject_data_inputs(&mut self.store, &self.instance, inputs)?;
        for input in inputs {
            self.bundled_data.push(GcBundledData {
                symbol: input.symbol,
                name: input.name.to_owned(),
                format: input.format,
                bytes: input.bytes.to_vec(),
            });
        }
        Ok(())
    }

    pub fn publication(&self) -> Option<&GcPublication> {
        self.publication.as_ref()
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    pub fn take_debug_events(&mut self) -> Vec<GcDebugEvent> {
        std::mem::take(&mut self.store.data_mut().debug_events)
    }

    pub fn usage(&self) -> GcTransformUsage {
        GcTransformUsage {
            fuel_limit: self.request_fuel,
            fuel_consumed: self.last_fuel_consumed,
            memory_limit_bytes: self.memory_limit,
        }
    }

    pub fn initialize(&mut self, sources: &[(&str, &[u8])]) -> Result<GcInitOutcome, String> {
        let with_fmt: Vec<(&str, GcDataFormat, &[u8])> = sources
            .iter()
            .map(|(n, b)| (*n, GcDataFormat::Json, *b))
            .collect();
        self.initialize_with_formats(&with_fmt)
    }

    pub fn initialize_with_formats(
        &mut self,
        sources: &[(&str, GcDataFormat, &[u8])],
    ) -> Result<GcInitOutcome, String> {
        if self.ready || self.poisoned {
            return Err("service initialization cannot be repeated".into());
        }
        self.poisoned = true;
        if sources.len() != self.sources.len()
            || !sources
                .iter()
                .zip(&self.sources)
                .all(|((supplied, _, _), declared)| supplied == declared)
        {
            return Err("service sources do not match declared sources".into());
        }
        self.saved_sources = sources
            .iter()
            .map(|(n, f, b)| ((*n).to_owned(), *f, b.to_vec()))
            .collect();

        let start_fuel = self.store.get_fuel().unwrap_or(0);
        let outcome =
            Self::run_service_init(&mut self.store, &self.instance, &self.manifest, sources)?;
        self.last_fuel_consumed = start_fuel.saturating_sub(self.store.get_fuel().unwrap_or(0));
        self.init_blames_len = self.store.data().blames.len();
        self.ready = outcome.success;
        self.poisoned = !outcome.success;
        Ok(outcome)
    }

    fn run_service_init(
        store: &mut Store<StoreState>,
        instance: &wasmtime::Instance,
        manifest: &Manifest,
        sources: &[(&str, GcDataFormat, &[u8])],
    ) -> Result<GcInitOutcome, String> {
        let root_fn = instance
            .get_func(&mut *store, "__telora_root")
            .ok_or("WasmGC service missing __telora_root")?;
        let init_fn = instance
            .get_func(&mut *store, "__telora_service_init")
            .ok_or("WasmGC service missing __telora_service_init")?;

        let mut parsed_pairs = Vec::with_capacity(sources.len());
        let mut sorted: Vec<(&str, GcDataFormat, &[u8])> = sources.to_vec();
        sorted.sort_by(|a, b| a.0.cmp(b.0));

        // Register virtual source ids for initialization sources so diagnostics can report source names cleanly.
        let mut src_ids = Vec::with_capacity(sorted.len());
        let next_base = store
            .data()
            .manifest
            .sources
            .iter()
            .map(|s| s.id)
            .max()
            .unwrap_or(0)
            + 1;
        for (idx, (name, _, bytes)) in sorted.iter().enumerate() {
            let sid = next_base + idx as u32;
            if let Ok(text) = core::str::from_utf8(bytes) {
                let lines = LineIndex::new(text)
                    .map(|idx| idx.ranges().collect())
                    .unwrap_or_default();
                if let Ok(lidx) = LineIndex::new(text) {
                    store.data_mut().line_indices.push((sid, SourceLines::Text(lidx)));
                }
                store.data_mut().manifest.sources.push(crate::types::SourceInfo {
                    id: sid,
                    name: format!("@service/{name}"),
                    lines,
                    module: None,
                });
            }
            src_ids.push(sid);
        }

        let mut init_status = 0i32;
        let mut parse_err_diags: Vec<serde_json::Value> = Vec::new();
        {
            let mut scope = RootScope::new(&mut *store);
            let mut plan_res = [Val::I32(0)];
            root_fn
                .call(&mut scope, &[], &mut plan_res)
                .map_err(|e| format!("WasmGC service plan failed: {e}"))?;
            for ((name, format, bytes), sid) in sorted.iter().zip(src_ids) {
                match parse_data_bytes_to_value_ref(
                    &mut scope,
                    format.to_data_plan(),
                    bytes,
                    name,
                    Some(sid),
                    0,
                )
                .map_err(|e| format!("WasmGC parse service source {name:?}: {e}"))?
                {
                    Ok(v) => parsed_pairs.push((*name, v)),
                    Err(msg) => {
                        parse_err_diags.push(serde_json::json!({
                            "severity": "Error",
                            "message": format!("@service/{name}: {msg}"),
                            "locs": []
                        }));
                    }
                }
            }
            if parse_err_diags.is_empty() {
                let mut k_vals = Vec::with_capacity(parsed_pairs.len());
                let mut v_vals = Vec::with_capacity(parsed_pairs.len());
                for (name, val_ref) in parsed_pairs {
                    let ks = crate::host::alloc_str_ref(&mut scope, 0, name.as_bytes())
                        .map_err(|e| e.to_string())?;
                    k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                    v_vals.push(Val::AnyRef(Some(val_ref.to_anyref())));
                }
                let pres = wasmtime::AsContext::as_context(&scope)
                    .data()
                    .value_pres
                    .clone()
                    .ok_or("WasmGC ValuePres not bound")?;
                let len = i32::try_from(k_vals.len()).map_err(|_| "too many service sources")?;
                let k_arr = ArrayRef::new_fixed(&mut scope, &pres.dict_keys_backing, &k_vals)
                    .map_err(|e| e.to_string())?;
                let v_arr = ArrayRef::new_fixed(&mut scope, &pres.dict_vals_backing, &v_vals)
                    .map_err(|e| e.to_string())?;
                let dict = StructRef::new(
                    &mut scope,
                    &pres.dict_val,
                    &[
                        Val::I64(0),
                        Val::AnyRef(Some(k_arr.to_anyref())),
                        Val::AnyRef(Some(v_arr.to_anyref())),
                        Val::I32(len),
                    ],
                )
                .map_err(|e| e.to_string())?;
                let mut res = [Val::I32(0)];
                let plan_val = plan_res[0].anyref().flatten().copied();
                init_fn
                    .call(
                        &mut scope,
                        &[Val::AnyRef(plan_val), Val::AnyRef(Some(dict.to_anyref()))],
                        &mut res,
                    )
                    .map_err(|e| format!("WasmGC service initialization trapped: {e:?}"))?;
                init_status = res[0].i32().unwrap_or(0);
            }
        }
        let _ = manifest;
        let mut diagnostics: Vec<serde_json::Value> = decode_diagnostics(store.data())
            .iter()
            .map(diag_to_json)
            .collect();
        diagnostics.extend(parse_err_diags);
        let success = init_status == 1 && diagnostics.iter().all(|d| d["severity"] != "Error");
        Ok(GcInitOutcome {
            success,
            diagnostics,
        })
    }

    pub fn reset(&mut self) -> Result<(), String> {
        if !self.ready && !self.poisoned {
            return Err("service is not initialized".into());
        }
        if !self.poisoned {
            if let Some(reset_fn) = self.instance.get_func(&mut self.store, "__telora_service_reset")
            {
                self.store
                    .set_fuel(self.init_fuel)
                    .map_err(|e| e.to_string())?;
                if reset_fn.call(&mut self.store, &[], &mut []).is_ok() {
                    let st = self.store.data_mut();
                    st.diagnostics.clear();
                    st.blames.truncate(self.init_blames_len);
                    st.diag_scopes.clear();
                    st.captured_diags.clear();
                    st.debug_events.clear();
                    st.last_json_blame = None;
                    st.current_init_root = -1;
                    st.active_globals.clear();
                    self.store
                        .set_fuel(self.request_fuel)
                        .map_err(|e| e.to_string())?;
                    self.last_fuel_consumed = 0;
                    return Ok(());
                }
            }
            self.poisoned = true;
        }
        let (mut fresh_store, fresh_instance) = Self::boot_instance(
            &self.engine,
            &self.module,
            &self.manifest,
            &self.bundled_data,
        )?;
        let source_refs: Vec<(&str, GcDataFormat, &[u8])> = self
            .saved_sources
            .iter()
            .map(|(n, f, b)| (n.as_str(), *f, b.as_slice()))
            .collect();
        let outcome =
            Self::run_service_init(&mut fresh_store, &fresh_instance, &self.manifest, &source_refs)?;
        if !outcome.success {
            return Err("WasmGC service recovery initialization failed".into());
        }
        self.init_blames_len = fresh_store.data().blames.len();
        {
            let st = fresh_store.data_mut();
            st.diagnostics.clear();
            st.blames.clear();
            st.diag_scopes.clear();
            st.captured_diags.clear();
            st.debug_events.clear();
            st.last_json_blame = None;
            st.current_init_root = -1;
            st.active_globals.clear();
        }
        fresh_store
            .set_fuel(self.request_fuel)
            .map_err(|e| e.to_string())?;
        self.store = fresh_store;
        self.instance = fresh_instance;
        self.poisoned = false;
        self.last_fuel_consumed = 0;
        Ok(())
    }

    pub fn transform(&mut self, input_json: &[u8]) -> Result<Vec<u8>, String> {
        if !self.ready {
            return Err("service is not initialized".into());
        }
        self.reset()?;
        self.poisoned = true;

        {
            let st = self.store.data_mut();
            st.line_indices.retain(|(id, _)| *id != self.input_src_id);
            if let Ok(text) = core::str::from_utf8(input_json)
                && let Ok(lidx) = LineIndex::new(text)
            {
                st.line_indices
                    .push((self.input_src_id, SourceLines::Text(lidx)));
            }
            if !st.manifest.sources.iter().any(|s| s.id == self.input_src_id) {
                st.manifest.sources.push(crate::types::SourceInfo {
                    id: self.input_src_id,
                    name: "<input>".to_owned(),
                    lines: vec![],
                    module: None,
                });
            }
        }
        let input_src_id = self.input_src_id;
        self.invoke_transform(move |scope| {
            parse_json_bytes_to_value_ref(scope, input_json, "<input>", Some(input_src_id), 0)
        })
    }

    pub fn transform_located(
        &mut self,
        input: &serde_json::Value,
        origins: &[crate::host_json::LocatedOrigin],
    ) -> Result<Vec<u8>, String> {
        if !self.ready {
            return Err("service is not initialized".into());
        }
        self.reset()?;
        self.poisoned = true;

        {
            let st = self.store.data_mut();
            st.line_indices.retain(|(id, _)| *id != self.input_src_id);
            if !st.manifest.sources.iter().any(|s| s.id == self.input_src_id) {
                st.manifest.sources.push(crate::types::SourceInfo {
                    id: self.input_src_id,
                    name: "<input>".to_owned(),
                    lines: vec![],
                    module: None,
                });
            }
        }
        let input_src_id = self.input_src_id;
        self.invoke_transform(move |scope| {
            crate::host_json::parse_located_json_value_to_ref(scope, input, origins, input_src_id)
        })
    }

    fn invoke_transform(
        &mut self,
        build_input: impl FnOnce(
            &mut RootScope<&mut Store<StoreState>>,
        ) -> wasmtime::Result<Result<wasmtime::Rooted<StructRef>, String>>,
    ) -> Result<Vec<u8>, String> {
        let xform_fn = self
            .instance
            .get_func(&mut self.store, "__telora_service_transform")
            .ok_or("WasmGC service missing __telora_service_transform")?;
        let str_ty_id = self
            .manifest
            .types
            .iter()
            .position(|t| t.kind == crate::types::TypeKind::String)
            .ok_or("WasmGC service manifest missing String type")? as u32;

        let start_fuel = self.store.get_fuel().unwrap_or(0);
        let mut results = [Val::I32(0)];
        enum XformCall {
            Reply(String),
            Fail,
            ParseError(String),
            Err(String),
        }
        let call_out = {
            let mut scope = RootScope::new(&mut self.store);
            match build_input(&mut scope) {
                Ok(Ok(input_ref)) => match xform_fn.call(
                    &mut scope,
                    &[Val::AnyRef(Some(input_ref.to_anyref()))],
                    &mut results,
                ) {
                    Ok(()) => match results[0].anyref().flatten().copied() {
                        Some(str_ref) => {
                            match decode_anyref(&mut scope, &self.manifest, str_ty_id, str_ref) {
                                Ok(GcValue::String(s)) => XformCall::Reply(s),
                                Ok(_) => {
                                    XformCall::Err("WasmGC service transform returned non-String".into())
                                }
                                Err(e) => {
                                    XformCall::Err(format!("WasmGC decode transform output: {e}"))
                                }
                            }
                        }
                        None => XformCall::Fail,
                    },
                    Err(err) => XformCall::Err(format!("{err:?}")),
                },
                Ok(Err(parse_err)) => XformCall::ParseError(parse_err),
                Err(e) => XformCall::Err(format!("WasmGC request input error: {e}")),
            }
        };
        self.last_fuel_consumed = start_fuel.saturating_sub(self.store.get_fuel().unwrap_or(0));

        match call_out {
            XformCall::ParseError(parse_err) => {
                self.poisoned = false;
                Ok(service_failure_bytes(&parse_err))
            }
            XformCall::Reply(reply) => {
                self.poisoned = false;
                if self.store.data().diagnostics.is_empty() {
                    Ok(reply.into_bytes())
                } else {
                    let extra: Vec<serde_json::Value> = decode_diagnostics(self.store.data())
                        .iter()
                        .map(diag_to_json)
                        .collect();
                    let mut obj: serde_json::Value = serde_json::from_str(&reply)
                        .unwrap_or_else(|_| serde_json::json!({"schema": "telora.service/v1", "ok": null, "error": false, "diagnostics": []}));
                    if let Some(arr) = obj.get_mut("diagnostics").and_then(|v| v.as_array_mut()) {
                        arr.extend(extra);
                    } else if let Some(map) = obj.as_object_mut() {
                        map.insert("diagnostics".into(), serde_json::Value::Array(extra));
                    }
                    Ok(serde_json::to_vec(&obj).expect("serializable service reply"))
                }
            }
            XformCall::Fail => {
                let diags: Vec<serde_json::Value> = decode_diagnostics(self.store.data())
                    .iter()
                    .map(diag_to_json)
                    .collect();
                self.poisoned = false;
                Ok(serde_json::to_vec(&serde_json::json!({
                    "schema": "telora.service/v1",
                    "ok": null,
                    "error": true,
                    "diagnostics": diags,
                }))
                .expect("serializable service failure"))
            }
            XformCall::Err(trap) => Err(trap),
        }
    }
}

pub fn diag_to_json(d: &GcDiagnostic) -> serde_json::Value {
    let severity = match d.severity {
        0 => "Error",
        1 => "Warning",
        _ => "Info",
    };
    let locs: Vec<serde_json::Value> = d
        .locs
        .iter()
        .map(|l| {
            serde_json::json!({
                "source": l.source,
                "start": {"line": l.start.line, "offset": l.start.offset},
                "end": {"line": l.end.line, "offset": l.end.offset},
            })
        })
        .collect();
    serde_json::json!({
        "severity": severity,
        "message": d.message,
        "locs": locs,
    })
}

pub fn service_failure_bytes(message: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": "telora.service/v1",
        "ok": null,
        "error": true,
        "diagnostics": [{"severity": "Error", "message": message, "locs": []}]
    }))
    .expect("serializable service failure")
}
