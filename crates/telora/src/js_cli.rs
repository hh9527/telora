//! JS backend CLI commands (`compile-js` and `sdk-host`).
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
};
use telora_js::{CompiledJsBundle, compile_exports};
use telora_wasm_gc::sdk_host::SdkHost;

#[derive(Args)]
pub struct CompileJsArgs {
    /// Prebuilt self-contained SDK `.wasm` artifact used as Stage 0 compiler plugin.
    #[arg(long = "sdk", value_name = "WASM")]
    sdk: PathBuf,
    /// Path to `plan.telora` (or `-` to read source from stdin).
    #[arg(value_name = "FILE")]
    input: PathBuf,
    /// Output `.mjs` ES module path (writes to stdout when omitted).
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Export name(s) to compile (defaults to all concrete `pub def` exports).
    #[arg(short = 'e', long = "export", value_name = "NAME")]
    exports: Vec<String>,
    /// Logical root module ID (e.g. `plan/main`).
    #[arg(long, value_name = "MODULE")]
    module: Option<String>,
}

#[derive(Args)]
pub struct SdkHostArgs {
    /// Prebuilt self-contained SDK `.wasm` artifact to host in memory.
    #[arg(long = "sdk", value_name = "WASM")]
    sdk: PathBuf,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HostRequest {
    Info,
    CallOp {
        name: String,
        plan: serde_json::Value,
        args: serde_json::Value,
    },
    CompileJs {
        source: String,
        #[serde(default)]
        exports: Vec<String>,
        module: Option<String>,
    },
    Check {
        source: String,
        module: Option<String>,
    },
}

#[derive(Serialize)]
struct ExportMeta<'a> {
    name: &'a str,
    is_function: bool,
}

fn load_host(sdk_path: &Path) -> Result<SdkHost, String> {
    let wasm = fs::read(sdk_path)
        .map_err(|e| format!("failed to read SDK {}: {e}", sdk_path.display()))?;
    SdkHost::load(&wasm)
}

fn derive_root_module(explicit: Option<&str>, input: Option<&Path>, sdk_crate: &str) -> String {
    if let Some(m) = explicit {
        return m.to_owned();
    }
    let stem = input
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("plan");
    let mut crate_name: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    if crate_name.is_empty() || crate_name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        crate_name.insert_str(0, "plan_");
    }
    if crate_name == sdk_crate {
        crate_name.insert_str(0, "plan_");
    }
    format!("{crate_name}/main")
}

fn compile_with_host(
    host: &mut SdkHost,
    root_module: &str,
    source: &str,
    exports: &[String],
) -> Result<CompiledJsBundle, String> {
    host.compile_transient_exports_with(root_module, source, exports, |sealed| {
        let refs: Vec<(&str, &telora_core::mir::SealedExecutable<'_>)> =
            sealed.iter().map(|(n, exe)| (*n, exe)).collect();
        compile_exports(&refs)
    })
}

pub fn compile_js(args: CompileJsArgs) -> Result<i32, String> {
    let mut host = load_host(&args.sdk)?;
    let source = if args.input == Path::new("-") {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        buf
    } else {
        fs::read_to_string(&args.input)
            .map_err(|e| format!("failed to read {}: {e}", args.input.display()))?
    };
    let root_module = derive_root_module(
        args.module.as_deref(),
        (args.input != Path::new("-")).then_some(args.input.as_path()),
        &host.metadata().crate_name,
    );
    let bundle = compile_with_host(&mut host, &root_module, &source, &args.exports)?;

    if let Some(out_path) = &args.output {
        let parent = out_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        file.write_all(bundle.source.as_bytes())
            .map_err(|e| e.to_string())?;
        file.persist(out_path).map_err(|e| e.to_string())?;
    } else {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(bundle.source.as_bytes())
            .map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
    }
    Ok(0)
}

pub fn sdk_host(args: SdkHostArgs) -> Result<i32, String> {
    let mut host = load_host(&args.sdk)?;
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("failed to read host stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reply = handle_host_line(&mut host, trimmed);
        writeln!(stdout, "{reply}").map_err(|e| format!("failed to write host stdout: {e}"))?;
        stdout
            .flush()
            .map_err(|e| format!("failed to flush host stdout: {e}"))?;
    }
    Ok(0)
}

fn handle_host_line(host: &mut SdkHost, line: &str) -> serde_json::Value {
    let req: HostRequest = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(err) => return json!({ "ok": false, "error": format!("invalid request: {err}") }),
    };
    match req {
        HostRequest::Info => {
            let meta = host.metadata();
            let modules: Vec<&str> = meta.modules.iter().map(|m| m.name.as_str()).collect();
            json!({
                "ok": true,
                "result": {
                    "crate_name": meta.crate_name,
                    "modules": modules,
                }
            })
        }
        HostRequest::CallOp { name, plan, args } => {
            let plan_bytes = match serde_json::to_vec(&plan) {
                Ok(b) => b,
                Err(e) => return json!({ "ok": false, "error": e.to_string() }),
            };
            let args_bytes = match serde_json::to_vec(&args) {
                Ok(b) => b,
                Err(e) => return json!({ "ok": false, "error": e.to_string() }),
            };
            match host.call_op_json(&name, &plan_bytes, &args_bytes) {
                Ok(out) => match serde_json::from_slice::<serde_json::Value>(&out) {
                    Ok(val) => json!({ "ok": true, "result": val }),
                    Err(e) => json!({ "ok": false, "error": format!("invalid SDK JSON output: {e}") }),
                },
                Err(err) => json!({ "ok": false, "error": err.message }),
            }
        }
        HostRequest::CompileJs {
            source,
            exports,
            module,
        } => {
            let root = derive_root_module(module.as_deref(), None, &host.metadata().crate_name);
            match compile_with_host(host, &root, &source, &exports) {
                Ok(bundle) => {
                    let exports: Vec<ExportMeta<'_>> = bundle
                        .exports
                        .iter()
                        .map(|e| ExportMeta {
                            name: &e.name,
                            is_function: e.is_function,
                        })
                        .collect();
                    json!({
                        "ok": true,
                        "result": {
                            "source": bundle.source,
                            "exports": exports,
                        }
                    })
                }
                Err(error) => json!({ "ok": false, "error": error }),
            }
        }
        HostRequest::Check { source, module } => {
            let root = derive_root_module(module.as_deref(), None, &host.metadata().crate_name);
            let outcome = host.check_source(&root, &source);
            json!({
                "ok": true,
                "result": {
                    "success": outcome.success,
                    "diagnostics": outcome.diagnostics,
                }
            })
        }
    }
}
