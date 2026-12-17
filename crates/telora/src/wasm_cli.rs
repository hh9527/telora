//! Source execution through Wasm. The frontend stops at SealedExecutable.
mod diagnostics;
mod eval_contract;
pub(crate) mod run;
mod test_fixtures;
pub(crate) mod testing;
mod timing;
use crate::static_input::Inventory;
use std::path::PathBuf;
use telora_core::{
    Diagnostic,
    mir::{ModuleTarget, SealedExecutable, SealedMir},
    source::Severity,
};
use timing::PhaseTimer;

fn load_session(
    bytes: &[u8],
    runtime: telora_core::RuntimeOptions,
) -> Result<telora_wasm::session::Session, String> {
    timing::artifact_size(bytes.len());
    let config = crate::execution_config_for(runtime)?;
    let mut session = telora_wasm::session::Session::load_with_limits(
        bytes,
        config.initialization_fuel,
        config.memory_limit,
    )?;
    session.set_request_fuel(config.request_fuel);
    if config.report_usage {
        session.usage_reporter = Some(|usage| {
            let _ = crate::emit_stderr(serde_json::json!({
                "schema": "telora.execution/v1", "record": "diagnostic",
                "severity": "info", "code": "execution-usage",
                "message": "Wasm execution resource usage", "locs": [],
                "usage": {
                    "fuel": {"limit": usage.fuel_budget,
                        "consumed": usage.fuel_budget.saturating_sub(usage.fuel_remaining),
                        "remaining": usage.fuel_remaining},
                    "linear_memory": {"bytes": usage.memory_bytes, "limit_bytes": usage.memory_limit}
                }
            }));
        });
    }
    Ok(session)
}

pub(crate) fn error(message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        severity: Severity::Error,
        message: message.into(),
        locs: vec![],
    }
}

fn compile(
    executable: &SealedExecutable<'_>,
    runtime: telora_core::RuntimeOptions,
) -> Result<telora_wasm::session::Session, String> {
    let bytes = {
        let _timer = PhaseTimer::new("codegen_link");
        telora_wasm::compile_executable(executable)?
    };
    let _timer = PhaseTimer::new("engine_load");
    // Use the engine's stopping boundary, including linked Rust library work.
    // No conversion to Telora operations or allocation costs is required.
    load_session(&bytes, runtime)
}

pub(crate) fn compile_check(
    sealed: SealedMir<'_>,
    runtime: telora_core::RuntimeOptions,
) -> Result<telora_wasm::session::Session, String> {
    compile_modules(sealed, true, runtime)
}

pub(crate) fn compile_tests(
    sealed: SealedMir<'_>,
    runtime: telora_core::RuntimeOptions,
) -> Result<telora_wasm::session::Session, String> {
    compile_modules(sealed, false, runtime)
}

fn compile_modules(
    sealed: SealedMir<'_>,
    check: bool,
    runtime: telora_core::RuntimeOptions,
) -> Result<telora_wasm::session::Session, String> {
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
    if !check {
        return compile(&executable, runtime);
    }
    let bytes = {
        let _timer = PhaseTimer::new("codegen_link");
        telora_wasm::compile_check(&executable)?
    };
    let _timer = PhaseTimer::new("engine_load");
    load_session(&bytes, runtime)
}

pub(crate) fn initialize(
    session: &mut telora_wasm::session::Session,
    inventory: &Inventory,
    sources: &mut telora_core::SourceDatabase,
) -> Result<(), String> {
    initialize_diagnostics(session, inventory, sources).map_err(|diagnostics| {
        diagnostics
            .iter()
            .map(|d| sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

pub(crate) fn initialize_diagnostics(
    session: &mut telora_wasm::session::Session,
    inventory: &Inventory,
    sources: &mut telora_core::SourceDatabase,
) -> Result<(), Vec<Diagnostic>> {
    let timer = PhaseTimer::new("data_input");
    session
        .set_debug_enabled(true)
        .map_err(|e| vec![error(e)])?;
    let mut diagnostics = vec![];
    let mut prepared = vec![];
    for module in session.manifest.data_modules.clone() {
        let (format, text) = match inventory.read_data_text(
            &module.name,
            crate::execution_config().data_limits.file_size,
        ) {
            Ok(data) => data,
            Err(message) => {
                diagnostics.push(error(message));
                continue;
            }
        };
        let source = sources
            .try_add_data(module.name, text)
            .map_err(|e| vec![error(e.to_string())])?;
        let value = match session
            .parse_data_source(sources.get(source), format)
            .map_err(|e| vec![error(e)])?
        {
            Ok(value) => value,
            Err(errors) => {
                diagnostics
                    .extend(diagnostics::parsed(errors, sources).map_err(|e| vec![error(e)])?);
                continue;
            }
        };
        prepared.push((module.symbol, value));
    }
    if !diagnostics.is_empty() {
        return Err(diagnostics);
    }
    for (symbol, value) in prepared {
        session
            .inject_data_value(symbol, value)
            .map_err(|e| vec![error(e)])?;
    }
    drop(timer);
    let _timer = PhaseTimer::new("initialize");
    let result = session.initialize();
    if result.is_ok() {
        timing::initialization_heap(session).map_err(|e| vec![error(e)])?;
    }
    if result.is_err() {
        Err(check_diagnostics(session, sources, result))
    } else {
        Ok(())
    }
}

pub(crate) fn check_diagnostics(
    session: &telora_wasm::session::Session,
    sources: &telora_core::SourceDatabase,
    result: Result<(), String>,
) -> Vec<Diagnostic> {
    let mut diagnostics = match diagnostics::collect(session, sources) {
        Ok(diagnostics) => diagnostics,
        Err(message) => vec![error(message)],
    };
    if let Err(message) = result {
        if !diagnostics.iter().any(|d| d.severity == Severity::Error) {
            let mut diagnostic = error(message);
            if let Ok(Some(root)) = session.active_initialization_root() {
                if let Some(location) = diagnostics::location(sources, root.origin) {
                    diagnostic.locs.push(location);
                }
                let root_name = match root.name {
                    Some(name) => format!("{name} ({}#{})", root.module, root.node),
                    None => format!("{}#{}", root.module, root.node),
                };
                diagnostic
                    .message
                    .push_str(&format!("; initialization root: {root_name}"));
            }
            if let Ok(usage) = session.arena_usage() {
                diagnostic.message.push_str(&format!(
                    "; language arenas: words={} bytes, content={} bytes",
                    usage.words, usage.content
                ));
            }
            diagnostics.push(diagnostic);
        }
    }
    diagnostics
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
    impl telora_wasm::auto_impl::AutoImplHost for ExportHost<'_> {
        fn solve(&mut self, expanded: &std::collections::BTreeSet<(String, String)>) -> telora_core::mir::Mir {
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
            sealed
                .seal_export(symbol)
                .map(|exe| exe.auto_impls().to_vec())
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.inventory.append_generated_source(target_module, snippet)
        }
    }

    let workspace = inventory.workspace();
    let resolver = match workspace.as_deref() {
        Some(ws) => telora_wasm::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let mut cache = match workspace.as_deref() {
        Some(ws) => {
            telora_wasm::auto_impl::AutoImplCache::with_disk_dir(ws.root().join(".telora-cache/auto-impl"))
        }
        None => telora_wasm::auto_impl::AutoImplCache::default(),
    };
    let mut host = ExportHost {
        inventory,
        root: root.to_owned(),
        export_name: export_name.to_owned(),
        transform,
        transform_error: None,
    };
    match telora_wasm::auto_impl::expand_auto_impls(&resolver, &mut cache, &mut host) {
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
    impl telora_wasm::auto_impl::AutoImplHost for ModulesHost<'_> {
        fn solve(&mut self, expanded: &std::collections::BTreeSet<(String, String)>) -> telora_core::mir::Mir {
            self.inventory.solve_roots_with_expanded(&self.roots, expanded)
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
            sealed
                .seal_modules(&modules)
                .map(|exe| exe.auto_impls().to_vec())
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.inventory.append_generated_source(target_module, snippet)
        }
    }

    let workspace = inventory.workspace();
    let resolver = match workspace.as_deref() {
        Some(ws) => telora_wasm::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let mut cache = match workspace.as_deref() {
        Some(ws) => {
            telora_wasm::auto_impl::AutoImplCache::with_disk_dir(ws.root().join(".telora-cache/auto-impl"))
        }
        None => telora_wasm::auto_impl::AutoImplCache::default(),
    };
    let mut host = ModulesHost {
        inventory,
        roots: roots.to_vec(),
    };
    telora_wasm::auto_impl::expand_auto_impls(&resolver, &mut cache, &mut host)
}

pub(crate) fn eval(context: PathBuf, module: &str, export: &str) -> Result<i32, String> {
    let timer = PhaseTimer::new("frontend");
    let mut inventory = Inventory::new(&context, module.starts_with("std/"))?;
    let root = inventory.select(module)?;
    let mut mir = solve_and_expand_export(&mut inventory, &root, export, false)?;
    let sealed = mir.seal().map_err(|diagnostics| {
        mir.diagnostics
            .iter()
            .chain(&diagnostics)
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let ModuleTarget::Bound(module) = mir.roots[0] else {
        return Err("unresolved Wasm eval module".into());
    };
    let symbol = *mir.exports[module.index()]
        .iter()
        .find(|id| mir.symbols[id.index()].name == export)
        .ok_or_else(|| format!("module has no export {export:?}"))?;
    eval_contract::validate(&mir, symbol)?;
    let executable = sealed.seal_export(symbol).map_err(|diagnostics| {
        diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    drop(timer);
    let mut session = compile(&executable, inventory.runtime_options())?;
    if session.manifest.value_type != Some(session.manifest.entry_type) {
        return Err("eval export: expected Value (std/value.Value)".into());
    }
    let result = initialize(&mut session, &inventory, &mut mir.sources);
    diagnostics::finish(&session, &mir.sources, 0, result)?;
    let before = session.diagnostics()?.len();
    let result = {
        let _timer = PhaseTimer::new("export_output");
        session.eval()
    };
    println!(
        "{}",
        diagnostics::finish(&session, &mir.sources, before, result)?
    );
    Ok(0)
}
