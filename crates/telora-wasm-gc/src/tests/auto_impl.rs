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
    decl field_count: Fn() -> Int;
    decl sum_fields: Fn(Self) -> Int;
};

@Metrics
type Vec3 = struct { x: Int, y: Int, z: Int };

pub def answer: (Int, Int) = (
    Metrics(Vec3).field_count(),
    Metrics(Vec3).sum_fields({ x: 10, y: 20, z: 12 }.ty!(Vec3)),
);
"#;

    let sources = BTreeMap::from([("app".into(), app_src.into())]);
    let plugins = BTreeMap::from([("plugin".into(), plugin_src.into())]);
    let mut cache = AutoImplCache::default();
    let v = eval_expanded(&mut sources.clone(), plugins, &mut cache);
    assert_eq!(v, GcValue::Tuple(vec![GcValue::Int(3), GcValue::Int(42)]));
}

#[test]
fn expansion_plan_cache_collapses_warm_run_to_single_round_and_invalidates_on_edit() {
    use crate::auto_impl::{AutoImplHost, PluginResolver, expand_auto_impls};
    use std::collections::BTreeSet;
    use telora_core::mir::{AutoImplId, Mir, ModuleKind, ModuleTarget, SealedMir};
    use telora_core::module_resolve::{self, ModuleSpec};
    use telora_core::source::Diagnostic;
    use telora_core::static_sources::{BUILTINS, native_module};

    struct PlanHost<'a> {
        originals: &'a BTreeMap<String, String>,
        working: BTreeMap<String, String>,
        resolver: &'a PluginResolver<'a>,
        plan_id: &'a str,
    }
    impl AutoImplHost for PlanHost<'_> {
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
            for (name, text) in &self.working {
                inventory.push(ModuleSpec {
                    native: None,
                    name: name.clone(),
                    kind: ModuleKind::Source,
                    implicit_imports: vec!["std/prelude".into()],
                });
                texts.insert(name.clone(), text.clone());
            }
            let mut mir = module_resolve::resolve(inventory, &["app".to_owned()], |_, n| {
                texts.get(n).cloned().ok_or_else(|| format!("missing {n}"))
            });
            if !mir.diagnostics.is_empty() {
                return mir;
            }
            telora_core::symbol_resolve::resolve(&mut mir);
            if !mir.diagnostics.is_empty() {
                return mir;
            }
            let mut evaluator = crate::type_fn::WasmGcTypeFnEvaluator::new(self.resolver);
            telora_core::type_resolve::resolve_with_hooks(
                &mut mir,
                telora_core::CompilerOptions::default(),
                expanded,
                Some(&mut evaluator),
            );
            mir
        }
        fn select_auto_impls(
            &self,
            mir: &Mir,
            sealed: SealedMir<'_>,
        ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
            let ModuleTarget::Bound(root_id) = mir.roots[0] else {
                panic!("root unbound");
            };
            let sym = *mir.exports[root_id.index()]
                .iter()
                .find(|s| mir.symbols[s.index()].name == "answer")
                .expect("answer export");
            sealed.auto_impls_for_export(sym)
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.working
                .get_mut(target_module)
                .expect("target module")
                .push_str(snippet);
            Ok(())
        }
        fn expansion_plan_id(&self) -> Option<String> {
            Some(self.plan_id.to_owned())
        }
        fn read_module_source(&self, module_name: &str) -> Option<String> {
            self.originals.get(module_name).cloned()
        }
    }

    let make_src = |val: i64| {
        format!(
            r#"use std::fmt as fmt;

@fmt::Display
type Item = struct {{ n: Int }};

pub def answer: String = fmt::to_string({{ n: {val} }}.ty!(Item));
"#
        )
    };
    let tmp_dir = std::env::temp_dir().join(format!(
        "telora_plan_cache_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create tmp dir");
    let resolver = PluginResolver::InMemory(BTreeMap::new());

    // Cold run: executes plugin across multiple rounds and saves expansion plan.
    let originals1 = BTreeMap::from([("app".into(), make_src(7))]);
    let mut cache1 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host1 = PlanHost {
        originals: &originals1,
        working: originals1.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:false",
    };
    expand_auto_impls(&resolver, &mut cache1, &mut host1)
        .map_err(|(_, msg)| msg)
        .expect("cold run");
    assert!(cache1.stats.rounds >= 2);
    assert_eq!(cache1.stats.executions, 1);

    // Warm run with brand-new in-memory cache: hits plan and converges in 1 round.
    let mut cache2 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host2 = PlanHost {
        originals: &originals1,
        working: originals1.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:false",
    };
    expand_auto_impls(&resolver, &mut cache2, &mut host2)
        .map_err(|(_, msg)| msg)
        .expect("warm run");
    assert_eq!(cache2.stats.rounds, 1);
    assert_eq!(cache2.stats.executions, 0);
    assert_eq!(cache2.stats.cache_hits, 1);

    // Edited source module: invalidates plan and re-runs multi-round expansion.
    let originals3 = BTreeMap::from([("app".into(), make_src(99))]);
    let mut cache3 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host3 = PlanHost {
        originals: &originals3,
        working: originals3.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:false",
    };
    expand_auto_impls(&resolver, &mut cache3, &mut host3)
        .map_err(|(_, msg)| msg)
        .expect("edited run");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(cache3.stats.rounds >= 2);
    assert_eq!(cache3.stats.executions, 0);
    assert_eq!(cache3.stats.cache_hits, 1);
}

#[test]
fn stage0_auto_inherent_generates_dynamic_methods_constrained_impls_and_dual_trait() {
    let entity_plugin_src = r#"use std::meta as meta;
use std::array as array;

def find_label: Fn(Array(meta::AttrInstance)) -> String = fn(attrs) {
    array::fold(attrs, "unknown", fn(acc, attr) {
        if attr.attr.name == "label" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => s,
                _ => acc,
            }
        } else {
            acc
        }
    })
};

def has_attr: Fn(Array(meta::AttrInstance), String) -> Bool = fn(attrs, target_name) {
    array::any(attrs, fn(attr) { attr.attr.name == target_name })
};

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    let label = find_label(input.target.attrs);
    let base_methods: Array(meta::InherentMethod) = [
        {
            name: "entity_label",
            is_pub: True,
            type_params: [],
            type_param_bounds: [],
            signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
            body: meta::Expr::Lambda((["self"], meta::Expr::LitString(label))),
        },
    ];
    let with_key = array::fold(input.target.fields, base_methods, fn(acc, f) {
        if has_attr(f.attrs, "id") {
            let key_method: meta::InherentMethod = {
                name: "key",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], f.ty)),
                body: meta::Expr::Lambda((["self"], meta::Expr::SelfField(f.name))),
            };
            array::push(acc, key_method)
        } else {
            acc
        }
    });
    let all_methods = array::fold(input.target.fields, with_key, fn(acc, f) {
        let setter_name = `with_\{f.name}`;
        let setter: meta::InherentMethod = {
            name: setter_name,
            is_pub: True,
            type_params: [],
            type_param_bounds: [],
            signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType, f.ty], meta::TypeRef::SelfType)),
            body: meta::Expr::Lambda((
                ["self", "v"],
                meta::Expr::RecordUpdate((
                    meta::Expr::Var("self"),
                    [(f.name, meta::Expr::Var("v"))],
                )),
            )),
        };
        array::push(acc, setter)
    });
    Ok({
        bounds: [],
        methods: all_methods,
    })
};
"#;

    let box_plugin_src = r#"use std::meta as meta;
use std::array as array;

def find_tag: Fn(Array(meta::AttrInstance)) -> String = fn(attrs) {
    array::fold(attrs, "box", fn(acc, attr) {
        if attr.attr.name == "tag" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => s,
                _ => acc,
            }
        } else {
            acc
        }
    })
};

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    let tag = find_tag(input.target.attrs);
    let display_sym: meta::Sym = { module: "std/fmt", name: "Display" };
    let to_string_sym: meta::Sym = { module: "std/fmt", name: "to_string" };
    let join_sym: meta::Sym = { module: "std/string", name: "join" };
    let bounds: Array(meta::ImplBound) = [
        { param: "A", trait_sym: display_sym },
    ];
    let display_label: meta::InherentMethod = {
        name: "display_label",
        is_pub: True,
        type_params: [],
        type_param_bounds: [],
        signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
        body: meta::Expr::Lambda((
            ["self"],
            meta::Expr::SymRef((
                join_sym,
                [
                    meta::Expr::ArrayLit([
                        meta::Expr::LitString(tag),
                        meta::Expr::SymRef((to_string_sym, [meta::Expr::SelfField("value")])),
                    ]),
                    meta::Expr::LitString(":"),
                ],
            )),
        )),
    };
    let map_box: meta::InherentMethod = {
        name: "map_box",
        is_pub: True,
        type_params: ["B"],
        type_param_bounds: [],
        signature: meta::TypeRef::Fn((
            [
                meta::TypeRef::SelfType,
                meta::TypeRef::Fn(([meta::TypeRef::Param("A")], meta::TypeRef::Param("B"))),
            ],
            meta::TypeRef::Named((input.target.sym, [meta::TypeRef::Param("B")])),
        )),
        body: meta::Expr::Lambda((
            ["self", "f"],
            meta::Expr::RecordLit((
                { module: "", name: "" },
                [(
                    "value",
                    meta::Expr::Call((
                        meta::Expr::Var("f"),
                        [meta::Expr::SelfField("value")],
                    )),
                )],
            )),
        )),
    };
    Ok({
        bounds: bounds,
        methods: [display_label, map_box],
    })
};
"#;

    let dual_plugin_src = r#"use std::meta as meta;
use std::array as array;

def find_prefix: Fn(Array(meta::AttrInstance)) -> String = fn(attrs) {
    array::fold(attrs, "p", fn(acc, attr) {
        if attr.attr.name == "prefix" {
            match array::get(attr.args, 0) {
                Some(meta::AttrArg::String(s)) => s,
                _ => acc,
            }
        } else {
            acc
        }
    })
};

pub def expand_trait: Fn(meta::AutoImplInput) -> Result(meta::AutoImplOutput, meta::Diagnostic) = fn(input) {
    let prefix = find_prefix(input.target.attrs);
    let to_string_sym: meta::Sym = { module: "std/fmt", name: "to_string" };
    let join_sym: meta::Sym = { module: "std/string", name: "join" };
    Ok({
        bounds: [],
        methods: [
            {
                name: "trait_tag",
                body: meta::Expr::Lambda((
                    ["self"],
                    meta::Expr::SymRef((
                        join_sym,
                        [
                            meta::Expr::ArrayLit([
                                meta::Expr::LitString(prefix),
                                meta::Expr::SymRef((to_string_sym, [meta::Expr::SelfField("code")])),
                            ]),
                            meta::Expr::LitString(":"),
                        ],
                    )),
                )),
            },
        ],
    })
};

pub def expand_inherent: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    let prefix = find_prefix(input.target.attrs);
    let to_string_sym: meta::Sym = { module: "std/fmt", name: "to_string" };
    let join_sym: meta::Sym = { module: "std/string", name: "join" };
    Ok({
        bounds: [],
        methods: [
            {
                name: "inherent_tag",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::String)),
                body: meta::Expr::Lambda((
                    ["self"],
                    meta::Expr::SymRef((
                        join_sym,
                        [
                            meta::Expr::ArrayLit([
                                meta::Expr::LitString(`\{prefix}_inh`),
                                meta::Expr::SymRef((to_string_sym, [meta::Expr::SelfField("code")])),
                            ]),
                            meta::Expr::LitString(":"),
                        ],
                    )),
                )),
            },
        ],
    })
};
"#;

    let app_src = r#"use std::meta as meta;
use std::fmt as fmt;

@meta::auto_inherent("entity_plugin/lib:expand")
trait Entity {
    @meta::attr(Type)
    decl label: Fn(String);
    @meta::attr(Field)
    decl id;
};

@meta::auto_inherent("box_plugin/lib:expand")
trait BoxMeta {
    @meta::attr(Type)
    decl tag: Fn(String);
};

@meta::auto_impl("dual_plugin/lib:expand_trait")
@meta::auto_inherent("dual_plugin/lib:expand_inherent")
trait DualTag {
    @meta::attr(Type)
    decl prefix: Fn(String);
    decl trait_tag: Fn(Self) -> String;
};

@Entity::label("user")
type User = struct {
    @Entity::id
    user_id: Int,
    name: String,
};

@BoxMeta::tag("wrapped")
type Box(A) = struct {
    value: A,
};

@DualTag::prefix("dual")
type Item = struct {
    code: Int,
};

pub def answer: (String, Int, String, String, String, String, String) = {
    let u: User = { user_id: 7, name: "Alice" };
    let u2 = u.with_name("Bob");
    let b: Box(Int) = { value: 12 };
    let b2 = b.map_box@[String](fn(n) { `v=\{fmt::to_string(n)}` });
    let item: Item = { code: 42 };
    (
        u.entity_label(),
        u.key(),
        u2.name,
        b.display_label(),
        b2.display_label(),
        DualTag(Item).trait_tag(item),
        item.inherent_tag(),
    )
};
"#;

    let mut sources = BTreeMap::from([("app".into(), app_src.into())]);
    let plugins = BTreeMap::from([
        ("entity_plugin".into(), entity_plugin_src.into()),
        ("box_plugin".into(), box_plugin_src.into()),
        ("dual_plugin".into(), dual_plugin_src.into()),
    ]);
    let mut cache = AutoImplCache::default();
    let v = eval_expanded(&mut sources.clone(), plugins, &mut cache);
    assert_eq!(
        v,
        GcValue::Tuple(vec![
            GcValue::String("user".into()),
            GcValue::Int(7),
            GcValue::String("Bob".into()),
            GcValue::String("wrapped:12".into()),
            GcValue::String("wrapped:v=12".into()),
            GcValue::String("dual:42".into()),
            GcValue::String("dual_inh:42".into()),
        ])
    );
    assert_eq!(cache.stats.executions, 4);

    // Second run with the same cache hits all memoized outputs without executing plugins.
    cache.reset_stats();
    let v2 = eval_expanded(&mut sources, BTreeMap::new(), &mut cache);
    assert_eq!(v2, v);
    assert_eq!(cache.stats.executions, 0);
    assert_eq!(cache.stats.cache_hits, 4);
}

#[test]
fn stage0_auto_inherent_plan_cache_collapses_warm_run_and_invalidates_on_edit() {
    use crate::auto_impl::{AutoImplHost, PluginResolver, expand_auto_impls};
    use std::collections::BTreeSet;
    use telora_core::mir::{AutoImplId, Mir, ModuleKind, ModuleTarget, SealedMir};
    use telora_core::module_resolve::{self, ModuleSpec};
    use telora_core::source::Diagnostic;
    use telora_core::static_sources::{BUILTINS, native_module};

    struct PlanHost<'a> {
        originals: &'a BTreeMap<String, String>,
        working: BTreeMap<String, String>,
        resolver: &'a PluginResolver<'a>,
        plan_id: &'a str,
    }
    impl AutoImplHost for PlanHost<'_> {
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
            for (name, text) in &self.working {
                inventory.push(ModuleSpec {
                    native: None,
                    name: name.clone(),
                    kind: ModuleKind::Source,
                    implicit_imports: vec!["std/prelude".into()],
                });
                texts.insert(name.clone(), text.clone());
            }
            let mut mir = module_resolve::resolve(inventory, &["app".to_owned()], |_, n| {
                texts.get(n).cloned().ok_or_else(|| format!("missing {n}"))
            });
            if !mir.diagnostics.is_empty() {
                return mir;
            }
            telora_core::symbol_resolve::resolve(&mut mir);
            if !mir.diagnostics.is_empty() {
                return mir;
            }
            let mut evaluator = crate::type_fn::WasmGcTypeFnEvaluator::new(self.resolver);
            telora_core::type_resolve::resolve_with_hooks(
                &mut mir,
                telora_core::CompilerOptions::default(),
                expanded,
                Some(&mut evaluator),
            );
            mir
        }
        fn select_auto_impls(
            &self,
            mir: &Mir,
            sealed: SealedMir<'_>,
        ) -> Result<Vec<AutoImplId>, Vec<Diagnostic>> {
            let ModuleTarget::Bound(root_id) = mir.roots[0] else {
                panic!("root unbound");
            };
            let sym = *mir.exports[root_id.index()]
                .iter()
                .find(|s| mir.symbols[s.index()].name == "answer")
                .expect("answer export");
            sealed.auto_impls_for_export(sym)
        }
        fn append_source(&mut self, target_module: &str, snippet: &str) -> Result<(), String> {
            self.working
                .get_mut(target_module)
                .expect("target module")
                .push_str(snippet);
            Ok(())
        }
        fn expansion_plan_id(&self) -> Option<String> {
            Some(self.plan_id.to_owned())
        }
        fn read_module_source(&self, module_name: &str) -> Option<String> {
            self.originals.get(module_name).cloned()
        }
    }

    let plugin_src = r#"use std::meta as meta;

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
                body: meta::Expr::Lambda((["self"], meta::Expr::SelfField("n"))),
            },
        ],
    })
};
"#;

    let make_src = |val: i64| {
        format!(
            r#"use std::meta as meta;

@meta::auto_inherent("inh_plan_plugin/lib:expand")
trait Magic {{}};

@Magic
type Item = struct {{ n: Int }};

pub def answer: Int = {{ n: {val} }}.ty!(Item).magic();
"#
        )
    };
    let tmp_dir = std::env::temp_dir().join(format!(
        "telora_inherent_plan_cache_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create tmp dir");
    let resolver =
        PluginResolver::InMemory(BTreeMap::from([("inh_plan_plugin".into(), plugin_src.into())]));

    // Cold run: executes plugin in Phase A and writes expansion plan.
    let originals1 = BTreeMap::from([("app".into(), make_src(7))]);
    let mut cache1 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host1 = PlanHost {
        originals: &originals1,
        working: originals1.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:inherent",
    };
    expand_auto_impls(&resolver, &mut cache1, &mut host1)
        .map_err(|(_, msg)| msg)
        .expect("cold run");
    assert!(cache1.stats.rounds >= 2);
    assert_eq!(cache1.stats.executions, 1);

    // Warm run with brand-new cache: hits plan and converges in 1 round with zero executions.
    let mut cache2 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host2 = PlanHost {
        originals: &originals1,
        working: originals1.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:inherent",
    };
    expand_auto_impls(&resolver, &mut cache2, &mut host2)
        .map_err(|(_, msg)| msg)
        .expect("warm run");
    assert_eq!(cache2.stats.rounds, 1);
    assert_eq!(cache2.stats.executions, 0);
    assert_eq!(cache2.stats.cache_hits, 1);

    // Edited source module: invalidates plan and re-runs Phase A.
    let originals3 = BTreeMap::from([("app".into(), make_src(99))]);
    let mut cache3 = AutoImplCache::with_disk_dir(&tmp_dir);
    let mut host3 = PlanHost {
        originals: &originals3,
        working: originals3.clone(),
        resolver: &resolver,
        plan_id: "export:app:answer:inherent",
    };
    expand_auto_impls(&resolver, &mut cache3, &mut host3)
        .map_err(|(_, msg)| msg)
        .expect("edited run");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    assert!(cache3.stats.rounds >= 2);
    assert_eq!(cache3.stats.executions, 0);
    assert_eq!(cache3.stats.cache_hits, 1);
}

#[test]
fn stage0_auto_inherent_plugin_err_maps_location_and_overlap_rejected() {
    let err_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(input) {
    Err({
        message: "entity requires at least one field",
        loc: Some(input.target.loc),
    })
};
"#;
    let err_app_src = r#"use std::meta as meta;

@meta::auto_inherent("err_plugin/lib:expand")
trait Checked {};

@Checked
type Marker = struct { tag: Int };

pub def answer: Int = 1;
"#;
    let mut err_sources = BTreeMap::from([("app".into(), err_app_src.into())]);
    let err_plugins = BTreeMap::from([("err_plugin".into(), err_plugin_src.into())]);
    let mut cache = AutoImplCache::default();
    let (err_mir, err_msg) = match expand_auto_impls_in_mir(
        &mut err_sources,
        "app",
        "answer",
        err_plugins,
        &mut cache,
    ) {
        Err(pair) => pair,
        Ok(_) => panic!("plugin Err should fail expansion"),
    };
    assert!(err_msg.is_empty(), "expected MIR diagnostic, got {err_msg}");
    let err_mir = err_mir.expect("expected MIR with plugin diagnostic");
    let diag = err_mir
        .diagnostics
        .iter()
        .find(|d| d.message.contains("entity requires at least one field"))
        .expect("mapped plugin diagnostic");
    let src_name = err_mir.sources.get(diag.locs[0].source).name.as_ref();
    assert_eq!(src_name, "app");

    let overlap_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        bounds: [],
        methods: [
            {
                name: "dup",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::Int)),
                body: meta::Expr::Lambda((["self"], meta::Expr::LitInt(1))),
            },
        ],
    })
};
"#;
    let overlap_app_src = r#"use std::meta as meta;

@meta::auto_inherent("overlap_plugin/lib:expand")
trait DupGen {};

@DupGen
type Boxed = struct { n: Int };

impl Boxed {
    pub def dup: Fn(Self) -> Int = fn(self) { self.n };
};

pub def answer: Int = { n: 1 }.ty!(Boxed).dup();
"#;
    let mut overlap_sources = BTreeMap::from([("app".into(), overlap_app_src.into())]);
    let overlap_plugins = BTreeMap::from([("overlap_plugin".into(), overlap_plugin_src.into())]);
    let (ov_mir, ov_msg) = match expand_auto_impls_in_mir(
        &mut overlap_sources,
        "app",
        "answer",
        overlap_plugins,
        &mut AutoImplCache::default(),
    ) {
        Err(pair) => pair,
        Ok(_) => panic!("overlapping inherent impl should fail coherence"),
    };
    assert!(ov_msg.is_empty(), "expected MIR diagnostic, got {ov_msg}");
    let ov_mir = ov_mir.expect("expected MIR with coherence diagnostic");
    assert!(
        ov_mir.diagnostics.iter().any(|d| {
            let m = d.message.to_lowercase();
            m.contains("dup")
                && (m.contains("duplicate")
                    || m.contains("overlap")
                    || m.contains("conflict")
                    || m.contains("already"))
        }),
        "expected overlap diagnostic, got {:?}",
        ov_mir.diagnostics
    );

    // Non-Fn signature is rejected during rendering with an explicit message.
    let bad_sig_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        bounds: [],
        methods: [
            {
                name: "bad",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Int,
                body: meta::Expr::LitInt(1),
            },
        ],
    })
};
"#;
    let bad_sig_app_src = r#"use std::meta as meta;

@meta::auto_inherent("bad_sig_plugin/lib:expand")
trait BadSig {};

@BadSig
type Holder = struct { n: Int };

pub def answer: Int = 1;
"#;
    let mut bad_sig_sources = BTreeMap::from([("app".into(), bad_sig_app_src.into())]);
    let bad_sig_plugins = BTreeMap::from([("bad_sig_plugin".into(), bad_sig_plugin_src.into())]);
    let (_, bad_sig_msg) = match expand_auto_impls_in_mir(
        &mut bad_sig_sources,
        "app",
        "answer",
        bad_sig_plugins,
        &mut AutoImplCache::default(),
    ) {
        Err(pair) => pair,
        Ok(_) => panic!("non-Fn signature should fail rendering"),
    };
    assert!(
        bad_sig_msg.contains("TypeRef::Fn"),
        "expected TypeRef::Fn error, got {bad_sig_msg:?}"
    );

    // Generated member colliding with an enum variant fails Stage 1 validation.
    let variant_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        bounds: [],
        methods: [
            {
                name: "Red",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::Int)),
                body: meta::Expr::Lambda((["self"], meta::Expr::LitInt(1))),
            },
        ],
    })
};
"#;
    let variant_app_src = r#"use std::meta as meta;

@meta::auto_inherent("variant_plugin/lib:expand")
trait VariantGen {};

@VariantGen
type Color = enum { Red, Blue };

pub def answer: Int = 1;
"#;
    let mut variant_sources = BTreeMap::from([("app".into(), variant_app_src.into())]);
    let variant_plugins = BTreeMap::from([("variant_plugin".into(), variant_plugin_src.into())]);
    let (var_mir, var_msg) = match expand_auto_impls_in_mir(
        &mut variant_sources,
        "app",
        "answer",
        variant_plugins,
        &mut AutoImplCache::default(),
    ) {
        Err(pair) => pair,
        Ok(_) => panic!("enum variant collision should fail Stage 1"),
    };
    assert!(var_msg.is_empty(), "expected MIR diagnostic, got {var_msg}");
    let var_mir = var_mir.expect("expected MIR with variant collision diagnostic");
    assert!(
        var_mir.diagnostics.iter().any(|d| {
            let m = d.message.to_lowercase();
            m.contains("red") && (m.contains("variant") || m.contains("conflict") || m.contains("duplicate") || m.contains("collide"))
        }),
        "expected variant collision diagnostic, got {:?}",
        var_mir.diagnostics
    );

    // Zero-hijacking: generated inherent method + in-scope trait method with same name -> ambiguous.
    let ambig_plugin_src = r#"use std::meta as meta;

pub def expand: Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic) = fn(_input) {
    Ok({
        bounds: [],
        methods: [
            {
                name: "score",
                is_pub: True,
                type_params: [],
                type_param_bounds: [],
                signature: meta::TypeRef::Fn(([meta::TypeRef::SelfType], meta::TypeRef::Int)),
                body: meta::Expr::Lambda((["self"], meta::Expr::SelfField("n"))),
            },
        ],
    })
};
"#;
    let ambig_app_src = r#"use std::meta as meta;

@meta::auto_inherent("ambig_plugin/lib:expand")
trait ScoreGen {};

trait Scorable {
    decl score: Fn(Self) -> Int;
};

@ScoreGen
type Entry = struct { n: Int };

impl Scorable for Entry {
    def score: Fn(Self) -> Int = fn(self) { self.n + 1 };
};

pub def answer: Int = { n: 5 }.ty!(Entry).score();
"#;
    let mut ambig_sources = BTreeMap::from([("app".into(), ambig_app_src.into())]);
    let ambig_plugins = BTreeMap::from([("ambig_plugin".into(), ambig_plugin_src.into())]);
    let (amb_mir, amb_msg) = match expand_auto_impls_in_mir(
        &mut ambig_sources,
        "app",
        "answer",
        ambig_plugins,
        &mut AutoImplCache::default(),
    ) {
        Err(pair) => pair,
        Ok(_) => panic!("inherent + trait method collision should report ambiguity"),
    };
    assert!(amb_msg.is_empty(), "expected MIR diagnostic, got {amb_msg}");
    let amb_mir = amb_mir.expect("expected MIR with ambiguity diagnostic");
    assert!(
        amb_mir.diagnostics.iter().any(|d| {
            let m = d.message.to_lowercase();
            m.contains("score") && m.contains("ambig")
        }),
        "expected ambiguity diagnostic, got {:?}",
        amb_mir.diagnostics
    );
}
