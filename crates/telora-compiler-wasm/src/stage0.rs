//! Host-callback Stage 0 evaluator (`@meta::type_fn`, `@meta::staged_fn`,
//! `@meta::auto_inherent`, `@meta::auto_impl`) for the Wasm-hosted compiler.
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use telora_core::{
    mir::{
        AutoImplId, MetaStagedCallOutput, MetaTypeData, MetaTypeDiagnostic, Mir, SealedMir,
        StagedFnEvalRequest, TypeFnEvalRequest, TypeFnEvaluator,
    },
    source::{Diagnostic, Location, Severity, TextRange},
};
use telora_wasm_gc::auto_impl::{
    input::{MetaLoc, build_auto_impl_input, build_auto_inherent_input},
    render::{
        InherentPluginResult, PluginResult, render_auto_impl_snippet, render_auto_inherent_snippet,
    },
};

const MAX_EXPANSION_ROUNDS: usize = 16;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stage0Stats {
    pub rounds: usize,
    pub executions: usize,
    pub cache_hits: usize,
}

#[derive(Serialize)]
struct HostStage0Request<'a> {
    kind: &'static str,
    entry: &'a str,
    input: &'a serde_json::Value,
}

#[derive(Debug, Deserialize)]
enum PluginTypeFnResult {
    Ok(MetaTypeData),
    Err(MetaTypeDiagnostic),
}

#[derive(Debug, Deserialize)]
enum PluginStagedFnResult {
    Ok(MetaStagedCallOutput),
    Err(MetaTypeDiagnostic),
}

thread_local! {
    static STAGE0_RESPONSE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

pub fn set_response(bytes: Vec<u8>) {
    STAGE0_RESPONSE.with(|cell| *cell.borrow_mut() = bytes);
}

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "telora_compiler_host")]
unsafe extern "C" {
    fn host_eval_stage0(req_ptr: u32, req_len: u32) -> i32;
}

fn call_host_stage0(
    kind: &'static str,
    entry: &str,
    input: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let req = HostStage0Request { kind, entry, input };
    let req_bytes =
        serde_json::to_vec(&req).map_err(|e| format!("stage0 request encode failed: {e}"))?;
    #[cfg(target_arch = "wasm32")]
    {
        STAGE0_RESPONSE.with(|cell| cell.borrow_mut().clear());
        let ok = unsafe { host_eval_stage0(req_bytes.as_ptr() as usize as u32, req_bytes.len() as u32) };
        let resp = STAGE0_RESPONSE.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
        if ok == 0 {
            let msg = String::from_utf8_lossy(&resp).into_owned();
            return Err(if msg.is_empty() {
                format!("Stage 0 host call `{kind}:{entry}` failed")
            } else {
                msg
            });
        }
        serde_json::from_slice(&resp)
            .map_err(|e| format!("Stage 0 host response JSON decode failed: {e}"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = req_bytes;
        Err(format!(
            "Stage 0 host callback `{kind}:{entry}` is only available on wasm32"
        ))
    }
}

pub fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut ctx = telora_sha256::Context::default();
    for p in parts {
        ctx.update(&(p.len() as u64).to_be_bytes());
        ctx.update(p);
    }
    ctx.finish().iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Default)]
pub struct Stage0Cache {
    pub type_fn_outputs: BTreeMap<String, MetaTypeData>,
    pub staged_fn_outputs: BTreeMap<String, MetaStagedCallOutput>,
    pub snippet_outputs: BTreeMap<String, String>,
    pub stats: Stage0Stats,
}

impl Stage0Cache {
    pub fn clear(&mut self) {
        self.type_fn_outputs.clear();
        self.staged_fn_outputs.clear();
        self.snippet_outputs.clear();
        self.stats = Stage0Stats::default();
    }
}

pub struct HostTypeFnEvaluator<'a> {
    pub sdk_sha256: &'a str,
    pub cache: &'a mut Stage0Cache,
}

impl HostTypeFnEvaluator<'_> {
    fn diag(message: impl Into<String>) -> MetaTypeDiagnostic {
        MetaTypeDiagnostic {
            message: message.into(),
            loc: None,
        }
    }

    fn dispatch(&mut self, plugin_entry: &str, input: &impl Serialize) -> Result<serde_json::Value, MetaTypeDiagnostic> {
        let (kind, entry) = if let Some(sdk_entry) = plugin_entry.strip_prefix("sdk_entry:") {
            ("sdk_entry", sdk_entry)
        } else if let Some(sdk_entry) = plugin_entry.strip_prefix("sdk_stage0:") {
            ("sdk_entry", sdk_entry)
        } else {
            ("plugin", plugin_entry)
        };
        let input_json = serde_json::to_value(input)
            .map_err(|e| Self::diag(format!("failed to serialize Stage 0 input: {e}")))?;
        self.cache.stats.executions += 1;
        call_host_stage0(kind, entry, &input_json).map_err(Self::diag)
    }
}

impl TypeFnEvaluator for HostTypeFnEvaluator<'_> {
    fn eval_type_fn(
        &mut self,
        request: &TypeFnEvalRequest,
    ) -> Result<MetaTypeData, MetaTypeDiagnostic> {
        let cache_key = sha256_hex(&[
            b"telora.wasm_compiler.type_fn.v1",
            self.sdk_sha256.as_bytes(),
            request.plugin_entry.as_bytes(),
            request.cache_key.as_bytes(),
        ]);
        if let Some(hit) = self.cache.type_fn_outputs.get(&cache_key) {
            self.cache.stats.cache_hits += 1;
            return Ok(hit.clone());
        }
        let val = self.dispatch(&request.plugin_entry, &request.input)?;
        let parsed: PluginTypeFnResult = serde_json::from_value(val).map_err(|e| {
            Self::diag(format!(
                "Stage 0 type_fn `{}` returned incompatible Result(TypeData, Diagnostic): {e}",
                request.plugin_entry
            ))
        })?;
        match parsed {
            PluginTypeFnResult::Ok(data) => {
                self.cache.type_fn_outputs.insert(cache_key, data.clone());
                Ok(data)
            }
            PluginTypeFnResult::Err(diag) => Err(diag),
        }
    }

    fn eval_staged_fn(
        &mut self,
        request: &StagedFnEvalRequest,
    ) -> Result<MetaStagedCallOutput, MetaTypeDiagnostic> {
        let cache_key = sha256_hex(&[
            b"telora.wasm_compiler.staged_fn.v1",
            self.sdk_sha256.as_bytes(),
            request.plugin_entry.as_bytes(),
            request.cache_key.as_bytes(),
        ]);
        if let Some(hit) = self.cache.staged_fn_outputs.get(&cache_key) {
            self.cache.stats.cache_hits += 1;
            return Ok(hit.clone());
        }
        let val = self.dispatch(&request.plugin_entry, &request.input)?;
        let parsed: PluginStagedFnResult = serde_json::from_value(val).map_err(|e| {
            Self::diag(format!(
                "Stage 0 staged_fn `{}` returned incompatible Result(StagedCallOutput, Diagnostic): {e}",
                request.plugin_entry
            ))
        })?;
        match parsed {
            PluginStagedFnResult::Ok(out) => {
                self.cache.staged_fn_outputs.insert(cache_key, out.clone());
                Ok(out)
            }
            PluginStagedFnResult::Err(diag) => Err(diag),
        }
    }
}

fn map_plugin_location(mir: &Mir, loc: Option<&MetaLoc>, fallback: Location) -> Location {
    let Some(loc) = loc else {
        return fallback;
    };
    let Some(file) = mir.sources.files().find(|f| f.name.as_ref() == loc.source) else {
        return fallback;
    };
    let (Ok(start), Ok(end)) = (u32::try_from(loc.start), u32::try_from(loc.end)) else {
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

pub trait WasmAutoImplHost {
    fn solve(
        &mut self,
        expanded: &BTreeSet<(String, String)>,
        cache: &mut Stage0Cache,
    ) -> Mir;
    fn select_auto_impls(
        &self,
        mir: &Mir,
        sealed: SealedMir<'_>,
    ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>>;
    fn append_snippet(&mut self, target_module: &str, snippet: &str) -> Result<(), String>;
}

pub fn expand_auto_impls_wasm(
    sdk_sha256: &str,
    cache: &mut Stage0Cache,
    host: &mut impl WasmAutoImplHost,
) -> Result<Mir, (Option<Mir>, String)> {
    let mut expanded = BTreeSet::<(String, String)>::new();
    let mut expanded_inherents = BTreeSet::<(String, String)>::new();

    for round in 0..MAX_EXPANSION_ROUNDS {
        cache.stats.rounds = round + 1;
        let mut mir = host.solve(&expanded, cache);

        // Phase A (Pre-Seal): `@meta::auto_inherent`
        let pending_inherents: Vec<usize> = mir
            .auto_inherents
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
            .collect();

        if !pending_inherents.is_empty() {
            let mut plugin_diagnostics = Vec::new();
            let mut appends = Vec::new();
            for idx in pending_inherents {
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
                let input = match build_auto_inherent_input(&mir, record) {
                    Ok(i) => i,
                    Err(e) => {
                        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
                            return Err((Some(mir), e));
                        }
                        return Err((None, format!("cannot encode AutoInherent input: {e}")));
                    }
                };
                let input_json = serde_json::to_value(&input)
                    .map_err(|e| (None, format!("cannot serialize AutoInherent input: {e}")))?;
                let canonical = serde_json::to_vec(&input_json)
                    .map_err(|e| (None, format!("cannot encode canonical input: {e}")))?;
                let cache_key = sha256_hex(&[
                    b"telora.wasm_compiler.auto_inherent.v1",
                    sdk_sha256.as_bytes(),
                    record.plugin_entry.as_bytes(),
                    target_mod.as_bytes(),
                    &canonical,
                ]);
                let snippet = if let Some(hit) = cache.snippet_outputs.get(&cache_key) {
                    cache.stats.cache_hits += 1;
                    hit.clone()
                } else {
                    cache.stats.executions += 1;
                    let resp = call_host_stage0("plugin", &record.plugin_entry, &input_json)
                        .map_err(|e| (None, e))?;
                    let parsed: InherentPluginResult = serde_json::from_value(resp).map_err(|e| {
                        (
                            None,
                            format!(
                                "Stage 0 plugin `{}` returned incompatible AutoInherent output: {e}",
                                record.plugin_entry
                            ),
                        )
                    })?;
                    match parsed {
                        InherentPluginResult::Ok(output) => {
                            let s = render_auto_inherent_snippet(
                                &target_mod,
                                &input.target,
                                &output,
                                &cache_key[..16],
                            )
                            .map_err(|e| (None, e))?;
                            cache.snippet_outputs.insert(cache_key.clone(), s.clone());
                            s
                        }
                        InherentPluginResult::Err(diag) => {
                            let loc = map_plugin_location(&mir, diag.loc.as_ref(), record.location);
                            plugin_diagnostics.push(Diagnostic::error(diag.message, loc));
                            continue;
                        }
                    }
                };
                appends.push((target_mod, snippet));
                expanded_inherents.insert(pair_key);
            }
            if !plugin_diagnostics.is_empty() {
                mir.diagnostics.extend(plugin_diagnostics);
                return Err((Some(mir), "Stage 0 auto_inherent plugin failed".into()));
            }
            for (target_mod, snippet) in appends {
                host.append_snippet(&target_mod, &snippet)
                    .map_err(|e| (None, e))?;
            }
            continue;
        }

        // Fast path: no auto_impls either, return immediately.
        if mir.auto_impls.is_empty() {
            return Ok(mir);
        }

        if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
            return Err((Some(mir), "compilation errors prevented auto_impl".into()));
        }

        let sealed = match mir.seal() {
            Ok(s) => s,
            Err(ds) => {
                let msg = ds
                    .iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Err((Some(mir), msg));
            }
        };
        let selected = match host.select_auto_impls(&mir, sealed) {
            Ok(ids) => ids,
            Err(ds) => {
                let msg = ds
                    .iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Err((Some(mir), msg));
            }
        };

        let pending_impls: Vec<usize> = selected
            .into_iter()
            .filter_map(|id| {
                let record = &mir.auto_impls[id.index()];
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
                (!expanded.contains(&pair_key)).then_some(id.index())
            })
            .collect();

        if pending_impls.is_empty() {
            return Ok(mir);
        }

        let mut plugin_diagnostics = Vec::new();
        let mut appends = Vec::new();
        for idx in pending_impls {
            let record = &mir.auto_impls[idx];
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
            let input = match build_auto_impl_input(&mir, record) {
                Ok(i) => i,
                Err(e) => return Err((Some(mir), format!("cannot encode AutoImpl input: {e}"))),
            };
            let input_json = serde_json::to_value(&input)
                .map_err(|e| (None, format!("cannot serialize AutoImpl input: {e}")))?;
            let canonical = serde_json::to_vec(&input_json)
                .map_err(|e| (None, format!("cannot encode canonical input: {e}")))?;
            let cache_key = sha256_hex(&[
                b"telora.wasm_compiler.auto_impl.v1",
                sdk_sha256.as_bytes(),
                record.plugin_entry.as_bytes(),
                target_mod.as_bytes(),
                &canonical,
            ]);
            let snippet = if let Some(hit) = cache.snippet_outputs.get(&cache_key) {
                cache.stats.cache_hits += 1;
                hit.clone()
            } else {
                cache.stats.executions += 1;
                let resp = call_host_stage0("plugin", &record.plugin_entry, &input_json)
                    .map_err(|e| (None, e))?;
                let parsed: PluginResult = serde_json::from_value(resp).map_err(|e| {
                    (
                        None,
                        format!(
                            "Stage 0 plugin `{}` returned incompatible AutoImpl output: {e}",
                            record.plugin_entry
                        ),
                    )
                })?;
                match parsed {
                    PluginResult::Ok(output) => {
                        let s = render_auto_impl_snippet(
                            &target_mod,
                            &input.target,
                            &input.trait_sym,
                            &output,
                            &cache_key[..16],
                        )
                        .map_err(|e| (None, e))?;
                        cache.snippet_outputs.insert(cache_key.clone(), s.clone());
                        s
                    }
                    PluginResult::Err(diag) => {
                        let loc = map_plugin_location(&mir, diag.loc.as_ref(), record.location);
                        plugin_diagnostics.push(Diagnostic::error(diag.message, loc));
                        continue;
                    }
                }
            };
            appends.push((target_mod, snippet));
            expanded.insert(pair_key);
        }
        if !plugin_diagnostics.is_empty() {
            mir.diagnostics.extend(plugin_diagnostics);
            return Err((Some(mir), "Stage 0 auto_impl plugin failed".into()));
        }
        for (target_mod, snippet) in appends {
            host.append_snippet(&target_mod, &snippet)
                .map_err(|e| (None, e))?;
        }
    }

    Err((
        None,
        format!("Stage 0 expansion exceeded {MAX_EXPANSION_ROUNDS} rounds"),
    ))
}
