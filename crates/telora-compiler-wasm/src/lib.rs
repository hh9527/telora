//! Compiler engine (`telora-core` + `telora-js` + optional `telora-wasm-gc` codegen)
//! embedded in the unified `telora-host-wasm` (`telora_host.wasm`) platform artifact.
//! Designed for zero-native-dependency hosting in Node.js (v22+/24+ V8 WasmGC).
pub mod sdk_reader;
pub mod stage0;

use sdk_reader::{SdkBundledData, SdkMetadata, SdkRuntimeOp, SdkStage0Entry, read_sdk_artifact};
use serde::{Deserialize, Serialize};
use stage0::{HostTypeFnEvaluator, Stage0Cache, Stage0Stats, WasmAutoImplHost, expand_auto_impls_wasm, sha256_hex};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use telora_core::{
    CompilerOptions,
    meta_lower::MetaModule,
    mir::{AutoImplId, Mir, ModuleKind, ModuleState, ModuleTarget, ResolveState, Role, SealedMir, SymbolKind},
    mir_query::MirQuery,
    module_resolve::{self, ModuleSpec},
    source::{Diagnostic, Severity, TextRange},
    static_sources::{BUILTINS, native_module},
    symbol_resolve,
    syntax::kinds::BindingKind,
    type_resolve,
};
#[cfg(feature = "wasm-gc")]
use telora_wasm_gc::{codegen::compile_export, types::Manifest};

struct LoadedSdk {
    meta: SdkMetadata,
    sdk_sha256: String,
    manifest: serde_json::Value,
    bundled_data: Vec<SdkBundledData>,
    stage0_wasms: BTreeMap<String, Vec<u8>>,
}

const MAX_BASE_SNAPSHOTS: usize = 4;

struct CompilerState {
    sdk: Option<LoadedSdk>,
    stage0_cache: Stage0Cache,
    parsed_cache: module_resolve::ParsedModuleCache,
    base_snapshots: BTreeMap<Vec<String>, Mir>,
    base_snapshot_order: Vec<Vec<String>>,
    base_implicit_imports: BTreeMap<String, Vec<String>>,
    out: Vec<u8>,
    out_wasm: Vec<u8>,
}

impl CompilerState {
    fn new() -> Self {
        Self {
            sdk: None,
            stage0_cache: Stage0Cache::default(),
            parsed_cache: module_resolve::ParsedModuleCache::default(),
            base_snapshots: BTreeMap::new(),
            base_snapshot_order: Vec::new(),
            base_implicit_imports: BTreeMap::new(),
            out: Vec::new(),
            out_wasm: Vec::new(),
        }
    }

    fn clear_base_snapshots(&mut self) {
        self.base_snapshots.clear();
        self.base_snapshot_order.clear();
        self.base_implicit_imports.clear();
    }

    fn set_out_json<T: Serialize>(&mut self, val: &T) -> u32 {
        self.out = serde_json::to_vec(val).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
        self.out.len() as u32
    }

    fn set_out_bytes(&mut self, bytes: &[u8]) -> u32 {
        self.out.clear();
        self.out.extend_from_slice(bytes);
        self.out.len() as u32
    }

    fn set_out_wasm(&mut self, bytes: Vec<u8>) -> u32 {
        self.out_wasm = bytes;
        self.out_wasm.len() as u32
    }
}

thread_local! {
    static STATE: RefCell<CompilerState> = RefCell::new(CompilerState::new());
}

unsafe fn slice_from_raw<'a>(ptr: u32, len: u32) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    unsafe { core::slice::from_raw_parts(ptr as usize as *const u8, len as usize) }
}

#[derive(Serialize)]
struct DiagLocOut {
    source: String,
    start: u32,
    end: u32,
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
    lsp_start_line: u32,
    lsp_start_char: u32,
    lsp_end_line: u32,
    lsp_end_char: u32,
}

#[derive(Serialize)]
struct DiagOut {
    severity: &'static str,
    message: String,
    rendered: String,
    locs: Vec<DiagLocOut>,
}

#[derive(Serialize)]
struct ErrorResponse {
    ok: bool,
    error: String,
    diagnostics: Vec<DiagOut>,
}

fn format_diagnostics(mir: &Mir) -> Vec<DiagOut> {
    mir.diagnostics
        .iter()
        .map(|d| diag_to_out(mir, d))
        .collect()
}

fn byte_to_pos(text: &telora_core::source::SourceText, offset: u32) -> (usize, usize, u32, u32) {
    let full_len = text.byte_len() as u32;
    let target = (offset.min(full_len)) as usize;
    let owned = text
        .slice(TextRange {
            start: 0,
            end: full_len,
        })
        .unwrap_or_default();
    let s = owned.as_ref();
    let bytes = s.as_bytes();
    let mut line = 1usize;
    let mut col = 0usize;
    let mut utf16_col = 0u32;
    for (idx, ch) in s.char_indices() {
        if idx >= target {
            return (line, col, line.saturating_sub(1) as u32, utf16_col);
        }
        if ch == '\n' {
            line += 1;
            col = 0;
            utf16_col = 0;
        } else if ch == '\r' {
            col += 1;
            if bytes.get(idx + 1) != Some(&b'\n') {
                utf16_col += 1;
            }
        } else {
            col += ch.len_utf8();
            utf16_col += ch.len_utf16() as u32;
        }
    }
    (line, col, line.saturating_sub(1) as u32, utf16_col)
}

fn diag_to_out(mir: &Mir, d: &Diagnostic) -> DiagOut {
    let rendered = mir.sources.render(d);
    let locs = d
        .locs
        .iter()
        .map(|dl| {
            let file = mir.sources.get(dl.source);
            let text = file.text();
            let (line, col, lsp_start_line, lsp_start_char) = byte_to_pos(text, dl.start);
            let (end_line, end_col, lsp_end_line, lsp_end_char) = byte_to_pos(text, dl.end);
            DiagLocOut {
                source: file.name.to_string(),
                start: dl.start,
                end: dl.end,
                line,
                col,
                end_line,
                end_col,
                lsp_start_line,
                lsp_start_char,
                lsp_end_line,
                lsp_end_char,
            }
        })
        .collect();
    DiagOut {
        severity: match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        },
        message: d.message.clone(),
        rendered,
        locs,
    }
}

fn error_json(message: impl Into<String>, diagnostics: Vec<DiagOut>) -> ErrorResponse {
    let msg = message.into();
    ErrorResponse {
        ok: false,
        error: msg,
        diagnostics,
    }
}

#[derive(Deserialize)]
struct CompileTeloraReq {
    #[serde(default = "default_root_module")]
    root_module: String,
    source: String,
    #[serde(default)]
    export: Option<String>,
    #[serde(default)]
    exports: Vec<String>,
    #[serde(default)]
    extra_meta_modules: BTreeMap<String, MetaModule>,
    #[serde(default)]
    source_map: Option<String>,
    #[serde(default)]
    provenance: bool,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Deserialize)]
struct CompileMetaModuleReq {
    #[serde(default = "default_root_module")]
    root_module: String,
    #[serde(default = "default_dsl_source_name")]
    dsl_source_name: String,
    #[serde(default)]
    dsl_source: String,
    #[serde(default)]
    dsl_sources: BTreeMap<String, String>,
    meta_module: MetaModule,
    #[serde(default)]
    export: Option<String>,
    #[serde(default)]
    exports: Vec<String>,
    #[serde(default)]
    extra_meta_modules: BTreeMap<String, MetaModule>,
    #[serde(default)]
    source_map: Option<String>,
    #[serde(default)]
    provenance: bool,
    #[serde(default)]
    format: Option<String>,
}

#[derive(Deserialize)]
struct CheckTeloraReq {
    #[serde(default = "default_root_module")]
    root_module: String,
    source: String,
    #[serde(default)]
    export: Option<String>,
    #[serde(default)]
    extra_meta_modules: BTreeMap<String, MetaModule>,
}

#[derive(Deserialize)]
struct CheckMetaModuleReq {
    #[serde(default = "default_root_module")]
    root_module: String,
    #[serde(default = "default_dsl_source_name")]
    dsl_source_name: String,
    #[serde(default)]
    dsl_source: String,
    #[serde(default)]
    dsl_sources: BTreeMap<String, String>,
    meta_module: MetaModule,
    #[serde(default)]
    export: Option<String>,
    #[serde(default)]
    extra_meta_modules: BTreeMap<String, MetaModule>,
}

#[derive(Serialize)]
struct CheckExportOut {
    name: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

#[derive(Serialize)]
struct CheckSuccessResponse {
    ok: bool,
    diagnostics: Vec<DiagOut>,
    exports: Vec<CheckExportOut>,
    stats: Stage0Stats,
}

fn normalize_meta_source(
    mut dsl_source_name: String,
    dsl_source: String,
    dsl_sources: BTreeMap<String, String>,
) -> (String, String, BTreeMap<String, String>) {
    if dsl_source.is_empty()
        && !dsl_sources.is_empty()
        && !dsl_sources.contains_key(&dsl_source_name)
        && dsl_source_name == default_dsl_source_name()
    {
        if let Some(first_key) = dsl_sources.keys().next().cloned() {
            dsl_source_name = first_key;
        }
    }
    (dsl_source_name, dsl_source, dsl_sources)
}

fn parse_source_map_mode(raw: Option<&str>) -> Result<telora_js::SourceMapMode, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("none") => Ok(telora_js::SourceMapMode::None),
        Some("inline") => Ok(telora_js::SourceMapMode::Inline),
        Some("external") => Ok(telora_js::SourceMapMode::External),
        Some(other) => Err(format!(
            "invalid source_map mode `{other}` (expected \"none\", \"inline\", or \"external\")"
        )),
    }
}

fn parse_js_format(raw: Option<&str>) -> Result<telora_js::JsModuleFormat, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("esm") => Ok(telora_js::JsModuleFormat::Esm),
        Some("iife") => Ok(telora_js::JsModuleFormat::Iife),
        Some(other) => Err(format!(
            "invalid format `{other}` (expected \"esm\" or \"iife\")"
        )),
    }
}

fn default_root_module() -> String {
    "plan".into()
}

fn default_dsl_source_name() -> String {
    "input.dsl".into()
}

#[derive(Serialize)]
struct JsSuccessResponse {
    ok: bool,
    js: String,
    export: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exports: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_map: Option<String>,
    stats: Stage0Stats,
}

#[cfg(feature = "wasm-gc")]
#[derive(Serialize)]
struct WasmSuccessResponse {
    ok: bool,
    manifest: Manifest,
    export: String,
    stats: Stage0Stats,
}

#[derive(Serialize)]
struct SdkSummaryResponse {
    ok: bool,
    crate_name: String,
    runtime_ops: Vec<SdkRuntimeOp>,
    stage0_plugins: Vec<String>,
    stage0_entries: Vec<SdkStage0Entry>,
    bundled_data_count: usize,
    manifest: serde_json::Value,
}

#[derive(Serialize)]
struct BundledDataMeta {
    symbol: u32,
    name: String,
    format: String,
}

fn build_base_inventory(sdk: Option<&LoadedSdk>) -> (Vec<ModuleSpec>, BTreeMap<String, Vec<String>>) {
    let mut inventory = Vec::new();
    let mut implicits = BTreeMap::new();
    for &(name, _) in BUILTINS {
        let imp = if name == "std/prelude" {
            vec![]
        } else {
            vec!["std/prelude".into()]
        };
        implicits.insert(name.to_owned(), imp.clone());
        inventory.push(ModuleSpec {
            native: native_module(name),
            name: name.to_owned(),
            kind: ModuleKind::Source,
            implicit_imports: imp,
        });
    }
    if let Some(sdk) = sdk {
        for iface in &sdk.meta.modules {
            let imp = vec!["std/prelude".into()];
            implicits.insert(iface.name.clone(), imp.clone());
            inventory.push(ModuleSpec {
                native: None,
                name: iface.name.clone(),
                kind: ModuleKind::Source,
                implicit_imports: imp,
            });
        }
    }
    (inventory, implicits)
}

fn read_base_source(sdk: Option<&LoadedSdk>, name: &str) -> Result<String, String> {
    if let Some(&(_, text)) = BUILTINS.iter().find(|&&(n, _)| n == name) {
        return Ok(text.to_owned());
    }
    if let Some(sdk) = sdk
        && let Some(iface) = sdk.meta.modules.iter().find(|m| m.name == name)
    {
        return Ok(iface.source.clone());
    }
    Err(format!("missing module {name:?}"))
}

fn is_builtin_module(name: &str) -> bool {
    name != "std/prelude" && BUILTINS.iter().any(|&(n, _)| n == name)
}

fn collect_std_hints(
    root_module: &str,
    root_input: &RootInput<'_>,
    extra_meta_modules: &BTreeMap<String, MetaModule>,
) -> Vec<String> {
    let mut hints = BTreeSet::new();
    let mut add_if_builtin = |name: String| {
        if is_builtin_module(&name) {
            hints.insert(name);
        }
    };
    match root_input {
        RootInput::Telora { source } => {
            let mut rest = source.as_str();
            while let Some(pos) = rest.find("std::") {
                rest = &rest[pos + 5..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                if end > 0 {
                    add_if_builtin(format!("std/{}", &rest[..end]));
                }
            }
        }
        RootInput::Meta { meta_module, .. } => {
            for m in meta_module.referenced_modules(root_module) {
                add_if_builtin(m);
            }
        }
    }
    for (name, mm) in extra_meta_modules {
        for m in mm.referenced_modules(name) {
            add_if_builtin(m);
        }
    }
    hints.into_iter().collect()
}

fn ensure_base_snapshot<'a>(
    sdk: Option<&LoadedSdk>,
    parsed_cache: &mut module_resolve::ParsedModuleCache,
    base_snapshots: &'a mut BTreeMap<Vec<String>, Mir>,
    base_snapshot_order: &mut Vec<Vec<String>>,
    base_implicit_imports: &mut BTreeMap<String, Vec<String>>,
    extra_std_roots: &[String],
) -> &'a Mir {
    let key = extra_std_roots.to_vec();
    if let Some(pos) = base_snapshot_order.iter().position(|k| k == &key) {
        let entry = base_snapshot_order.remove(pos);
        base_snapshot_order.push(entry);
    } else {
        let (inventory, implicits) = build_base_inventory(sdk);
        if base_implicit_imports.is_empty() {
            *base_implicit_imports = implicits;
        }
        let mut roots = vec!["std/prelude".to_owned()];
        if let Some(sdk) = sdk {
            for iface in &sdk.meta.modules {
                roots.push(iface.name.clone());
            }
        }
        for name in extra_std_roots {
            if !roots.iter().any(|r| r == name) {
                roots.push(name.clone());
            }
        }
        let mut mir = module_resolve::resolve_base_with_cache(
            inventory,
            &roots,
            |_, name| read_base_source(sdk, name),
            parsed_cache,
        );
        symbol_resolve::resolve(&mut mir);
        if base_snapshots.len() >= MAX_BASE_SNAPSHOTS
            && let Some(oldest) = base_snapshot_order.iter().position(|k| !k.is_empty())
        {
            let evicted = base_snapshot_order.remove(oldest);
            base_snapshots.remove(&evicted);
        }
        base_snapshots.insert(key.clone(), mir);
        base_snapshot_order.push(key.clone());
    }
    base_snapshots.get(&key).expect("base snapshot inserted")
}

fn check_module_conflict(sdk: Option<&LoadedSdk>, root_module: &str) -> Result<(), String> {
    let Some(sdk) = sdk else {
        return Ok(());
    };
    let script_crate = root_module.split('/').next().unwrap_or(root_module);
    if script_crate == sdk.meta.crate_name
        || sdk
            .meta
            .modules
            .iter()
            .any(|m| m.name.split('/').next().unwrap_or(&m.name) == script_crate)
    {
        return Err(format!(
            "script module name `{root_module}` conflicts with bundled SDK crate `{script_crate}`"
        ));
    }
    Ok(())
}

fn append_stage0_snippets_to_meta_root(mir: &mut Mir, root_id: telora_core::mir::ModuleId, snippets: &[String]) {
    if snippets.is_empty() {
        return;
    }
    let ModuleState::Source { body: root_body, .. } = mir.modules[root_id.index()].state else {
        return;
    };
    for (idx, snippet) in snippets.iter().enumerate() {
        let name = format!("{} (stage0#{idx})", mir.modules[root_id.index()].name);
        let Ok(src_id) = mir.sources.try_add(name, snippet.clone()) else {
            continue;
        };
        let Some(doc) = mir.sources.get(src_id).text().document() else {
            continue;
        };
        let parsed = telora_core::syntax::telora::parse_document(src_id, doc);
        let lowered = telora_core::hir_lower::lower_module(mir, root_id, src_id, &parsed.syntax);
        mir.diagnostics.extend(parsed.diagnostics);
        mir.diagnostics.extend(lowered.diagnostics);
        let extra_edges: Vec<_> = mir.hir[lowered.body.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Binding)
            .copied()
            .collect();
        mir.hir[root_body.index()].children.extend(extra_edges);
    }
}

enum RootInput<'a> {
    Telora { source: String },
    Meta {
        dsl_source_name: String,
        dsl_source: String,
        dsl_sources: BTreeMap<String, String>,
        meta_module: &'a MetaModule,
    },
}

fn resolve_root_mir(
    state: &mut CompilerState,
    root_module: &str,
    root_input: RootInput<'_>,
    extra_meta_modules: &BTreeMap<String, MetaModule>,
) -> Result<(Mir, Stage0Stats), ErrorResponse> {
    if let Err(msg) = check_module_conflict(state.sdk.as_ref(), root_module) {
        return Err(error_json(msg, vec![]));
    }
    let std_hints = collect_std_hints(root_module, &root_input, extra_meta_modules);
    let base_snapshot = ensure_base_snapshot(
        state.sdk.as_ref(),
        &mut state.parsed_cache,
        &mut state.base_snapshots,
        &mut state.base_snapshot_order,
        &mut state.base_implicit_imports,
        &std_hints,
    );
    let sdk = state.sdk.as_ref();
    let sdk_sha256 = sdk.map(|s| s.sdk_sha256.as_str()).unwrap_or("");
    let before_stats = state.stage0_cache.stats.clone();
    let base_implicit_imports = &state.base_implicit_imports;
    let parsed_cache = &mut state.parsed_cache;

    struct WasmHost<'a> {
        sdk: Option<&'a LoadedSdk>,
        sdk_sha256: &'a str,
        base_snapshot: &'a Mir,
        base_implicit_imports: &'a BTreeMap<String, Vec<String>>,
        parsed_cache: &'a mut module_resolve::ParsedModuleCache,
        root_module: String,
        root_source: Option<String>,
        meta_spec: Option<(String, String, BTreeMap<String, String>, &'a MetaModule)>,
        extra_meta_modules: &'a BTreeMap<String, MetaModule>,
        meta_snippets: Vec<String>,
    }

    impl WasmAutoImplHost for WasmHost<'_> {
        fn solve(
            &mut self,
            expanded: &BTreeSet<(String, String)>,
            cache: &mut Stage0Cache,
        ) -> Mir {
            let mut mir = self.base_snapshot.clone_symbol_snapshot();
            let mut extra_inventory = Vec::new();
            for name in self.extra_meta_modules.keys() {
                if name != &self.root_module && !mir.modules.iter().any(|m| m.name == *name) {
                    extra_inventory.push(ModuleSpec {
                        native: None,
                        name: name.clone(),
                        kind: ModuleKind::Source,
                        implicit_imports: vec!["std/prelude".into()],
                    });
                }
            }
            if !mir.modules.iter().any(|m| m.name == self.root_module) {
                extra_inventory.push(ModuleSpec {
                    native: None,
                    name: self.root_module.clone(),
                    kind: ModuleKind::Source,
                    implicit_imports: vec!["std/prelude".into()],
                });
            }
            let mut meta_map: BTreeMap<String, (String, String, &MetaModule)> = BTreeMap::new();
            for (name, mm) in self.extra_meta_modules {
                meta_map.insert(name.clone(), (format!("{name} (meta)"), String::new(), mm));
            }
            let empty_sources = BTreeMap::new();
            let extra_sources = if let Some((ref dsl_name, ref dsl_text, ref dsl_sources, meta_mod)) =
                self.meta_spec
            {
                meta_map.insert(
                    self.root_module.clone(),
                    (dsl_name.clone(), dsl_text.clone(), meta_mod),
                );
                dsl_sources
            } else {
                &empty_sources
            };
            let root_name = self.root_module.as_str();
            let root_source = self.root_source.as_deref();
            let sdk = self.sdk;
            let cp = module_resolve::extend_mir_with_roots(
                &mut mir,
                self.base_implicit_imports,
                extra_inventory,
                &[self.root_module.clone()],
                meta_map,
                extra_sources,
                |_, name| {
                    if name == root_name
                        && let Some(src) = root_source
                    {
                        return Ok(src.to_owned());
                    }
                    read_base_source(sdk, name)
                },
                self.parsed_cache,
            );
            if self.meta_spec.is_some()
                && let ModuleTarget::Bound(root_id) = mir.roots[0]
            {
                append_stage0_snippets_to_meta_root(&mut mir, root_id, &self.meta_snippets);
            }
            if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                return mir;
            }
            symbol_resolve::resolve_incremental(&mut mir, cp);
            if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                return mir;
            }
            let mut evaluator = HostTypeFnEvaluator {
                sdk_sha256: self.sdk_sha256,
                cache,
            };
            type_resolve::resolve_with_hooks(
                &mut mir,
                CompilerOptions::default(),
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
                    message: format!("unresolved root module `{}`", self.root_module),
                    locs: vec![],
                }]);
            };
            sealed.auto_impls_in_modules(&[root_id])
        }

        fn append_snippet(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            if target_module != self.root_module {
                return Err(format!(
                    "module `{target_module}` is read-only; Stage 0 plugins can only expand `{}`",
                    self.root_module
                ));
            }
            if let Some(ref mut src) = self.root_source {
                src.push_str(snippet);
            } else {
                self.meta_snippets.push(snippet.to_owned());
            }
            Ok(())
        }
    }

    let mut host = match root_input {
        RootInput::Telora { source } => WasmHost {
            sdk,
            sdk_sha256,
            base_snapshot,
            base_implicit_imports,
            parsed_cache,
            root_module: root_module.to_owned(),
            root_source: Some(source),
            meta_spec: None,
            extra_meta_modules,
            meta_snippets: Vec::new(),
        },
        RootInput::Meta {
            dsl_source_name,
            dsl_source,
            dsl_sources,
            meta_module,
        } => WasmHost {
            sdk,
            sdk_sha256,
            base_snapshot,
            base_implicit_imports,
            parsed_cache,
            root_module: root_module.to_owned(),
            root_source: None,
            meta_spec: Some((dsl_source_name, dsl_source, dsl_sources, meta_module)),
            extra_meta_modules,
            meta_snippets: Vec::new(),
        },
    };

    let res = expand_auto_impls_wasm(sdk_sha256, &mut state.stage0_cache, &mut host);
    let delta_stats = Stage0Stats {
        rounds: state.stage0_cache.stats.rounds,
        executions: state
            .stage0_cache
            .stats
            .executions
            .saturating_sub(before_stats.executions),
        cache_hits: state
            .stage0_cache
            .stats
            .cache_hits
            .saturating_sub(before_stats.cache_hits),
    };
    match res {
        Ok(mir) => {
            if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                let diags = format_diagnostics(&mir);
                let msg = diags
                    .iter()
                    .map(|d| d.rendered.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                Err(error_json(msg, diags))
            } else {
                Ok((mir, delta_stats))
            }
        }
        Err((Some(mir), msg)) => {
            let diags = format_diagnostics(&mir);
            let combined = if !diags.is_empty() {
                diags
                    .iter()
                    .map(|d| d.rendered.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                msg
            };
            Err(error_json(combined, diags))
        }
        Err((None, msg)) => Err(error_json(msg, vec![])),
    }
}

fn select_export(mir: &Mir, requested: Option<&str>) -> Result<(String, telora_core::mir::SymbolId), ErrorResponse> {
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        return Err(error_json("root module did not bind", vec![]));
    };
    let root_exports = &mir.exports[root_id.index()];
    if let Some(name) = requested {
        let sym = *root_exports
            .iter()
            .find(|s| mir.symbols[s.index()].name == name)
            .ok_or_else(|| error_json(format!("export `{name}` not found"), vec![]))?;
        return Ok((name.to_owned(), sym));
    }
    let mut candidates = Vec::new();
    for &sym in root_exports {
        let target = match mir.symbols[sym.index()].resolution {
            telora_core::mir::ResolveState::Bound(t) => t,
            _ => sym,
        };
        if matches!(
            mir.symbols[target.index()].kind,
            SymbolKind::Declaration(BindingKind::Def | BindingKind::Let)
        ) && mir.symbol_generics[target.index()].is_empty()
        {
            candidates.push((mir.symbols[sym.index()].name.clone(), sym));
        }
    }
    if candidates.len() == 1 {
        Ok(candidates.pop().unwrap())
    } else if candidates.is_empty() {
        Err(error_json("root module exports no concrete value or function definitions", vec![]))
    } else {
        candidates
            .iter()
            .find(|(n, _)| n == "answer")
            .cloned()
            .ok_or_else(|| error_json("multiple exports found; specify `export` explicitly", vec![]))
    }
}

fn compile_to_js_inner(
    state: &mut CompilerState,
    root_module: &str,
    root_input: RootInput<'_>,
    export: Option<&str>,
    exports: &[String],
    extra_meta_modules: &BTreeMap<String, MetaModule>,
    source_map: telora_js::SourceMapMode,
    provenance: bool,
    format: telora_js::JsModuleFormat,
) -> i32 {
    state.out_wasm.clear();
    let (mir, stats) = match resolve_root_mir(
        state,
        root_module,
        root_input,
        extra_meta_modules,
    ) {
        Ok(v) => v,
        Err(err) => {
            state.set_out_json(&err);
            return 0;
        }
    };
    let mut selected = Vec::new();
    if exports.is_empty() {
        match select_export(&mir, export) {
            Ok(v) => selected.push(v),
            Err(err) => {
                state.set_out_json(&err);
                return 0;
            }
        }
    } else {
        for name in exports {
            match select_export(&mir, Some(name.as_str())) {
                Ok(v) => selected.push(v),
                Err(err) => {
                    state.set_out_json(&err);
                    return 0;
                }
            }
        }
    }
    let mut sealed_exes = Vec::with_capacity(selected.len());
    for (name, sym) in selected {
        match mir.seal_export(sym) {
            Ok(exe) => sealed_exes.push((name, exe)),
            Err(ds) => {
                let diags: Vec<_> = ds.iter().map(|d| diag_to_out(&mir, d)).collect();
                let msg = diags
                    .iter()
                    .map(|d| d.rendered.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                state.set_out_json(&error_json(msg, diags));
                return 0;
            }
        }
    }
    let pairs: Vec<(&str, &telora_core::mir::SealedExecutable<'_>)> = sealed_exes
        .iter()
        .map(|(name, exe)| (name.as_str(), exe))
        .collect();
    let primary_export = sealed_exes[0].0.clone();
    let export_names: Vec<String> = sealed_exes.iter().map(|(n, _)| n.clone()).collect();
    let js_opts = telora_js::CompileJsOptions {
        source_map,
        generated_file: None,
        source_map_url: None,
        root_source_name: None,
        provenance,
        format,
    };
    match telora_js::compile_exports_with_options(&pairs, &js_opts) {
        Ok(bundle) => {
            state.set_out_json(&JsSuccessResponse {
                ok: true,
                js: bundle.source,
                export: primary_export,
                exports: export_names,
                source_map: bundle.source_map,
                stats,
            });
            1
        }
        Err(msg) => {
            state.set_out_json(&error_json(msg, vec![]));
            0
        }
    }
}

#[cfg(feature = "wasm-gc")]
fn compile_to_wasm_inner(
    state: &mut CompilerState,
    root_module: &str,
    root_input: RootInput<'_>,
    export: Option<&str>,
    extra_meta_modules: &BTreeMap<String, MetaModule>,
) -> i32 {
    state.out_wasm.clear();
    let (mir, stats) = match resolve_root_mir(
        state,
        root_module,
        root_input,
        extra_meta_modules,
    ) {
        Ok(v) => v,
        Err(err) => {
            state.set_out_json(&err);
            return 0;
        }
    };
    let (export_name, sym) = match select_export(&mir, export) {
        Ok(v) => v,
        Err(err) => {
            state.set_out_json(&err);
            return 0;
        }
    };
    let exe = match mir.seal_export(sym) {
        Ok(e) => e,
        Err(ds) => {
            let diags: Vec<_> = ds.iter().map(|d| diag_to_out(&mir, d)).collect();
            let msg = diags
                .iter()
                .map(|d| d.rendered.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            state.set_out_json(&error_json(msg, diags));
            return 0;
        }
    };
    match compile_export(&exe) {
        Ok(compiled) => {
            state.set_out_wasm(compiled.wasm_bytes);
            state.set_out_json(&WasmSuccessResponse {
                ok: true,
                manifest: compiled.manifest,
                export: export_name,
                stats,
            });
            1
        }
        Err(msg) => {
            state.set_out_json(&error_json(msg, vec![]));
            0
        }
    }
}

#[cfg(not(feature = "wasm-gc"))]
fn compile_to_wasm_inner(
    state: &mut CompilerState,
    _root_module: &str,
    _root_input: RootInput<'_>,
    _export: Option<&str>,
    _extra_meta_modules: &BTreeMap<String, MetaModule>,
) -> i32 {
    state.out_wasm.clear();
    state.set_out_json(&error_json(
        "WasmGC codegen is disabled in this js-only build",
        vec![],
    ));
    0
}

// ============================================================================
// Public wrapper API (re-exported by unified telora-host-wasm)
// ============================================================================

pub fn compiler_out_ptr() -> u32 {
    STATE.with(|s| s.borrow().out.as_ptr() as usize as u32)
}

pub fn compiler_out_len() -> u32 {
    STATE.with(|s| s.borrow().out.len() as u32)
}

pub fn compiler_out_wasm_ptr() -> u32 {
    STATE.with(|s| s.borrow().out_wasm.as_ptr() as usize as u32)
}

pub fn compiler_out_wasm_len() -> u32 {
    STATE.with(|s| s.borrow().out_wasm.len() as u32)
}

pub fn compiler_set_stage0_response(ptr: u32, len: u32) {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    stage0::set_response(bytes.to_vec());
}

pub fn compiler_reset_sdk() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.sdk = None;
        st.stage0_cache.clear();
        st.clear_base_snapshots();
        st.out.clear();
        st.out_wasm.clear();
    });
}

pub fn compiler_load_sdk(wasm_ptr: u32, wasm_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(wasm_ptr, wasm_len) };
    let artifact = match read_sdk_artifact(bytes) {
        Ok(a) => a,
        Err(msg) => {
            STATE.with(|s| s.borrow_mut().set_out_json(&error_json(msg, vec![])));
            return 0;
        }
    };
    let sdk_sha256 = sha256_hex(&[b"telora.sdk.wasm.v1", bytes]);
    let summary = SdkSummaryResponse {
        ok: true,
        crate_name: artifact.meta.crate_name.clone(),
        runtime_ops: artifact.meta.runtime_ops.clone(),
        stage0_plugins: artifact.stage0_wasms.keys().cloned().collect(),
        stage0_entries: artifact.meta.stage0_entries.clone(),
        bundled_data_count: artifact.bundled_data.len(),
        manifest: artifact.manifest.clone(),
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.stage0_cache.clear();
        st.clear_base_snapshots();
        st.sdk = Some(LoadedSdk {
            meta: artifact.meta,
            sdk_sha256,
            manifest: artifact.manifest,
            bundled_data: artifact.bundled_data,
            stage0_wasms: artifact.stage0_wasms,
        });
        st.set_out_json(&summary);
    });
    1
}

pub fn compiler_get_sdk_stage0_wasm(entry_ptr: u32, entry_len: u32) -> i32 {
    let entry_bytes = unsafe { slice_from_raw(entry_ptr, entry_len) };
    let Ok(entry) = core::str::from_utf8(entry_bytes) else {
        return 0;
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let bytes = st
            .sdk
            .as_ref()
            .and_then(|sdk| sdk.stage0_wasms.get(entry))
            .cloned();
        match bytes {
            Some(w) => {
                st.set_out_wasm(w);
                1
            }
            None => 0,
        }
    })
}

pub fn compiler_get_sdk_bundled_data(index: u32) -> i32 {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let item = st
            .sdk
            .as_ref()
            .and_then(|sdk| sdk.bundled_data.get(index as usize))
            .cloned();
        match item {
            Some(d) => {
                let meta = BundledDataMeta {
                    symbol: d.symbol,
                    name: d.name,
                    format: d.format,
                };
                st.set_out_json(&meta);
                st.set_out_wasm(d.bytes);
                1
            }
            None => 0,
        }
    })
}

pub fn compiler_get_sdk_manifest_json() -> i32 {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        let manifest = st.sdk.as_ref().map(|sdk| sdk.manifest.clone());
        match manifest {
            Some(m) => {
                st.set_out_json(&m);
                1
            }
            None => {
                st.set_out_bytes(b"{}");
                0
            }
        }
    })
}

pub fn compiler_compile_telora_to_js(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CompileTeloraReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    let source_map = match parse_source_map_mode(req.source_map.as_deref()) {
        Ok(m) => m,
        Err(msg) => {
            STATE.with(|s| s.borrow_mut().set_out_json(&error_json(msg, vec![])));
            return 0;
        }
    };
    let format = match parse_js_format(req.format.as_deref()) {
        Ok(f) => f,
        Err(msg) => {
            STATE.with(|s| s.borrow_mut().set_out_json(&error_json(msg, vec![])));
            return 0;
        }
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        compile_to_js_inner(
            &mut st,
            &req.root_module,
            RootInput::Telora { source: req.source },
            req.export.as_deref(),
            &req.exports,
            &req.extra_meta_modules,
            source_map,
            req.provenance,
            format,
        )
    })
}

pub fn compiler_compile_telora_to_wasm(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CompileTeloraReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        compile_to_wasm_inner(
            &mut st,
            &req.root_module,
            RootInput::Telora { source: req.source },
            req.export.as_deref(),
            &req.extra_meta_modules,
        )
    })
}

fn check_inner(
    state: &mut CompilerState,
    root_module: &str,
    root_input: RootInput<'_>,
    export: Option<&str>,
    extra_meta_modules: &BTreeMap<String, MetaModule>,
) -> i32 {
    state.out_wasm.clear();
    let (mir, stats) = match resolve_root_mir(
        state,
        root_module,
        root_input,
        extra_meta_modules,
    ) {
        Ok(v) => v,
        Err(err) => {
            state.set_out_json(&err);
            return 0;
        }
    };
    let seal_res = if let Some(name) = export {
        let (_, sym) = match select_export(&mir, Some(name)) {
            Ok(v) => v,
            Err(err) => {
                state.set_out_json(&err);
                return 0;
            }
        };
        mir.seal_export(sym).map(|_| ())
    } else {
        mir.seal().map(|_| ())
    };
    if let Err(ds) = seal_res {
        let diags: Vec<_> = ds.iter().map(|d| diag_to_out(&mir, d)).collect();
        let msg = diags
            .iter()
            .map(|d| d.rendered.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        state.set_out_json(&error_json(msg, diags));
        return 0;
    }
    let mut exports = Vec::new();
    if let ModuleTarget::Bound(root_id) = mir.roots[0] {
        let query = MirQuery::new(&mir);
        for &sym in &mir.exports[root_id.index()] {
            let target = match mir.symbols[sym.index()].resolution {
                ResolveState::Bound(t) => t,
                _ => sym,
            };
            let kind = match mir.symbols[target.index()].kind {
                SymbolKind::Declaration(BindingKind::Def | BindingKind::Let) => "def",
                SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType) => "type",
                SymbolKind::Declaration(BindingKind::Trait) => "trait",
                _ => "other",
            };
            exports.push(CheckExportOut {
                name: mir.symbols[sym.index()].name.clone(),
                kind,
                signature: query.symbol_signature(sym),
            });
        }
    }
    state.set_out_json(&CheckSuccessResponse {
        ok: true,
        diagnostics: format_diagnostics(&mir),
        exports,
        stats,
    });
    1
}

pub fn compiler_check_telora(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CheckTeloraReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        check_inner(
            &mut st,
            &req.root_module,
            RootInput::Telora { source: req.source },
            req.export.as_deref(),
            &req.extra_meta_modules,
        )
    })
}

pub fn compiler_check_meta_module(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CheckMetaModuleReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    let (dsl_source_name, dsl_source, dsl_sources) =
        normalize_meta_source(req.dsl_source_name, req.dsl_source, req.dsl_sources);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        check_inner(
            &mut st,
            &req.root_module,
            RootInput::Meta {
                dsl_source_name,
                dsl_source,
                dsl_sources,
                meta_module: &req.meta_module,
            },
            req.export.as_deref(),
            &req.extra_meta_modules,
        )
    })
}

pub fn compiler_compile_meta_module_to_js(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CompileMetaModuleReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    let source_map = match parse_source_map_mode(req.source_map.as_deref()) {
        Ok(m) => m,
        Err(msg) => {
            STATE.with(|s| s.borrow_mut().set_out_json(&error_json(msg, vec![])));
            return 0;
        }
    };
    let format = match parse_js_format(req.format.as_deref()) {
        Ok(f) => f,
        Err(msg) => {
            STATE.with(|s| s.borrow_mut().set_out_json(&error_json(msg, vec![])));
            return 0;
        }
    };
    let (dsl_source_name, dsl_source, dsl_sources) =
        normalize_meta_source(req.dsl_source_name, req.dsl_source, req.dsl_sources);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        compile_to_js_inner(
            &mut st,
            &req.root_module,
            RootInput::Meta {
                dsl_source_name,
                dsl_source,
                dsl_sources,
                meta_module: &req.meta_module,
            },
            req.export.as_deref(),
            &req.exports,
            &req.extra_meta_modules,
            source_map,
            req.provenance,
            format,
        )
    })
}

pub fn compiler_compile_meta_module_to_wasm(req_ptr: u32, req_len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(req_ptr, req_len) };
    let req: CompileMetaModuleReq = match serde_json::from_slice(bytes) {
        Ok(r) => r,
        Err(e) => {
            STATE.with(|s| {
                s.borrow_mut()
                    .set_out_json(&error_json(format!("invalid request JSON: {e}"), vec![]))
            });
            return 0;
        }
    };
    let (dsl_source_name, dsl_source, dsl_sources) =
        normalize_meta_source(req.dsl_source_name, req.dsl_source, req.dsl_sources);
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        compile_to_wasm_inner(
            &mut st,
            &req.root_module,
            RootInput::Meta {
                dsl_source_name,
                dsl_source,
                dsl_sources,
                meta_module: &req.meta_module,
            },
            req.export.as_deref(),
            &req.extra_meta_modules,
        )
    })
}
