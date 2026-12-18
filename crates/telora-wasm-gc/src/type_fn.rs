use crate::auto_impl::runner::{
    CompiledPlugin, PluginResolver, compile_stage0_plugin, plugin_engine, sha256_hex,
};
use crate::GcSession;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use telora_core::mir::{MetaTypeData, MetaTypeDiagnostic, TypeFnEvalRequest, TypeFnEvaluator};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TypeFnStats {
    pub compiled_plugins: usize,
    pub executions: usize,
    pub cache_hits: usize,
}

#[derive(Debug, Deserialize)]
enum PluginTypeFnResult {
    Ok(MetaTypeData),
    Err(MetaTypeDiagnostic),
}

pub struct WasmGcTypeFnEvaluator<'a> {
    resolver: &'a PluginResolver<'a>,
    plugins: BTreeMap<(String, String), CompiledPlugin>,
    outputs: BTreeMap<String, MetaTypeData>,
    disk_dir: Option<PathBuf>,
    tmp_seq: usize,
    pub stats: TypeFnStats,
}

impl<'a> WasmGcTypeFnEvaluator<'a> {
    pub fn new(resolver: &'a PluginResolver<'a>) -> Self {
        Self {
            resolver,
            plugins: BTreeMap::new(),
            outputs: BTreeMap::new(),
            disk_dir: None,
            tmp_seq: 0,
            stats: TypeFnStats::default(),
        }
    }

    pub fn with_disk_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.disk_dir = Some(dir.into());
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
        let compiled = compile_stage0_plugin(declaring_crate, entry, self.resolver)?;
        self.stats.compiled_plugins += 1;
        self.plugins.insert(key, compiled.clone());
        Ok(compiled)
    }

    fn read_disk_cache(&self, key: &str) -> Option<MetaTypeData> {
        let dir = self.disk_dir.as_ref()?;
        let path = dir.join(format!("{key}.json"));
        let bytes = fs::read(path).ok()?;
        serde_json::from_slice::<MetaTypeData>(&bytes).ok()
    }

    fn write_disk_cache(&mut self, key: &str, value: &MetaTypeData) {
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
        if let Some(cached) = self.read_disk_cache(&cache_key) {
            self.stats.cache_hits += 1;
            self.outputs.insert(cache_key, cached.clone());
            return Ok(cached);
        }

        let input_json = serde_json::to_value(&request.input)
            .map_err(|e| Self::diag(format!("failed to serialize TypeEvalInput: {e}")))?;
        let engine = plugin_engine().map_err(Self::diag)?;
        let outcome = GcSession::call_root_json(engine, &plugin.compiled, &input_json)
            .map_err(Self::diag)?;
        self.stats.executions += 1;

        if let Some(trap) = outcome.trap {
            return Err(Self::diag(format!(
                "Stage 0 type_fn `{}` trapped: {trap}",
                request.plugin_entry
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
                    "Stage 0 type_fn `{}` failed without returning Result(TypeData, Diagnostic)",
                    request.plugin_entry
                )
            } else {
                format!("Stage 0 type_fn `{}` failed: {msg}", request.plugin_entry)
            }));
        };

        let parsed = serde_json::from_value::<PluginTypeFnResult>(result_json).map_err(|e| {
            Self::diag(format!(
                "Stage 0 type_fn `{}` returned incompatible Result(TypeData, Diagnostic): {e}",
                request.plugin_entry
            ))
        })?;

        match parsed {
            PluginTypeFnResult::Ok(data) => {
                self.outputs.insert(cache_key.clone(), data.clone());
                self.write_disk_cache(&cache_key, &data);
                Ok(data)
            }
            PluginTypeFnResult::Err(diag) => Err(diag),
        }
    }
}
