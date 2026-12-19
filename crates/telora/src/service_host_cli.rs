//! Persistent stdio JSONL host for self-contained WasmGC `MainService` artifacts.
use clap::Args;
use serde::Deserialize;
use serde_json::json;
use std::{
    fs,
    io::{self, BufRead, Write},
    path::PathBuf,
};
use telora_wasm_gc::{
    artifact::read_artifact,
    host_json::{LocatedOrigin, OriginSegment},
    transform::GcTransformSession,
};

#[derive(Args)]
pub struct ServiceHostArgs {
    /// Prebuilt self-contained WasmGC service `.wasm` artifact to host in memory.
    #[arg(long = "artifact", value_name = "WASM")]
    artifact: PathBuf,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WireSegment {
    Key(String),
    Index(usize),
}

#[derive(Deserialize)]
struct WireSpan {
    start: u32,
    end: u32,
}

#[derive(Deserialize)]
struct WireOrigin {
    path: Vec<WireSegment>,
    span: WireSpan,
    #[serde(default)]
    key: bool,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HostRequest {
    Info,
    Request {
        method: String,
        input: serde_json::Value,
        #[serde(default)]
        origins: Vec<WireOrigin>,
    },
}

fn convert_origins(origins: Vec<WireOrigin>) -> Vec<LocatedOrigin> {
    origins
        .into_iter()
        .map(|o| {
            let mut path = Vec::with_capacity(o.path.len() + 1);
            path.push(OriginSegment::Key("input".to_owned()));
            for seg in o.path {
                path.push(match seg {
                    WireSegment::Key(k) => OriginSegment::Key(k),
                    WireSegment::Index(i) => OriginSegment::Index(i),
                });
            }
            LocatedOrigin {
                path,
                start: o.span.start,
                end: o.span.end,
                key: o.key,
            }
        })
        .collect()
}

pub fn execute(args: ServiceHostArgs) -> Result<i32, String> {
    let wasm = fs::read(&args.artifact)
        .map_err(|e| format!("failed to read artifact {}: {e}", args.artifact.display()))?;
    let artifact = read_artifact(&wasm)?;
    let (init_fuel, request_fuel, memory_limit) =
        crate::service_host_limits(artifact.publication.as_ref());

    let mut session = GcTransformSession::load(&wasm, init_fuel, request_fuel, memory_limit)?;
    if !session.sources().is_empty() {
        return Err(format!(
            "service-host requires a self-contained service with no external sources (found {:?})",
            session.sources()
        ));
    }
    let init = session.initialize(&[])?;
    if !init.success {
        let msg = init
            .diagnostics
            .iter()
            .filter_map(|d| d.get("message").and_then(|m| m.as_str()))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(if msg.is_empty() {
            "service initialization failed".into()
        } else {
            format!("service initialization failed: {msg}")
        });
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("failed to read host stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let reply = handle_line(&mut session, trimmed);
        writeln!(stdout, "{reply}").map_err(|e| format!("failed to write host stdout: {e}"))?;
        stdout
            .flush()
            .map_err(|e| format!("failed to flush host stdout: {e}"))?;
    }
    Ok(0)
}

fn handle_line(session: &mut GcTransformSession, line: &str) -> serde_json::Value {
    let req: HostRequest = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(err) => return json!({ "ok": false, "error": format!("invalid request: {err}") }),
    };
    match req {
        HostRequest::Info => {
            let publication = session.publication().map(|p| {
                json!({
                    "version": p.version,
                    "initialization_fuel": p.initialization_fuel,
                    "request_fuel": p.request_fuel,
                    "memory_limit": p.memory_limit,
                })
            });
            json!({
                "ok": true,
                "result": {
                    "sources": session.sources(),
                    "publication": publication,
                }
            })
        }
        HostRequest::Request {
            method,
            input,
            origins,
        } => {
            let envelope = json!({ "method": method, "input": input });
            let located = convert_origins(origins);
            match session.transform_located(&envelope, &located) {
                Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
                    Ok(reply) => json!({ "ok": true, "result": reply }),
                    Err(e) => {
                        json!({ "ok": false, "error": format!("invalid service JSON output: {e}") })
                    }
                },
                Err(trap) => json!({ "ok": false, "error": trap }),
            }
        }
    }
}
