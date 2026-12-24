use super::*;

#[test]
fn seal_requires_a_record_for_every_construction_check() {
    let mut mir = graph(&[(
        "@src/main",
        "@check(fn(value) {Ok(())}) type Checked = struct(Int); pub use self::{Checked};",
    )]);
    resolve(&mut mir);
    mir.seal()
        .unwrap_or_else(|d| panic!("{d:?}\n{}", mir.dump()));
    mir.construction_checks.clear();
    assert!(
        mir.seal().is_err(),
        "a solved checker must not disappear before codegen"
    );

    let mut mir = graph(&[(
        "@src/main",
        r#"
        def verify: Fn(Int) -> Result((), Never) = fn(value) {Ok(())};
        type Choice = enum { @check(verify) Empty };
        pub use self::{Choice};
    "#,
    )]);
    resolve(&mut mir);
    assert!(!mir.diagnostics.is_empty());
    assert!(
        mir.type_conflicts.is_empty(),
        "the invalid placement has a well-typed checker"
    );
    assert!(
        mir.type_unknowns.is_empty(),
        "checker types are fully determined"
    );
    mir.diagnostics.clear();
    assert!(
        mir.seal().is_err(),
        "unsupported check sites cannot bypass seal by clearing diagnostics"
    );
}

#[test]
fn invalid_check_signatures_keep_the_original_conflict_and_contract_context() {
    for expression in [
        "fn(value) {True}",
        "fn(value) {Ok(value)}",
        "fn(value) {Err(\"bad\")}",
        "fn(value) {None}",
    ] {
        let source = format!(
            "@check({expression}) type Checked = struct(Int); pub def independent: Int = 42;"
        );
        let mut mir = graph(&[("@src/main", &source)]);
        resolve(&mut mir);
        let diagnostics = mir
            .diagnostics
            .iter()
            .filter(|d| d.message.starts_with("invalid @check function:"))
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1, "{}", mir.dump());
        assert!(diagnostics[0].message.contains("Result((), BlameError)"));
        assert!(diagnostics[0].message.contains("type mismatch"));
        assert!(!diagnostics[0].locs.is_empty());
        assert!(matches!(
            symbol_type(&mir, "independent"),
            TypeState::Known(_)
        ));
        assert!(mir.seal().is_err());
    }
    let mut mir = graph(&[(
        "@src/main",
        "@check(missing) type Checked = struct(Int); pub def independent: Int = 42;",
    )]);
    let count = mir.diagnostics.len();
    resolve(&mut mir);
    assert_eq!(mir.diagnostics.len(), count);
    assert!(
        !mir.diagnostics
            .iter()
            .any(|d| d.message.starts_with("invalid @check"))
    );
    assert!(mir.seal().is_err());
}

#[test]
fn deferred_check_conflicts_retain_language_fixture_context() {
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/language/src/check");
    for case in [
        "empty-body",
        "err-payload",
        "input",
        "legacy-none",
        "legacy-some",
        "ok-payload",
        "result",
        "result-statement",
        "return-unit",
        "warning-tail",
    ] {
        let source =
            std::fs::read_to_string(directory.join(format!("diag-check-{case}/testee.telora")))
                .unwrap();
        let mut sources = vec![("@src/main", source.as_str())];
        sources.extend_from_slice(crate::static_sources::BUILTINS);
        let mut mir = graph(&sources);
        resolve(&mut mir);
        assert!(
            mir.diagnostics
                .iter()
                .any(|d| d.message.starts_with("invalid @check function:")),
            "{case}: {:?}",
            mir.diagnostics
        );
        assert!(mir.seal().is_err());
    }
}

#[test]
fn checked_return_closes_the_callable_signature_before_instantiation() {
    let mut mir = graph(&[(
        "@src/main",
        "type Box(T) = struct {value: T}; def finish: for(T) Fn(Unchecked(Box(T))) -> Box(T) = fn(value) { value }; def candidate: Unchecked(Box(Int)) = {value: 42}; pub def answer: Box(Int) = finish(candidate);",
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());
    mir.seal().unwrap();
    let closure = HirId(
        mir.hir
            .iter()
            .position(|node| matches!(node.kind, HirKind::Closure))
            .unwrap() as u32,
    );
    let boundary = mir.hir[closure.index()]
        .children
        .iter()
        .find(|edge| edge.role == Role::ReturnType)
        .unwrap()
        .node;
    assert!(mir.value_adjustments[closure.index()].is_some());
    let instance = mir
        .generic_instances
        .iter()
        .find(|instance| mir.symbols[instance.symbol.index()].name == "finish" && instance.concrete)
        .unwrap();
    let callable = instance.adjustment(closure).unwrap();
    assert_eq!(callable, instance.signature);
    let signature = &mir.types[callable.index()];
    assert_eq!(signature.constructor, TypeConstructor::Function);
    assert_eq!(
        signature.arguments.last().copied(),
        instance.adjustment(boundary)
    );
    mir.value_adjustments[boundary.index()] = None;
    assert!(
        mir.seal().is_err(),
        "a checked signature without its return check must not seal"
    );
}

#[test]
fn unchecked_identity_and_conversion_evidence_are_separate() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        type Point = struct {x: Int};
        def candidate: Unchecked(Unchecked(Point)) = {x: 42};
        pub def checked: Point = candidate;
    "#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());
    mir.seal().unwrap();
    let TypeState::Known(candidate) = symbol_type(&mir, "candidate") else {
        panic!("candidate");
    };
    let TypeState::Known(checked) = symbol_type(&mir, "checked") else {
        panic!("checked");
    };
    assert_ne!(candidate, checked);
    assert_eq!(
        mir.types[candidate.index()].constructor,
        TypeConstructor::Unchecked
    );
    assert_eq!(mir.types[candidate.index()].arguments, [checked]);
    assert_eq!(mir.value_adjustments.iter().flatten().count(), 1);
    mir.seal().unwrap();
    let image = crate::type_image::TypeImage::from_mir(&mir).unwrap();
    drop(mir);
    assert!(std::ptr::eq(
        image.layout(candidate).unwrap(),
        image.layout(checked).unwrap()
    ));
    for source in [
        "pub type Bad = Unchecked(Int);",
        "type Item = struct(Int); pub type Bad = Unchecked(Item);",
        "type Item = enum {One}; pub type Bad = Unchecked(Item);",
        "type A = struct {x: Int}; type B = struct {x: Int}; def candidate: Unchecked(A) = {x: 1}; pub def wrong: B = candidate;",
        "type Wrap(T) = Unchecked(T); pub type Bad = Wrap(Int);",
    ] {
        let mut mir = graph(&[("@src/main", source)]);
        resolve(&mut mir);
        assert!(!mir.diagnostics.is_empty(), "{source}\n{}", mir.dump());
        assert!(mir.seal().is_err());
    }
}

#[test]
fn generic_construction_checks_close_bodies_and_member_discovered_owners() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        def identity: for(T) Fn(T) -> T = fn(value) { value };
        @check(fn(value) { let copied = identity(value.item); Ok(()) })
        type Item(T) = struct { item: T };
        type Envelope(T) = struct { child: Item(T) };
        pub def first: TypeOf(Envelope(Int)) = Envelope(Int).type;
        pub def second: TypeOf(Envelope(String)) = Envelope(String).type;
    "#,
    )]);
    let hir = mir.hir.as_ptr();
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());
    mir.seal().unwrap();
    assert_eq!(hir, mir.hir.as_ptr());
    let checks = mir
        .construction_checks
        .iter()
        .filter(|check| check.concrete)
        .collect::<Vec<_>>();
    assert_eq!(checks.len(), 2, "{}", mir.dump());
    for check in checks {
        let instance = &mir.generic_instances[check.instance.unwrap().index()];
        assert!(instance.concrete);
        assert_eq!(instance.ty(check.checker), Some(check.signature));
        assert!(instance.references.iter().any(|(_, reference)| {
            let target = &mir.generic_instances[reference.index()];
            mir.symbols[target.symbol.index()].name == "identity" && target.concrete
        }));
        let input = mir.types[check.signature.index()].arguments[0];
        assert_eq!(mir.types[input.index()].arguments, [check.owner]);
    }
}

#[test]
fn construction_checks_are_separate_closed_contracts_without_execution() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        @check(fn(value) { if value.port > 0 { Ok(()) } else { Err(blame!("positive port", value.port)) } })
        type Endpoint = struct { port: Int };
        @check(fn(value) { if value > 0 { Ok(()) } else { Err(blame!("positive count", value)) } })
        type Count = struct(Int);
        type Event = enum { @check(fn(value) { if value > 0 { Ok(()) } else { Err(blame!("positive payload", value)) } }) Item(Int), Empty };
        @check(fn(value) { fail!("must not execute during static solving") })
        type Deferred = struct { value: Int };
        pub def answer: TypeOf(Endpoint) = Endpoint.type;
    "#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());
    mir.seal().unwrap();
    assert_eq!(mir.construction_checks.len(), 4);
    assert!(mir.regex_parsers.is_empty());
    assert!(mir.codec_attrs.is_empty());
    for check in &mir.construction_checks {
        let signature = &mir.types[check.signature.index()];
        assert_eq!(signature.constructor, TypeConstructor::Function);
        assert_eq!(signature.arguments.len(), 2);
        let result = &mir.types[signature.arguments[1].index()];
        assert_eq!(result.constructor, TypeConstructor::Result);
        assert_eq!(
            mir.types[result.arguments[0].index()].constructor,
            TypeConstructor::Tuple
        );
        assert!(mir.types[result.arguments[0].index()].arguments.is_empty());
        assert_eq!(
            mir.types[result.arguments[1].index()].constructor,
            TypeConstructor::Native(NativeTypeId::BLAME_ERROR)
        );
        let input = &mir.types[signature.arguments[0].index()];
        let TypeConstructor::Nominal(symbol) = mir.types[check.owner.index()].constructor else {
            panic!("owner")
        };
        if ["Endpoint", "Deferred"].contains(&mir.symbols[symbol.index()].name.as_str()) {
            assert_eq!(input.constructor, TypeConstructor::Unchecked);
            assert_eq!(input.arguments, [check.owner]);
        } else {
            assert_eq!(input.constructor, TypeConstructor::Int);
        }
    }
}

#[test]
fn construction_checks_reject_wrong_boundaries_and_signatures() {
    for source in [
        "@check type Item = struct(Int);",
        "@check(fn(x) { Ok(()) }, fn(x) { Ok(()) }) type Item = struct(Int);",
        "@check(fn(x) { Ok(()) }) @check(fn(x) { Ok(()) }) type Item = struct(Int);",
        "@check(fn(x) { Ok(()) }) type Item = enum { One(Int) };",
        "type Item = enum { @check(fn(x) { Ok(()) }) Empty };",
        "type Item = struct { @check(fn(x) { Ok(()) }) value: Int };",
        "@check(fn(x) { 42 }) type Item = struct(Int);",
        "@check(fn(x) { Err(\"wrong error type\") }) type Item = struct(Int);",
    ] {
        let mut mir = graph(&[("@src/main", source)]);
        resolve(&mut mir);
        assert!(!mir.diagnostics.is_empty(), "{source}");
        assert!(mir.seal().is_err(), "{source}");
    }
}

#[test]
fn service_collection_entry_reads_closed_member_types() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        type First = struct { a: Int };
        type Second = struct { b: String };
        pub type MainService = struct { second: Second, first: First };
    "#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|id| mir.symbols[id.index()].name == "MainService")
        .unwrap();
    let fields = crate::entry_plan::collection_fields(&mir, export).unwrap();
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].0, "first");
    assert_eq!(fields[1].0, "second");
    assert_ne!(fields[0].1, fields[1].1);
}

#[test]
fn service_collection_entry_resolves_reexport_and_rejects_non_struct() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        type Bundle = struct { item: Int };
        type Variant = enum { Item(Int) };
        pub use self::{ Bundle as MainService, Variant as NotCollection };
    "#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let export = |name: &str| {
        mir.exports
            .iter()
            .flatten()
            .copied()
            .find(|id| mir.symbols[id.index()].name == name)
            .unwrap()
    };
    let fields = crate::entry_plan::collection_fields(&mir, export("MainService")).unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].0, "item");
    assert_eq!(
        crate::entry_plan::collection_fields(&mir, export("NotCollection")).unwrap_err(),
        "service collection must be a struct"
    );
}

#[test]
fn service_collection_entry_uses_instantiated_field_types() {
    let mut mir = graph(&[(
        "@src/main",
        r#"
        type Bundle(T) = struct { item: T };
        pub type MainService = Bundle(Int);
    "#,
    )]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|id| mir.symbols[id.index()].name == "MainService")
        .unwrap();
    let fields = crate::entry_plan::collection_fields(&mir, export).unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].0, "item");
    assert_eq!(
        mir.types[fields[0].1.index()].constructor,
        crate::mir::TypeConstructor::Int
    );
}

#[test]
fn trait_evidence_rejects_missing_cycles_overlap_and_wrong_member_signatures() {
    for (source, message) in [
        (
            "trait Show { decl show: Fn(Self) -> String; }; pub def answer: String = Show.show(1);",
            "no static evidence",
        ),
        (
            "trait Show { decl show: Fn(Self) -> String; }; impl(T: Show) Show for T { def show = fn(x) { \"cycle\" }; }; pub def answer: String = Show.show(1);",
            "no static evidence",
        ),
        (
            "trait Show { decl show: Fn(Self) -> String; }; impl(T) Show for T { def show = fn(x) { \"all\" }; }; impl Show for Int { def show = fn(x) { \"int\" }; }; pub use self::{ Show };",
            "overlapping trait implementations",
        ),
        (
            "trait Show { decl show: Fn(Self) -> String; }; impl Show for Int { def show = fn(x) { 42 }; }; pub use self::{ Show };",
            "type mismatch",
        ),
    ] {
        let mut mir = graph(&[("@src/main", source)]);
        resolve(&mut mir);
        assert!(
            mir.diagnostics.iter().any(|d| d.message.contains(message)),
            "{message}: {:?}",
            mir.diagnostics
        );
    }
}

#[test]
fn codec_text_bridge_is_selected_by_property_and_requires_its_trait_capabilities() {
    let source = r#"
        use std::codec as codec;
        use std::string as string;
        use std::fmt as fmt;
        use std::value::{Value};
        @string::decode_by_parse
        @string::encode_by_display
        @fmt::Display::by("{value}")
        type Textual = struct { value: Int };
        impl string::FromStr for Textual {
            def from_str = fn(input) { Ok({value: 1}.ty!(Textual)) };
        };
        @string::decode_by_parse
        @string::encode_by_display
        type Explicit = struct { value: Int };
        impl codec::Decode for Explicit {
            def decode = fn(value) { Ok({value: 3}.ty!(Explicit)) };
        };
        impl codec::Encode for Explicit {
            def encode = fn(value) { Value::Int(value.value) };
        };
        type Plain = struct { value: Int };
        pub def textual: Value = codec::encode({value: 1}.ty!(Textual));
        pub def plain: Value = codec::encode({value: 2}.ty!(Plain));
        pub def explicit_encoded: Value = codec::encode({value: 3}.ty!(Explicit));
        pub def explicit_decoded: Result(Explicit, codec::BlameError) =
            codec::decode@[Explicit](Value::Int(3));
    "#;
    let mut sources = vec![("@src/main", source)];
    sources.extend_from_slice(crate::static_sources::BUILTINS);
    let mut mir = graph(&sources);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());

    assert!(
        mir.codec_attrs
            .values()
            .any(|attrs| attrs.encode_by_display && attrs.decode_by_parse)
    );
    assert!(
        mir.evidence
            .iter()
            .any(|evidence| matches!(evidence.state, BoundState::Implementation(_)))
    );

    let missing = r#"
        use std::codec as codec;
        use std::string as string;
        use std::value::{Value};
        @string::decode_by_parse
        type Missing = struct { value: Int };
        pub def answer: Result(Missing, codec::BlameError) =
            codec::decode@[Missing](Value::String("1"));
    "#;
    let mut sources = vec![("@src/main", missing)];
    sources.extend_from_slice(crate::static_sources::BUILTINS);
    let mut mir = graph(&sources);
    resolve(&mut mir);
    assert!(
        mir.diagnostics.iter().any(|diagnostic| {
            diagnostic.message.contains("no static evidence")
                && diagnostic.message.contains("Decode")
        }),
        "{}",
        mir.dump()
    );
}

#[test]
fn closed_codec_and_regex_attrs_record_metadata_and_reject_unsupported_decorators() {
    let source = r#"
        use std::json as json;
        use std::regex as regex;
        @json::rename_all(json::RenameCase::CamelCase)
        @json::untagged
        type Choice = enum { FirstItem(Int) };
        @regex::parse_by(regex::compile(r"^(?P<value>\d+)$"))
        type Parsed = struct { value: Int };
        pub use self::{Choice, Parsed};
    "#;
    let mut sources = vec![("@src/main", source)];
    sources.extend_from_slice(crate::static_sources::BUILTINS);
    let mut mir = graph(&sources);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{}", mir.dump());
    mir.seal().unwrap();
    assert!(
        mir.codec_attrs
            .values()
            .any(|attrs| attrs.rename_all && attrs.untagged)
    );
    assert_eq!(mir.regex_parsers.len(), 1);

    let invalid = r#"
        def custom: Fn(Int) -> Int = fn(x) { x };
        @custom
        type Bad = struct { value: Int };
        pub use self::{Bad};
    "#;
    let mut sources = vec![("@src/main", invalid)];
    sources.extend_from_slice(crate::static_sources::BUILTINS);
    let mut mir = graph(&sources);
    resolve(&mut mir);
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("unsupported decorator")),
        "{:?}",
        mir.diagnostics
    );
    assert!(mir.seal().is_err());
}
