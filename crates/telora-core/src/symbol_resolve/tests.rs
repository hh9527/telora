use super::*;
use crate::module_resolve::{self, ModuleSpec};
mod scheduling;

#[test]
fn deep_expression_symbol_indexing_uses_a_bounded_call_stack() {
    // Parse before entering the small stack: this test measures symbol closure,
    // independently of the parser's own depth limits.
    let source = format!("pub def result: Int = {};", vec!["1"; 4_000].join(" + "));
    let mut mir = graph(&[("@src/main", &source)]);
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            resolve(&mut mir);
            assert!(mir.symbols_closed);
            assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
            assert!(mir.hir_scopes.iter().all(Option::is_some));
        })
        .unwrap()
        .join()
        .unwrap();
}

fn graph(sources: &[(&str, &str)]) -> Mir {
    let authored_root = sources[0].0;
    let root = authored_root
        .rsplit_once('/')
        .map_or(authored_root, |(parent, _)| parent)
        .to_owned();
    let children = sources
        .iter()
        .skip(1)
        .filter(|(name, _)| name.starts_with("@src/") && !name.contains('.'))
        .map(|(name, _)| name.rsplit('/').next().unwrap().to_owned())
        .collect::<Vec<_>>();
    let declarations = children
        .iter()
        .map(|name| format!("mod {name};"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut owned = sources
        .iter()
        .enumerate()
        .map(|(index, (name, source))| {
            let name = if index == 0 {
                root.clone()
            } else {
                (*name).to_owned()
            };
            let source = if index == 0 {
                format!("{declarations} {source}")
            } else {
                (*source).to_owned()
            };
            (name, source)
        })
        .collect::<Vec<_>>();
    owned.push((
        "std/prelude".into(),
        "native type Int @4; pub use self::{ Int };".into(),
    ));
    let inventory = owned
        .iter()
        .map(|(name, _)| ModuleSpec {
            native: crate::static_sources::native_module(name),
            name: name.clone(),
            kind: ModuleKind::Source,
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        })
        .collect();
    let mir = module_resolve::resolve(inventory, &[root], |_, name| {
        Ok(owned.iter().find(|(key, _)| key == name).unwrap().1.clone())
    });
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    mir
}

#[test]
fn closes_aliases_and_lexical_references_without_changing_syntax_or_types() {
    let mut mir = graph(&[
        (
            "@src/main",
            r#"use self::bridge::{ renamed }; use self::base as ns;
          pub def result = fn(x: Int) { let before = x; let x = x; (x, before, renamed, ns.original) };"#,
        ),
        (
            "@src/bridge",
            r#"use crate::base::{ original }; pub use self::{ original as renamed };"#,
        ),
        // A type error is irrelevant to symbol closure.
        ("@src/base", r#"pub def original: Int = "wrong";"#),
    ]);
    let allocation = mir.hir.as_ptr();
    let slots = mir.ty_slots.len();
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(allocation, mir.hir.as_ptr());
    assert_eq!(slots, mir.ty_slots.len());
    assert!(
        mir.ty_slots
            .iter()
            .all(|state| *state == TypeState::Unknown)
    );
    assert!(
        mir.resolve_slots
            .iter()
            .all(|state| matches!(state, ResolveState::Bound(_)))
    );
    let original = mir
        .symbols
        .iter()
        .position(|symbol| {
            symbol.name == "original" && symbol.kind == SymbolKind::Declaration(BindingKind::Def)
        })
        .unwrap();
    for node in &mir.hir {
        if matches!(&node.kind, HirKind::Variable(name) if name == "renamed")
            || matches!(node.kind, HirKind::Field)
        {
            assert_eq!(
                mir.resolve_slots[node.resolution.unwrap().index()],
                ResolveState::Bound(SymbolId(original as u32))
            );
        }
    }
    let x_targets = mir
        .hir
        .iter()
        .filter(|node| matches!(&node.kind, HirKind::Variable(name) if name == "x"))
        .map(|node| mir.resolve_slots[node.resolution.unwrap().index()].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        x_targets[0], x_targets[1],
        "let initializer sees preceding x"
    );
    assert_ne!(x_targets[1], x_targets[2], "later reference sees new x");
    assert!(mir.symbols_closed);
}

#[test]
fn records_duplicate_definitions_and_conflicting_explicit_aliases() {
    let mut mir = graph(&[
        (
            "@src/main",
            r#"use self::a::{ shared }; use self::b::{ shared };
          def duplicate = 1; def duplicate = 2;
          pub def bad = shared;
          pub def safe = do { let shared = 3; shared };"#,
        ),
        ("@src/a", "pub def shared = 1; pub def unused = 1;"),
        ("@src/b", "pub def shared = 2; pub def unused = 2;"),
    ]);
    resolve(&mut mir);
    assert_eq!(
        mir.resolve_conflicts.len(),
        2,
        "{:?}",
        mir.resolve_conflicts
    );
    assert!(
        matches!(&mir.resolve_conflicts[0], ResolveConflict::DuplicateDefinition { name, definitions }
        if name == "duplicate" && definitions.len() == 2 && definitions[0] != definitions[1])
    );
    assert!(matches!(
        &mir.resolve_conflicts[1],
        ResolveConflict::DuplicateDefinition { name, definitions }
            if name == "shared" && definitions.len() == 2
    ));
    assert!(!mir.resolve_slots.contains(&ResolveState::Pending));
    assert!(mir.symbols_closed);
}

#[test]
fn unresolved_diagnostics_preserve_authored_names_and_import_requests() {
    let mut mir = graph(&[
        (
            "@src/main",
            "use self::base::{absent as local}; pub def bad = missing; pub def good = 42;",
        ),
        ("@src/base", "pub def present = 1;"),
    ]);
    resolve(&mut mir);
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message == "unknown imported binding \"absent\""),
        "{:?}",
        mir.diagnostics
    );
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message == "unknown binding \"missing\"")
    );
    assert!(
        !mir.diagnostics
            .iter()
            .any(|d| d.message.contains("Variable("))
    );
    assert!(mir.symbols_closed);
    assert!(!mir.resolve_slots.contains(&ResolveState::Pending));
    assert!(mir.resolve_slots.contains(&ResolveState::Unresolved));
}

#[test]
fn keeps_unresolved_results_and_explicit_member_constraints() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        pub def record = { a: 1 };
        pub def field = record.a;
        pub def broken = absent;
        pub def pattern = fn(x) { match x { captured => captured } };
    "#,
    )]);
    resolve(&mut mir);
    assert!(!mir.resolve_slots.contains(&ResolveState::Pending));
    assert!(mir.resolve_slots.contains(&ResolveState::Unresolved));
    assert!(
        mir.resolve_slots
            .iter()
            .any(|state| matches!(state, ResolveState::Member { .. }))
    );
    assert!(
        mir.symbols
            .iter()
            .any(|symbol| symbol.name == "captured" && symbol.kind == SymbolKind::Pattern)
    );
    assert!(
        mir.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("absent"))
    );
    assert!(mir.dump().contains("symbol 0"));
}

#[test]
fn constructor_patterns_use_source_declarations_without_type_evaluation() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        type Wrap = struct(Int);
        pub def unwrap = fn(value) { match value { Wrap(payload) => payload } };
    "#,
    )]);
    resolve(&mut mir);
    let wrap = mir
        .symbols
        .iter()
        .position(|symbol| {
            symbol.name == "Wrap" && symbol.kind == SymbolKind::Declaration(BindingKind::Type)
        })
        .unwrap();
    let reference = mir
        .hir
        .iter()
        .find(|node| matches!(&node.kind, HirKind::Variable(name) if name == "Wrap"))
        .unwrap();
    assert_eq!(
        mir.resolve_slots[reference.resolution.unwrap().index()],
        ResolveState::Bound(SymbolId(wrap as u32))
    );
    assert!(
        mir.hir
            .iter()
            .any(|node| matches!(&node.kind, HirKind::PatternName(name) if name == "payload"))
    );
    assert!(!mir.resolve_slots.contains(&ResolveState::Pending));
}

#[test]
fn incremental_base_snapshot_matches_full_resolution() {
    use crate::mir_query::MirQuery;
    use crate::static_sources::{BUILTINS, native_module};
    use std::collections::BTreeMap;

    let base_inventory = || -> (Vec<ModuleSpec>, BTreeMap<String, Vec<String>>) {
        let mut inv = Vec::new();
        let mut imps = BTreeMap::new();
        for &(name, _) in BUILTINS {
            let imp = if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            };
            imps.insert(name.to_owned(), imp.clone());
            inv.push(ModuleSpec {
                native: native_module(name),
                name: name.to_owned(),
                kind: ModuleKind::Source,
                implicit_imports: imp,
            });
        }
        (inv, imps)
    };
    let read_builtin = |name: &str| -> Result<String, String> {
        BUILTINS
            .iter()
            .find(|&&(n, _)| n == name)
            .map(|&(_, s)| s.to_owned())
            .ok_or_else(|| format!("missing {name}"))
    };
    let summarize = |mir: &Mir| -> (Vec<String>, Vec<(String, Option<String>)>) {
        let diags = mir.diagnostics.iter().map(|d| d.message.clone()).collect();
        let mut exports = Vec::new();
        if let Some(ModuleTarget::Bound(root_id)) = mir.roots.first() {
            let q = MirQuery::new(mir);
            for &sym in &mir.exports[root_id.index()] {
                exports.push((mir.symbols[sym.index()].name.clone(), q.symbol_signature(sym)));
            }
        }
        (diags, exports)
    };

    let mut cache = module_resolve::ParsedModuleCache::default();
    let (inv, imps) = base_inventory();
    let mut base = module_resolve::resolve_base_with_cache(
        inv,
        &["std/prelude".into()],
        |_, n| read_builtin(n),
        &mut cache,
    );
    resolve(&mut base);

    // 1. Plain Telora root + on-demand unloaded stdlib module (std/regex)
    let regex_src = "use std::regex as re;\npub def answer: Bool = re::compile(\"a+\").is_match(\"aaa\");";
    let run_full_telora = |src: &str| {
        let (mut inv, _) = base_inventory();
        inv.push(ModuleSpec {
            native: None,
            name: "app".into(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
        let mut m = module_resolve::resolve(inv, &["app".into()], |_, n| {
            if n == "app" {
                Ok(src.to_owned())
            } else {
                read_builtin(n)
            }
        });
        resolve(&mut m);
        crate::type_resolve::resolve(&mut m);
        summarize(&m)
    };
    let run_inc_telora = |src: &str, cache: &mut module_resolve::ParsedModuleCache| {
        let mut m = base.clone_symbol_snapshot();
        let cp = module_resolve::extend_mir_with_roots(
            &mut m,
            &imps,
            vec![ModuleSpec {
                native: None,
                name: "app".into(),
                kind: ModuleKind::Source,
                implicit_imports: vec!["std/prelude".into()],
            }],
            &["app".into()],
            BTreeMap::new(),
            &BTreeMap::new(),
            |_, n| {
                if n == "app" {
                    Ok(src.to_owned())
                } else {
                    read_builtin(n)
                }
            },
            cache,
        );
        resolve_incremental(&mut m, cp);
        crate::type_resolve::resolve(&mut m);
        summarize(&m)
    };
    assert_eq!(run_full_telora(regex_src), run_inc_telora(regex_src, &mut cache));
    // Second run hits ParsedModuleCache for std/regex too.
    assert_eq!(run_full_telora(regex_src), run_inc_telora(regex_src, &mut cache));

    // 2. Unknown binding + static type error diagnostics match exactly
    let bad_bind = "pub def answer: Int = no_such_var;";
    assert_eq!(run_full_telora(bad_bind), run_inc_telora(bad_bind, &mut cache));
    let bad_ty = "pub def answer: Int = \"oops\";";
    assert_eq!(run_full_telora(bad_ty), run_inc_telora(bad_ty, &mut cache));

    // 3. MetaModule root + extra_meta_modules + multi-file dsl_sources
    let extra_mm: crate::meta_lower::MetaModule = serde_json::from_value(serde_json::json!({
        "defs": [{
            "name": "bonus",
            "is_pub": true,
            "ty": "Int",
            "body": { "LitInt": 7 }
        }]
    }))
    .unwrap();
    let root_mm: crate::meta_lower::MetaModule = serde_json::from_value(serde_json::json!({
        "defs": [{
            "name": "answer",
            "is_pub": true,
            "ty": "Int",
            "body": {
                "Binary": [
                    "+",
                    { "SymRef": [{ "module": "extra_fe", "name": "bonus" }, []] },
                    {
                        "Spanned": [
                            { "source": "other.dsl", "start": 0, "end": 2 },
                            { "LitInt": 35 }
                        ]
                    }
                ]
            }
        }]
    }))
    .unwrap();
    let dsl_sources = BTreeMap::from([("other.dsl".into(), "35\n".into())]);
    let (mut full_inv, _) = base_inventory();
    for name in ["extra_fe", "dsl_root"] {
        full_inv.push(ModuleSpec {
            native: None,
            name: name.into(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        });
    }
    let full_meta = BTreeMap::from([
        ("extra_fe".into(), ("extra_fe (meta)".into(), String::new(), &extra_mm)),
        ("dsl_root".into(), ("main.dsl".into(), "".into(), &root_mm)),
    ]);
    let mut full_m = module_resolve::resolve_with_meta_modules_and_sources(
        full_inv,
        &["dsl_root".into()],
        full_meta,
        &dsl_sources,
        |_, n| read_builtin(n),
    );
    resolve(&mut full_m);
    crate::type_resolve::resolve(&mut full_m);

    let mut inc_m = base.clone_symbol_snapshot();
    let inc_meta = BTreeMap::from([
        ("extra_fe".into(), ("extra_fe (meta)".into(), String::new(), &extra_mm)),
        ("dsl_root".into(), ("main.dsl".into(), "".into(), &root_mm)),
    ]);
    let cp = module_resolve::extend_mir_with_roots(
        &mut inc_m,
        &imps,
        ["extra_fe", "dsl_root"]
            .into_iter()
            .map(|n| ModuleSpec {
                native: None,
                name: n.into(),
                kind: ModuleKind::Source,
                implicit_imports: vec!["std/prelude".into()],
            })
            .collect(),
        &["dsl_root".into()],
        inc_meta,
        &dsl_sources,
        |_, n| read_builtin(n),
        &mut cache,
    );
    resolve_incremental(&mut inc_m, cp);
    crate::type_resolve::resolve(&mut inc_m);
    assert_eq!(summarize(&full_m), summarize(&inc_m));
    assert!(summarize(&inc_m).0.is_empty(), "{:?}", summarize(&inc_m).0);
}

#[test]
fn malformed_parameter_syntax_does_not_panic() {
    let source = "pub def f = fn(123) { 1 };";
    let inventory = vec![
        ModuleSpec {
            native: None,
            name: "@src".into(),
            kind: ModuleKind::Source,
            implicit_imports: vec!["std/prelude".into()],
        },
        ModuleSpec {
            native: crate::static_sources::native_module("std/prelude"),
            name: "std/prelude".into(),
            kind: ModuleKind::Source,
            implicit_imports: vec![],
        },
    ];
    let mut mir = module_resolve::resolve(inventory, &["@src".into()], |_, name| {
        Ok(if name == "@src" {
            source.to_owned()
        } else {
            "native type Int @4; pub use self::{ Int };".to_owned()
        })
    });
    assert!(
        !mir.diagnostics.is_empty(),
        "expected syntax diagnostic for malformed parameter"
    );
    resolve(&mut mir);
    assert!(mir.symbols_closed);
}

#[test]
fn wildcard_closure_parameters_resolve_distinctly() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
pub def f1 = fn(_) { 42 };
pub def f2 = fn(_, _) { 42 };
pub def f3 = fn(_: Int, x: Int) -> Int { x };
"#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let params = mir
        .symbols
        .iter()
        .filter(|s| s.kind == SymbolKind::Parameter)
        .map(|s| s.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(params.len(), 5);
    assert_eq!(params.iter().filter(|n| n.starts_with("\0discard_")).count(), 4);
    assert!(params.contains(&"x"));
}
