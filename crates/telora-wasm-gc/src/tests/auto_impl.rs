use crate::auto_impl::{AutoImplCache, expand_auto_impls_in_mir};
use crate::{GcCompiled, GcEngine, GcSession, GcValue};
use std::collections::BTreeMap;

fn eval_expanded(
    sources: &mut BTreeMap<String, String>,
    plugins: BTreeMap<String, String>,
    cache: &mut AutoImplCache,
) -> GcValue {
    let mir = expand_auto_impls_in_mir(sources, "app", "answer", plugins, cache)
        .unwrap_or_else(|(m, e)| panic!("AutoImpl expansion failed: {e}\n{}", m.map(|x| x.dump()).unwrap_or_default()));
    let root_id = match mir.roots[0] {
        telora_core::mir::ModuleTarget::Bound(id) => id,
        _ => panic!("root unbound"),
    };
    let sym = *mir.exports[root_id.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("answer export");
    let exe = mir.seal_export(sym).expect("seal_export");
    let engine = GcEngine::with_default_config().unwrap();
    let compiled = GcCompiled::compile(&engine, &exe).unwrap();
    let out = GcSession::eval(&engine, &compiled).unwrap();
    assert!(out.trap.is_none(), "trap: {:?}", out.trap);
    assert!(out.diagnostics.is_empty(), "diags: {:?}", out.diagnostics);
    out.value.expect("value")
}

#[test]
fn stage0_builtin_fmt_display_and_service_sources_work_under_wasm_gc() {
    let mut sources = BTreeMap::from([(
        "app".into(),
        r#"use std::fmt as fmt;
use std::transform_service as service;
use std::array as array;

@fmt::Display
type Pair = struct { left: Int, right: String };

@service::ServiceSources::source("cfg")
@service::ServiceSources::source("weights")
type Model = struct { n: Int };

def render_pair: Fn(Pair) -> String = fn(p) {
    fmt::to_string(p)
};

pub def answer: (String, Array(String)) = (
    render_pair({ left: 7, right: "gc" }.ty!(Pair)),
    service::ServiceSources(Model).sources(),
);
"#
        .into(),
    )]);

    let mut cache = AutoImplCache::default();
    let v1 = eval_expanded(&mut sources.clone(), BTreeMap::new(), &mut cache);
    assert_eq!(cache.stats.executions, 2);
    assert_eq!(cache.stats.cache_hits, 0);

    let GcValue::Tuple(ref items) = v1 else {
        panic!("expected tuple, got {v1:?}");
    };
    assert_eq!(items[0], GcValue::String("Pair(left=7, right=gc)".into()));
    assert_eq!(
        items[1],
        GcValue::Array(vec![
            GcValue::String("cfg".into()),
            GcValue::String("weights".into()),
        ])
    );

    // Second expansion with same cache hits both memoized outputs.
    cache.reset_stats();
    let v2 = eval_expanded(&mut sources, BTreeMap::new(), &mut cache);
    assert_eq!(v1, v2);
    assert_eq!(cache.stats.executions, 0);
    assert_eq!(cache.stats.cache_hits, 2);
}

#[test]
fn stage0_custom_plugin_with_quote_splices_executes_under_wasm_gc() {
    let plugin_src = r#"use std::meta as meta;
use std::array as array;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    let count = array::length(input.target.fields);
    let sum_expr = array::fold(input.target.fields, quote!(0), fn(acc, f) {
        let field_name = f.name;
        quote!($(acc) + self.$(field_name))
    });
    Ok({
        bounds: [],
        methods: [
            { name: "field_count", body: meta::Expr::Lambda(([], quote!($(count)))) },
            { name: "sum_fields", body: meta::Expr::Lambda((["self"], sum_expr)) },
        ],
    })
};
"#;

    let app_src = r#"use std::meta as meta;

@meta::auto_impl("plugin/lib:expand")
trait Metrics {
    field_count: Fn() -> Int,
    sum_fields: Fn(Self) -> Int,
};

@Metrics
type Vec3 = struct { x: Int, y: Int, z: Int };

pub def answer: (Int, Int) = (
    Metrics(Vec3).field_count(),
    Metrics(Vec3).sum_fields({ x: 10, y: 20, z: 12 }.ty!(Vec3)),
);
"#;

    let mut sources = BTreeMap::from([("app".into(), app_src.into())]);
    let plugins = BTreeMap::from([("plugin".into(), plugin_src.into())]);
    let mut cache = AutoImplCache::default();
    let v = eval_expanded(&mut sources, plugins, &mut cache);
    assert_eq!(v, GcValue::Tuple(vec![GcValue::Int(3), GcValue::Int(42)]));
}
