//! One static service entry, driven in one-shot stdin->stdout mode on WasmGC.
use super::*;
use std::io::Write;
use telora_wasm_gc::transform::{GcTransformSession, service_failure_bytes};

pub(crate) fn execute(
    context: PathBuf,
    arguments: crate::ApplicationArgs,
    bind: Option<telora_run::transport::Bind>,
) -> Result<i32, String> {
    if bind.is_some() {
        return Err(
            "http/stdio serving is deferred in WasmGC runtime; use one-shot transform via stdin"
                .into(),
        );
    }
    let frontend = PhaseTimer::new("frontend");
    if arguments.module.contains(':') {
        return Err("service entry expects MODULE, exporting MainService".into());
    }
    let mut inventory = Inventory::new(&context, arguments.module.starts_with("std/"))?;
    let module = inventory.select(&arguments.module)?;
    let mut mir = solve_and_expand_export(&mut inventory, &module, "main", true)?;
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
    evaluate_statics_for_inventory(&mut mir, &inventory, &config)?;
    let sealed = mir.seal().map_err(|ds| {
        ds.iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    let ModuleTarget::Bound(root) = mir.roots[0] else {
        return Err("unresolved service entry".into());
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

    let compiled = {
        let _timer = PhaseTimer::new("codegen_link");
        telora_wasm_gc::compile_service(&executable)?
    };
    timing::artifact_size(compiled.wasm_bytes.len());

    let mut service = {
        let _timer = PhaseTimer::new("engine_load");
        GcTransformSession::load(
            &compiled.wasm_bytes,
            config.initialization_fuel,
            config.request_fuel,
            config.memory_limit,
        )?
    };

    {
        let _timer = PhaseTimer::new("data_input");
        let data_owned = prepare_data_inputs(service.manifest(), &inventory, &mut mir.sources)
            .map_err(|ds| {
                ds.iter()
                    .map(|d| mir.sources.render(d))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        let data_refs = data_inputs_as_gc(&data_owned);
        service.inject_data(&data_refs)?;
    }

    let service_init = PhaseTimer::new("service_initialize");
    let names = crate::source_arg::service_source_names(&arguments.sources)?;
    if names != service.sources() {
        return Err(format!(
            "service sources differ: declared {:?}, supplied {names:?}",
            service.sources()
        ));
    }
    crate::source_arg::reject_stdin_sources(&arguments.sources)?;
    let limits = config.data_limits;
    let mut source_bufs: Vec<(String, telora_wasm_gc::artifact::GcDataFormat, Vec<u8>)> =
        Vec::new();
    for reader in crate::source_arg::service_source_readers(arguments.sources) {
        let reader = reader?;
        let bytes =
            crate::source_arg::read_limited(reader.reader, limits.file_size, &reader.name)?;
        source_bufs.push((
            reader.name,
            telora_wasm_gc::artifact::GcDataFormat::from_data_plan(reader.format),
            bytes,
        ));
    }
    let source_refs: Vec<(&str, telora_wasm_gc::artifact::GcDataFormat, &[u8])> = source_bufs
        .iter()
        .map(|(n, f, b)| (n.as_str(), *f, b.as_slice()))
        .collect();
    let initialization = service.initialize_with_formats(&source_refs)?;
    for diagnostic in &initialization.diagnostics {
        emit_diagnostic(diagnostic)?;
    }
    diagnostics::emit_debug_events(&service.take_debug_events())?;
    if !initialization.success {
        return Ok(1);
    }
    drop(service_init);

    let stdin = std::io::stdin();
    let input = crate::source_arg::read_limited(stdin.lock(), limits.file_size, "query input")?;
    let response = transform(&mut service, &input);
    if config.report_usage {
        let u = service.usage();
        emit_usage(u.fuel_limit, u.fuel_consumed, u.memory_limit_bytes);
    }
    let reply: Reply<'_> = serde_json::from_slice(&response).map_err(|e| e.to_string())?;
    if reply.schema != "telora.service/v1" {
        return Err("invalid service response schema".into());
    }
    for diagnostic in &reply.diagnostics {
        emit_diagnostic(diagnostic)?;
    }
    if reply.error {
        return Ok(1);
    }
    write_json(reply.ok.get().as_bytes())?;
    Ok(0)
}

#[derive(serde::Deserialize)]
struct Reply<'a> {
    schema: &'a str,
    #[serde(borrow)]
    ok: &'a serde_json::value::RawValue,
    error: bool,
    diagnostics: Vec<serde_json::Value>,
}

fn write_json(bytes: &[u8]) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    out.write_all(bytes)
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|e| e.to_string())
}

fn transform(service: &mut GcTransformSession, input: &[u8]) -> Vec<u8> {
    let result = (|| {
        {
            let _timer = PhaseTimer::new("request_reset");
            service.reset()?;
        }
        let _timer = PhaseTimer::new("request_transform");
        let result = service.transform(input);
        diagnostics::emit_debug_events(&service.take_debug_events())?;
        result
    })();
    match result {
        Ok(response) => response,
        Err(error) => service_failure_bytes(&error),
    }
}

fn emit_diagnostic(diagnostic: &serde_json::Value) -> Result<(), String> {
    crate::emit_stderr(serde_json::json!({
        "schema": "telora.execution/v1",
        "record": "diagnostic",
        "severity": diagnostic["severity"],
        "message": diagnostic["message"],
        "locs": diagnostic["locs"]
    }))
}
