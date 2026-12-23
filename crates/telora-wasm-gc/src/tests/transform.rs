use crate::artifact::{
    GcBundledData, GcPublication, PUBLICATION_VERSION, attach_data, finish_publication,
    read_artifact,
};
use crate::auto_impl::{AutoImplCache, AutoImplHost, PluginResolver, expand_auto_impls};
use crate::transform::GcTransformSession;
use crate::{GcEngine, GcSession, compile_service};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{AutoImplId, Mir, ModuleKind, ModuleTarget, SealedMir};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::{Diagnostic, Severity};
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{symbol_resolve, type_resolve};

struct ServiceTestHost {
    app_src: String,
    data_name: Option<String>,
}

impl AutoImplHost for ServiceTestHost {
    fn solve(&mut self, expanded: &BTreeSet<(String, String)>) -> Mir {
        let mut inventory = Vec::new();
        for &(name, _) in BUILTINS {
            inventory.push(ModuleSpec {
                name: name.into(),
                kind: ModuleKind::Source,
                native: native_module(name),
                implicit_imports: if name == "std/prelude" {
                    vec![]
                } else {
                    vec!["std/prelude".into()]
                },
            });
        }
        inventory.push(ModuleSpec {
            name: "app".into(),
            kind: ModuleKind::Source,
            native: None,
            implicit_imports: vec!["std/prelude".into()],
        });
        if let Some(d) = &self.data_name {
            inventory.push(ModuleSpec {
                name: d.clone(),
                kind: ModuleKind::Data,
                native: None,
                implicit_imports: vec!["std/prelude".into()],
            });
        }
        let app_src = &self.app_src;
        let mut mir = module_resolve::resolve(inventory, &["app".into()], |_, name| {
            if name == "app" {
                Ok(app_src.clone())
            } else {
                Ok(BUILTINS
                    .iter()
                    .find(|(m, _)| *m == name)
                    .map(|(_, t)| (*t).to_owned())
                    .unwrap_or_default())
            }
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
                message: "unbound app root".into(),
                locs: vec![],
            }]);
        };
        let sym = *mir.exports[root_id.index()]
            .iter()
            .find(|s| mir.symbols[s.index()].name == "__entry_main")
            .unwrap();
        sealed
            .seal_export(sym)
            .map(|exe| exe.auto_impls().to_vec())
    }

    fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
        assert_eq!(target_module, "app");
        self.app_src.push_str(snippet);
        Ok(())
    }
}

fn compile_transform_service(main_src: &str, data_name: Option<&str>) -> Vec<u8> {
    let full_src = format!(
        "{main_src}\nuse std::_entry::collection as __entry;\n#[allow(unused)]\npub def __entry_main: __entry::Plan = __entry::prepare((MainService).type);"
    );
    let mut host = ServiceTestHost {
        app_src: full_src,
        data_name: data_name.map(str::to_owned),
    };
    let resolver = PluginResolver::InMemory(BTreeMap::new());
    let mut cache = AutoImplCache::default();
    let mir = expand_auto_impls(&resolver, &mut cache, &mut host)
        .unwrap_or_else(|(m, e)| panic!("AutoImpl service failed: {e}\n{}", m.map(|x| x.dump()).unwrap_or_default()));
    let ModuleTarget::Bound(root_id) = mir.roots[0] else {
        panic!("unbound root");
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "__entry_main")
        .unwrap();
    let sealed = mir.seal().expect("seal");
    let exe = sealed.seal_export(sym).expect("seal_export");
    compile_service(&exe).expect("compile_service").wasm_bytes
}

#[test]
fn service_collection_init_multi_request_and_artifact_roundtrip() {
    let src = r#"use std::transform_service as service;
use std::value::{Value};
data cfg = import(json) "./cfg.json";

def spin: Fn(Int) -> Int = fn(x) { spin(x) };

@service::ServiceSources::source("weights")
type Model = struct { w: Value };
impl service::TransformService for Model {
    init: fn(ctx) { { w: ctx.sources["weights"] }.ty!(Self) },
    transform: fn(self, input) {
        match input {
            Value::String("spin") => Value::Int(spin(0)),
            Value::None => fail!("missing input", input),
            _ => Value::Array([self.w, cfg, input]),
        }
    },
};

@service::ServiceCollection
pub type MainService = struct {
    @service::ServiceCollection::slot("transform")
    service: Model,
};
"#;
    let wasm = compile_transform_service(src, Some("app/cfg.json"));
    let cfg_sym = crate::artifact::read_artifact(&wasm)
        .unwrap()
        .manifest
        .data_modules[0]
        .symbol;
    let bundled = vec![GcBundledData {
        symbol: cfg_sym,
        name: "app/cfg.json".into(),
        format: crate::artifact::GcDataFormat::Json,
        bytes: br#"{"scale":10}"#.to_vec(),
    }];
    let with_data = attach_data(&wasm, &bundled).unwrap();
    let published = finish_publication(
        &with_data,
        &GcPublication {
            version: PUBLICATION_VERSION,
            initialization_fuel: 20_000_000,
            request_fuel: 200_000,
            memory_limit: 8 << 20,
        },
    )
    .unwrap();

    let artifact = read_artifact(&published).unwrap();
    assert_eq!(artifact.publication.unwrap().request_fuel, 200_000);
    assert_eq!(artifact.bundled_data.len(), 1);

    let mut session =
        GcTransformSession::load(&published, 20_000_000, 200_000, 8 << 20).unwrap();
    assert_eq!(session.sources(), &["weights"]);
    let init = session.initialize(&[("weights", br#"{"bias":3}"#)]).unwrap();
    assert!(init.success, "init diagnostics: {:?}", init.diagnostics);

    // 1. Normal request
    let r1: serde_json::Value =
        serde_json::from_slice(&session.transform(br#"{"method":"transform","input":42}"#).unwrap())
            .unwrap();
    assert_eq!(r1["error"], false);
    assert_eq!(r1["ok"], serde_json::json!([{"bias": 3}, {"scale": 10}, 42]));

    // 2. Recoverable language failure
    let r2: serde_json::Value =
        serde_json::from_slice(&session.transform(br#"{"method":"transform","input":null}"#).unwrap())
            .unwrap();
    assert_eq!(r2["error"], true);
    assert_eq!(r2["diagnostics"][0]["message"], "missing input");

    // 3. Fuel exhaustion trap -> poisoned, auto-recovers on next request!
    let trap = session.transform(br#"{"method":"transform","input":"spin"}"#);
    assert!(trap.is_err(), "infinite loop must trap on request fuel");

    // 4. Auto-recovery re-initializes cleanly with bundled data and saved sources!
    let r4: serde_json::Value =
        serde_json::from_slice(&session.transform(br#"{"method":"transform","input":"ok"}"#).unwrap())
            .unwrap();
    assert_eq!(r4["error"], false);
    assert_eq!(r4["ok"], serde_json::json!([{"bias": 3}, {"scale": 10}, "ok"]));

    let _ = (GcEngine::with_default_config, GcSession::eval);
}

#[test]
fn transform_located_reports_explicit_input_offsets() {
    let src = r#"use std::dict as dict;
use std::transform_service as service;
use std::value::{Value};

type Echo = struct {};
impl service::TransformService for Echo {
    init: fn(ctx) { {}.ty!(Self) },
    transform: fn(self, input) {
        match input {
            Value::Object(obj) => match dict::get(obj, "bad") {
                Some(v) => fail!("bad field", v),
                None => input,
            },
            _ => input,
        }
    },
};

@service::ServiceCollection
pub type MainService = struct {
    @service::ServiceCollection::slot("ontology/model")
    model: Echo,
};
"#;
    let wasm = compile_transform_service(src, None);
    let mut session = GcTransformSession::load(&wasm, 20_000_000, 200_000, 8 << 20).unwrap();
    assert!(session.initialize(&[]).unwrap().success);

    let envelope = serde_json::json!({
        "method": "ontology/model",
        "input": { "bad": 123 }
    });
    let origins = vec![crate::host_json::LocatedOrigin {
        path: vec![
            crate::host_json::OriginSegment::Key("input".into()),
            crate::host_json::OriginSegment::Key("bad".into()),
        ],
        start: 42,
        end: 57,
        key: false,
    }];
    let reply: serde_json::Value =
        serde_json::from_slice(&session.transform_located(&envelope, &origins).unwrap()).unwrap();
    assert_eq!(reply["error"], true);
    let locs = reply["diagnostics"][0]["locs"].as_array().unwrap();
    assert!(
        locs.iter().any(|l| {
            l["source"] == "<input>" && l["start"]["offset"] == 42 && l["end"]["offset"] == 57
        }),
        "expected <input> 42..57 in {locs:?}"
    );
}

#[test]
fn transform_service_accepts_yaml_data_and_toml_source() {
    let src = r#"
use std::transform_service as service;
use std::codec as codec;
use std::value::{ Value };
data cfg = import(yaml) "./cfg.yaml";

type Cfg = struct { scale: Int };
type Weights = struct { bias: Int };

@service::ServiceSources::source("weights")
type Adder = struct { scale: Int, bias: Int };

impl service::TransformService for Adder {
    init: fn(ctx) {
        let c = codec::decode@[(Cfg)](cfg).unwrap!();
        let w = codec::decode@[(Weights)](ctx.sources["weights"]).unwrap!();
        { scale: c.scale, bias: w.bias }.ty!(Self)
    },
    transform: fn(self, input) {
        let n = codec::decode@[(Int)](input).unwrap!();
        Value::Int(n * self.scale + self.bias)
    },
};

@service::ServiceCollection
pub type MainService = struct {
    @service::ServiceCollection::slot("calc")
    calc: Adder,
};
"#;
    let wasm = compile_transform_service(src, Some("app/cfg.yaml"));
    let cfg_sym = read_artifact(&wasm).unwrap().manifest.data_modules[0].symbol;
    let bundled = vec![GcBundledData {
        symbol: cfg_sym,
        name: "app/cfg.yaml".into(),
        format: crate::artifact::GcDataFormat::Yaml,
        bytes: b"scale: 10\n".to_vec(),
    }];
    let with_data = attach_data(&wasm, &bundled).unwrap();
    let published = finish_publication(
        &with_data,
        &GcPublication {
            version: PUBLICATION_VERSION,
            initialization_fuel: 20_000_000,
            request_fuel: 200_000,
            memory_limit: 8 << 20,
        },
    )
    .unwrap();

    let mut session = GcTransformSession::load(&published, 20_000_000, 200_000, 8 << 20).unwrap();
    let init = session
        .initialize_with_formats(&[("weights", crate::artifact::GcDataFormat::Toml, b"bias = 3\n")])
        .unwrap();
    assert!(init.success, "init diagnostics: {:?}", init.diagnostics);

    let r1: serde_json::Value =
        serde_json::from_slice(&session.transform(br#"{"method":"calc","input":4}"#).unwrap())
            .unwrap();
    assert_eq!(r1["error"], false);
    assert_eq!(r1["ok"], 43);

    session.reset().unwrap();
    let r2: serde_json::Value =
        serde_json::from_slice(&session.transform(br#"{"method":"calc","input":5}"#).unwrap())
            .unwrap();
    assert_eq!(r2["error"], false);
    assert_eq!(r2["ok"], 53);
}
