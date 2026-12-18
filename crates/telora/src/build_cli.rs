//! File publication is separate from source execution.
use clap::{Args, ValueEnum};
use std::{io::Write, path::PathBuf};
use telora_core::{data_plan::Format, mir::ModuleTarget, source::Severity};
use telora_wasm_gc::artifact::{GcBundledData, GcPublication, PUBLICATION_VERSION, attach_data, finish_publication};

#[derive(Args)]
pub struct BuildArgs {
    #[arg(value_name = "MODULE")]
    module: String,
    #[arg(short, long, value_name = "FILE")]
    output: PathBuf,
    /// Snapshot builds are deferred in WasmGC runtime.
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "runtime", require_equals = true)]
    snapshot: Option<SnapshotArg>,
    /// Staged builds are deferred in WasmGC runtime.
    #[arg(long, value_enum, num_args = 0..=1, default_missing_value = "runtime", require_equals = true, conflicts_with_all = ["snapshot", "sources"])]
    staged: Option<SnapshotArg>,
    #[arg(long = "source", requires = "snapshot", value_name = "NAME=SOURCE", value_parser = crate::parse_named_source)]
    sources: Vec<crate::NamedSource>,
    /// Build a self-contained prebuilt SDK artifact (no upstream .telora source exposed).
    #[arg(long, conflicts_with_all = ["snapshot", "staged", "sources"])]
    sdk: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum SnapshotArg {
    Runtime,
    Full,
}

struct PhaseTimer {
    phase: &'static str,
    start: Option<std::time::Instant>,
}

impl PhaseTimer {
    fn new(phase: &'static str) -> Self {
        let enabled = crate::execution_config().report_usage
            || std::env::var_os("TELORA_WASM_TIMINGS").as_deref()
                == Some(std::ffi::OsStr::new("1"));
        Self {
            phase,
            start: enabled.then(std::time::Instant::now),
        }
    }
}

impl Drop for PhaseTimer {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            report_phase(self.phase, start.elapsed());
        }
    }
}

fn report_phase(phase: &str, elapsed: std::time::Duration) {
    if crate::execution_config().report_usage
        || std::env::var_os("TELORA_WASM_TIMINGS").as_deref() == Some(std::ffi::OsStr::new("1"))
    {
        let parent = if phase == "total" { None } else { Some("total") };
        eprintln!(
            "{}",
            serde_json::json!({
                "schema": "telora.build.timing/v1",
                "record": "diagnostic",
                "parent_phase": parent,
                "severity": "info",
                "code": "build-phase-timing",
                "message": "Build phase elapsed time",
                "locs": [],
                "phase": phase,
                "elapsed_seconds": elapsed.as_secs_f64(),
            })
        );
    }
}

pub fn execute(context: PathBuf, args: BuildArgs) -> Result<i32, String> {
    if args.snapshot.is_some() || args.staged.is_some() {
        return Err("--snapshot and --staged are deferred in WasmGC build".into());
    }
    if args.sdk {
        return execute_sdk(context, args);
    }
    let _total = PhaseTimer::new("total");
    let frontend = PhaseTimer::new("frontend");
    if args.module.contains(':') {
        return Err("build expects a module exporting MainService".into());
    }
    let mut inventory =
        crate::static_input::Inventory::new(&context, args.module.starts_with("std/"))?;
    inventory.normalize_eol();
    let root = inventory.select(&args.module)?;
    let mir = crate::wasm_cli::solve_and_expand_export(&mut inventory, &root, "main", true)?;
    if mir
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let sealed = mir.seal().map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let ModuleTarget::Bound(root) = mir.roots[0] else {
        return Err("unresolved entry".into());
    };
    let symbol = *mir.exports[root.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "main")
        .ok_or("missing static service plan")?;
    let executable = sealed.seal_export(symbol).map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    drop(frontend);

    let codegen = PhaseTimer::new("codegen_link");
    let compiled = telora_wasm_gc::compile_service(&executable)?;
    drop(codegen);

    let bundle = PhaseTimer::new("data_bundle");
    drop(executable);
    let config = crate::execution_config_for(inventory.runtime_options())?;
    let mut bundled = Vec::with_capacity(compiled.manifest.data_modules.len());
    for data in &compiled.manifest.data_modules {
        let (format, text) = inventory.read_data_text(&data.name, config.data_limits.file_size)?;
        if !matches!(format, Format::Json) {
            return Err(format!(
                "YAML/TOML data module {:?} is not supported in WasmGC build (JSON only)",
                data.name
            ));
        }
        bundled.push(GcBundledData {
            symbol: data.symbol,
            name: data.name.clone(),
            json_bytes: text.into_bytes(),
        });
    }
    let bytes = attach_data(&compiled.wasm_bytes, &bundled)?;
    drop(bundle);

    let _output = PhaseTimer::new("artifact_output");
    let bytes = finish_publication(
        &bytes,
        &GcPublication {
            version: PUBLICATION_VERSION,
            initialization_fuel: config.initialization_fuel,
            request_fuel: config.request_fuel,
            memory_limit: config.memory_limit as u64,
        },
    )?;

    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.persist(&args.output).map_err(|e| e.to_string())?;
    Ok(0)
}

fn execute_sdk(context: PathBuf, args: BuildArgs) -> Result<i32, String> {
    if args.module.contains(':') {
        return Err("--sdk expects a crate or module root, not an export path".into());
    }
    let mut inventory =
        crate::static_input::Inventory::new(&context, args.module.starts_with("std/"))?;
    inventory.normalize_eol();
    let root = inventory.select(&args.module)?;
    let crate_name = root.split('/').next().unwrap_or(&root).to_owned();
    let mir = crate::wasm_cli::solve_and_expand_modules(&mut inventory, &[root]).map_err(
        |(maybe_mir, msg)| {
            if let Some(m) = maybe_mir
                && !m.diagnostics.is_empty()
            {
                m.diagnostics
                    .iter()
                    .map(|d| m.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                msg
            }
        },
    )?;
    if mir
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let config = crate::execution_config_for(inventory.runtime_options())?;
    let ws = inventory.workspace();
    let resolver = match ws.as_deref() {
        Some(ws) => telora_wasm_gc::auto_impl::PluginResolver::Workspace(ws),
        None => telora_wasm_gc::auto_impl::PluginResolver::InMemory(Default::default()),
    };
    let bytes = telora_wasm_gc::sdk_build::build_sdk_artifact_with_data_loader(
        &mir,
        &resolver,
        telora_wasm_gc::sdk_build::SdkBuildOptions {
            crate_name,
            publication: GcPublication {
                version: PUBLICATION_VERSION,
                initialization_fuel: config.initialization_fuel,
                request_fuel: config.request_fuel,
                memory_limit: config.memory_limit as u64,
            },
            bundled_data: Vec::new(),
        },
        |name| {
            let (format, text) = inventory.read_data_text(name, config.data_limits.file_size)?;
            if !matches!(format, Format::Json) {
                return Err(format!(
                    "YAML/TOML data module {name:?} is not supported in WasmGC SDK build (JSON only)"
                ));
            }
            Ok(text.into_bytes())
        },
    )?;
    let parent = args
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.persist(&args.output).map_err(|e| e.to_string())?;
    Ok(0)
}
