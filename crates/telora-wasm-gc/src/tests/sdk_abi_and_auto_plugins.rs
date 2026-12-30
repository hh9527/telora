use crate::GcValue;
use crate::artifact::{GcDataFormat, GcPublication, PUBLICATION_VERSION};
use crate::auto_impl::runner::PluginResolver;
use crate::sdk::SdkOpKind;
use crate::sdk_build::{SdkBuildOptions, build_sdk_artifact_with_data_loader};
use crate::sdk_host::SdkHost;
use crate::type_fn::WasmGcTypeFnEvaluator;
use std::collections::BTreeMap;
use telora_core::mir::ModuleKind;
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::source::Severity;
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{CompilerOptions, symbol_resolve, type_resolve};

fn try_build_sdk_from_memory(
    crate_name: &str,
    sources: BTreeMap<String, String>,
    data_modules: BTreeMap<String, String>,
    plugins: BTreeMap<String, String>,
) -> Result<Vec<u8>, String> {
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
    for (name, text) in sources {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
        texts.insert(name, text);
    }
    for (name, text) in &data_modules {
        inventory.push(ModuleSpec {
            native: None,
            name: name.clone(),
            kind: ModuleKind::Data,
            implicit_imports: vec![],
        });
        texts.insert(name.clone(), text.clone());
    }

    let roots = vec![crate_name.to_owned()];
    let mut mir = module_resolve::resolve(inventory, &roots, |_, name| {
        texts
            .get(name)
            .cloned()
            .ok_or_else(|| format!("missing module {name:?}"))
    });
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    symbol_resolve::resolve(&mut mir);
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let resolver = PluginResolver::InMemory(plugins);
    let mut evaluator = WasmGcTypeFnEvaluator::new(&resolver);
    type_resolve::resolve_with_hooks(
        &mut mir,
        CompilerOptions::default(),
        &Default::default(),
        Some(&mut evaluator),
    );
    if mir.diagnostics.iter().any(|d| d.severity == Severity::Error) {
        return Err(mir
            .diagnostics
            .iter()
            .map(|d| mir.sources.render(d))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let opts = SdkBuildOptions {
        crate_name: crate_name.to_owned(),
        publication: GcPublication {
            version: PUBLICATION_VERSION,
            initialization_fuel: 200_000_000,
            request_fuel: 200_000_000,
            memory_limit: 64 << 20,
        },
        bundled_data: Vec::new(),
    };
    build_sdk_artifact_with_data_loader(&mir, &resolver, opts, |name| {
        let text = data_modules
            .get(name)
            .ok_or_else(|| format!("missing data module {name:?}"))?;
        Ok((GcDataFormat::Json, text.as_bytes().to_vec()))
    })
}

#[test]
fn sdk_abi_export_top_level_and_inherent_methods_roundtrip_without_source_leakage() {
    let sdk_src = r#"
use std::meta as meta;
use std::array as array;
use std::dict as dict;
use std::value::{ Value };

data cfg = import(json) "./cfg.json";

// SECRET_PRIVATE_SDK_BODY_MARKER
def private_bonus: Fn() -> Int = fn() {
    match cfg {
        Value::Object(m) => match dict::get(m, "bonus") {
            Some(Value::Int(n)) => n,
            _ => 0,
        },
        _ => 0,
    }
};

type InternalNote = struct { text: String };

pub type Order = struct {
    id: Int,
    amount: Int,
    tag: Option(String),
};

pub type Summary = struct {
    count: Int,
    large_count: Int,
};

@meta::abi_export
pub def total_with_bonus: Fn(Int) -> Int = fn(base) {
    base + private_bonus()
};

@meta::abi_export
pub def make_summary: Fn(Array(Order)) -> Summary = fn(orders) {
    let count = array::length(orders);
    let large_count = array::fold(orders, 0, fn(acc, o) {
        if o.is_large() { acc + 1 } else { acc }
    });
    { count: count, large_count: large_count }
};

@meta::abi_export
pub def check_limit: Fn(Int) -> Result(Int, String) = fn(n) {
    if n >= 0 {
        Ok(n + private_bonus())
    } else {
        Err("negative amount")
    }
};

@meta::abi_export
pub def noop: Fn(Unit) -> Unit = fn(_u) { () };

impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) {
        o.amount + private_bonus() >= 100
    };

    @meta::abi_export
    pub def scale: Fn(Self, Int) -> Self = fn(o, factor) {
        o <~ { amount: o.amount * factor }
    };

    @meta::abi_export
    pub def describe: Fn(Self) -> String = fn(o) {
        let label = match o.tag {
            Some(t) => t,
            None => "untagged",
        };
        `order-\{o.id}:\{label}:\{o.amount}`
    };

    pub def non_exported_hof: Fn(Self, Fn(Int) -> Bool) -> Bool = fn(o, pred) {
        pred(o.amount)
    };
};

pub def unannotated_helper: Fn(Int) -> Int = fn(x) { x * 999 };
"#;
    let sources = BTreeMap::from([("acme".into(), sdk_src.into())]);
    let data = BTreeMap::from([("acme/cfg.json".into(), r#"{"bonus": 15}"#.into())]);
    let sdk_wasm = try_build_sdk_from_memory("acme", sources, data, BTreeMap::new())
        .expect("build abi_export SDK");

    let mut host = SdkHost::load(&sdk_wasm).expect("load SDK");
    let meta = host.metadata();
    assert!(
        meta.runtime_ops
            .iter()
            .all(|op| op.kind == SdkOpKind::AbiExport),
        "runtime ops: {:?}",
        meta.runtime_ops
    );
    assert!(
        meta.runtime_ops.iter().any(|op| op.op_name == "acme:Order::is_large"),
        "missing Order::is_large op: {:?}",
        meta.runtime_ops
    );
    assert!(
        meta.runtime_ops.iter().any(|op| op.op_name == "acme:total_with_bonus"),
        "missing total_with_bonus op: {:?}",
        meta.runtime_ops
    );
    assert!(
        !meta.runtime_ops.iter().any(|op| op.op_name.contains("unannotated_helper")),
        "unannotated pub def must not be exported"
    );
    assert!(
        !meta.runtime_ops.iter().any(|op| op.op_name.contains("non_exported_hof")),
        "unannotated inherent method must not be exported"
    );
    for iface in &meta.modules {
        assert!(
            !iface.source.contains("SECRET_PRIVATE_SDK_BODY_MARKER"),
            "private source leaked into iface {}: {}",
            iface.name,
            iface.source
        );
        assert!(
            !iface.source.contains("private_bonus"),
            "private helper leaked into iface {}: {}",
            iface.name,
            iface.source
        );
        assert!(
            !iface.source.contains("InternalNote"),
            "private type leaked into iface {}: {}",
            iface.name,
            iface.source
        );
    }

    let script = r#"
use acme::{ Order, total_with_bonus, make_summary, check_limit, noop };
use std::array as array;

pub def run: Fn(Int) -> (Int, Array(Bool), Int, Int, String, Result(Int, String), Result(Int, String), Unit) = fn(base) {
    let o1: Order = { id: 1, amount: 90, tag: Some("vip") };
    let o2: Order = { id: 2, amount: 10, tag: None };
    let o3 = o2.scale(5);
    let orders = [o1, o2, o3];
    let flags = array::map(orders, Order::is_large);
    let summary = make_summary(orders);
    let _u = noop(());
    (
        total_with_bonus(base),
        flags,
        summary.count,
        summary.large_count,
        o1.describe(),
        check_limit(5),
        check_limit(-1),
        _u,
    )
};
"#;
    let check = host.check_source("user_app", script);
    assert!(check.success, "check failed: {:?}", check.diagnostics);

    let out = host
        .eval_fn_json("user_app", script, "run", &serde_json::json!(10))
        .expect("eval_fn_json");
    assert!(out.trap.is_none(), "trap: {:?}", out.trap);
    assert!(out.diagnostics.is_empty(), "diags: {:?}", out.diagnostics);
    assert_eq!(
        out.json,
        Some(serde_json::json!([
            25,
            [true, false, false],
            3,
            1,
            "order-1:vip:90",
            { "Ok": 20 },
            { "Err": "negative amount" },
            null
        ]))
    );
    let _ = GcValue::Unit;
}

#[test]
fn sdk_build_rejects_private_type_leakage_in_abi_export() {
    let leak_param = r#"
use std::meta as meta;
type Secret = struct { n: Int };
@meta::abi_export
pub def leak: Fn(Secret) -> Int = fn(s) { s.n };
"#;
    let err = try_build_sdk_from_memory(
        "acme",
        BTreeMap::from([("acme".into(), leak_param.into())]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect_err("expected private type leakage error");
    assert!(err.contains("private type `Secret`"), "unexpected err: {err}");

    let leak_target = r#"
use std::meta as meta;
type Secret = struct { n: Int };
impl Secret {
    @meta::abi_export
    pub def get: Fn(Self) -> Int = fn(s) { s.n };
};
"#;
    let err = try_build_sdk_from_memory(
        "acme",
        BTreeMap::from([("acme".into(), leak_target.into())]),
        BTreeMap::new(),
        BTreeMap::new(),
    )
    .expect_err("expected private target error");
    assert!(
        err.contains("publicly exported nominal target type"),
        "unexpected err: {err}"
    );
}

#[test]
fn sdk_auto_inherent_and_auto_impl_plugins_expand_via_prebuilt_wasm_and_call_abi_export() {
    let plugin_src = r#"
use std::meta as meta;
use std::array as array;

// SECRET_PLUGIN_SOURCE_SHOULD_NOT_LEAK_IN_META
def find_table: Fn(Array(meta::AttrInstance)) -> Result(String, meta::Diagnostic) = fn(attrs) {
    array::fold(attrs, Err({ message: "missing @Entity::table(\"...\")", loc: None }), fn(acc, attr) {
        if attr.attr.name == "table" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => if s == "" {
                    Err({ message: "table name must not be empty", loc: Some(attr.loc) })
                } else {
                    Ok(s)
                },
                _ => Err({ message: "table expects a string literal", loc: Some(attr.loc) }),
            }
        } else {
            acc
        }
    })
};

pub def expand_entity: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    match find_table(input.target.attrs) {
        Err(d) => Err(d),
        Ok(table_name) => Ok({
            bounds: [],
            methods: [
                {
                    name: "table_name",
                    is_pub: True,
                    type_params: [],
                    type_param_bounds: [],
                    signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                    body: meta::Expr::Lambda((["self"], meta::Expr::LitString(table_name))),
                },
                {
                    name: "qualified_name",
                    is_pub: True,
                    type_params: [],
                    type_param_bounds: [],
                    signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                    body: meta::Expr::Lambda((
                        ["self"],
                        meta::Expr::SymRef((
                            { module: "acme", name: "qualify_table" },
                            [meta::Expr::LitString(table_name)],
                        )),
                    )),
                },
            ],
        }),
    }
};

pub def expand_tagged: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    let tag = array::fold(input.target.attrs, "default", fn(acc, attr) {
        if attr.attr.name == "tag" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => s,
                _ => acc,
            }
        } else {
            acc
        }
    });
    Ok({
        bounds: [],
        methods: [
            {
                name: "kind_tag",
                body: meta::Expr::Lambda((["self"], meta::Expr::LitString(tag))),
            },
        ],
    })
};
"#;

    let sdk_src = r#"
use std::meta as meta;

@meta::abi_export
pub def qualify_table: Fn(String) -> String = fn(name) {
    `prod.\{name}`
};

@meta::auto_inherent("acme_plugin/lib:expand_entity")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait Entity {
    @meta::attr(Type) decl table: Fn(String);
    @meta::attr(Field) decl primary_key;
};

@meta::auto_impl("acme_plugin/lib:expand_tagged")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait Tagged {
    @meta::attr(Type) decl tag: Fn(String);
    decl kind_tag: Fn(Self) -> String;
};
"#;

    let plugins = BTreeMap::from([("acme_plugin".into(), plugin_src.into())]);
    let sdk_wasm = try_build_sdk_from_memory(
        "acme",
        BTreeMap::from([("acme".into(), sdk_src.into())]),
        BTreeMap::new(),
        plugins,
    )
    .expect("build auto-plugin SDK");

    let mut host = SdkHost::load(&sdk_wasm).expect("load SDK");
    assert_eq!(host.metadata().stage0_plugins.len(), 2);
    for iface in &host.metadata().modules {
        assert!(
            !iface.source.contains("SECRET_PLUGIN_SOURCE_SHOULD_NOT_LEAK_IN_META"),
            "plugin source leaked into iface"
        );
    }

    let script = r#"
use acme::{ Entity, Tagged };
use std::fmt as fmt;

@Entity::table("orders")
@Tagged::tag("commerce")
@fmt::Display
type Order = struct {
    @Entity::primary_key
    id: Int,
};

pub def answer: (String, String, String, String) = {
    let o: Order = { id: 7 };
    (o.table_name(), o.qualified_name(), o.kind_tag(), fmt::to_string(o))
};
"#;
    let check = host.check_source("user_app", script);
    assert!(check.success, "check failed: {:?}", check.diagnostics);

    let out = host
        .eval_export("user_app", script, "answer")
        .expect("eval_export");
    assert!(out.trap.is_none(), "trap: {:?}", out.trap);
    assert!(out.diagnostics.is_empty(), "diags: {:?}", out.diagnostics);
    assert_eq!(
        out.value,
        Some(GcValue::Tuple(vec![
            GcValue::String("orders".into()),
            GcValue::String("prod.orders".into()),
            GcValue::String("commerce".into()),
            GcValue::String("Order(id=7)".into()),
        ]))
    );
    assert!(
        host.auto_impl_stats().cache_hits >= 1,
        "expected cache hit on second run, stats: {:?}",
        host.auto_impl_stats()
    );

    // Plugin Err(Diagnostic) maps cleanly to check_source diagnostics.
    let bad_script = r#"
use acme::{ Entity };

@Entity::table("")
type Bad = struct { id: Int };
"#;
    let bad_check = host.check_source("user_bad", bad_script);
    assert!(!bad_check.success, "expected plugin diagnostic error");
    assert!(
        bad_check
            .diagnostics
            .iter()
            .any(|d| d.contains("table name must not be empty")),
        "unexpected diags: {:?}",
        bad_check.diagnostics
    );
}

#[test]
fn pure_stage0_plugin_sdk_builds_and_expands_with_zero_runtime_ops() {
    let plugin_src = r#"
use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        bounds: [],
        methods: [
            {
                name: "magic",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::Int)),
                body: meta::Expr::Lambda((["self"], meta::Expr::LitInt(42))),
            },
        ],
    })
};
"#;
    let sdk_src = r#"
use std::meta as meta;

@meta::auto_inherent("pure_plugin/lib:expand")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait Magic {
    @meta::attr(Type) decl enable;
};
"#;
    let sdk_wasm = try_build_sdk_from_memory(
        "pure_sdk",
        BTreeMap::from([("pure_sdk".into(), sdk_src.into())]),
        BTreeMap::new(),
        BTreeMap::from([("pure_plugin".into(), plugin_src.into())]),
    )
    .expect("build pure stage0 plugin SDK");

    let mut host = SdkHost::load(&sdk_wasm).expect("load pure plugin SDK");
    assert!(host.metadata().runtime_ops.is_empty());
    assert_eq!(host.metadata().stage0_plugins.len(), 1);

    let script = r#"
use pure_sdk::{ Magic };

@Magic::enable
type Widget = struct { x: Int };

pub def answer: Int = {
    let w: Widget = { x: 1 };
    w.magic()
};
"#;
    let out = host
        .eval_export("user_app", script, "answer")
        .expect("eval_export");
    assert!(out.trap.is_none(), "trap: {:?}", out.trap);
    assert!(out.diagnostics.is_empty(), "diags: {:?}", out.diagnostics);
    assert_eq!(out.value, Some(GcValue::Int(42)));
}
