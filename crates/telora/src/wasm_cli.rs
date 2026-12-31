//! Source execution through WasmGC. The frontend stops at SealedExecutable.
mod diagnostics;
mod eval_contract;
pub(crate) mod run;
mod test_fixtures;
pub(crate) mod testing;
mod timing;
use crate::static_input::Inventory;
use std::path::PathBuf;
use telora_core::{
    Diagnostic, SourceDatabase,
    mir::{ModuleTarget, SealedMir},
    source::Severity,
};
use telora_wasm_gc::{
    GcCompiled, GcEngine, GcRuntimeConfig, GcSession,
    output::gc_value_to_serde_json,
    session::GcDataInput,
    types::Manifest,
};
use timing::PhaseTimer;

pub(crate) fn error(message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        message: message.into(),
        locs: vec![],
    }
}

pub(crate) struct OwnedDataInput {
    pub symbol: u32,
    pub name: String,
    pub format: telora_wasm_gc::artifact::GcDataFormat,
    pub src_id: u32,
    pub bytes: Vec<u8>,
}

pub(crate) fn data_inputs_as_gc(owned: &[OwnedDataInput]) -> Vec<GcDataInput<'_>> {
    owned
        .iter()
        .map(|d| GcDataInput {
            symbol: d.symbol,
            name: &d.name,
            format: d.format,
            src_id: Some(d.src_id),
            bytes: &d.bytes,
        })
        .collect()
}

pub(crate) fn prepare_data_inputs(
    manifest: &Manifest,
    inventory: &Inventory,
    sources: &mut SourceDatabase,
) -> Result<Vec<OwnedDataInput>, Vec<Diagnostic>> {
    let config = crate::execution_config();
    let mut diagnostics = Vec::new();
    let mut prepared = Vec::with_capacity(manifest.data_modules.len());
    for module in &manifest.data_modules {
        let (format, text) = match inventory.read_data_text(&module.name, config.data_limits.file_size) {
            Ok(data) => data,
            Err(message) => {
                diagnostics.push(error(message));
                continue;
            }
        };
        let source = match sources.try_add_data(module.name.clone(), text.clone()) {
            Ok(id) => id,
            Err(e) => {
                diagnostics.push(error(e.to_string()));
                continue;
            }
        };
        prepared.push(OwnedDataInput {
            symbol: module.symbol,
            name: module.name.clone(),
            format: telora_wasm_gc::artifact::GcDataFormat::from_data_plan(format),
            src_id: source.get(),
            bytes: text.into_bytes(),
        });
    }
    if diagnostics.is_empty() {
        Ok(prepared)
    } else {
        Err(diagnostics)
    }
}

pub(crate) fn emit_usage(fuel_limit: u64, fuel_consumed: u64, memory_limit: usize) {
    let _ = crate::emit_stderr(serde_json::json!({
        "schema": "telora.execution/v1",
        "record": "diagnostic",
        "severity": "info",
        "code": "execution-usage",
        "message": "Wasm execution resource usage",
        "locs": [],
        "usage": {
            "fuel": {
                "limit": fuel_limit,
                "consumed": fuel_consumed,
                "remaining": fuel_limit.saturating_sub(fuel_consumed),
            },
            "linear_memory": {
                "bytes": 0,
                "limit_bytes": memory_limit,
            }
        }
    }));
}

fn engine_with_fuel(fuel_budget: u64, memory_limit: usize) -> Result<GcEngine, String> {
    GcEngine::new_fast(GcRuntimeConfig {
        fuel_budget,
        gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
        gc_heap_limit_bytes: memory_limit as u64,
        linear_memory_limit_bytes: memory_limit,
    })
}

pub(crate) fn prepare_check(
    sealed: SealedMir<'_>,
    runtime: telora_core::RuntimeOptions,
) -> Result<(GcEngine, GcCompiled, crate::ExecutionConfig), Vec<Diagnostic>> {
    let graph = sealed.mir();
    let modules = graph
        .hir
        .iter()
        .map(|node| node.module)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let executable = sealed.seal_modules(&modules)?;
    let config = crate::execution_config_for(runtime).map_err(|e| vec![error(e)])?;
    let engine =
        engine_with_fuel(config.initialization_fuel, config.memory_limit).map_err(|e| vec![error(e)])?;
    let compiled = {
        let _timer = PhaseTimer::new("codegen_link");
        GcCompiled::compile_check(&engine, &executable).map_err(|e| vec![error(e)])?
    };
    timing::artifact_size(compiled.wasm_bytes.len());
    Ok((engine, compiled, config))
}

pub(crate) fn execute_check(
    engine: GcEngine,
    compiled: GcCompiled,
    config: crate::ExecutionConfig,
    inventory: &Inventory,
    sources: &mut SourceDatabase,
) -> Vec<(Diagnostic, Option<telora_wasm_gc::output::GcInitOrigin>)> {
    let data_owned = match prepare_data_inputs(&compiled.manifest, inventory, sources) {
        Ok(d) => d,
        Err(ds) => return ds.into_iter().map(|d| (d, None)).collect(),
    };
    let data_refs = data_inputs_as_gc(&data_owned);
    let _timer = PhaseTimer::new("initialize");
    let outcome = match GcSession::run_check(&engine, &compiled, &data_refs) {
        Ok(o) => o,
        Err(e) => return vec![(error(e), None)],
    };
    if let Err(e) = diagnostics::emit_debug_events(&outcome.debug_events) {
        return vec![(error(e), None)];
    }
    if config.report_usage {
        emit_usage(
            config.initialization_fuel,
            outcome.fuel_consumed,
            config.memory_limit,
        );
    }
    let mut diags = diagnostics::convert_with_origins(outcome.diagnostics, sources);
    if let Some(trap) = outcome.trap
        && !diags.iter().any(|(d, _)| d.severity == Severity::Error)
    {
        diags.push((error(trap), None));
    }
    diags
}

pub(crate) fn compile_tests(
    sealed: SealedMir<'_>,
    runtime: telora_core::RuntimeOptions,
) -> Result<(GcEngine, GcCompiled, crate::ExecutionConfig), String> {
    let graph = sealed.mir();
    let modules = graph
        .hir
        .iter()
        .map(|node| node.module)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let executable = sealed.seal_modules(&modules).map_err(|diagnostics| {
        diagnostics
            .iter()
            .map(|d| graph.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let config = crate::execution_config_for(runtime)?;
    let engine = engine_with_fuel(config.initialization_fuel, config.memory_limit)?;
    let compiled = {
        let _timer = PhaseTimer::new("codegen_link");
        GcCompiled::compile_tests(&engine, &executable)?
    };
    timing::artifact_size(compiled.wasm_bytes.len());
    Ok((engine, compiled, config))
}

pub(crate) fn solve_and_expand_export(
    inventory: &mut Inventory,
    root: &str,
    export_name: &str,
    transform: bool,
) -> Result<telora_core::mir::Mir, String> {
    struct ExportHost<'a> {
        inventory: &'a mut Inventory,
        root: String,
        export_name: String,
        transform: bool,
        transform_error: Option<String>,
    }
    impl telora_wasm_gc::auto_impl::AutoImplHost for ExportHost<'_> {
        fn solve(
            &mut self,
            expanded: &std::collections::BTreeSet<(String, String)>,
        ) -> telora_core::mir::Mir {
            if self.transform {
                match self
                    .inventory
                    .solve_transform_with_expanded(&self.root, expanded)
                {
                    Ok(mir) => mir,
                    Err(e) => {
                        self.transform_error = Some(e);
                        telora_core::mir::Mir::default()
                    }
                }
            } else {
                self.inventory.solve_with_expanded(&self.root, expanded)
            }
        }
        fn select_auto_impls(
            &self,
            mir: &telora_core::mir::Mir,
            sealed: SealedMir<'_>,
        ) -> Result<Vec<telora_core::mir::AutoImplId>, Vec<Diagnostic>> {
            let ModuleTarget::Bound(module) = mir.roots[0] else {
                return Err(vec![error("unresolved Wasm entry module")]);
            };
            let symbol = *mir.exports[module.index()]
                .iter()
                .find(|id| mir.symbols[id.index()].name == self.export_name)
                .ok_or_else(|| vec![error(format!("module has no export {:?}", self.export_name))])?;
            sealed.auto_impls_for_export(symbol)
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.inventory
                .append_generated_source(target_module, snippet)
        }
        fn expansion_plan_id(&self) -> Option<String> {
            Some(format!(
                "export:{}:{}:{}",
                self.root, self.export_name, self.transform
            ))
        }
        fn read_module_source(&self, module_name: &str) -> Option<String> {
            self.inventory.read_original_source(module_name)
        }
    }

    let workspace = inventory.workspace();
    let resolver = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm_gc::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let plugin_limits = crate::execution_config_for(inventory.runtime_options())
        .unwrap_or_else(|_| crate::execution_config())
        .plugin_limits();
    let mut cache = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::AutoImplCache::with_disk_dir(
            ws.root().join(".telora-cache/auto-impl"),
        ),
        None => telora_wasm_gc::auto_impl::AutoImplCache::default(),
    }
    .with_limits(plugin_limits);
    let mut host = ExportHost {
        inventory,
        root: root.to_owned(),
        export_name: export_name.to_owned(),
        transform,
        transform_error: None,
    };
    match telora_wasm_gc::auto_impl::expand_auto_impls(&resolver, &mut cache, &mut host) {
        Ok(mir) => Ok(mir),
        Err((_, msg)) if host.transform_error.is_some() => {
            Err(host.transform_error.unwrap_or(msg))
        }
        Err((Some(mir), msg)) => {
            let rendered = mir
                .diagnostics
                .iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n");
            if rendered.is_empty() {
                Err(msg)
            } else {
                Err(rendered)
            }
        }
        Err((None, msg)) => Err(msg),
    }
}

pub(crate) fn solve_and_expand_modules(
    inventory: &mut Inventory,
    roots: &[String],
) -> Result<telora_core::mir::Mir, (Option<telora_core::mir::Mir>, String)> {
    struct ModulesHost<'a> {
        inventory: &'a mut Inventory,
        roots: Vec<String>,
    }
    impl telora_wasm_gc::auto_impl::AutoImplHost for ModulesHost<'_> {
        fn solve(
            &mut self,
            expanded: &std::collections::BTreeSet<(String, String)>,
        ) -> telora_core::mir::Mir {
            self.inventory
                .solve_roots_with_expanded(&self.roots, expanded)
        }
        fn select_auto_impls(
            &self,
            mir: &telora_core::mir::Mir,
            sealed: SealedMir<'_>,
        ) -> Result<Vec<telora_core::mir::AutoImplId>, Vec<Diagnostic>> {
            let modules = mir
                .hir
                .iter()
                .map(|node| node.module)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            sealed.auto_impls_in_modules(&modules)
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.inventory
                .append_generated_source(target_module, snippet)
        }
        fn expansion_plan_id(&self) -> Option<String> {
            Some(format!("modules:{}", self.roots.join(",")))
        }
        fn read_module_source(&self, module_name: &str) -> Option<String> {
            self.inventory.read_original_source(module_name)
        }
    }

    let workspace = inventory.workspace();
    let resolver = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm_gc::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let plugin_limits = crate::execution_config_for(inventory.runtime_options())
        .unwrap_or_else(|_| crate::execution_config())
        .plugin_limits();
    let mut cache = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::AutoImplCache::with_disk_dir(
            ws.root().join(".telora-cache/auto-impl"),
        ),
        None => telora_wasm_gc::auto_impl::AutoImplCache::default(),
    }
    .with_limits(plugin_limits);
    let mut host = ModulesHost {
        inventory,
        roots: roots.to_vec(),
    };
    telora_wasm_gc::auto_impl::expand_auto_impls(&resolver, &mut cache, &mut host)
}

/// Pre-Seal-only expansion for `check --only-types` and `query`.
/// Zero-overhead fast path when `initial_mir.auto_inherents` is empty.
pub(crate) fn expand_auto_inherents_only(
    inventory: &mut Inventory,
    initial_mir: telora_core::mir::Mir,
    solve: impl FnMut(&mut Inventory) -> telora_core::mir::Mir,
) -> Result<telora_core::mir::Mir, String> {
    if initial_mir.auto_inherents.is_empty() {
        return Ok(initial_mir);
    }
    struct OnlyHost<'a, F> {
        inventory: &'a mut Inventory,
        solve: F,
    }
    impl<F: FnMut(&mut Inventory) -> telora_core::mir::Mir>
        telora_wasm_gc::auto_impl::AutoInherentHost for OnlyHost<'_, F>
    {
        fn solve(&mut self) -> Result<telora_core::mir::Mir, ()> {
            Ok((self.solve)(self.inventory))
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.inventory
                .append_generated_source(target_module, snippet)
        }
    }

    let workspace = inventory.workspace();
    let resolver = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm_gc::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let plugin_limits = crate::execution_config_for(inventory.runtime_options())
        .unwrap_or_else(|_| crate::execution_config())
        .plugin_limits();
    let mut cache = match workspace.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::AutoImplCache::with_disk_dir(
            ws.root().join(".telora-cache/auto-impl"),
        ),
        None => telora_wasm_gc::auto_impl::AutoImplCache::default(),
    }
    .with_limits(plugin_limits);
    let mut host = OnlyHost { inventory, solve };
    match telora_wasm_gc::auto_impl::expand_auto_inherents_from_initial(
        initial_mir,
        &resolver,
        &mut cache,
        &mut host,
    ) {
        Ok(mir) | Err(telora_wasm_gc::auto_impl::AutoInherentExpandError::DiagnosticMir(mir)) => {
            Ok(mir)
        }
        Err(telora_wasm_gc::auto_impl::AutoInherentExpandError::Message(msg)) => Err(msg),
        Err(telora_wasm_gc::auto_impl::AutoInherentExpandError::Cancelled) => {
            Err("auto_inherent expansion cancelled".into())
        }
    }
}

pub(crate) fn evaluate_statics_for_inventory(
    mir: &mut telora_core::mir::Mir,
    inventory: &Inventory,
    config: &crate::ExecutionConfig,
) -> Result<(), String> {
    if mir.static_bindings.is_empty() {
        return Ok(());
    }
    let mut owned = Vec::new();
    for (idx, module) in mir.modules.iter().enumerate() {
        if module.kind != telora_core::mir::ModuleKind::Data {
            continue;
        }
        let (format, text) =
            inventory.read_data_text(&module.name, config.data_limits.file_size)?;
        owned.push(OwnedDataInput {
            symbol: idx as u32,
            name: module.name.clone(),
            format: telora_wasm_gc::artifact::GcDataFormat::from_data_plan(format),
            src_id: 0,
            bytes: text.into_bytes(),
        });
    }
    let data_refs = data_inputs_as_gc(&owned);
    let options = telora_wasm_gc::static_eval::StaticEvalOptions {
        limits: config.plugin_limits(),
        disk_dir: inventory
            .workspace()
            .map(|ws| ws.root().join(".telora-cache/static-eval")),
    };
    telora_wasm_gc::static_eval::eval_static_bindings(mir, &data_refs, &options)?;
    Ok(())
}

pub(crate) fn eval(
    context: PathBuf,
    module: &str,
    export: &str,
    raw: bool,
    output: Option<PathBuf>,
) -> Result<i32, String> {
    let timer = PhaseTimer::new("frontend");
    let mut inventory = Inventory::new(&context, module.starts_with("std/"))?;
    let root = inventory.select(module)?;
    let mut mir = solve_and_expand_export(&mut inventory, &root, export, false)?;
    let config = crate::execution_config_for(inventory.runtime_options())?;
    evaluate_statics_for_inventory(&mut mir, &inventory, &config)?;
    let sealed = mir.seal().map_err(|diagnostics| {
        mir.diagnostics
            .iter()
            .chain(&diagnostics)
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let ModuleTarget::Bound(module_id) = mir.roots[0] else {
        return Err("unresolved Wasm eval module".into());
    };
    let symbol = *mir.exports[module_id.index()]
        .iter()
        .find(|id| mir.symbols[id.index()].name == export)
        .ok_or_else(|| format!("module has no export {export:?}"))?;
    eval_contract::validate(&mir, symbol, raw)?;
    let executable = sealed.seal_export(symbol).map_err(|diagnostics| {
        diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    drop(timer);

    let engine = engine_with_fuel(config.request_fuel, config.memory_limit)?;
    let compiled = {
        let _timer = PhaseTimer::new("codegen_link");
        GcCompiled::compile_transient(&engine, &executable)?
    };
    timing::artifact_size(compiled.wasm_bytes.len());
    let is_value = compiled.manifest.value_type == Some(compiled.manifest.root_type);
    let is_string = matches!(
        compiled.manifest.types.get(compiled.manifest.root_type as usize),
        Some(desc) if matches!(desc.kind, telora_wasm_gc::types::TypeKind::String)
    );
    if !is_value && !(raw && is_string) {
        let msg = if raw {
            "eval --raw export: expected String or Value (std/value.Value)"
        } else {
            "eval export: expected Value (std/value.Value)"
        };
        return Err(msg.into());
    }

    let data_owned = prepare_data_inputs(&compiled.manifest, &inventory, &mut mir.sources)
        .map_err(|ds| {
            ds.iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    let data_refs = data_inputs_as_gc(&data_owned);
    let _timer = PhaseTimer::new("export_output");
    let outcome = GcSession::eval_with_data(&engine, &compiled, &data_refs)?;
    diagnostics::emit_debug_events(&outcome.debug_events)?;
    if config.report_usage {
        emit_usage(config.request_fuel, outcome.fuel_consumed, config.memory_limit);
    }
    let diags = diagnostics::convert(outcome.diagnostics, &mir.sources);
    let gc_val =
        diagnostics::finish_outcome(&diags, &mir.sources, outcome.value, outcome.trap)?;
    let json_val =
        gc_value_to_serde_json(&gc_val, &compiled.manifest, compiled.manifest.root_type)?;
    if raw {
        let serde_json::Value::String(raw_text) = json_val else {
            return Err("eval --raw: expected String or Value::String".into());
        };
        if let Some(path) = output {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
            }
            std::fs::write(&path, raw_text.as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        } else {
            print!("{raw_text}");
        }
    } else {
        let text = serde_json::to_string(&json_val).map_err(|e| e.to_string())?;
        if let Some(path) = output {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
            }
            std::fs::write(&path, format!("{text}\n").as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        } else {
            println!("{text}");
        }
    }
    Ok(0)
}
