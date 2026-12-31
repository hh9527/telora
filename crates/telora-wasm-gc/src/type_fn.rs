use crate::auto_impl::runner::{
    CompiledPlugin, PluginLimits, PluginResolver, compile_stage0_plugin_with_limits,
    fuel_trap_hint, sha256_hex,
};
use crate::GcSession;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use telora_core::mir::{
    MetaStagedCallOutput, MetaTypeData, MetaTypeDiagnostic, StagedFnEvalRequest, TypeFnEvalRequest,
    TypeFnEvaluator,
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TypeFnStats {
    pub compiled_plugins: usize,
    pub executions: usize,
    pub cache_hits: usize,
}

#[derive(Debug, Deserialize)]
pub(crate) enum PluginTypeFnResult {
    Ok(MetaTypeData),
    Err(MetaTypeDiagnostic),
}

#[derive(Debug, Deserialize)]
pub(crate) enum PluginStagedFnResult {
    Ok(MetaStagedCallOutput),
    Err(MetaTypeDiagnostic),
}

pub struct WasmGcTypeFnEvaluator<'a> {
    resolver: &'a PluginResolver<'a>,
    plugins: BTreeMap<(String, String), CompiledPlugin>,
    pub(crate) outputs: BTreeMap<String, MetaTypeData>,
    pub(crate) staged_outputs: BTreeMap<String, MetaStagedCallOutput>,
    disk_dir: Option<PathBuf>,
    limits: PluginLimits,
    tmp_seq: usize,
    pub stats: TypeFnStats,
}

impl<'a> WasmGcTypeFnEvaluator<'a> {
    pub fn new(resolver: &'a PluginResolver<'a>) -> Self {
        Self {
            resolver,
            plugins: BTreeMap::new(),
            outputs: BTreeMap::new(),
            staged_outputs: BTreeMap::new(),
            disk_dir: None,
            limits: PluginLimits::default(),
            tmp_seq: 0,
            stats: TypeFnStats::default(),
        }
    }

    pub fn with_disk_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.disk_dir = Some(dir.into());
        self
    }

    pub fn with_limits(mut self, limits: PluginLimits) -> Self {
        if self.limits.memory_limit != limits.memory_limit {
            self.plugins.clear();
        }
        self.limits = limits;
        self
    }

    fn diag(message: impl Into<String>) -> MetaTypeDiagnostic {
        MetaTypeDiagnostic {
            message: message.into(),
            loc: None,
        }
    }

    fn compile_or_get(
        &mut self,
        declaring_crate: &str,
        entry: &str,
    ) -> Result<CompiledPlugin, String> {
        let key = (declaring_crate.to_owned(), entry.to_owned());
        if let Some(plugin) = self.plugins.get(&key) {
            return Ok(plugin.clone());
        }
        let compiled =
            compile_stage0_plugin_with_limits(declaring_crate, entry, self.resolver, self.limits)?;
        self.stats.compiled_plugins += 1;
        self.plugins.insert(key, compiled.clone());
        Ok(compiled)
    }

    fn read_disk_cache_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let dir = self.disk_dir.as_ref()?;
        let path = dir.join(format!("{key}.json"));
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice::<T>(&bytes).ok()
    }

    fn write_disk_cache_json<T: Serialize>(&mut self, key: &str, value: &T) {
        let Some(dir) = self.disk_dir.as_ref() else {
            return;
        };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(value) else {
            return;
        };
        self.tmp_seq += 1;
        let tmp = dir.join(format!(".{key}.tmp.{}.{}", std::process::id(), self.tmp_seq));
        let final_path = dir.join(format!("{key}.json"));
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(tmp, final_path);
        }
    }

    fn invoke_json_plugin(
        &mut self,
        plugin: &CompiledPlugin,
        kind_label: &str,
        plugin_entry: &str,
        expected_desc: &str,
        input: &impl Serialize,
    ) -> Result<serde_json::Value, MetaTypeDiagnostic> {
        let input_json = serde_json::to_value(input)
            .map_err(|e| Self::diag(format!("failed to serialize {kind_label} input: {e}")))?;
        let outcome = GcSession::call_root_json_with_limits(
            &plugin.engine,
            &plugin.compiled,
            &input_json,
            Some(self.limits.fuel_budget),
            None,
        )
        .map_err(Self::diag)?;
        self.stats.executions += 1;

        if let Some(trap) = outcome.trap {
            let hint = fuel_trap_hint(&trap);
            return Err(Self::diag(format!(
                "Stage 0 {kind_label} `{plugin_entry}` trapped: {trap}{hint}"
            )));
        }
        let Some(result_json) = outcome.json else {
            let msg = outcome
                .diagnostics
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("; ");
            return Err(Self::diag(if msg.is_empty() {
                format!(
                    "Stage 0 {kind_label} `{plugin_entry}` failed without returning {expected_desc}"
                )
            } else {
                format!("Stage 0 {kind_label} `{plugin_entry}` failed: {msg}")
            }));
        };
        Ok(result_json)
    }
}

impl TypeFnEvaluator for WasmGcTypeFnEvaluator<'_> {
    fn eval_type_fn(
        &mut self,
        request: &TypeFnEvalRequest,
    ) -> Result<MetaTypeData, MetaTypeDiagnostic> {
        let plugin = self
            .compile_or_get(&request.declaring_crate, &request.plugin_entry)
            .map_err(Self::diag)?;
        let cache_key = sha256_hex(&[
            b"telora.type_fn.eval.v1",
            plugin.sha256.as_bytes(),
            request.cache_key.as_bytes(),
        ]);

        if let Some(cached) = self.outputs.get(&cache_key) {
            self.stats.cache_hits += 1;
            return Ok(cached.clone());
        }
        if let Some(cached) = self.read_disk_cache_json::<MetaTypeData>(&cache_key) {
            self.stats.cache_hits += 1;
            self.outputs.insert(cache_key, cached.clone());
            return Ok(cached);
        }

        let result_json = self.invoke_json_plugin(
            &plugin,
            "type_fn",
            &request.plugin_entry,
            "Result(TypeData, Diagnostic)",
            &request.input,
        )?;
        let parsed = serde_json::from_value::<PluginTypeFnResult>(result_json).map_err(|e| {
            Self::diag(format!(
                "Stage 0 type_fn `{}` returned incompatible Result(TypeData, Diagnostic): {e}",
                request.plugin_entry
            ))
        })?;

        match parsed {
            PluginTypeFnResult::Ok(data) => {
                self.outputs.insert(cache_key.clone(), data.clone());
                self.write_disk_cache_json(&cache_key, &data);
                Ok(data)
            }
            PluginTypeFnResult::Err(diag) => Err(diag),
        }
    }

    fn eval_staged_fn(
        &mut self,
        request: &StagedFnEvalRequest,
    ) -> Result<MetaStagedCallOutput, MetaTypeDiagnostic> {
        let plugin = self
            .compile_or_get(&request.declaring_crate, &request.plugin_entry)
            .map_err(Self::diag)?;
        let cache_key = sha256_hex(&[
            b"telora.staged_fn.eval.v1",
            plugin.sha256.as_bytes(),
            request.cache_key.as_bytes(),
        ]);

        if let Some(cached) = self.staged_outputs.get(&cache_key) {
            self.stats.cache_hits += 1;
            return Ok(cached.clone());
        }
        if let Some(cached) = self.read_disk_cache_json::<MetaStagedCallOutput>(&cache_key) {
            self.stats.cache_hits += 1;
            self.staged_outputs.insert(cache_key, cached.clone());
            return Ok(cached);
        }

        let result_json = self.invoke_json_plugin(
            &plugin,
            "staged_fn",
            &request.plugin_entry,
            "Result(StagedCallOutput, Diagnostic)",
            &request.input,
        )?;
        let parsed = serde_json::from_value::<PluginStagedFnResult>(result_json).map_err(|e| {
            Self::diag(format!(
                "Stage 0 staged_fn `{}` returned incompatible Result(StagedCallOutput, Diagnostic): {e}",
                request.plugin_entry
            ))
        })?;

        match parsed {
            PluginStagedFnResult::Ok(output) => {
                self.staged_outputs
                    .insert(cache_key.clone(), output.clone());
                self.write_disk_cache_json(&cache_key, &output);
                Ok(output)
            }
            PluginStagedFnResult::Err(diag) => Err(diag),
        }
    }
}
