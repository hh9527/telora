//! Read-only CLI consumers of the new MIR, including unsuccessful pass outcomes.
use crate::{
    ModuleSelector, QUERY_SCHEMA, QueryArgs, QueryCommand, QueryPosition, ShowKind, emit,
    kind_name, static_input::Inventory,
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Instant};
use telora_core::{
    Location, PositionEncoding, TextPosition,
    mir::{Mir, ModuleState, ResolveState, Symbol, SymbolId, SymbolKind, TypeState},
    mir_query::MirQuery,
    source::{Diagnostic, Severity},
    syntax::kinds::BindingKind,
};

fn location(mir: &Mir, loc: Location) -> Value {
    let source = mir.sources.get(loc.source);
    let start = source.utf8_position(loc.start);
    let end = source.utf8_position(loc.end);
    json!({"line": start.line+1, "column": start.character, "end_line": end.line+1, "end_column": end.character})
}

pub(crate) fn diagnostic(mir: &Mir, schema: &str, root: &str, d: &Diagnostic) -> Value {
    let module = d
        .locs
        .first()
        .and_then(|loc| {
            mir.modules.iter().find_map(|module| match module.state {
                ModuleState::Source { source, .. } if source == loc.source => {
                    Some(module.name.as_str())
                }
                _ => None,
            })
        })
        .unwrap_or(root);
    json!({"schema": schema, "module": module, "session": root, "record": "diagnostic",
        "constraint_ids": mir.type_conflicts.iter().enumerate().filter_map(|(id, conflict)|
            conflict.diagnostic.and_then(|index| mir.diagnostics.get(index))
                .filter(|original| std::ptr::eq(*original, d)).map(|_| id)).collect::<Vec<_>>(),
        "severity": match d.severity { Severity::Error => "error", Severity::Warning => "warning", Severity::Info => "info" },
        "message": d.message,
        "locs": d.locs.iter().map(|loc| json!({"source": mir.sources.get(loc.source).name.as_ref(),
            "location": location(mir, *loc)})).collect::<Vec<_>>()})
}

pub fn check(context: PathBuf, args: crate::CheckArgs, schema: &str) -> Result<i32, String> {
    let types_only = args.types_only || args.dump_types_layout.is_some();
    let started = Instant::now();
    let mut inventory = Inventory::new(
        &context,
        args.module_id
            .as_deref()
            .is_some_and(|s| s.starts_with("std/")),
    )?;
    let mut roots = if let Some(selector) = &args.module_id {
        vec![inventory.select(selector)?]
    } else {
        inventory.check_roots(args.lib, args.tests)?
    };
    let root = if args.module_id.is_some() {
        roots[0].clone()
    } else {
        match (args.lib, args.tests) {
            (true, true) => "--lib --tests",
            (true, false) => "--lib",
            _ => "--tests",
        }
        .to_owned()
    };
    let catalog_seconds = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let mut mir = if roots.is_empty() {
        inventory.solve_roots(&roots)
    } else if types_only {
        let initial = inventory.solve_roots(&roots);
        crate::wasm_cli::expand_auto_inherents_only(&mut inventory, initial, |inv| {
            inv.solve_roots(&roots)
        })?
    } else {
        match crate::wasm_cli::solve_and_expand_modules(&mut inventory, &roots) {
            Ok(mir) => mir,
            Err((Some(mir), _)) => mir,
            Err((None, message)) => return Err(message),
        }
    };
    if args.module_id.is_none() {
        roots = mir
            .roots
            .iter()
            .filter_map(|target| match target {
                telora_core::mir::ModuleTarget::Bound(id) => {
                    Some(mir.modules[id.index()].name.clone())
                }
                _ => None,
            })
            .collect();
        roots.sort();
    }
    let unproven_bounds = mir
        .bound_requirements
        .iter()
        .filter(|r| !r.state.is_proven())
        .count();
    let static_failed = mir
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
        || !mir.type_unknowns.is_empty()
        || !mir.type_conflicts.is_empty()
        || unproven_bounds != 0;
    let mut static_eval_error = None;
    if !types_only && !static_failed && !mir.static_bindings.is_empty() {
        match crate::execution_config_for(inventory.runtime_options()) {
            Ok(cfg) => {
                if let Err(msg) =
                    crate::wasm_cli::evaluate_statics_for_inventory(&mut mir, &inventory, &cfg)
                {
                    static_eval_error = Some(msg);
                }
            }
            Err(msg) => static_eval_error = Some(msg),
        }
    }
    let (sealed, seal_diagnostics) = if static_failed || static_eval_error.is_some() {
        (None, vec![])
    } else {
        match mir.seal() {
            Ok(sealed) => (Some(sealed), vec![]),
            Err(diagnostics) => (None, diagnostics),
        }
    };
    if let Some(msg) = static_eval_error {
        return Err(msg);
    }
    let static_failed = static_failed || !seal_diagnostics.is_empty();
    let static_seconds = started.elapsed().as_secs_f64();
    if let (Some(path), Some(sealed)) = (&args.dump_types_layout, &sealed) {
        let entries = if roots.is_empty() {
            vec![]
        } else {
            telora_core::candidate_layout::calculate(sealed)?
        };
        let mut templates = 0;
        let mut compile_time = 0;
        let mut uninhabited = 0;
        let mut layouts = Vec::with_capacity(entries.len());
        for entry in &entries {
            match entry.layout {
                telora_core::candidate_layout::State::Template { .. } => templates += 1,
                telora_core::candidate_layout::State::CompileTime { .. } => compile_time += 1,
                telora_core::candidate_layout::State::Uninhabited { .. } => uninhabited += 1,
                _ => {}
            }
            let type_name = MirQuery::new(sealed.mir()).type_name(entry.id());
            layouts.push(json!({"type_name": type_name, "entry": entry}));
        }
        let report = json!({"schema": "telora.types-layout/v1", "candidate": true, "roots": roots,
            "target": {"word_bytes": 8, "heap_id_bytes": 4, "type_id_bytes": 4},
            "types": layouts, "summary": {"types": entries.len(), "pending": 0, "templates": templates,
                "compile_time": compile_time, "uninhabited": uninhabited,
                "known": entries.len()-templates-compile_time-uninhabited, "closed": true},
            "header": {"loc_offset": 0, "type_id_offset": 12, "data_offset": 16},
            "offset_bases": {"members": "object_start", "variants": "value_start"}});
        write_layout_report(path, &report)?;
    }
    let execution_started = Instant::now();
    let mut execution_diagnostics = vec![];
    let has_execution = match &sealed {
        Some(sealed) if !types_only && !roots.is_empty() => {
            let modules = sealed
                .mir()
                .hir
                .iter()
                .map(|node| node.module)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            sealed.has_module_roots(&modules)
        }
        _ => false,
    };
    let prepared = if let (Some(sealed), true) = (sealed, has_execution) {
        Some(crate::wasm_cli::prepare_check(
            sealed,
            inventory.runtime_options(),
        ))
    } else {
        None
    };
    if let Some(prepared) = prepared {
        execution_diagnostics = match prepared {
            Ok((engine, compiled, config)) => crate::wasm_cli::execute_check(
                engine,
                compiled,
                config,
                &inventory,
                &mut mir.sources,
            ),
            Err(ds) => ds.into_iter().map(|d| (d, None)).collect(),
        };
    }
    let execution_seconds = if !has_execution {
        0.0
    } else {
        execution_started.elapsed().as_secs_f64()
    };
    let failed = static_failed
        || execution_diagnostics
            .iter()
            .any(|(d, _)| d.severity == Severity::Error);
    for d in mir.diagnostics.iter().chain(&seal_diagnostics) {
        emit(diagnostic(&mir, schema, &root, d))?;
    }
    for (d, init) in &execution_diagnostics {
        let mut record = diagnostic(&mir, schema, &root, d);
        if let Some(origin) = init {
            record["initialization"] = serde_json::to_value(origin).map_err(|e| e.to_string())?;
        }
        emit(record)?;
    }
    let check_seconds = static_seconds + execution_seconds;
    emit(
        json!({"schema": schema, "module": root, "record": "summary",
        "status": if failed { "error" } else { "ok" }, "types_only": types_only,
        "roots": roots,
        "dependencies": mir.modules.iter().filter(|m| !matches!(m.state, ModuleState::Unloaded)
            && inventory.entries.get(&m.name).is_some_and(|entry| entry.origin != "builtin")
            && roots.binary_search(&m.name).is_err()).count(),
        "unknown_types": mir.type_unknowns.len(), "type_conflicts": mir.type_conflicts.len(),
        "bound_requirements": mir.bound_requirements.len(), "unproven_bounds": unproven_bounds,
        "check_seconds": check_seconds, "static_seconds": static_seconds, "execution_seconds": execution_seconds,
        "catalog_seconds": catalog_seconds}),
    )?;
    Ok(i32::from(failed))
}

/// Stage in the destination directory so replacement stays on one filesystem.
/// Serialization and write failures leave an existing destination untouched.
fn write_layout_report(path: &std::path::Path, report: &Value) -> Result<(), String> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let write = || -> Result<(), Box<dyn std::error::Error>> {
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut staged, report)?;
        staged.write_all(b"\n")?;
        staged.flush()?;
        staged.persist(path)?;
        Ok(())
    };
    write().map_err(|e| format!("cannot pub type layouts to {}: {e}", path.display()))
}

fn type_fields(mir: &Mir, state: TypeState) -> (Option<usize>, Option<String>, &'static str) {
    match state {
        TypeState::Known(id) => (
            Some(id.index()),
            Some(MirQuery::new(mir).type_name(id)),
            "Known",
        ),
        TypeState::Unknown => (None, None, "Unknown"),
        TypeState::Conflicted(_) => (None, None, "Conflicted"),
        TypeState::ProxyTo(_) | TypeState::Structure(_) => {
            unreachable!("type pass normalizes all slots")
        }
    }
}

fn kind(symbol: &Symbol) -> Option<ShowKind> {
    match symbol.kind {
        SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType) => {
            Some(ShowKind::Type)
        }
        SymbolKind::Declaration(BindingKind::Let) => Some(ShowKind::Let),
        SymbolKind::Declaration(BindingKind::Def | BindingKind::Decl | BindingKind::Native) => {
            Some(ShowKind::Def)
        }
        SymbolKind::Import | SymbolKind::Namespace(_) => Some(ShowKind::Use),
        _ => None,
    }
}

fn resolve_fields(state: &ResolveState) -> (&'static str, Option<usize>) {
    match state {
        ResolveState::Bound(id) => ("Bound", Some(id.index())),
        ResolveState::Unresolved => ("Unresolved", None),
        ResolveState::Conflicted(_) => ("Conflicted", None),
        ResolveState::Member { .. } => ("Member", None),
        ResolveState::Pending => unreachable!("symbol pass closes all references"),
    }
}

fn definition(mir: &Mir, root: &str, id: SymbolId, kind: ShowKind) -> Value {
    let index = id.index();
    let symbol = &mir.symbols[index];
    let (type_id, _, state) = type_fields(mir, MirQuery::new(mir).symbol_type(id));
    let ty = MirQuery::new(mir).symbol_signature(id);
    let (resolution, target_id) = resolve_fields(&symbol.resolution);
    let loc = MirQuery::new(mir)
        .definition_locations(id)
        .next()
        .map(|loc| location(mir, loc));
    let target = match symbol.kind {
        SymbolKind::Namespace(id) => Some(mir.modules[id.index()].name.as_str()),
        _ => None,
    };
    json!({"schema": QUERY_SCHEMA, "module": root, "record": "definition", "authority": "authoritative",
        "symbol_id": index, "name": symbol.name, "kind": kind_name(kind), "type_id": type_id,
        "type": ty, "state": state, "failed_constraints": symbol_failures(mir, id),
        "resolution": resolution, "target_id": target_id, "target": target, "location": loc})
}

fn symbol_failures(mir: &Mir, symbol: SymbolId) -> Vec<usize> {
    let target = match mir.symbols[symbol.index()].resolution {
        ResolveState::Bound(target) => target,
        _ => symbol,
    };
    mir.symbols[target.index()]
        .declarations
        .iter()
        .flat_map(|&node| mir.type_conflicts_in(node))
        .map(|id| id.index())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn position_range(
    mir: &Mir,
    module: usize,
    at: &QueryPosition,
) -> Result<(telora_core::source::SourceId, u32, u32), String> {
    let ModuleState::Source { source, .. } = mir.modules[module].state else {
        return Err("selected module has no source".into());
    };
    let text = mir
        .sources
        .get(source)
        .text()
        .document()
        .ok_or("selected module is not code")?;
    let line = u32::try_from(at.line - 1).map_err(|_| "line is outside module")?;
    let (start, end) = if let Some(column) = at.column {
        let column = u32::try_from(column).map_err(|_| "column is outside module")?;
        let start = text
            .offset(TextPosition::new(line, column), PositionEncoding::Utf8)
            .map_err(|e| format!("position is outside valid source coordinates: {e}"))?;
        (start, start)
    } else {
        text.line_content_offsets(line).map_err(|e| e.to_string())?
    };
    Ok((source, start, end))
}

pub fn query(context: PathBuf, args: QueryArgs) -> Result<i32, String> {
    if let QueryCommand::Modules(args) = &args.command {
        let inventory = Inventory::new(&context, false)?;
        for e in inventory
            .catalog()
            .filter(|e| args.pattern.as_deref().is_none_or(|p| e.name.contains(p)))
        {
            emit(
                json!({"schema": QUERY_SCHEMA, "record": "module", "module": e.name,
                "origin": e.origin, "visibility": e.visibility, "format": e.format.name()}),
            )?;
        }
        return Ok(0);
    }
    let selector = match &args.command {
        QueryCommand::Exports(a) => &a.module_id,
        QueryCommand::At(a) => &a.selector.module_id,
        QueryCommand::Methods(a) => &a.module_id,
        QueryCommand::Modules(_) => unreachable!(),
    };
    let mut inventory = Inventory::new(&context, selector.starts_with("std/"))?;
    let root = match inventory.select(selector) {
        Ok(root) => root,
        Err(message) => {
            emit(
                json!({"schema": QUERY_SCHEMA, "module": selector, "record": "diagnostic",
                "severity": "error", "message": message, "locs": []}),
            )?;
            return Ok(1);
        }
    };
    let initial = inventory.solve(&root);
    let mir = crate::wasm_cli::expand_auto_inherents_only(&mut inventory, initial, |inv| {
        inv.solve(&root)
    })?;
    for d in &mir.diagnostics {
        emit(diagnostic(&mir, QUERY_SCHEMA, &root, d))?;
    }
    let Some(module) = mir.modules.iter().position(|m| m.name == root) else {
        return Ok(1);
    };
    if !matches!(
        mir.modules[module].state,
        ModuleState::Source { .. } | ModuleState::Data { .. }
    ) {
        return Ok(1);
    }
    match args.command {
        QueryCommand::Exports(args) => {
            let mut exports = mir.exports[module].clone();
            exports.sort_by_key(|id| &mir.symbols[id.index()].name);
            for id in exports {
                let symbol = &mir.symbols[id.index()];
                if args
                    .pattern
                    .as_deref()
                    .is_some_and(|p| !symbol.name.contains(p))
                {
                    continue;
                }
                let (type_id, _, state) = type_fields(&mir, MirQuery::new(&mir).symbol_type(id));
                let ty = MirQuery::new(&mir).symbol_signature(id);
                let (resolution, target_id) = resolve_fields(&symbol.resolution);
                emit(
                    json!({"schema": QUERY_SCHEMA, "module": root, "record": "export", "authority": "authoritative",
                    "name": symbol.name, "symbol_id": id.index(), "target_id": target_id, "resolution": resolution,
                    "type_id": type_id, "type": ty, "state": state,
                    "failed_constraints": symbol_failures(&mir, id)}),
                )?;
            }
        }
        QueryCommand::At(args) => {
            let ModuleSelector { position, .. } = args.selector;
            if position.is_some() && (args.pattern.is_some() || args.kinds.is_some()) {
                return Err("-p/--pattern and -k/--kind require a module-only query target".into());
            }
            let range = position
                .as_ref()
                .map(|at| position_range(&mir, module, at))
                .transpose()?;
            let intersects = |loc: Location| {
                range.is_some_and(|(source, start, end)| {
                    loc.source == source
                        && if start == end {
                            loc.start <= start && start < loc.end
                        } else {
                            loc.start < end && start < loc.end
                        }
                })
            };
            let mut definitions = MirQuery::new(&mir)
                .symbols()
                .filter(|(_, s)| s.module.is_some_and(|id| id.index() == module))
                .filter_map(|(i, s)| kind(s).map(|k| (i, s, k)))
                .filter(|(_, s, k)| {
                    if range.is_some() {
                        s.declarations
                            .iter()
                            .any(|id| intersects(mir.hir[id.index()].location))
                    } else {
                        s.scope == mir.module_scopes[module]
                            && args.pattern.as_deref().is_none_or(|p| s.name.contains(p))
                            && args.kinds.as_ref().is_none_or(|ks| ks.0.contains(k))
                    }
                })
                .collect::<Vec<_>>();
            definitions.sort_by_key(|(i, s, k)| (&s.name, *k, *i));
            for (i, _, k) in definitions {
                emit(definition(&mir, &root, i, k))?;
            }
            if range.is_some() {
                for reference in MirQuery::new(&mir)
                    .references()
                    .filter(|reference| intersects(reference.location))
                {
                    let node = &mir.hir[reference.node.index()];
                    let slot = node.resolution.expect("reference has a resolve slot");
                    let (resolution, raw_target_id) = resolve_fields(reference.resolution);
                    let target_id = raw_target_id.or_else(|| {
                        MirQuery::new(&mir)
                            .reference_target(reference.node)
                            .map(|id| id.index())
                    });
                    let name = match &node.kind {
                        telora_core::mir::HirKind::Variable(n)
                        | telora_core::mir::HirKind::PatternName(n) => Some(n.as_str()),
                        telora_core::mir::HirKind::Field
                        | telora_core::mir::HirKind::MethodTarget => node
                            .children
                            .iter()
                            .find(|e| e.role == telora_core::mir::Role::Name)
                            .and_then(|e| match &mir.hir[e.node.index()].kind {
                                telora_core::mir::HirKind::Name(n) => Some(n.as_str()),
                                _ => None,
                            }),
                        _ => None,
                    };
                    emit(
                        json!({"schema": QUERY_SCHEMA, "module": root, "record": "reference", "authority": "authoritative",
                        "hir_id": reference.node.index(), "resolve_slot": slot.index(), "name": name, "resolved": target_id.is_some(),
                        "resolution": resolution, "target_id": target_id,
                        "failed_constraints": mir.type_conflicts_in(reference.node).iter().map(|id| id.index()).collect::<Vec<_>>(),
                        "location": location(&mir, reference.location)}),
                    )?;
                }
                for (id, node) in MirQuery::new(&mir)
                    .expressions()
                    .filter(|(_, n)| n.module.index() == module && intersects(n.location))
                {
                    let i = id.index();
                    if mir.required_types[i] {
                        let (type_id, ty, state) = type_fields(&mir, mir.ty_slots[i]);
                        emit(
                            json!({"schema": QUERY_SCHEMA, "module": root, "record": "expression", "authority": "authoritative",
                            "hir_id": i, "type_slot": i, "type_id": type_id, "type": ty, "state": state,
                            "failed_constraints": mir.type_conflicts_in(id).iter().map(|id| id.index()).collect::<Vec<_>>(),
                            "location": location(&mir,node.location)}),
                        )?;
                    }
                }
            }
        }
        QueryCommand::Methods(args) => {
            let query = MirQuery::new(&mir);
            let mut entries = Vec::new();
            for imp in &mir.inherent_implementations {
                let in_module = imp.module.index() == module;
                if args.target.is_none() && !in_module {
                    continue;
                }
                let target_name = query.type_name(imp.target_type);
                if args
                    .target
                    .as_deref()
                    .is_some_and(|filter| !target_name.contains(filter))
                {
                    continue;
                }
                let decl_module = mir.modules[imp.module.index()].name.as_str();
                for member in &imp.members {
                    if !in_module && !member.is_pub {
                        continue;
                    }
                    if args
                        .pattern
                        .as_deref()
                        .is_some_and(|p| !member.name.contains(p))
                    {
                        continue;
                    }
                    entries.push((target_name.clone(), decl_module, member));
                }
            }
            entries.sort_by_key(|(target, _, member)| (target.clone(), &member.name, member.symbol));
            for (target_name, decl_module, member) in entries {
                let ty = query.symbol_signature(member.symbol);
                let loc = query
                    .definition_locations(member.symbol)
                    .next()
                    .map(|loc| location(&mir, loc));
                emit(
                    json!({"schema": QUERY_SCHEMA, "module": decl_module, "record": "method",
                    "authority": "authoritative", "target": target_name, "name": member.name,
                    "symbol_id": member.symbol.index(),
                    "kind": if member.is_receiver_method { "method" } else { "assoc" },
                    "visibility": if member.is_pub { "pub" } else { "private" },
                    "type": ty, "location": loc}),
                )?;
            }
        }
        QueryCommand::Modules(_) => unreachable!(),
    }
    // Query success means facts were returned, even if the program has diagnostics.
    Ok(0)
}
