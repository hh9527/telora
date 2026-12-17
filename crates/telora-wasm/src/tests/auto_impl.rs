use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use telora_core::mir::{AutoImplId, Mir, ModuleKind, ModuleTarget, SealedMir};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::package::{ResolvedWorkspace, WorkspaceSpec};
use telora_core::source::{Diagnostic, Severity};
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{symbol_resolve, type_resolve};

use crate::auto_impl::{AutoImplCache, AutoImplHost, PluginResolver, expand_auto_impls};
use crate::session::Session;

fn example_workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/auto-impl")
}

fn collect_crate_dir(
    crate_name: &str,
    dir: &Path,
    src_root: &Path,
    out: &mut BTreeMap<String, String>,
) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_crate_dir(crate_name, &path, src_root, out);
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("telora") {
            continue;
        }
        let rel = path.strip_prefix(src_root).unwrap().with_extension("");
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let mod_name = if rel_str == "lib" {
            crate_name.to_owned()
        } else {
            format!("{crate_name}/{rel_str}")
        };
        out.insert(mod_name, fs::read_to_string(&path).unwrap());
    }
}

struct WorkspaceExportHost {
    sources: BTreeMap<String, String>,
    root_module: String,
    export_name: String,
}

impl WorkspaceExportHost {
    fn from_crate(workspace: &ResolvedWorkspace, crate_name: &str, export_name: &str) -> Self {
        let mut sources = BTreeMap::new();
        let root = workspace.crate_root(crate_name).unwrap();
        let src_root = root.join("src");
        collect_crate_dir(crate_name, &src_root, &src_root, &mut sources);
        Self {
            sources,
            root_module: crate_name.to_owned(),
            export_name: export_name.to_owned(),
        }
    }
}

impl AutoImplHost for WorkspaceExportHost {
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
        for (name, text) in &self.sources {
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
                .ok_or_else(|| format!("missing module {name:?}"))
        });
        if !mir.diagnostics.is_empty() {
            return mir;
        }
        symbol_resolve::resolve(&mut mir);
        if !mir.diagnostics.is_empty() {
            return mir;
        }
        type_resolve::resolve_with_expanded(&mut mir, Default::default(), expanded);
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
                message: "unresolved root".into(),
                locs: vec![],
            }]);
        };
        let symbol = *mir.exports[root_id.index()]
            .iter()
            .find(|s| mir.symbols[s.index()].name == self.export_name)
            .ok_or_else(|| {
                vec![Diagnostic {
                    severity: Severity::Error,
                    message: format!("missing export {:?}", self.export_name),
                    locs: vec![],
                }]
            })?;
        sealed
            .seal_export(symbol)
            .map(|exe| exe.auto_impls().to_vec())
    }

    fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
        let buf = self
            .sources
            .get_mut(target_module)
            .ok_or_else(|| format!("missing target module {target_module:?}"))?;
        buf.push_str(snippet);
        Ok(())
    }
}

#[test]
fn example_workspace_zero_exec_check_and_full_eval_with_cache_and_demand_diagnostics() {
    let workspace = WorkspaceSpec::discover(&example_workspace_root())
        .unwrap()
        .resolve_workspace_only()
        .unwrap();

    // 1. Zero-execution type check & seal closes cleanly without invoking Stage 0.
    let mut check_host = WorkspaceExportHost::from_crate(&workspace, "app", "result");
    let check_mir = check_host.solve(&BTreeSet::new());
    assert!(
        check_mir.diagnostics.is_empty(),
        "{:?}",
        check_mir.diagnostics
    );
    assert_eq!(check_mir.auto_impls.len(), 7);
    check_mir.seal().unwrap();

    // 2. Full Stage 0 expansion + execution of `result` succeeds and skips UnusedModel.
    let resolver = PluginResolver::Workspace(&workspace);
    let mut cache = AutoImplCache::default();
    let mut host = WorkspaceExportHost::from_crate(&workspace, "app", "result");
    let mir = expand_auto_impls(&resolver, &mut cache, &mut host).unwrap_or_else(|(m, msg)| {
        let app_src = host.sources.get("app").cloned().unwrap_or_default();
        let numbered = app_src
            .lines()
            .enumerate()
            .map(|(i, l)| format!("{:>3}: {l}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(m) = m {
            let rendered: Vec<_> = m.diagnostics.iter().map(|d| m.sources.render(d)).collect();
            panic!(
                "expand_auto_impls failed:\n{}\n{msg}\n--- app source ---\n{numbered}",
                rendered.join("\n")
            );
        }
        panic!("expand_auto_impls failed: {msg}\n--- app source ---\n{numbered}");
    });
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert!(cache.stats.executions >= 5, "{:?}", cache.stats);
    assert_eq!(cache.stats.cache_hits, 0);

    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("missing root");
    };
    let result_sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "result")
        .unwrap();
    let executable = mir.seal_export(result_sym).unwrap();
    assert!(executable.auto_impls().is_empty());

    let wasm = crate::compile_executable(&executable).unwrap();
    let mut session = Session::load(&wasm, 5_000_000).unwrap();
    session.initialize().unwrap();
    let val = session.eval().unwrap();
    assert_eq!(val["custom"], "tag:edge-gw");
    assert_eq!(val["endpoint"], "Endpoint(host=10.0.0.1, port_no=8443)");
    assert_eq!(val["service"], "auth@cn-north-1");
    assert_eq!(
        val["pair"],
        "Pair(first=tag:edge-gw, second=Endpoint(host=10.0.0.1, port_no=8443))"
    );
    assert_eq!(val["status_show"], "Degraded(high-latency)");
    assert_eq!(val["status_desc"], "DeviceStatus::Degraded[warn]");
    let kpi = val["kpi"].as_f64().unwrap();
    assert!((kpi - 0.75).abs() < 1e-9, "kpi={kpi}");

    // 3. Re-running with the same AutoImplCache achieves 100% cache hit.
    cache.reset_stats();
    let mut host2 = WorkspaceExportHost::from_crate(&workspace, "app", "result");
    let mir2 = expand_auto_impls(&resolver, &mut cache, &mut host2).unwrap_or_else(|(m, msg)| {
        if let Some(m) = m {
            let rendered: Vec<_> = m.diagnostics.iter().map(|d| m.sources.render(d)).collect();
            panic!("expand_auto_impls cached run failed:\n{}\n{msg}", rendered.join("\n"));
        }
        panic!("expand_auto_impls cached run failed: {msg}");
    });
    assert!(mir2.diagnostics.is_empty());
    assert_eq!(cache.stats.executions, 0, "{:?}", cache.stats);
    assert!(cache.stats.cache_hits >= 5, "{:?}", cache.stats);

    // 4. Evaluating `broken_unused` triggers UnusedModel's Stage 0 plugin diagnostic.
    let mut bad_host = WorkspaceExportHost::from_crate(&workspace, "app", "broken_unused");
    let err = expand_auto_impls(&resolver, &mut cache, &mut bad_host)
        .err()
        .expect("broken_unused should report Stage 0 template error");
    let (Some(bad_mir), _) = err else {
        panic!("expected structured MIR diagnostics, got {:?}", err.1);
    };
    let rendered = bad_mir
        .diagnostics
        .iter()
        .map(|d| bad_mir.sources.render(d))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("nonexistent"), "{rendered}");
    assert!(rendered.contains("app"), "{rendered}");
}

#[test]
fn builtin_std_fmt_display_auto_impl_supports_nested_generic_and_diagnostics() {
    let source = r#"
use std::fmt as fmt;

type Tag = struct { raw: String };
impl fmt::Display for Tag {
    fmt: fn(self, f) {
        fmt::write_str(fmt::write_str(f, "tag:"), self.raw)
    },
};

@fmt::Display::by("{host}:{port}")
type Endpoint = struct { host: String, port: Int };

@fmt::Display
type Pair(A, B) = struct { first: A, second: B };

@fmt::Display::by("{name}@{endpoint} {{ok}} {flag}")
type Service = struct { name: String, endpoint: Endpoint, flag: Bool };

@fmt::Display
type Status = enum { Ready, Degraded(String) };

pub def answer: Array(String) = {
    let ep: Endpoint = { host: "10.0.0.1", port: 8443 };
    let pair: Pair(Tag, Endpoint) = { first: { raw: "edge" }, second: ep };
    let svc: Service = { name: "auth", endpoint: ep, flag: True };
    [
        fmt::to_string(svc),
        fmt::to_string(pair),
        fmt::to_string(Status::Ready),
        fmt::to_string(Status::Degraded("slow")),
    ]
};
"#;
    let bytes = super::compile(source).unwrap();
    let mut session = Session::load(&bytes, 10_000_000).unwrap();
    session.initialize().unwrap();
    let val = session.eval().unwrap();
    assert_eq!(
        val,
        serde_json::json!([
            "auth@10.0.0.1:8443 {ok} True",
            "Pair(first=tag:edge, second=10.0.0.1:8443)",
            "Ready",
            "Degraded(slow)",
        ])
    );

    let bad_field = super::try_graph(
        r#"
use std::fmt as fmt;
@fmt::Display::by("{missing}")
type Bad = struct { value: Int };
pub def answer: Int = 1;
"#,
    )
    .err()
    .expect("expected unknown field error");
    assert!(bad_field.contains("unknown field") && bad_field.contains("missing"), "{bad_field}");

    let bad_template = super::try_graph(
        r#"
use std::fmt as fmt;
@fmt::Display::by("{unclosed")
type Bad = struct { value: Int };
pub def answer: Int = 1;
"#,
    )
    .err()
    .expect("expected unclosed template error");
    assert!(bad_template.contains("unclosed Display template field"), "{bad_template}");
}

#[test]
fn builtin_std_service_collection_and_http_routes_are_orthogonal() {
    use crate::transform_service::{SourceInput, TransformSession};
    use telora_core::data_plan::Format;

    let full_source = r#"
use std::http as http;
use std::transform_service as service;
use std::_entry::collection as entry;
use std::value::{Value};

@service::ServiceSources::source("prefix")
type Echo = struct { prefix: String };
impl service::TransformService for Echo {
    init: fn(ctx) {
        match ctx.sources["prefix"] {
            Value::String(s) => { prefix: s }.ty!(Self),
            _ => fail!("expected string prefix"),
        }
    },
    transform: fn(self, input) {
        Value::Array([Value::String(self.prefix), input])
    },
};

type UserInfo = struct {};
impl service::TransformService for UserInfo {
    init: fn(ctx) { {}.ty!(Self) },
    transform: fn(self, input) {
        match input {
            Value::Object(req) => Value::Object({ path: req["path"], query: req["query"] }),
            _ => Value::None,
        }
    },
};

@service::ServiceCollection
type App = struct {
    @service::ServiceCollection::slot("echo")
    @http::Routes::post("/echo")
    echo: Echo,
    @service::ServiceCollection::slot("user")
    @http::Routes::get("/users/{id}")
    user: UserInfo,
};

pub def answer: entry::Plan = entry::prepare(App.type);
"#;
    let mir = super::graph(full_source);
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .unwrap();
    let built = crate::codegen::compile_service_build(&mir.seal_export(export).unwrap()).unwrap();
    let mut service = TransformSession::new(Session::load(&built.bytes, 50_000_000).unwrap()).unwrap();
    let init = service
        .initialize(&[SourceInput {
            name: "prefix",
            data: b"\"hi\"",
            format: Format::Json,
        }])
        .unwrap();
    assert!(init.success, "{}", init.diagnostics);
    service.seal_initialization().unwrap();

    let echo_bytes = service
        .transform(br#"{"method": "echo", "input": 123}"#)
        .unwrap();
    let echo_reply: serde_json::Value = serde_json::from_slice(&echo_bytes).unwrap();
    assert_eq!(echo_reply["ok"], serde_json::json!(["hi", 123]));

    let http_bytes = service
        .transform(br#"{"http": {"method": "GET", "path": "/users/42", "query": {"v": "1"}}, "input": null}"#)
        .unwrap();
    let http_get: serde_json::Value = serde_json::from_slice(&http_bytes).unwrap();
    assert_eq!(
        http_get["ok"],
        serde_json::json!({"path": {"id": "42"}, "query": {"v": "1"}})
    );

    let not_found_bytes = service
        .transform(br#"{"http": {"method": "GET", "path": "/nope", "query": {}}, "input": null}"#)
        .unwrap();
    let not_found: serde_json::Value = serde_json::from_slice(&not_found_bytes).unwrap();
    assert_eq!(not_found["httpStatus"], serde_json::json!(404));

    // Verify a JSONL-only ServiceCollection does NOT trigger std/_meta/http plugin execution.
    let jsonl_only = r#"
use std::transform_service as service;
use std::_entry::collection as entry;
use std::value::{Value};

type Ping = struct {};
impl service::TransformService for Ping {
    init: fn(ctx) { {}.ty!(Self) },
    transform: fn(self, input) { input },
};

type JsonlApp = struct {
    @service::ServiceCollection::slot("ping")
    ping: Ping,
};

pub def answer: entry::Plan = entry::prepare(JsonlApp.type);
"#;
    let jsonl_mir = super::graph(jsonl_only);
    let plugins_used: BTreeSet<&str> = jsonl_mir
        .auto_impls
        .iter()
        .map(|r| r.plugin_entry.as_str())
        .collect();
    assert_eq!(plugins_used, BTreeSet::from(["std/_meta/transform_service:expand_collection"]));
}
