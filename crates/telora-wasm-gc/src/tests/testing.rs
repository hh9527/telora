use crate::compile_tests;
use crate::testing::{GcTestDescriptionKind, GcTestSession};
use crate::{GcCompiled, GcEngine, GcRuntimeConfig};
use telora_core::mir::ModuleTarget;
use telora_core::test_plan::TestPlan;

#[test]
fn test_session_handles_ok_fail_with_and_json_fixtures() {
    let source = r#"use std::test as test;
use std::value::{Value};

pub def t_ok: test::Test = test::should_ok(fn() { 40 + 2 });
pub def t_fail: test::Test = test::should_fail(fn() { fail!("boom") });
pub def t_fail_with: test::Test = test::should_fail_with(fn() { fail!("bad key X") }, "bad key");
pub def t_fix: test::Test = test::with_fixtures(["a.json"], fn(v) {
    test::should_ok(fn() {
        match v {
            Value::Int(n) => if n == 7 { True } else { fail!("wrong fixture") },
            _ => fail!("expected int"),
        }
    })
});
"#;
    let mir = super::solve_mir(source).expect("solve test module");
    let ModuleTarget::Bound(root_mod) = mir.roots[0] else {
        panic!("root unbound");
    };
    let sealed = mir.seal().expect("seal");
    let plan = TestPlan::from_mir(&sealed, root_mod).expect("TestPlan");
    let modules: Vec<_> = mir
        .hir
        .iter()
        .map(|n| n.module)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let exe = sealed.seal_modules(&modules).expect("seal_modules");

    let engine = GcEngine::new(GcRuntimeConfig::default()).unwrap();
    let compiled = GcCompiled::from_compiled(&engine, compile_tests(&exe).unwrap()).unwrap();
    let mut session = GcTestSession::new(&engine, compiled).unwrap();
    let init_diags = session.initialize_roots().unwrap();
    assert!(init_diags.is_empty(), "init diags: {init_diags:?}");

    assert_eq!(plan.exports.len(), 4);
    for case in &plan.exports {
        let test_val = session.global_value(case.target.index() as u32).unwrap();
        let desc = session.describe(&test_val).unwrap();
        match (case.name.as_str(), desc.kind) {
            ("t_ok", GcTestDescriptionKind::ShouldOk { callable, fn_ty }) => {
                let inv = session.invoke(&callable, fn_ty, None).unwrap();
                assert!(inv.value.is_some() && inv.terminal.is_none());
            }
            ("t_fail", GcTestDescriptionKind::ShouldFail { callable, fn_ty }) => {
                let inv = session.invoke(&callable, fn_ty, None).unwrap();
                assert!(inv.value.is_none() && inv.terminal.is_none());
            }
            ("t_fail_with", GcTestDescriptionKind::ShouldFailWith { callable, fn_ty, text }) => {
                let inv = session.invoke(&callable, fn_ty, None).unwrap();
                assert!(inv.value.is_none() && inv.terminal.is_none());
                assert!(inv.diagnostics.iter().any(|d| d.severity == 0 && d.message.contains(&text)));
            }
            ("t_fix", GcTestDescriptionKind::Fixtures { sources, factory, fn_ty }) => {
                assert_eq!(sources, ["a.json"]);
                let fix = session.parse_json_fixture("a.json", None, b"7").unwrap().unwrap();
                let inner = session.invoke(&factory, fn_ty, Some(&fix)).unwrap();
                let inner_val = inner.value.expect("inner Test");
                let GcTestDescriptionKind::ShouldOk { callable, fn_ty } =
                    session.describe(&inner_val).unwrap().kind
                else {
                    panic!("expected ShouldOk from fixture factory");
                };
                let inv = session.invoke(&callable, fn_ty, None).unwrap();
                assert!(inv.value.is_some() && inv.terminal.is_none());
            }
            (name, _) => panic!("unexpected case {name}"),
        }
    }
}

#[test]
fn test_description_with_diverging_trailing_semicolon_compiles_and_compares() {
    let source = r#"use std::test as test;
use std::value::{Value};

def must_not_run: Fn() -> Int = fn() -> Int { fail!("must not run"); };
def first: test::Test = test::should_ok(must_not_run);
def second: test::Test = test::should_ok(must_not_run);

pub def answer: Value = Value::Array([
    if first == first { Value::True } else { Value::False },
    if first != second { Value::True } else { Value::False },
]);
"#;
    let mir = super::solve_mir(source).expect("solve test module");
    let ModuleTarget::Bound(root_mod) = mir.roots[0] else {
        panic!("root unbound");
    };
    let sym = *mir.exports[root_mod.index()]
        .iter()
        .find(|s| mir.symbols[s.index()].name == "answer")
        .expect("answer export");
    let exe = mir.seal_export(sym).expect("seal_export");
    let engine = GcEngine::new(GcRuntimeConfig::default()).unwrap();
    let compiled = GcCompiled::compile(&engine, &exe).unwrap();
    let out = crate::GcSession::eval(&engine, &compiled).unwrap();
    assert!(out.trap.is_none(), "trap: {:?}", out.trap);
    assert!(out.diagnostics.is_empty(), "diags: {:?}", out.diagnostics);
    assert_eq!(
        out.value,
        Some(crate::GcValue::Enum(
            "Array".into(),
            Some(Box::new(crate::GcValue::Array(vec![
                crate::GcValue::Enum("True".into(), None),
                crate::GcValue::Enum("True".into(), None),
            ])))
        ))
    );
}
