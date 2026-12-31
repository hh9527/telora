//! Build-time evaluation engine for module-level `static` bindings.
use crate::{
    auto_impl::runner::{PluginLimits, fuel_trap_hint, plugin_engine_for, sha256_hex},
    output::GcValue,
    session::{GcCompiled, GcDataInput, GcEngine, GcSession},
    types::{Manifest, TypeKind},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::PathBuf,
};
use telora_core::mir::{Mir, StaticValue, SymbolId};

#[derive(Clone, Debug, Default)]
pub struct StaticEvalOptions {
    pub limits: PluginLimits,
    pub disk_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StaticEvalStats {
    pub evaluated: usize,
    pub cache_hits: usize,
}

fn gc_value_to_static_value(
    manifest: &Manifest,
    ty_idx: u32,
    val: &GcValue,
) -> Result<StaticValue, String> {
    let info = manifest
        .types
        .get(ty_idx as usize)
        .ok_or_else(|| format!("static eval: missing manifest type {ty_idx}"))?;
    match (info.kind, val) {
        (TypeKind::Int, GcValue::Int(v)) => Ok(StaticValue::Int(*v)),
        (TypeKind::Float, GcValue::Float(v)) => Ok(StaticValue::FloatBits(v.to_bits())),
        (TypeKind::Bool, GcValue::Bool(v)) => Ok(StaticValue::Bool(*v)),
        (TypeKind::Unit, GcValue::Unit) => Ok(StaticValue::Unit),
        (TypeKind::String, GcValue::String(s)) => Ok(StaticValue::String(s.clone())),
        (TypeKind::Bytes, GcValue::Bytes(b)) => Ok(StaticValue::Bytes(b.clone())),
        (TypeKind::Tuple, GcValue::Tuple(items)) => {
            if items.len() != info.fields.len() {
                return Err("static eval: tuple arity mismatch".into());
            }
            let mut out = Vec::with_capacity(items.len());
            for (field, item) in info.fields.iter().zip(items) {
                out.push(gc_value_to_static_value(manifest, field.ty, item)?);
            }
            Ok(StaticValue::Tuple(out))
        }
        (TypeKind::Newtype, GcValue::Newtype(inner)) => {
            let field = info
                .fields
                .first()
                .ok_or("static eval: newtype missing field")?;
            Ok(StaticValue::Newtype(Box::new(gc_value_to_static_value(
                manifest, field.ty, inner,
            )?)))
        }
        (TypeKind::Record, GcValue::Record(entries)) => {
            let mut by_name = BTreeMap::new();
            for (name, v) in entries {
                by_name.insert(name.as_str(), v);
            }
            let mut out = Vec::with_capacity(info.fields.len());
            for field in &info.fields {
                let Some(fv) = by_name.get(field.name.as_str()) else {
                    return Err(format!(
                        "static eval: record missing field `{}`",
                        field.name
                    ));
                };
                out.push(gc_value_to_static_value(manifest, field.ty, fv)?);
            }
            Ok(StaticValue::Record(out))
        }
        (TypeKind::Enum | TypeKind::Option, GcValue::Enum(name, payload)) => {
            let Some((idx, vinfo)) = info
                .variants
                .iter()
                .enumerate()
                .find(|(_, v)| v.name == *name)
            else {
                return Err(format!("static eval: unknown enum variant `{name}`"));
            };
            let converted_payload = match (vinfo.payload, payload) {
                (Some(pty), Some(pv)) => {
                    Some(Box::new(gc_value_to_static_value(manifest, pty, pv)?))
                }
                (None, None) => None,
                _ => {
                    return Err(format!(
                        "static eval: enum variant `{name}` payload shape mismatch"
                    ));
                }
            };
            Ok(StaticValue::Enum {
                variant: idx as u32,
                payload: converted_payload,
            })
        }
        (TypeKind::Array, GcValue::Array(items)) => {
            let elem_ty = info
                .elem
                .ok_or("static eval: array missing element type")?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(gc_value_to_static_value(manifest, elem_ty, item)?);
            }
            Ok(StaticValue::Array(out))
        }
        (TypeKind::Dict, GcValue::Dict(pairs)) => {
            let key_ty = info.key.ok_or("static eval: dict missing key type")?;
            let val_ty = info.elem.ok_or("static eval: dict missing value type")?;
            let mut out = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                out.push((
                    gc_value_to_static_value(manifest, key_ty, k)?,
                    gc_value_to_static_value(manifest, val_ty, v)?,
                ));
            }
            Ok(StaticValue::Dict(out))
        }
        (kind, other) => Err(format!(
            "static eval: unsupported value {other} for type kind {kind:?}"
        )),
    }
}

fn static_symbol_label(mir: &Mir, sym: SymbolId) -> String {
    let info = &mir.symbols[sym.index()];
    if let Some(m) = info.module {
        format!("{}::{}", mir.modules[m.index()].name, info.name)
    } else {
        info.name.clone()
    }
}

fn static_symbol_loc(mir: &Mir, sym: SymbolId) -> String {
    mir.symbols[sym.index()]
        .declarations
        .first()
        .map(|node| {
            let loc = mir.hir[node.index()].location;
            let file = mir.sources.get(loc.source);
            let name = file.name.as_ref();
            format!("{name}:{}", loc.start)
        })
        .unwrap_or_else(|| "<unknown>".into())
}

fn render_static_error(mir: &Mir, sym: SymbolId, message: impl Into<String>) -> String {
    let label = static_symbol_label(mir, sym);
    let loc_opt = mir.symbols[sym.index()]
        .declarations
        .first()
        .map(|node| mir.hir[node.index()].location);
    let msg = format!("static binding `{label}` failed at build time: {}", message.into());
    if let Some(loc) = loc_opt {
        mir.sources
            .render(&telora_core::source::Diagnostic::error(msg, loc))
    } else {
        msg
    }
}

fn topological_order(mir: &Mir, pending: &[SymbolId]) -> Result<Vec<SymbolId>, String> {
    let pending_set: BTreeSet<SymbolId> = pending.iter().copied().collect();

    let mut deps: BTreeMap<SymbolId, BTreeSet<SymbolId>> = BTreeMap::new();
    let mut dependents: BTreeMap<SymbolId, Vec<SymbolId>> = BTreeMap::new();
    let mut indegree: BTreeMap<SymbolId, usize> = BTreeMap::new();

    for &sym in pending {
        indegree.insert(sym, 0);
        deps.insert(sym, BTreeSet::new());
    }

    for &sym in pending {
        let sealed = mir.seal().map_err(|ds| {
            ds.iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        let exe = sealed.seal_symbol(sym).map_err(|ds| {
            ds.iter()
                .map(|d| mir.sources.render(d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        for &g in exe.globals() {
            if g != sym && pending_set.contains(&g) && deps.get_mut(&sym).unwrap().insert(g) {
                dependents.entry(g).or_default().push(sym);
                *indegree.get_mut(&sym).unwrap() += 1;
            }
        }
    }

    let mut queue: VecDeque<SymbolId> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(&s, _)| s)
        .collect();
    let mut order = Vec::with_capacity(pending.len());
    while let Some(sym) = queue.pop_front() {
        order.push(sym);
        if let Some(nexts) = dependents.remove(&sym) {
            for next in nexts {
                let d = indegree.get_mut(&next).unwrap();
                *d -= 1;
                if *d == 0 {
                    queue.push_back(next);
                }
            }
        }
    }

    if order.len() != pending.len() {
        let cycle: Vec<String> = pending
            .iter()
            .filter(|s| indegree.get(s).copied().unwrap_or(0) > 0)
            .map(|&s| format!("{} ({})", static_symbol_label(mir, s), static_symbol_loc(mir, s)))
            .collect();
        return Err(format!(
            "cyclic dependency among static bindings: {}",
            cycle.join(", ")
        ));
    }
    Ok(order)
}

fn cache_key_for_static(
    mir: &Mir,
    sym: SymbolId,
    data_inputs: &[GcDataInput<'_>],
) -> String {
    let mut ctx = telora_sha256::Context::default();
    ctx.update(b"telora.static_eval.v1");
    let label = static_symbol_label(mir, sym);
    ctx.update(&(label.len() as u64).to_be_bytes());
    ctx.update(label.as_bytes());
    // Include all source texts deterministically.
    let mut files: Vec<_> = mir
        .sources
        .files()
        .map(|f| (f.name.as_ref(), f.text()))
        .collect();
    files.sort_by_key(|(name, _)| *name);
    for (name, text) in files {
        ctx.update(&(name.len() as u64).to_be_bytes());
        ctx.update(name.as_bytes());
        ctx.update(&(text.byte_len() as u64).to_be_bytes());
        for chunk in text.chunks() {
            ctx.update(chunk.as_bytes());
        }
    }
    let mut datas: Vec<(&str, u8, &[u8])> = data_inputs
        .iter()
        .map(|d| (d.name, d.format as u8, d.bytes))
        .collect();
    datas.sort_by_key(|(name, _, _)| *name);
    for (name, fmt, bytes) in datas {
        ctx.update(&(name.len() as u64).to_be_bytes());
        ctx.update(name.as_bytes());
        ctx.update(&[fmt]);
        ctx.update(&(bytes.len() as u64).to_be_bytes());
        ctx.update(bytes);
    }
    // Include hashes of already-evaluated static values so chained statics stay coherent.
    for (dep_sym, dep_val) in &mir.static_values {
        let dep_label = static_symbol_label(mir, *dep_sym);
        ctx.update(&(dep_label.len() as u64).to_be_bytes());
        ctx.update(dep_label.as_bytes());
        if let Ok(encoded) = serde_json::to_vec(dep_val) {
            let h = sha256_hex(&[&encoded]);
            ctx.update(h.as_bytes());
        }
    }
    ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
}

fn read_disk_cache(options: &StaticEvalOptions, key: &str) -> Option<StaticValue> {
    let dir = options.disk_dir.as_ref()?;
    let bytes = fs::read(dir.join(format!("{key}.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_disk_cache(options: &StaticEvalOptions, key: &str, value: &StaticValue) {
    let Some(dir) = options.disk_dir.as_ref() else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(value) else {
        return;
    };
    let tmp = dir.join(format!(".{key}.tmp.{}", std::process::id()));
    let dst = dir.join(format!("{key}.json"));
    if fs::write(&tmp, bytes).is_ok() {
        let _ = fs::rename(tmp, dst);
    }
}

/// Evaluates all unevaluated `mir.static_bindings` in topological order using WasmGC
/// with `options.limits` (`buildtimeFuel` / `buildtimeMemoryLimit`) and populates `mir.static_values`.
pub fn eval_static_bindings(
    mir: &mut Mir,
    data_inputs: &[GcDataInput<'_>],
    options: &StaticEvalOptions,
) -> Result<StaticEvalStats, String> {
    if mir.static_bindings.is_empty() {
        return Ok(StaticEvalStats::default());
    }
    let pending: Vec<SymbolId> = mir
        .static_bindings
        .iter()
        .copied()
        .filter(|sym| !mir.static_values.contains_key(sym))
        .collect();
    if pending.is_empty() {
        return Ok(StaticEvalStats::default());
    }

    let order = topological_order(mir, &pending)?;
    let engine: std::sync::Arc<GcEngine> = plugin_engine_for(options.limits.memory_limit)?;
    let mut stats = StaticEvalStats::default();

    for sym in order {
        let cache_key = cache_key_for_static(mir, sym, data_inputs);
        if let Some(cached) = read_disk_cache(options, &cache_key) {
            mir.static_values.insert(sym, cached);
            stats.cache_hits += 1;
            continue;
        }

        let outcome = {
            let sealed = mir.seal().map_err(|ds| {
                ds.iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
            let executable = sealed.seal_symbol(sym).map_err(|ds| {
                ds.iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
            let compiled = GcCompiled::compile(&engine, &executable)
                .map_err(|e| render_static_error(mir, sym, e))?;
            let mut matched_inputs = Vec::with_capacity(compiled.manifest.data_modules.len());
            for dm in &compiled.manifest.data_modules {
                let Some(src) = data_inputs.iter().find(|d| d.name == dm.name) else {
                    return Err(render_static_error(
                        mir,
                        sym,
                        format!("missing data module `{}` required at build time", dm.name),
                    ));
                };
                matched_inputs.push(GcDataInput {
                    symbol: dm.symbol,
                    name: src.name,
                    format: src.format,
                    src_id: src.src_id,
                    bytes: src.bytes,
                });
            }
            let eval = GcSession::eval_with_data_and_fuel(
                &engine,
                &compiled,
                &matched_inputs,
                options.limits.fuel_budget,
            )
            .map_err(|e| render_static_error(mir, sym, e))?;
            (eval, compiled.manifest)
        };

        let (eval, manifest) = outcome;
        if let Some(trap) = eval.trap {
            let hint = fuel_trap_hint(&trap);
            return Err(render_static_error(mir, sym, format!("trapped: {trap}{hint}")));
        }
        let Some(gc_val) = eval.value else {
            let msg = eval
                .diagnostics
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("; ");
            let msg = if msg.is_empty() {
                "did not produce a value".into()
            } else {
                msg
            };
            return Err(render_static_error(mir, sym, msg));
        };

        let static_val = gc_value_to_static_value(&manifest, manifest.root_type, &gc_val)
            .map_err(|e| render_static_error(mir, sym, e))?;
        write_disk_cache(options, &cache_key, &static_val);
        mir.static_values.insert(sym, static_val);
        stats.evaluated += 1;
    }

    Ok(stats)
}
