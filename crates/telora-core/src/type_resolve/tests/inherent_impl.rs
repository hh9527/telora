use super::*;

#[test]
fn inherent_impl_supports_generics_self_alias_method_generics_and_outer_name_reuse() {
    let types_src = r#"
pub type Box(A) = struct { value: A };
pub type Tag = enum { Red, Blue };
pub type UserId = struct(Int);
"#;
    let main_src = r#"
use crate::types::{ Box, Tag, UserId };

def get_value: for(A) Fn(Box(A)) -> A = fn(b) { b.value };

impl(A) Box(A) {
    pub def get_value: Fn(Self) -> A = get_value;
    def private_helper: Fn(Self) -> Int = fn(_b) { 1 };
    pub def map_to: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) {
        { value: f(b.value) }.ty!(Box(B))
    };
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
};

impl Tag {
    pub def code: Fn(Self) -> Int = fn(t) {
        match t { Tag::Red => 1, Tag::Blue => 2 }
    };
};

impl UserId {
    pub def raw: Fn(Self) -> Int = fn(id) { id.0 };
};

pub def ok: Int = 0;
"#;
    let mut mir = graph(&[("@src/main", main_src), ("@src/types", types_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(
        mir.inherent_implementations
            .iter()
            .filter(|imp| mir.modules[imp.module.index()].name == "@src")
            .count(),
        3
    );

    let box_impl = mir
        .inherent_implementations
        .iter()
        .find(|imp| {
            let TypeConstructor::Nominal(sym) = mir.types[imp.target_type.index()].constructor
            else {
                return false;
            };
            mir.symbols[sym.index()].name == "Box"
        })
        .expect("Box inherent impl");

    let member = |name: &str| {
        box_impl
            .members
            .iter()
            .find(|m| m.name == name)
            .unwrap_or_else(|| panic!("missing member {name}"))
    };
    assert!(member("get_value").is_pub);
    assert!(member("get_value").is_receiver_method);
    assert!(!member("private_helper").is_pub);
    assert!(member("private_helper").is_receiver_method);
    assert!(member("map_to").is_receiver_method);
    assert_eq!(member("map_to").method_params.len(), 1);
    assert!(!member("wrap").is_receiver_method);
    assert_eq!(member("wrap").method_params.len(), 0);
}

#[test]
fn inherent_impl_rejects_missing_annotation_unconstrained_param_and_non_std_native() {
    let missing_annot = r#"
        type Box(A) = struct { value: A };
        impl(A) Box(A) {
            pub def bad = fn(x) { x };
        };
        pub def ok: Int = 0;
    "#;
    let inv = vec![ModuleSpec {
        native: None,
        name: "@src/main".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec![],
    }];
    let mir = module_resolve::resolve(inv, &["@src/main".into()], |_, _| Ok(missing_annot.into()));
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("explicit type annotation")),
        "{:?}",
        mir.diagnostics
    );

    let mut native_mir = graph(&[(
        "@src/main",
        r#"
        type Box(A) = struct { value: A };
        impl(A) Box(A) {
            native bad: Fn(Self) -> Int;
        };
        pub def ok: Int = 0;
        "#,
    )]);
    module_resolve::validate_source_modules(&mut native_mir, |name| name.starts_with("std/"));
    assert!(
        native_mir
            .diagnostics
            .iter()
            .any(|d| d
                .message
                .contains("native declarations are only allowed in built-in std modules")),
        "{:?}",
        native_mir.diagnostics
    );

    let mut mir = graph(&[(
        "@src/main",
        r#"
        type Box(A) = struct { value: A };
        impl(A, B) Box(A) {
            pub def bad: Fn(Self) -> Int = fn(_x) { 0 };
        };
        pub def ok: Int = 0;
        "#,
    )]);
    resolve(&mut mir);
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("unconstrained type parameter `B`")),
        "{:?}",
        mir.diagnostics
    );
}

#[test]
fn inherent_impl_enforces_package_orphan_rule_and_enum_variant_disjointness() {
    for (source, expected) in [
        (
            r#"
            impl String {
                pub def extra: Fn(Self) -> Int = fn(_s) { 0 };
            };
            pub def ok: Int = 0;
            "#,
            "orphan inherent impl",
        ),
        (
            r#"
            impl Array(Int) {
                pub def extra: Fn(Self) -> Int = fn(_xs) { 0 };
            };
            pub def ok: Int = 0;
            "#,
            "orphan inherent impl",
        ),
        (
            r#"
            type Color = enum { Red, Blue };
            impl Color {
                pub def Red: Fn() -> Int = fn() { 1 };
            };
            pub def ok: Int = 0;
            "#,
            "conflicts with enum variant `Red`",
        ),
    ] {
        let mut mir = graph(&[("@src/main", source)]);
        resolve(&mut mir);
        assert!(
            mir.diagnostics.iter().any(|d| d.message.contains(expected)),
            "expected {expected:?} in {:?}",
            mir.diagnostics
        );
    }
}

#[test]
fn inherent_impl_overlap_coherence_allows_disjoint_names_and_rejects_duplicates() {
    let ok_src = r#"
type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def map_it: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) { { value: f(b.value) }.ty!(Box(B)) };
};
impl Box(String) {
    pub def len_it: Fn(Self) -> Int = fn(_b) { 0 };
};
impl Box(Int) {
    pub def kind: Fn(Self) -> Int = fn(_b) { 1 };
};
impl Box(Bool) {
    pub def kind: Fn(Self) -> Int = fn(_b) { 2 };
};
pub def ok: Int = 0;
"#;
    let mut ok_mir = graph(&[("@src/main", ok_src)]);
    resolve(&mut ok_mir);
    assert!(ok_mir.diagnostics.is_empty(), "{:?}", ok_mir.diagnostics);

    let bad_src = r#"
type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def dup: Fn(Self) -> Int = fn(_b) { 1 };
};
impl Box(String) {
    pub def dup: Fn(Self) -> Int = fn(_b) { 2 };
};
pub def ok: Int = 0;
"#;
    let mut bad_mir = graph(&[("@src/main", bad_src)]);
    resolve(&mut bad_mir);
    assert!(
        bad_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("overlapping inherent impls both define member `dup`")),
        "{:?}",
        bad_mir.diagnostics
    );
}

#[test]
fn declaration_time_receiver_eligibility_rejects_pair_swap_and_non_self_trait_member() {
    let src = r#"
use std::codec as codec;
use std::fmt as fmt;

type Pair(A, B) = struct { left: A, right: B };
impl(A, B) Pair(A, B) {
    pub def first: Fn(Self) -> A = fn(p) { p.left };
    pub def swap_arg: Fn(Pair(B, A)) -> Int = fn(_p) { 0 };
};
pub def ok: Int = 0;
"#;
    let mut mir = graph(&[("@src/main", src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);

    let pair_impl = mir
        .inherent_implementations
        .iter()
        .find(|imp| {
            let TypeConstructor::Nominal(sym) = mir.types[imp.target_type.index()].constructor
            else {
                return false;
            };
            mir.symbols[sym.index()].name == "Pair"
        })
        .expect("Pair inherent impl");
    assert!(
        pair_impl
            .members
            .iter()
            .find(|m| m.name == "first")
            .unwrap()
            .is_receiver_method
    );
    assert!(
        !pair_impl
            .members
            .iter()
            .find(|m| m.name == "swap_arg")
            .unwrap()
            .is_receiver_method
    );

    let find_flag = |trait_name: &str, member_name: &str| {
        mir.trait_member_is_receiver
            .iter()
            .find(|((sym, name), _)| {
                mir.symbols[sym.index()].name == trait_name && name == member_name
            })
            .map(|(_, flag)| *flag)
    };
    assert_eq!(find_flag("Display", "fmt"), Some(true));
    assert_eq!(find_flag("Encode", "encode"), Some(true));
    assert_eq!(find_flag("Decode", "decode"), Some(false));
}

#[test]
fn method_lookup_two_scope_type_args_and_zero_hijacking_ambiguity() {
    let valid_src = r#"
use std::array as array;
use std::fmt as fmt;
use std::fmt::{ Display };

type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def get: Fn(Self) -> A = fn(b) { b.value };
    pub def map_to: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) {
        { value: f(b.value) }.ty!(Box(B))
    };
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
    pub def empty_box: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
};

type Holder = struct { cb: Fn(Int) -> Int };

def fmt_generic: for(T: Display) Fn(T, fmt::Fmt) -> fmt::Fmt = fn(x, f) { x.fmt(f) };

pub def r1: Int = Box(Int)::wrap(7).get();
pub def r2: Box(String) = Box::wrap(1).map_to@[String](fn(_n) { "hi" });
pub def r3: Box(String) = Box(Int)::map_to@[String](Box(Int)::wrap(1), fn(_n) { "ok" });
pub def r4: Box(String) = Box::map_to@[String](Box::wrap(1), fn(_n) { "also" });
pub def r5: Int = {
    let h: Holder = { cb: fn(x) { x + 1 } };
    (h.cb)(41)
};
pub def r6: Array(Int) = array::map([Box::wrap(1), Box::wrap(2)], fn(b) { b.get() });
pub def r7: String = fmt::render(fmt_generic(42, fmt::empty()));
pub def r8: Box(Int) = Box(Int)::empty_box(9);
"#;
    let mut mir = graph(&[("@src/main", valid_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    mir.seal().unwrap_or_else(|d| panic!("{d:?}"));

    // Zero-hijacking: inherent + in-scope trait method with same name MUST error.
    let hijack_src = r#"
trait Norm { decl norm: Fn(Self) -> Int; };
type Item = struct { x: Int };
impl Norm for Item { def norm = fn(i) { i.x }; };
impl Item { pub def norm: Fn(Self) -> Int = fn(i) { i.x + 1 }; };
pub def bad: Int = {
    let i: Item = { x: 1 };
    i.norm()
};
"#;
    let mut hijack_mir = graph(&[("@src/main", hijack_src)]);
    resolve(&mut hijack_mir);
    assert!(
        hijack_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("ambiguous method call `norm`")),
        "{:?}",
        hijack_mir.diagnostics
    );

    // Explicit disambiguation passes.
    let disambig_src = r#"
trait Norm { decl norm: Fn(Self) -> Int; };
type Item = struct { x: Int };
impl Norm for Item { def norm = fn(i) { i.x }; };
impl Item { pub def norm: Fn(Self) -> Int = fn(i) { i.x + 1 }; };
pub def ok1: Int = Item::norm({ x: 1 });
pub def ok2: Int = {
    let i: Item = { x: 1 };
    Norm::norm(i)
};
"#;
    let mut disambig_mir = graph(&[("@src/main", disambig_src)]);
    resolve(&mut disambig_mir);
    assert!(disambig_mir.diagnostics.is_empty(), "{:?}", disambig_mir.diagnostics);

    // Two-scope arity error on `Box::empty_box@[String](...)`.
    let arity_src = r#"
type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def empty_box: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
};
pub def bad: Box(String) = Box::empty_box@[String]("x");
"#;
    let mut arity_mir = graph(&[("@src/main", arity_src)]);
    resolve(&mut arity_mir);
    assert!(
        arity_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("expects 0 method type arguments")),
        "{:?}",
        arity_mir.diagnostics
    );

    // Declaration-time receiver exclusion at call site: `Pair::swap_arg` and `Container::wrap`.
    let recv_err_src = r#"
type Pair(A, B) = struct { left: A, right: B };
impl(A, B) Pair(A, B) {
    pub def swap_arg: Fn(Pair(B, A)) -> Int = fn(_p) { 0 };
};
pub def bad: Int = {
    let p: Pair(Int, Int) = { left: 1, right: 2 };
    p.swap_arg()
};
"#;
    let mut recv_mir = graph(&[("@src/main", recv_err_src)]);
    resolve(&mut recv_mir);
    assert!(
        recv_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no method named `swap_arg`")),
        "{:?}",
        recv_mir.diagnostics
    );

    // Trait not in scope does NOT resolve as method call.
    let trait_mod = r#"
pub trait Hidden { decl secret: Fn(Self) -> Int; };
impl Hidden for Int { def secret = fn(x) { x }; };
"#;
    let no_import_src = r#"
pub def bad: Int = 1.secret();
"#;
    let mut no_imp_mir = graph(&[("@src/main", no_import_src), ("@src/t", trait_mod)]);
    resolve(&mut no_imp_mir);
    assert!(
        no_imp_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no method named `secret`")),
        "{:?}",
        no_imp_mir.diagnostics
    );

    // Closure field call without parens emits helpful `(receiver.cb)(...)` hint.
    let field_src = r#"
type H = struct { cb: Fn(Int) -> Int };
pub def bad: Int = {
    let h: H = { cb: fn(x) { x } };
    h.cb(1)
};
"#;
    let mut field_mir = graph(&[("@src/main", field_src)]);
    resolve(&mut field_mir);
    assert!(
        field_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("(receiver.cb)(...)")),
        "{:?}",
        field_mir.diagnostics
    );

    // Private inherent method rejected from another module.
    let owner_mod = r#"
pub type Secret = struct { n: Int };
impl Secret {
    def hidden: Fn(Self) -> Int = fn(s) { s.n };
    pub def shown: Fn(Self) -> Int = fn(s) { s.hidden() };
};
"#;
    let caller_src = r#"
use crate::owner::{ Secret };
pub def bad: Int = {
    let s: Secret = { n: 5 };
    s.hidden()
};
"#;
    let mut priv_mir = graph(&[("@src/main", caller_src), ("@src/owner", owner_mod)]);
    resolve(&mut priv_mir);
    assert!(
        priv_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no method named `hidden`")),
        "{:?}",
        priv_mir.diagnostics
    );
}

#[test]
fn std_prelude_inherent_methods_and_two_scope_errors_resolve() {
    let valid_src = r#"
pub def a1: Array(String) = Array(String)::empty();
pub def a2: String = Array::join(["a", "b"], "-");
pub def m1: Map(String, Int) = Map(String, Int)::empty();
pub def d1: Dict(Int) = Dict(Int)::empty();
pub def p1: Int = String::parse@[Int]("42").unwrap_or(0);
pub def p2: Int = "42".parse@[Int]().unwrap_or(0);
pub def o1: Bool = None.ty!(Option(Int)).is_none();
pub def r1: Bool = Err("x").ty!(Result(Int, String)).is_err();
"#;
    let mut mir = graph(&[("@src/main", valid_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    mir.seal().unwrap_or_else(|d| panic!("{d:?}"));

    let arity_src = r#"
pub def bad: Array(String) = Array::empty@[String]();
"#;
    let mut arity_mir = graph(&[("@src/main", arity_src)]);
    resolve(&mut arity_mir);
    assert!(
        arity_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("expects 0 method type arguments")),
        "{:?}",
        arity_mir.diagnostics
    );
}

#[test]
fn constrained_inherent_impl_resolves_when_bound_holds_and_rejects_missing_bound() {
    let ok_src = r#"
use std::fmt as fmt;
use std::fmt::{ Display };

type Wrap(A) = struct { value: A };
impl(A: Display) Wrap(A) {
    pub def label: Fn(Self) -> String = fn(w) {
        fmt::render(w.value.fmt(fmt::empty()))
    };
};

pub def ok: String = {
    let w: Wrap(Int) = { value: 42 };
    w.label()
};
"#;
    let mut ok_mir = graph(&[("@src/main", ok_src)]);
    resolve(&mut ok_mir);
    assert!(ok_mir.diagnostics.is_empty(), "{:?}", ok_mir.diagnostics);
    ok_mir.seal().unwrap_or_else(|d| panic!("{d:?}"));

    let bad_src = r#"
use std::fmt as fmt;
use std::fmt::{ Display };

type Raw = struct { n: Int };
type Wrap(A) = struct { value: A };
impl(A: Display) Wrap(A) {
    pub def label: Fn(Self) -> String = fn(w) {
        fmt::render(w.value.fmt(fmt::empty()))
    };
};

pub def bad: String = {
    let w: Wrap(Raw) = { value: { n: 1 } };
    w.label()
};
"#;
    let mut bad_mir = graph(&[("@src/main", bad_src)]);
    resolve(&mut bad_mir);
    assert!(
        bad_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("no method named `label`")),
        "{:?}",
        bad_mir.diagnostics
    );
}

#[test]
fn auto_inherent_trait_registers_records_coexists_with_auto_impl_and_rejects_duplicate() {
    let src = r#"
use std::meta as meta;

@meta::auto_inherent("plugins/entity:expand")
trait Entity {
    @meta::attr(Type) decl label: Fn(String);
    @meta::attr(Field) decl id;
};

@meta::auto_impl("plugins/both:expand_trait")
@meta::auto_inherent("plugins/both:expand_inherent")
trait Dual {
    @meta::attr(Type) decl tag: Fn(String);
    decl get_tag: Fn(Self) -> String;
};

@Entity::label("user")
type User = struct {
    @Entity::id
    user_id: Int,
};

@Dual::tag("order")
type Order = struct {
    order_id: Int,
};
"#;
    let mut mir = graph(&[("@src/main", src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(mir.auto_inherent_traits.len(), 2);
    assert_eq!(mir.auto_inherents.len(), 2);
    assert_eq!(mir.auto_impls.len(), 1);
    assert_eq!(
        mir.symbols[mir.auto_impls[0].target_symbol.index()].name,
        "Order"
    );
    let user_rec = mir
        .auto_inherents
        .iter()
        .find(|r| mir.symbols[r.target_symbol.index()].name == "User")
        .expect("User auto_inherent record");
    assert_eq!(user_rec.attr_uses.len(), 2);

    let dup_src = r#"
use std::meta as meta;
@meta::auto_inherent("plugins/a:one")
@meta::auto_inherent("plugins/b:two")
trait Dup {
    @meta::attr(Type) decl mark;
};
"#;
    let mut dup_mir = graph(&[("@src/main", dup_src)]);
    resolve(&mut dup_mir);
    assert!(
        dup_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("duplicate @meta::auto_inherent")),
        "{:?}",
        dup_mir.diagnostics
    );

    let bad_site_src = r#"
use std::meta as meta;
@meta::auto_inherent("plugins/entity:expand")
trait Entity {
    @meta::attr(Field) decl id;
};
@Entity::id
type Bad = struct { x: Int };
"#;
    let mut bad_site_mir = graph(&[("@src/main", bad_site_src)]);
    resolve(&mut bad_site_mir);
    assert!(
        bad_site_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("only valid on struct fields")),
        "{:?}",
        bad_site_mir.diagnostics
    );
}

#[test]
fn abi_export_and_abi_import_validate_contracts_and_seal() {
    let valid_src = r#"
use std::meta as meta;
use std::value::{ Value };

pub type Status = enum { Active, Paused };
pub type Order = struct {
    id: Int,
    amount: Int,
    status: Status,
    tags: Array(String),
    meta: Dict(Value),
};

@meta::abi_export
pub def make_order: Fn(Int, Int) -> Order = fn(id, amount) {
    { id: id, amount: amount, status: Status::Active, tags: [], meta: {} }
};

@meta::abi_export
pub def try_scale: Fn(Option(Order)) -> Result(Order, String) = fn(opt) {
    match opt {
        Some(o) => Ok(o <~ { amount: o.amount * 2 }),
        None => Err("missing"),
    }
};

impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) { o.amount > 100 };

    pub def check_with: Fn(Self, Fn(Int) -> Bool) -> Bool = fn(o, pred) { pred(o.amount) };
};

@meta::abi_import("sdk:onto:fetch_order")
pub def fetch_order: Fn(Int) -> Order = panic!("abi_import stub");

impl Order {
    @meta::abi_import("sdk:onto:Order::label")
    pub def label: Fn(Self) -> String = panic!("abi_import stub");
};
"#;
    let mut mir = graph(&[("@src/main", valid_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(mir.abi_exports.len(), 3);
    assert!(
        mir.abi_exports
            .iter()
            .any(|r| r.member_name == "is_large"
                && r.inherent_target
                    .is_some_and(|t| mir.symbols[t.index()].name == "Order"))
    );
    assert_eq!(mir.abi_imports.len(), 2);
    assert!(
        mir.abi_imports
            .values()
            .any(|s| s.op_name == "onto:Order::label"
                && s.inherent_target
                    .is_some_and(|t| mir.symbols[t.index()].name == "Order"))
    );
    mir.seal().unwrap_or_else(|ds| panic!("seal failed: {ds:?}"));

    let cases: &[(&str, &str)] = &[
        // Private top-level def
        (
            "use std::meta as meta;\n@meta::abi_export\ndef hidden: Fn(Int) -> Int = fn(x) { x };\n",
            "must be `pub`",
        ),
        // Private inherent method
        (
            "use std::meta as meta;\npub type O = struct { n: Int };\nimpl O {\n@meta::abi_export\ndef h: Fn(Self) -> Int = fn(o) { o.n };\n};\n",
            "must be `pub`",
        ),
        // Private target type
        (
            "use std::meta as meta;\ntype Priv = struct { n: Int };\nimpl Priv {\n@meta::abi_export\npub def h: Fn(Self) -> Int = fn(o) { o.n };\n};\n",
            "publicly exported nominal target type",
        ),
        // Generic top-level function
        (
            "use std::meta as meta;\n@meta::abi_export\npub def id: for(T) Fn(T) -> T = fn(x) { x };\n",
            "must not be generic",
        ),
        // Generic inherent impl
        (
            "use std::meta as meta;\npub type Box(A) = struct { v: A };\nimpl(A) Box(A) {\n@meta::abi_export\npub def get: Fn(Self) -> A = fn(b) { b.v };\n};\n",
            "generic inherent impl",
        ),
        // Closure parameter
        (
            "use std::meta as meta;\n@meta::abi_export\npub def hof: Fn(Fn(Int) -> Int) -> Int = fn(f) { f(1) };\n",
            "closure type",
        ),
        // Type metadata parameter
        (
            "use std::meta as meta;\n@meta::abi_export\npub def meta_fn: Fn(Type) -> Int = fn(_t) { 1 };\n",
            "type metadata",
        ),
        // Non-function binding
        (
            "use std::meta as meta;\n@meta::abi_export\npub def x: Int = 1;\n",
            "requires a function binding",
        ),
        // Duplicate @meta::abi_export
        (
            "use std::meta as meta;\n@meta::abi_export\n@meta::abi_export\npub def f: Fn(Int) -> Int = fn(x) { x };\n",
            "duplicate @meta::abi_export",
        ),
        // Malformed @meta::abi_import
        (
            "use std::meta as meta;\n@meta::abi_import(\"bad\")\npub def f: Fn(Int) -> Int = panic!(\"stub\");\n",
            "must have form",
        ),
        // Struct containing Fn field rejected transitively
        (
            "use std::meta as meta;\npub type WithCb = struct { cb: Fn(Int) -> Int };\n@meta::abi_export\npub def take_cb: Fn(WithCb) -> Int = fn(w) { (w.cb)(1) };\n",
            "closure type",
        ),
        // Non-String Map key rejected as non-RPC-safe
        (
            "use std::meta as meta;\n@meta::abi_export\npub def bad_map: Fn(Map(Int, String)) -> Int = fn(_m) { 0 };\n",
            "Map with non-String keys is not RPC-safe",
        ),
    ];
    for (src, expected) in cases {
        let mut m = graph(&[("@src/main", src)]);
        resolve(&mut m);
        assert!(
            m.diagnostics.iter().any(|d| d.message.contains(expected)),
            "expected {expected:?} for:\n{src}\ngot: {:?}",
            m.diagnostics
        );
    }

    // Decorator on trait impl member is rejected during HIR lowering.
    let trait_impl_src = "use std::meta as meta;\ntrait T { decl f: Fn(Self) -> Int; };\nimpl T for Int {\n@meta::abi_export\ndef f = fn(x) { x };\n};\n";
    let inv = vec![ModuleSpec {
        native: None,
        name: "@src/main".into(),
        kind: ModuleKind::Source,
        implicit_imports: vec![],
    }];
    let lowered_mir =
        module_resolve::resolve(inv, &["@src/main".into()], |_, _| Ok(trait_impl_src.into()));
    assert!(
        lowered_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("decorators are not allowed on trait impl members")),
        "{:?}",
        lowered_mir.diagnostics
    );
}
