use super::*;

fn traits_module() -> &'static str {
    r#"
use std::meta as meta;

@meta::auto_impl("plugins/src/display:expand")
pub trait Show {
    decl show: Fn(Self) -> String;

    @meta::attr(Type)  decl format_template: Fn(String);
    @meta::attr(Field) decl skip;
    @meta::attr(Field) decl label: Fn(String);
    @meta::attr(Field) decl kpi_expr: meta::ExprArg(Fn(Int) -> Int);
};

impl Show for Int {
    def show = fn(v) { "int" };
};

impl Show for String {
    def show = fn(v) { v };
};
"#
}

#[test]
fn a2_trait_attributes_zero_execution_closure_and_pruning() {
    let main_src = r#"
use crate::traits::{Show};

@Show
type Endpoint = struct {
    host: String,
    @Show::label("port_no")
    port: Int,
    @Show::skip
    secret: String,
    @Show::kpi_expr(fn(x: Int) { x + 1 })
    factor: Int,
};

@Show
type Pair(A, B) = struct {
    first: A,
    second: B,
};

@Show
type Unused = struct {
    value: Int,
};

def render: for(T: Show) Fn(T) -> String = fn(v) { Show::show(v) };

pub def result: Fn() -> String = fn() {
    let ep: Endpoint = { host: "localhost", port: 8080, secret: "s", factor: 2 };
    let pair: Pair(Int, Endpoint) = { first: 1, second: ep };
    render@[Pair(Int, Endpoint)](pair)
};
"#;
    let mut mir = graph(&[("@src/main", main_src), ("@src/traits", traits_module())]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(mir.auto_impls.len(), 3);

    let result_sym = mir
        .symbols
        .iter()
        .enumerate()
        .find(|(_, s)| s.name == "result" && s.kind == SymbolKind::Declaration(BindingKind::Def))
        .map(|(i, _)| SymbolId(i as u32))
        .unwrap();

    let executable = mir.seal_export(result_sym).unwrap();
    let selected_targets: BTreeSet<&str> = executable
        .auto_impls()
        .iter()
        .map(|id| {
            let record = &mir.auto_impls[id.index()];
            mir.symbols[record.target_symbol.index()].name.as_str()
        })
        .collect();
    assert_eq!(selected_targets, BTreeSet::from(["Endpoint", "Pair"]));
}

#[test]
fn generic_auto_impl_inherits_bounds_and_rejects_unsatisfied_arg() {
    let main_src = r#"
use crate::traits::{Show};

type NoShow = struct { x: Int };

@Show
type Pair(A, B) = struct {
    first: A,
    second: B,
};

pub def bad: Fn() -> String = fn() {
    let ns: NoShow = { x: 1 };
    let p: Pair(NoShow, Int) = { first: ns, second: 2 };
    Show::show(p)
};
"#;
    let mut mir = graph(&[("@src/main", main_src), ("@src/traits", traits_module())]);
    resolve(&mut mir);
    assert!(
        !mir.diagnostics.is_empty(),
        "expected missing Show bound diagnostic for NoShow"
    );
}

#[test]
fn rejects_overlap_between_manual_impl_and_auto_impl() {
    let main_src = r#"
use crate::traits::{Show};

@Show
type CustomTag = struct {
    name: String,
};

impl Show for CustomTag {
    def show = fn(v) { v.name };
};

pub def run: Fn() -> String = fn() {
    let tag: CustomTag = { name: "x" };
    Show::show(tag)
};
"#;
    let mut mir = graph(&[("@src/main", main_src), ("@src/traits", traits_module())]);
    resolve(&mut mir);
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("overlapping trait implementations")),
        "{:?}",
        mir.diagnostics
    );
}

#[test]
fn rejects_wrong_site_unknown_attr_wrong_arg_type_and_bad_expr_arg() {
    let main_src = r#"
use crate::traits::{Show};

@Show
@Show::label("wrong_site")
@Show::nonexistent
type BadSite = struct {
    @Show::label(123)
    bad_arg: Int,
    @Show::kpi_expr(fn(x: Int) { x + "oops" })
    bad_expr: Int,
};
"#;
    let mut mir = graph(&[("@src/main", main_src), ("@src/traits", traits_module())]);
    resolve(&mut mir);
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("only valid on struct fields")),
        "{:?}",
        mir.diagnostics
    );
    assert!(
        mir.diagnostics
            .iter()
            .any(|d| d.message.contains("no compile-time attribute `nonexistent`")),
        "{:?}",
        mir.diagnostics
    );
    assert!(mir.diagnostics.len() >= 4, "{:?}", mir.diagnostics);
}

#[test]
fn quote_typechecks_splices_and_rejects_invalid_splices() {
    let good_src = r#"
use std::meta as meta;
use std::string as string;

pub def make: Fn(meta::Sym, String, Array(meta::Expr)) -> meta::Expr =
    fn(trait_sym, fname, parts) {
        let label = "prefix=";
        quote!(string::join([$(label), $(trait_sym)::show(self.$(fname)), $(...parts)], ", "))
    };
"#;
    let mut mir = graph(&[("@src/main", good_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    mir.seal().unwrap();

    let bad_src = r#"
use std::meta as meta;

pub def outside_splice: Fn() -> Int = fn() { $(1) };

pub def bad_splice_type: Fn() -> meta::Expr = fn() {
    let arr = [1, 2];
    quote!($(arr))
};
"#;
    let mut bad_mir = graph(&[("@src/main", bad_src)]);
    resolve(&mut bad_mir);
    assert!(
        bad_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("only valid inside `quote!")),
        "{:?}",
        bad_mir.diagnostics
    );
    assert!(
        bad_mir
            .diagnostics
            .iter()
            .any(|d| d.message.contains("`$(...)` splice expects")),
        "{:?}",
        bad_mir.diagnostics
    );

    let bad_dynamic_positions = r#"
use std::meta as meta;

pub def bad_let: Fn() -> Int = fn() {
    let $("x") = 1;
    1
};

pub def bad_param: Fn() -> Int = fn() {
    let f = fn($("p")) { 1 };
    0
};

pub def bad_dict_key: Fn() -> Int = fn() {
    let d = { $("k"): 1 };
    0
};

pub def bad_dict_spread: Fn() -> Int = fn() {
    let d = { $(...[]) };
    0
};
"#;
    let mut bad_dyn_mir = graph(&[("@src/main", bad_dynamic_positions)]);
    resolve(&mut bad_dyn_mir);
    assert!(
        bad_dyn_mir
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("only valid inside `quote!"))
            .count()
            >= 4,
        "{:?}",
        bad_dyn_mir.diagnostics
    );
}

#[test]
fn auto_impl_default_blanket_allows_auto_impl_override_and_plain_fallback() {
    let trait_src = r#"
use std::meta as meta;

@meta::auto_impl("plugin/mod:expand")
@meta::auto_impl_params(meta::ParamMode::None)
pub trait RouteInfo {
    @meta::attr(Field) decl tag: Fn(String);
    decl count: Fn() -> Int;
};

impl(T) RouteInfo for T {
    def count = fn() { 0 };
};
"#;
    let app_src = r#"
use crate::traits::{RouteInfo};

pub type Annotated = struct {
    @RouteInfo::tag("a") first: Int,
};

pub type Plain = struct {
    x: Int,
};

def use_route: for(T: RouteInfo) Fn() -> Int = fn() { RouteInfo(T).count() };
pub def answer: Fn() -> (Int, Int) = fn() { (use_route@[Annotated](), use_route@[Plain]()) };
"#;
    let mut mir = graph(&[("@src/main", app_src), ("@src/traits", trait_src)]);
    resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
    assert_eq!(mir.auto_impls.len(), 1);
    let sealed = mir.seal().unwrap();
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .unwrap();
    let exe = sealed.seal_export(export).unwrap();
    assert_eq!(exe.auto_impls().len(), 1);
}
