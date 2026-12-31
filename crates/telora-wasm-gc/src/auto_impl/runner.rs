use super::input::{build_auto_impl_input, build_auto_inherent_input};
use super::render::{
    InherentPluginResult, PluginResult, render_auto_impl_snippet, render_auto_inherent_snippet,
};
use crate::{GcCompiled, GcEngine, GcRuntimeConfig, GcSession};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use telora_core::mir::{AutoImplId, Mir, ModuleKind, ModuleTarget, SealedMir};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::package::ResolvedWorkspace;
use telora_core::source::{Diagnostic, Location, Severity, TextRange};
use telora_core::static_sources::{BUILTINS, native_module};

const MAX_EXPANSION_ROUNDS: usize = 16;

/// Fuel and memory budgets for Stage 0 plugin compilation/execution and build-time evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginLimits {
    pub fuel_budget: u64,
    pub memory_limit: usize,
}

impl Default for PluginLimits {
    fn default() -> Self {
        Self {
            // Matches RuntimeOptions::default().buildtime_fuel (5000M) and buildtime_memory_limit (256 MiB).
            fuel_budget: 5_000_000_000,
            memory_limit: 256 * 1024 * 1024,
        }
    }
}

static PLUGIN_ENGINES: OnceLock<Mutex<BTreeMap<usize, Arc<GcEngine>>>> = OnceLock::new();
static STD_PLUGIN_CACHE: OnceLock<Mutex<BTreeMap<(usize, String), CompiledPlugin>>> =
    OnceLock::new();
static BUILTINS_FINGERPRINT: OnceLock<String> = OnceLock::new();

pub(crate) fn plugin_engine_for(memory_limit: usize) -> Result<Arc<GcEngine>, String> {
    let map = PLUGIN_ENGINES.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap();
    if let Some(existing) = guard.get(&memory_limit) {
        return Ok(existing.clone());
    }
    let engine = Arc::new(GcEngine::new_fast(GcRuntimeConfig {
        fuel_budget: PluginLimits::default().fuel_budget,
        gc_heap_initial_bytes: (memory_limit as u64).min(256 << 10),
        gc_heap_limit_bytes: memory_limit as u64,
        linear_memory_limit_bytes: memory_limit,
    })?);
    guard.insert(memory_limit, engine.clone());
    Ok(engine)
}

#[allow(dead_code)]
pub(crate) fn plugin_engine() -> Result<Arc<GcEngine>, String> {
    plugin_engine_for(PluginLimits::default().memory_limit)
}

pub(crate) fn fuel_trap_hint(trap: &str) -> &'static str {
    if trap.to_ascii_lowercase().contains("fuel") {
        " (increase runtime.buildtimeFuel in telora-config.json or pass --buildtime-fuel)"
    } else {
        ""
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AutoImplStats {
    pub rounds: usize,
    pub compiled_plugins: usize,
    pub executions: usize,
    pub cache_hits: usize,
}

#[derive(Clone)]
pub struct CompiledPlugin {
    pub(crate) engine: Arc<GcEngine>,
    pub(crate) compiled: Arc<GcCompiled>,
    pub(crate) sha256: String,
}

impl std::fmt::Debug for CompiledPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledPlugin")
            .field("sha256", &self.sha256)
            .finish()
    }
}

#[derive(Clone, Debug, Default)]
pub struct AutoImplCache {
    plugins: BTreeMap<String, CompiledPlugin>,
    plugin_fingerprints: BTreeMap<String, String>,
    outputs: BTreeMap<String, String>,
    disk_dir: Option<PathBuf>,
    limits: PluginLimits,
    pub stats: AutoImplStats,
}

impl AutoImplCache {
    pub fn with_disk_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            disk_dir: Some(dir.into()),
            ..Self::default()
        }
    }

    pub fn with_limits(mut self, limits: PluginLimits) -> Self {
        self.set_limits(limits);
        self
    }

    pub fn set_limits(&mut self, limits: PluginLimits) {
        if self.limits.memory_limit != limits.memory_limit {
            self.plugins.clear();
        }
        self.limits = limits;
    }

    pub fn limits(&self) -> PluginLimits {
        self.limits
    }

    pub fn reset_stats(&mut self) {
        self.stats = AutoImplStats::default();
    }
}

pub enum PluginResolver<'a> {
    Workspace(&'a ResolvedWorkspace),
    InMemory(BTreeMap<String, String>),
    Prebuilt(BTreeMap<String, CompiledPlugin>),
}

#[allow(dead_code)]
pub(crate) fn compiled_plugin_from_wasm_bytes(wasm_bytes: Vec<u8>) -> Result<CompiledPlugin, String> {
    compiled_plugin_from_wasm_bytes_with_limits(wasm_bytes, PluginLimits::default())
}

pub(crate) fn compiled_plugin_from_wasm_bytes_with_limits(
    wasm_bytes: Vec<u8>,
    limits: PluginLimits,
) -> Result<CompiledPlugin, String> {
    let engine = plugin_engine_for(limits.memory_limit)?;
    let sha256 = sha256_hex(&[b"telora.auto_impl.plugin.gc.v1", &wasm_bytes]);
    let compiled = GcCompiled::from_wasm_bytes(&engine, wasm_bytes)?;
    Ok(CompiledPlugin {
        engine,
        compiled: Arc::new(compiled),
        sha256,
    })
}

impl<'a> PluginResolver<'a> {
    fn resolve_plugin_module(
        &self,
        declaring_crate: &str,
        entry: &str,
    ) -> Result<(String, String, BTreeMap<String, String>), String> {
        let (module_part, export_name) = entry.rsplit_once(':').ok_or_else(|| {
            format!(
                "invalid AutoImpl plugin entry {entry:?}; expected `\"<crate>/<module>:<export>\"`"
            )
        })?;
        if export_name.is_empty() {
            return Err(format!("AutoImpl plugin entry {entry:?} has empty export"));
        }
        let (plugin_crate, rest) = module_part.split_once('/').ok_or_else(|| {
            format!(
                "invalid AutoImpl plugin entry {entry:?}; expected `\"<crate>/<module>:<export>\"`"
            )
        })?;
        let rel = rest.strip_prefix("src/").unwrap_or(rest);
        let rel = rel.strip_suffix(".telora").unwrap_or(rel);
        let plugin_module = if rel == "lib" {
            plugin_crate.to_owned()
        } else {
            format!("{plugin_crate}/{rel}")
        };

        let mut sources = BTreeMap::new();
        if plugin_crate == "std" {
            if !BUILTINS.iter().any(|(name, _)| *name == plugin_module) {
                return Err(format!(
                    "built-in Stage 0 plugin module {plugin_module:?} (from {entry:?}) does not exist"
                ));
            }
            return Ok((plugin_module, export_name.to_owned(), sources));
        }
        match self {
            PluginResolver::Workspace(workspace) => {
                if !declaring_crate.is_empty()
                    && !workspace.declares_meta_dependency(declaring_crate, plugin_crate)
                {
                    return Err(format!(
                        "crate {declaring_crate:?} cannot invoke Stage 0 plugin {entry:?}: add {plugin_crate:?} to `metaDependencies` in telora-crate.json"
                    ));
                }
                let mut crates_to_load = Vec::new();
                let mut seen_crates = BTreeSet::new();
                let mut queue = vec![plugin_crate.to_owned()];
                while let Some(c) = queue.pop() {
                    if !seen_crates.insert(c.clone()) {
                        continue;
                    }
                    crates_to_load.push(c.clone());
                    if let Some(deps) = workspace.dependencies(&c) {
                        for (dep, _) in deps {
                            queue.push(dep.to_owned());
                        }
                    }
                }
                for crate_name in crates_to_load {
                    let root = workspace.crate_root(&crate_name).ok_or_else(|| {
                        format!("AutoImpl plugin crate {crate_name:?} not found in workspace")
                    })?;
                    collect_crate_sources(&crate_name, &root.join("src"), &mut sources)?;
                }
            }
            PluginResolver::InMemory(map) => {
                sources = map.clone();
            }
            PluginResolver::Prebuilt(_) => {
                if plugin_crate != "std" {
                    return Err(format!(
                        "Stage 0 plugin `{entry}` is not bundled in the prebuilt SDK"
                    ));
                }
            }
        }
        if !sources.contains_key(&plugin_module) {
            return Err(format!(
                "AutoImpl plugin module {plugin_module:?} (from {entry:?}) does not exist"
            ));
        }
        Ok((plugin_module, export_name.to_owned(), sources))
    }
}

fn collect_crate_sources(
    crate_name: &str,
    src_dir: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    fn walk(
        crate_name: &str,
        src_root: &Path,
        dir: &Path,
        out: &mut BTreeMap<String, String>,
    ) -> Result<(), String> {
        let entries = fs::read_dir(dir)
            .map_err(|e| format!("cannot inspect plugin directory {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                walk(crate_name, src_root, &path, out)?;
                continue;
            }
            if path.extension().and_then(|s| s.to_str()) != Some("telora") {
                continue;
            }
            let rel = path.strip_prefix(src_root).map_err(|e| e.to_string())?;
            let rel_no_ext = rel.with_extension("");
            let rel_str = rel_no_ext
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let module_name = if rel_str == "lib" {
                crate_name.to_owned()
            } else {
                format!("{crate_name}/{rel_str}")
            };
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("cannot read plugin source {}: {e}", path.display()))?;
            out.insert(module_name, text);
        }
        Ok(())
    }
    walk(crate_name, src_dir, src_dir, out)
}

pub(crate) fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut ctx = telora_sha256::Context::default();
    for part in parts {
        ctx.update(&(part.len() as u64).to_be_bytes());
        ctx.update(part);
    }
    ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
}

fn builtins_fingerprint() -> &'static str {
    BUILTINS_FINGERPRINT.get_or_init(|| {
        let mut ctx = telora_sha256::Context::default();
        ctx.update(b"telora.auto_impl.builtins.v1");
        for &(name, text) in BUILTINS {
            ctx.update(&(name.len() as u64).to_be_bytes());
            ctx.update(name.as_bytes());
            ctx.update(&(text.len() as u64).to_be_bytes());
            ctx.update(text.as_bytes());
        }
        ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
    })
}

fn plugin_source_fingerprint(
    declaring_crate: &str,
    entry: &str,
    resolver: &PluginResolver<'_>,
    cache: &mut AutoImplCache,
) -> Result<String, String> {
    if let Some(fp) = cache.plugin_fingerprints.get(entry) {
        return Ok(fp.clone());
    }
    let fp = if let PluginResolver::Prebuilt(map) = resolver
        && let Some(compiled) = map.get(entry)
    {
        compiled.sha256.clone()
    } else if matches!(resolver, PluginResolver::Prebuilt(_)) && !entry.starts_with("std/") {
        return Err(format!(
            "Stage 0 plugin `{entry}` is not bundled in the prebuilt SDK"
        ));
    } else {
        let (plugin_module, export_name, file_sources) =
            resolver.resolve_plugin_module(declaring_crate, entry)?;
        let mut ctx = telora_sha256::Context::default();
        ctx.update(b"telora.auto_impl.plugin.src.v1");
        ctx.update(&(plugin_module.len() as u64).to_be_bytes());
        ctx.update(plugin_module.as_bytes());
        ctx.update(&(export_name.len() as u64).to_be_bytes());
        ctx.update(export_name.as_bytes());
        let builtins_fp = builtins_fingerprint();
        ctx.update(&(builtins_fp.len() as u64).to_be_bytes());
        ctx.update(builtins_fp.as_bytes());
        for (name, text) in &file_sources {
            ctx.update(&(name.len() as u64).to_be_bytes());
            ctx.update(name.as_bytes());
            ctx.update(&(text.len() as u64).to_be_bytes());
            ctx.update(text.as_bytes());
        }
        ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
    };
    cache
        .plugin_fingerprints
        .insert(entry.to_owned(), fp.clone());
    Ok(fp)
}

#[allow(dead_code)]
pub(crate) fn compile_stage0_plugin(
    declaring_crate: &str,
    entry: &str,
    resolver: &PluginResolver<'_>,
) -> Result<CompiledPlugin, String> {
    compile_stage0_plugin_with_limits(declaring_crate, entry, resolver, PluginLimits::default())
}

pub(crate) fn compile_stage0_plugin_with_limits(
    declaring_crate: &str,
    entry: &str,
    resolver: &PluginResolver<'_>,
    limits: PluginLimits,
) -> Result<CompiledPlugin, String> {
    if let PluginResolver::Prebuilt(map) = resolver {
        if let Some(compiled) = map.get(entry) {
            return Ok(compiled.clone());
        }
        if !entry.starts_with("std/") {
            return Err(format!(
                "Stage 0 plugin `{entry}` is not bundled in the prebuilt SDK"
            ));
        }
    }
    let (plugin_module, export_name, file_sources) =
        resolver.resolve_plugin_module(declaring_crate, entry)?;

    let mut inventory = Vec::new();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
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
    for (name, text) in file_sources {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
        texts.insert(name, text);
    }

    let roots = vec![plugin_module.clone()];
    let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing Stage 0 module {name:?}"))
    });
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(render_diagnostics(
            &format!("Stage 0 plugin `{entry}` module resolution failed"),
            &mir,
            &mir.diagnostics,
        ));
    }
    telora_core::symbol_resolve::resolve(&mut mir);
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(render_diagnostics(
            &format!("Stage 0 plugin `{entry}` symbol resolution failed"),
            &mir,
            &mir.diagnostics,
        ));
    }
    telora_core::type_resolve::resolve(&mut mir);
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(render_diagnostics(
            &format!("Stage 0 plugin `{entry}` type check failed"),
            &mir,
            &mir.diagnostics,
        ));
    }
    let sealed = mir
        .seal()
        .map_err(|ds| render_diagnostics(&format!("Stage 0 plugin `{entry}` seal failed"), &mir, &ds))?;
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        return Err(format!("Stage 0 plugin `{plugin_module}` did not bind"));
    };
    let symbol = *mir.exports[root_id.index()]
        .iter()
        .find(|sym| mir.symbols[sym.index()].name == export_name)
        .ok_or_else(|| {
            format!("Stage 0 plugin `{plugin_module}` does not export `{export_name}`")
        })?;
    let executable = sealed
        .seal_export(symbol)
        .map_err(|ds| render_diagnostics(&format!("Stage 0 plugin `{entry}` export seal failed"), &mir, &ds))?;
    if !executable.auto_impls().is_empty() {
        return Err(format!(
            "Stage 0 plugin `{entry}` cannot itself rely on unexpanded AutoImpls"
        ));
    }
    let engine = plugin_engine_for(limits.memory_limit)?;
    let compiled = GcCompiled::compile(&engine, &executable)?;
    let sha256 = sha256_hex(&[b"telora.auto_impl.plugin.gc.v1", &compiled.wasm_bytes]);
    Ok(CompiledPlugin {
        engine,
        compiled: Arc::new(compiled),
        sha256,
    })
}

fn render_diagnostics(prefix: &str, mir: &Mir, ds: &[Diagnostic]) -> String {
    let body = ds
        .iter()
        .map(|d| mir.sources.render(d))
        .collect::<Vec<_>>()
        .join("\n");
    format!("{prefix}:\n{body}")
}

fn map_plugin_location(mir: &Mir, loc: Option<&super::input::MetaLoc>, fallback: Location) -> Location {
    let Some(loc) = loc else {
        return fallback;
    };
    let Some(file) = mir.sources.files().find(|f| f.name.as_ref() == loc.source) else {
        return fallback;
    };
    let Ok(start) = u32::try_from(loc.start) else {
        return fallback;
    };
    let Ok(end) = u32::try_from(loc.end) else {
        return fallback;
    };
    let Ok(range) = TextRange::new(start, end) else {
        return fallback;
    };
    if file.text().slice(range).is_ok() {
        Location {
            source: file.id(),
            start,
            end,
        }
    } else {
        fallback
    }
}

fn invoke_stage0_plugin_typed<R: serde::de::DeserializeOwned>(
    plugin: &CompiledPlugin,
    input_json: &serde_json::Value,
    entry: &str,
    fuel_budget: u64,
) -> Result<R, String> {
    let outcome = GcSession::call_root_json_with_limits(
        &plugin.engine,
        &plugin.compiled,
        input_json,
        Some(fuel_budget),
        None,
    )?;
    if let Some(trap) = outcome.trap {
        let hint = fuel_trap_hint(&trap);
        return Err(format!("Stage 0 plugin `{entry}` trapped: {trap}{hint}"));
    }
    let Some(result_json) = outcome.json else {
        let msg = outcome
            .diagnostics
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
            .join("; ");
        return Err(if msg.is_empty() {
            format!("Stage 0 plugin `{entry}` failed without returning a result")
        } else {
            format!("Stage 0 plugin `{entry}` failed: {msg}")
        });
    };
    serde_json::from_value::<R>(result_json).map_err(|e| {
        format!("Stage 0 plugin `{entry}` returned incompatible result shape: {e}")
    })
}

fn invoke_stage0_plugin(
    plugin: &CompiledPlugin,
    input_json: &serde_json::Value,
    entry: &str,
    fuel_budget: u64,
) -> Result<PluginResult, String> {
    invoke_stage0_plugin_typed(plugin, input_json, entry, fuel_budget)
}

pub trait AutoImplHost {
    fn solve(&mut self, expanded: &BTreeSet<(String, String)>) -> Mir;
    fn select_auto_impls(
        &self,
        mir: &Mir,
        sealed: SealedMir<'_>,
    ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>>;
    fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String>;
    fn expansion_plan_id(&self) -> Option<String> {
        None
    }
    fn read_module_source(&self, _module_name: &str) -> Option<String> {
        None
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ExpansionPlan {
    version: String,
    builtins_fp: String,
    modules: Vec<(String, String)>,
    plugins: Vec<(String, String, String)>,
    expansions: Vec<(String, String, String, String)>,
}

const EXPANSION_PLAN_VERSION: &str = "telora.auto_impl.plan.v1";
const INHERENT_KEY_PREFIX: &str = "inherent:";

fn sha256_document(doc: &telora_core::DocumentText) -> String {
    let mut ctx = telora_sha256::Context::default();
    ctx.update(&(doc.byte_len() as u64).to_be_bytes());
    for chunk in doc.chunks() {
        ctx.update(chunk.as_bytes());
    }
    ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
}

fn try_load_expansion_plan(
    dir: &Path,
    plan_path: &Path,
    resolver: &PluginResolver<'_>,
    cache: &mut AutoImplCache,
    host: &impl AutoImplHost,
) -> Option<Vec<(String, String, String, String)>> {
    let raw = fs::read_to_string(plan_path).ok()?;
    let plan: ExpansionPlan = serde_json::from_str(&raw).ok()?;
    if plan.version != EXPANSION_PLAN_VERSION
        || plan.builtins_fp != builtins_fingerprint()
        || plan.expansions.is_empty()
    {
        return None;
    }
    for (mod_name, expected_hash) in &plan.modules {
        let text = host.read_module_source(mod_name)?;
        if sha256_hex(&[text.as_bytes()]) != *expected_hash {
            return None;
        }
    }
    for (decl_crate, entry, expected_fp) in &plan.plugins {
        let fp = plugin_source_fingerprint(decl_crate, entry, resolver, cache).ok()?;
        if fp != *expected_fp {
            return None;
        }
    }
    let mut loaded = Vec::with_capacity(plan.expansions.len());
    for (target_mod, pair_target, pair_trait, cache_key) in plan.expansions {
        let snippet = if let Some(hit) = cache.outputs.get(&cache_key) {
            hit.clone()
        } else {
            let disk_text = fs::read_to_string(dir.join(format!("{cache_key}.telora"))).ok()?;
            cache.outputs.insert(cache_key.clone(), disk_text.clone());
            disk_text
        };
        loaded.push((target_mod, pair_target, pair_trait, snippet));
    }
    Some(loaded)
}

pub trait AutoInherentHost {
    fn solve(&mut self) -> Result<Mir, ()>;
    fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String>;
    fn is_cancelled(&self) -> bool {
        false
    }
}

pub enum AutoInherentExpandError {
    Cancelled,
    DiagnosticMir(Mir),
    Message(String),
}

struct InherentRoundOutcome {
    target_mod: String,
    pair_key: (String, String),
    trait_spec_crate: String,
    plugin_entry: String,
    plugin_fp: String,
    cache_key: String,
    snippet: String,
}

fn collect_pending_inherents(
    mir: &Mir,
    expanded_inherents: &BTreeSet<(String, String)>,
) -> Vec<usize> {
    mir.auto_inherents
        .iter()
        .enumerate()
        .filter_map(|(idx, record)| {
            let target_sym = &mir.symbols[record.target_symbol.index()];
            let target_mod = target_sym
                .module
                .map(|m| mir.modules[m.index()].name.as_str())
                .unwrap_or("");
            let trait_sym = &mir.symbols[record.trait_symbol.index()];
            let trait_mod = trait_sym
                .module
                .map(|m| mir.modules[m.index()].name.as_str())
                .unwrap_or("");
            let pair_key = (
                format!("{target_mod}::{}", target_sym.name),
                format!("{trait_mod}::{}", trait_sym.name),
            );
            (!expanded_inherents.contains(&pair_key)).then_some(idx)
        })
        .collect()
}

fn expand_pending_inherents_round(
    mir: &mut Mir,
    pending_inherents: Vec<usize>,
    resolver: &PluginResolver<'_>,
    cache: &mut AutoImplCache,
    expanded_inherents: &mut BTreeSet<(String, String)>,
    is_cancelled: &impl Fn() -> bool,
    mut on_snippet: impl FnMut(InherentRoundOutcome) -> Result<(), String>,
) -> Result<(), AutoInherentExpandError> {
    let mut plugin_diagnostics = Vec::new();
    for idx in pending_inherents {
        if is_cancelled() {
            return Err(AutoInherentExpandError::Cancelled);
        }
        let record = &mir.auto_inherents[idx];
        let target_sym = &mir.symbols[record.target_symbol.index()];
        let target_mod = target_sym
            .module
            .map(|m| mir.modules[m.index()].name.clone())
            .unwrap_or_default();
        let trait_sym = &mir.symbols[record.trait_symbol.index()];
        let trait_mod = trait_sym
            .module
            .map(|m| mir.modules[m.index()].name.clone())
            .unwrap_or_default();
        let pair_key = (
            format!("{target_mod}::{}", target_sym.name),
            format!("{trait_mod}::{}", trait_sym.name),
        );
        if expanded_inherents.contains(&pair_key) {
            continue;
        }
        let trait_spec_crate = mir
            .auto_inherent_traits
            .iter()
            .find(|spec| spec.trait_symbol == record.trait_symbol)
            .map(|spec| {
                let m = mir.hir[spec.spec_node.index()].module;
                mir.modules[m.index()]
                    .name
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_owned()
            })
            .unwrap_or_else(|| target_mod.split('/').next().unwrap_or("").to_owned());

        let input = match build_auto_inherent_input(mir, record) {
            Ok(input) => input,
            Err(e) => {
                if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                    return Err(AutoInherentExpandError::DiagnosticMir(std::mem::take(mir)));
                }
                return Err(AutoInherentExpandError::Message(format!(
                    "cannot encode AutoInherent input: {e}"
                )));
            }
        };
        let input_json = serde_json::to_value(&input).map_err(|e| {
            AutoInherentExpandError::Message(format!("cannot serialize AutoInherent input: {e}"))
        })?;
        let canonical_input = serde_json::to_vec(&input_json).map_err(|e| {
            AutoInherentExpandError::Message(format!(
                "cannot encode canonical AutoInherent input: {e}"
            ))
        })?;

        let plugin_fp =
            plugin_source_fingerprint(&trait_spec_crate, &record.plugin_entry, resolver, cache)
                .map_err(AutoInherentExpandError::Message)?;
        let cache_key = sha256_hex(&[
            b"telora.auto_inherent.output.gc.v1",
            plugin_fp.as_bytes(),
            target_mod.as_bytes(),
            &canonical_input,
        ]);

        let snippet = if let Some(hit) = cache.outputs.get(&cache_key) {
            cache.stats.cache_hits += 1;
            hit.clone()
        } else if let Some(disk_text) = cache.disk_dir.as_ref().and_then(|dir| {
            fs::read_to_string(dir.join(format!("{cache_key}.telora"))).ok()
        }) {
            cache.stats.cache_hits += 1;
            cache.outputs.insert(cache_key.clone(), disk_text.clone());
            disk_text
        } else {
            if is_cancelled() {
                return Err(AutoInherentExpandError::Cancelled);
            }
            let plugin = if let Some(compiled) = cache.plugins.get(&record.plugin_entry) {
                compiled.clone()
            } else if record.plugin_entry.starts_with("std/") {
                let global = STD_PLUGIN_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
                let key = (cache.limits.memory_limit, record.plugin_entry.clone());
                let existing = global.lock().unwrap().get(&key).cloned();
                let compiled = if let Some(hit) = existing {
                    hit
                } else {
                    let compiled = compile_stage0_plugin_with_limits(
                        &trait_spec_crate,
                        &record.plugin_entry,
                        resolver,
                        cache.limits,
                    )
                    .map_err(AutoInherentExpandError::Message)?;
                    global.lock().unwrap().insert(key, compiled.clone());
                    compiled
                };
                cache.stats.compiled_plugins += 1;
                cache
                    .plugins
                    .insert(record.plugin_entry.clone(), compiled.clone());
                compiled
            } else {
                let compiled = compile_stage0_plugin_with_limits(
                    &trait_spec_crate,
                    &record.plugin_entry,
                    resolver,
                    cache.limits,
                )
                .map_err(AutoInherentExpandError::Message)?;
                cache.stats.compiled_plugins += 1;
                cache
                    .plugins
                    .insert(record.plugin_entry.clone(), compiled.clone());
                compiled
            };
            cache.stats.executions += 1;
            let result: InherentPluginResult = invoke_stage0_plugin_typed(
                &plugin,
                &input_json,
                &record.plugin_entry,
                cache.limits.fuel_budget,
            )
            .map_err(AutoInherentExpandError::Message)?;
            match result {
                InherentPluginResult::Ok(output) => {
                    let snippet = render_auto_inherent_snippet(
                        &target_mod,
                        &input.target,
                        &output,
                        &cache_key[..16],
                    )
                    .map_err(AutoInherentExpandError::Message)?;
                    if let Some(dir) = &cache.disk_dir {
                        let _ = fs::create_dir_all(dir);
                        let _ = fs::write(dir.join(format!("{cache_key}.telora")), &snippet);
                    }
                    cache.outputs.insert(cache_key.clone(), snippet.clone());
                    snippet
                }
                InherentPluginResult::Err(diag) => {
                    let loc = map_plugin_location(mir, diag.loc.as_ref(), record.location);
                    plugin_diagnostics.push(Diagnostic::error(diag.message, loc));
                    continue;
                }
            }
        };

        let plugin_entry = record.plugin_entry.clone();
        on_snippet(InherentRoundOutcome {
            target_mod,
            pair_key: pair_key.clone(),
            trait_spec_crate,
            plugin_entry,
            plugin_fp,
            cache_key,
            snippet,
        })
        .map_err(AutoInherentExpandError::Message)?;
        expanded_inherents.insert(pair_key);
    }
    if !plugin_diagnostics.is_empty() {
        mir.diagnostics.extend(plugin_diagnostics);
        return Err(AutoInherentExpandError::DiagnosticMir(std::mem::take(mir)));
    }
    Ok(())
}

/// Pre-Seal-only expansion entry point for `check --only-types`, `query`, and LSP.
/// Returns `Ok(initial_mir)` immediately when `initial_mir.auto_inherents` is empty.
pub fn expand_auto_inherents_from_initial(
    initial_mir: Mir,
    resolver: &PluginResolver<'_>,
    cache: &mut AutoImplCache,
    host: &mut impl AutoInherentHost,
) -> Result<Mir, AutoInherentExpandError> {
    if initial_mir.auto_inherents.is_empty() {
        return Ok(initial_mir);
    }
    let mut expanded_inherents = BTreeSet::<(String, String)>::new();
    let mut mir = initial_mir;
    for round in 0..MAX_EXPANSION_ROUNDS {
        cache.stats.rounds = round + 1;
        let pending_inherents = collect_pending_inherents(&mir, &expanded_inherents);
        if pending_inherents.is_empty() {
            return Ok(mir);
        }
        let cancelled = || host.is_cancelled();
        let mut appends = Vec::new();
        expand_pending_inherents_round(
            &mut mir,
            pending_inherents,
            resolver,
            cache,
            &mut expanded_inherents,
            &cancelled,
            |outcome| {
                appends.push((outcome.target_mod, outcome.snippet));
                Ok(())
            },
        )?;
        for (target_mod, snippet) in appends {
            host.append_source(&target_mod, &snippet)
                .map_err(AutoInherentExpandError::Message)?;
        }
        if host.is_cancelled() {
            return Err(AutoInherentExpandError::Cancelled);
        }
        mir = host
            .solve()
            .map_err(|()| AutoInherentExpandError::Cancelled)?;
    }
    Err(AutoInherentExpandError::Message(format!(
        "AutoInherent expansion exceeded {MAX_EXPANSION_ROUNDS} rounds"
    )))
}

/// Repeatedly solves Stage 1, inspects only the reachable `AutoImplId`s from the
/// selected `SealedExecutable`, invokes Stage 0 plugins (with SHA-256 caching),
/// and appends hygienic `impl` code back to each target module until fixpoint.
pub fn expand_auto_impls(
    resolver: &PluginResolver<'_>,
    cache: &mut AutoImplCache,
    host: &mut impl AutoImplHost,
) -> Result<Mir, (Option<Mir>, String)> {
    let mut expanded = BTreeSet::<(String, String)>::new();
    let mut expanded_inherents = BTreeSet::<(String, String)>::new();
    let plan_path = match (&cache.disk_dir, host.expansion_plan_id()) {
        (Some(dir), Some(plan_id)) => Some((
            dir.clone(),
            dir.join(format!(
                "plan-{}.json",
                sha256_hex(&[b"telora.auto_impl.plan_id.v1", plan_id.as_bytes()])
            )),
        )),
        _ => None,
    };
    let mut plan_preseeded = false;
    if let Some((dir, path)) = &plan_path
        && let Some(loaded) = try_load_expansion_plan(dir, path, resolver, cache, host)
    {
        for (target_mod, pair_target, pair_trait, snippet) in loaded {
            host.append_source(&target_mod, &snippet)
                .map_err(|e| (None, e))?;
            if let Some(raw_trait) = pair_trait.strip_prefix(INHERENT_KEY_PREFIX) {
                expanded_inherents.insert((pair_target, raw_trait.to_owned()));
            } else {
                expanded.insert((pair_target, pair_trait));
            }
            cache.stats.cache_hits += 1;
        }
        plan_preseeded = true;
    }

    let mut original_module_hashes: BTreeMap<String, String> = BTreeMap::new();
    let mut modified_modules: BTreeSet<String> = BTreeSet::new();
    let mut used_plugins: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut applied_expansions: Vec<(String, String, String, String)> = Vec::new();
    let record_modules = |mir: &Mir,
                          hashes: &mut BTreeMap<String, String>,
                          modified: &BTreeSet<String>| {
        for module in &mir.modules {
            if module.name == "std"
                || module.name.starts_with("std/")
                || modified.contains(&module.name)
                || hashes.contains_key(&module.name)
            {
                continue;
            }
            if let telora_core::mir::ModuleState::Source { source, .. } = module.state
                && let Some(doc) = mir.sources.get(source).text().document()
            {
                hashes.insert(module.name.clone(), sha256_document(doc));
            }
        }
    };
    let save_plan = |mir: &Mir,
                     plan_path: &Option<(PathBuf, PathBuf)>,
                     plan_preseeded: bool,
                     applied: &[(String, String, String, String)],
                     modules: &BTreeMap<String, String>,
                     plugins: &BTreeMap<(String, String), String>| {
        if !plan_preseeded
            && !applied.is_empty()
            && mir.type_fns.is_empty()
            && let Some((dir, path)) = plan_path
        {
            let plan = ExpansionPlan {
                version: EXPANSION_PLAN_VERSION.to_owned(),
                builtins_fp: builtins_fingerprint().to_owned(),
                modules: modules
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                plugins: plugins
                    .iter()
                    .map(|((c, e), fp)| (c.clone(), e.clone(), fp.clone()))
                    .collect(),
                expansions: applied.to_vec(),
            };
            if let Ok(json) = serde_json::to_vec(&plan) {
                let _ = fs::create_dir_all(dir);
                let _ = fs::write(path, json);
            }
        }
    };

    for round in 0..MAX_EXPANSION_ROUNDS {
        let mut mir = host.solve(&expanded);
        cache.stats.rounds = round + 1;
        if !plan_preseeded {
            record_modules(&mir, &mut original_module_hashes, &modified_modules);
        }

        // Phase A (RFC 0328): Pre-Seal expansion of data-driven `@meta::auto_inherent` blocks.
        let pending_inherents = collect_pending_inherents(&mir, &expanded_inherents);
        if !pending_inherents.is_empty() {
            let never_cancelled = || false;
            match expand_pending_inherents_round(
                &mut mir,
                pending_inherents,
                resolver,
                cache,
                &mut expanded_inherents,
                &never_cancelled,
                |outcome| {
                    if !plan_preseeded && !original_module_hashes.contains_key(&outcome.target_mod) {
                        if let Some(orig) = host.read_module_source(&outcome.target_mod) {
                            original_module_hashes
                                .insert(outcome.target_mod.clone(), sha256_hex(&[orig.as_bytes()]));
                        }
                    }
                    host.append_source(&outcome.target_mod, &outcome.snippet)?;
                    modified_modules.insert(outcome.target_mod.clone());
                    if !plan_preseeded {
                        used_plugins.insert(
                            (outcome.trait_spec_crate, outcome.plugin_entry),
                            outcome.plugin_fp,
                        );
                        applied_expansions.push((
                            outcome.target_mod,
                            outcome.pair_key.0,
                            format!("{INHERENT_KEY_PREFIX}{}", outcome.pair_key.1),
                            outcome.cache_key,
                        ));
                    }
                    Ok(())
                },
            ) {
                Ok(()) => continue,
                Err(AutoInherentExpandError::DiagnosticMir(m)) => {
                    return Err((Some(m), String::new()));
                }
                Err(AutoInherentExpandError::Message(e)) => return Err((None, e)),
                Err(AutoInherentExpandError::Cancelled) => unreachable!("host cannot cancel"),
            }
        }

        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return Err((Some(mir), String::new()));
        }
        if !mir.auto_impls.iter().any(|record| {
            let target_sym = &mir.symbols[record.target_symbol.index()];
            let target_mod = target_sym
                .module
                .map(|m| mir.modules[m.index()].name.as_str())
                .unwrap_or("");
            let trait_sym = &mir.symbols[record.trait_symbol.index()];
            let trait_mod = trait_sym
                .module
                .map(|m| mir.modules[m.index()].name.as_str())
                .unwrap_or("");
            !expanded.contains(&(
                format!("{target_mod}::{}", target_sym.name),
                format!("{trait_mod}::{}", trait_sym.name),
            ))
        }) {
            save_plan(
                &mir,
                &plan_path,
                plan_preseeded,
                &applied_expansions,
                &original_module_hashes,
                &used_plugins,
            );
            return Ok(mir);
        }
        let sealed = match mir.seal() {
            Ok(sealed) => sealed,
            Err(ds) => {
                mir.diagnostics.extend(ds);
                return Err((Some(mir), String::new()));
            }
        };
        let mut pending_ids = match host.select_auto_impls(&mir, sealed) {
            Ok(ids) => ids,
            Err(ds) => {
                mir.diagnostics.extend(ds);
                return Err((Some(mir), String::new()));
            }
        };
        pending_ids.retain(|&id| {
            let record = &mir.auto_impls[id.index()];
            let target_sym = &mir.symbols[record.target_symbol.index()];
            let target_mod = target_sym
                .module
                .map(|m| mir.modules[m.index()].name.clone())
                .unwrap_or_default();
            let trait_sym = &mir.symbols[record.trait_symbol.index()];
            let trait_mod = trait_sym
                .module
                .map(|m| mir.modules[m.index()].name.clone())
                .unwrap_or_default();
            let pair_key = (
                format!("{target_mod}::{}", target_sym.name),
                format!("{trait_mod}::{}", trait_sym.name),
            );
            !expanded.contains(&pair_key)
        });
        if pending_ids.is_empty() {
            save_plan(
                &mir,
                &plan_path,
                plan_preseeded,
                &applied_expansions,
                &original_module_hashes,
                &used_plugins,
            );
            return Ok(mir);
        }

        let mut plugin_diagnostics = Vec::new();
        for id in pending_ids {
            let record = &mir.auto_impls[id.index()];
            let target_sym = &mir.symbols[record.target_symbol.index()];
            let target_mod = target_sym
                .module
                .map(|m| mir.modules[m.index()].name.clone())
                .unwrap_or_default();
            let trait_sym = &mir.symbols[record.trait_symbol.index()];
            let trait_mod = trait_sym
                .module
                .map(|m| mir.modules[m.index()].name.clone())
                .unwrap_or_default();

            let pair_key = (
                format!("{target_mod}::{}", target_sym.name),
                format!("{trait_mod}::{}", trait_sym.name),
            );
            if expanded.contains(&pair_key) {
                continue;
            }

            let trait_spec_crate = mir
                .auto_impl_traits
                .iter()
                .find(|spec| spec.trait_symbol == record.trait_symbol)
                .map(|spec| {
                    let m = mir.hir[spec.spec_node.index()].module;
                    mir.modules[m.index()]
                        .name
                        .split('/')
                        .next()
                        .unwrap_or("")
                        .to_owned()
                })
                .unwrap_or_else(|| target_mod.split('/').next().unwrap_or("").to_owned());

            let input = build_auto_impl_input(&mir, record)
                .map_err(|e| (None, format!("cannot encode AutoImpl input: {e}")))?;
            let input_json = serde_json::to_value(&input)
                .map_err(|e| (None, format!("cannot serialize AutoImpl input: {e}")))?;
            let canonical_input = serde_json::to_vec(&input_json)
                .map_err(|e| (None, format!("cannot encode canonical AutoImpl input: {e}")))?;

            let plugin_fp = plugin_source_fingerprint(
                &trait_spec_crate,
                &record.plugin_entry,
                resolver,
                cache,
            )
            .map_err(|e| (None, e))?;
            let cache_key = sha256_hex(&[
                b"telora.auto_impl.output.gc.v3",
                plugin_fp.as_bytes(),
                target_mod.as_bytes(),
                &canonical_input,
            ]);

            let snippet = if let Some(hit) = cache.outputs.get(&cache_key) {
                cache.stats.cache_hits += 1;
                hit.clone()
            } else if let Some(disk_text) = cache.disk_dir.as_ref().and_then(|dir| {
                fs::read_to_string(dir.join(format!("{cache_key}.telora"))).ok()
            }) {
                cache.stats.cache_hits += 1;
                cache.outputs.insert(cache_key.clone(), disk_text.clone());
                disk_text
            } else {
                let plugin = if let Some(compiled) = cache.plugins.get(&record.plugin_entry) {
                    compiled.clone()
                } else if record.plugin_entry.starts_with("std/") {
                    let global = STD_PLUGIN_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
                    let key = (cache.limits.memory_limit, record.plugin_entry.clone());
                    let existing = global.lock().unwrap().get(&key).cloned();
                    let compiled = if let Some(hit) = existing {
                        hit
                    } else {
                        let compiled = compile_stage0_plugin_with_limits(
                            &trait_spec_crate,
                            &record.plugin_entry,
                            resolver,
                            cache.limits,
                        )
                        .map_err(|e| (None, e))?;
                        global.lock().unwrap().insert(key, compiled.clone());
                        compiled
                    };
                    cache.stats.compiled_plugins += 1;
                    cache
                        .plugins
                        .insert(record.plugin_entry.clone(), compiled.clone());
                    compiled
                } else {
                    let compiled = compile_stage0_plugin_with_limits(
                        &trait_spec_crate,
                        &record.plugin_entry,
                        resolver,
                        cache.limits,
                    )
                    .map_err(|e| (None, e))?;
                    cache.stats.compiled_plugins += 1;
                    cache
                        .plugins
                        .insert(record.plugin_entry.clone(), compiled.clone());
                    compiled
                };
                cache.stats.executions += 1;
                let result = invoke_stage0_plugin(
                    &plugin,
                    &input_json,
                    &record.plugin_entry,
                    cache.limits.fuel_budget,
                )
                .map_err(|e| (None, e))?;
                match result {
                    PluginResult::Ok(output) => {
                        let snippet = render_auto_impl_snippet(
                            &target_mod,
                            &input.target,
                            &input.trait_sym,
                            &output,
                            &cache_key[..16],
                        )
                        .map_err(|e| (None, e))?;
                        if let Some(dir) = &cache.disk_dir {
                            let _ = fs::create_dir_all(dir);
                            let _ = fs::write(dir.join(format!("{cache_key}.telora")), &snippet);
                        }
                        cache.outputs.insert(cache_key.clone(), snippet.clone());
                        snippet
                    }
                    PluginResult::Err(diag) => {
                        let loc = map_plugin_location(&mir, diag.loc.as_ref(), record.location);
                        plugin_diagnostics.push(Diagnostic::error(diag.message, loc));
                        continue;
                    }
                }
            };

            if !plan_preseeded && !original_module_hashes.contains_key(&target_mod) {
                if let Some(orig) = host.read_module_source(&target_mod) {
                    original_module_hashes
                        .insert(target_mod.clone(), sha256_hex(&[orig.as_bytes()]));
                }
            }
            host.append_source(&target_mod, &snippet)
                .map_err(|e| (None, e))?;
            modified_modules.insert(target_mod.clone());
            if !plan_preseeded {
                used_plugins.insert(
                    (trait_spec_crate, record.plugin_entry.clone()),
                    plugin_fp,
                );
                applied_expansions.push((
                    target_mod,
                    pair_key.0.clone(),
                    pair_key.1.clone(),
                    cache_key,
                ));
            }
            expanded.insert(pair_key);
        }

        if !plugin_diagnostics.is_empty() {
            mir.diagnostics.extend(plugin_diagnostics);
            return Err((Some(mir), String::new()));
        }
    }

    Err((
        None,
        format!("AutoImpl expansion did not converge after {MAX_EXPANSION_ROUNDS} rounds"),
    ))
}

struct InMemoryHost<'a> {
    sources: &'a mut BTreeMap<String, String>,
    resolver: &'a PluginResolver<'a>,
    root_module: String,
    export_name: String,
    limits: PluginLimits,
}

impl AutoImplHost for InMemoryHost<'_> {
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
        for (name, text) in self.sources.iter() {
            inventory.push(ModuleSpec {
                native: None,
                name: name.clone(),
                kind: ModuleKind::Source,
                implicit_imports: vec!["std/prelude".into()],
            });
            texts.insert(name.clone(), text.clone());
        }
        let roots = vec![self.root_module.clone()];
        let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
            texts
                .get(name)
                .cloned()
                .ok_or_else(|| format!("missing Stage 1 module {name:?}"))
        });
        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return mir;
        }
        telora_core::symbol_resolve::resolve(&mut mir);
        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return mir;
        }
        let mut evaluator = crate::type_fn::WasmGcTypeFnEvaluator::new(self.resolver)
            .with_limits(self.limits);
        telora_core::type_resolve::resolve_with_hooks(
            &mut mir,
            telora_core::CompilerOptions::default(),
            expanded,
            Some(&mut evaluator),
        );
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
                message: format!("unresolved root module {:?}", self.root_module),
                locs: vec![],
            }]);
        };
        let symbol = *mir.exports[root_id.index()]
            .iter()
            .find(|sym| mir.symbols[sym.index()].name == self.export_name)
            .ok_or_else(|| {
                vec![Diagnostic {
                    severity: Severity::Error,
                    message: format!("missing export {:?}", self.export_name),
                    locs: vec![],
                }]
            })?;
        sealed.auto_impls_for_export(symbol)
    }

    fn append_source(&mut self, target_mod: &str, snippet: &str) -> Result<(), String> {
        let buf = self
            .sources
            .get_mut(target_mod)
            .ok_or_else(|| format!("missing target module buffer {target_mod:?}"))?;
        buf.push_str(snippet);
        Ok(())
    }
}

/// Helper for unit tests and in-memory multi-module pipelines targeting a single export `root:export`.
pub fn expand_auto_impls_in_mir(
    sources: &mut BTreeMap<String, String>,
    root_module: &str,
    export_name: &str,
    plugins: BTreeMap<String, String>,
    cache: &mut AutoImplCache,
) -> Result<Mir, (Option<Mir>, String)> {
    let resolver = PluginResolver::InMemory(plugins);
    let mut host = InMemoryHost {
        sources,
        resolver: &resolver,
        root_module: root_module.to_owned(),
        export_name: export_name.to_owned(),
        limits: cache.limits(),
    };
    expand_auto_impls(&resolver, cache, &mut host)
}
