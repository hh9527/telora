//! Test scheduling and reports are Host protocol; callbacks stay in WasmGC.
use super::test_fixtures::{Fixtures, Input, diagnostic};
use telora_core::{
    DataLimits, Diagnostic, Loc, SourceDatabase, TestContext, data_plan::Format,
    source::Severity,
    test_plan::{TestNotice, TestPlan, TestReport, TestResult},
};
use telora_wasm_gc::{
    testing::{GcTestDescriptionKind, GcTestSession, GcTestValue},
};

enum Work {
    Value {
        value: GcTestValue,
        result: TestResult,
        depth: usize,
        origin: Option<Loc>,
    },
    Fixture {
        plan: Result<Input, Vec<Diagnostic>>,
        factory: GcTestValue,
        factory_ty: u32,
        result: TestResult,
        depth: usize,
        origin: Option<Loc>,
    },
}

pub(crate) fn run(
    mut testing: GcTestSession,
    plan: TestPlan,
    sources: &mut SourceDatabase,
    mut context: TestContext<'_>,
    limits: DataLimits,
) -> Result<TestReport, String> {
    let mut report = TestReport::default();
    let mut pending = vec![];
    for case in plan.exports.into_iter().rev() {
        let value = testing.global_value(case.target.index() as u32)?;
        pending.push(Work::Value {
            value,
            result: TestResult {
                name: case.name,
                fixtures: vec![],
                sources: vec![],
                phase: "initialization",
                passed: false,
                diagnostics: vec![],
            },
            depth: 0,
            origin: Some(case.location),
        });
    }
    let mut fixtures = Fixtures {
        context: &mut context,
        limits,
        sources,
        admitted_bytes: 0,
    };
    let mut expanded = 0;
    while !pending.is_empty() {
        if report.aborted {
            break;
        }
        if let Err(message) = testing.collect_garbage() {
            report.diagnostics.push(super::error(message));
            report.aborted = true;
            break;
        }
        let work = pending.pop().unwrap();
        let (value, mut result, depth, fallback) = match work {
            Work::Value {
                value,
                result,
                depth,
                origin,
            } => (value, result, depth, origin),
            Work::Fixture {
                plan,
                factory,
                factory_ty,
                mut result,
                depth,
                origin,
            } => {
                if expanded >= fixtures.context.limits.cases {
                    fail(
                        &mut report,
                        result,
                        "test expansion limit exceeded",
                        origin,
                        true,
                    );
                    continue;
                }
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(diagnostics) => {
                        expanded += 1;
                        result.diagnostics.extend(diagnostics);
                        report.cases.push(result);
                        continue;
                    }
                };
                if !matches!(plan.format, Format::Json) {
                    expanded += 1;
                    result.diagnostics.push(diagnostic(
                        "YAML/TOML test fixtures are not supported in WasmGC runtime (JSON only)",
                        origin,
                    ));
                    report.cases.push(result);
                    continue;
                }
                let text = fixtures.sources.get(plan.source).text();
                let len = text.byte_len() as u32;
                let bytes = text
                    .slice(telora_core::source::TextRange::new(0, len).unwrap())
                    .map(|c| c.into_owned().into_bytes())
                    .unwrap_or_default();
                let src_name = fixtures.sources.get(plan.source).name.to_string();
                let input = testing.parse_json_fixture(
                    &src_name,
                    Some(plan.source.get()),
                    &bytes,
                );
                let input = match input {
                    Ok(Ok(input)) => input,
                    Ok(Err(msg)) => {
                        expanded += 1;
                        result.diagnostics.push(diagnostic(msg, origin));
                        report.cases.push(result);
                        continue;
                    }
                    Err(message) => {
                        fail(&mut report, result, message, origin, true);
                        continue;
                    }
                };
                result.phase = "factory";
                let execution = testing.invoke(&factory, factory_ty, Some(&input))?;
                result
                    .diagnostics
                    .extend(super::diagnostics::convert(execution.diagnostics, fixtures.sources));
                flush_debug(&mut testing)?;
                if let Some(message) = execution.terminal {
                    fail(&mut report, result, message, origin, true);
                } else if let Some(value) = execution.value {
                    notice(&mut report, &mut result);
                    result.phase = "discovery";
                    pending.push(Work::Value {
                        value,
                        result,
                        depth: depth + 1,
                        origin,
                    });
                } else {
                    expanded += 1;
                    report.cases.push(result);
                }
                continue;
            }
        };
        expanded += 1;
        if expanded > fixtures.context.limits.cases || depth > fixtures.context.limits.depth {
            fail(
                &mut report,
                result,
                "test expansion limit exceeded",
                fallback,
                true,
            );
            continue;
        }
        let description = testing.describe(&value)?;
        let origin = description
            .origin
            .as_ref()
            .and_then(|l| super::diagnostics::source_loc(fixtures.sources, l))
            .or(fallback);
        if let GcTestDescriptionKind::Fixtures {
            sources,
            factory,
            fn_ty,
        } = description.kind
        {
            result.phase = "discovery";
            if sources.is_empty() {
                fail(&mut report, result, "no fixtures", origin, false);
                continue;
            }
            if sources.len() > fixtures.context.limits.cases.saturating_sub(expanded) {
                fail(
                    &mut report,
                    result,
                    "test expansion limit exceeded",
                    origin,
                    true,
                );
                continue;
            }
            notice(&mut report, &mut result);
            let mut cache = std::collections::HashMap::new();
            let mut children = vec![];
            for (index, label) in sources.iter().enumerate() {
                let mut child = result.clone();
                child.fixtures.push(index);
                child.sources.push(label.clone());
                child.phase = "fixture";
                let plan = fixtures.prepare(&plan.module_name, &child, label, origin, &mut cache);
                if fixtures.admitted_bytes > fixtures.context.limits.fixture_bytes {
                    child.diagnostics.extend(plan.err().unwrap_or_default());
                    report.cases.push(child);
                    report.aborted = true;
                    break;
                }
                children.push(Work::Fixture {
                    plan,
                    factory: factory.clone(),
                    factory_ty: fn_ty,
                    result: child,
                    depth,
                    origin,
                });
            }
            pending.extend(children.into_iter().rev());
            continue;
        }
        result.phase = "execution";
        let (callback, fn_ty, expected) = match description.kind {
            GcTestDescriptionKind::ShouldOk { callable, fn_ty } => (callable, fn_ty, None),
            GcTestDescriptionKind::ShouldFail { callable, fn_ty } => {
                (callable, fn_ty, Some(None))
            }
            GcTestDescriptionKind::ShouldFailWith {
                callable,
                fn_ty,
                text,
            } => (callable, fn_ty, Some(Some(text))),
            GcTestDescriptionKind::Fixtures { .. } => unreachable!(),
        };
        let execution = testing.invoke(&callback, fn_ty, None)?;
        flush_debug(&mut testing)?;
        let terminal = execution.terminal.is_some();
        let language_failed = execution.value.is_none() && !terminal;
        result.passed = !terminal
            && match &expected {
                None => !language_failed,
                Some(None) => language_failed,
                Some(Some(text)) => {
                    language_failed
                        && execution
                            .diagnostics
                            .iter()
                            .any(|d| d.severity == 0 && d.message.contains(text))
                }
            };
        let diagnostics = super::diagnostics::convert(execution.diagnostics, fixtures.sources);
        result.diagnostics.extend(
            diagnostics
                .into_iter()
                .filter(|d| !result.passed || expected.is_none() || d.severity != Severity::Error),
        );
        if let Some(message) = execution.terminal {
            result.diagnostics.push(diagnostic(message, origin));
        }
        if !result.passed
            && !terminal
            && let Some(expected) = expected
        {
            let message = expected
                .map(|text| format!("expected a recoverable failure containing {text:?}"))
                .unwrap_or_else(|| {
                    "expected a recoverable failure, but thunk returned normally".into()
                });
            result.diagnostics.push(diagnostic(message, origin));
        }
        report.aborted |= terminal;
        report.cases.push(result);
    }
    Ok(report)
}

fn flush_debug(testing: &mut GcTestSession) -> Result<(), String> {
    super::diagnostics::emit_debug_events(&testing.take_debug_events())
}

fn notice(report: &mut TestReport, result: &mut TestResult) {
    if !result.diagnostics.is_empty() {
        report.notices.push(TestNotice {
            before_case: report.cases.len(),
            context: result.clone(),
        });
        result.diagnostics.clear();
    }
}

fn fail(
    report: &mut TestReport,
    mut result: TestResult,
    message: impl Into<String>,
    origin: Option<Loc>,
    terminal: bool,
) {
    result.diagnostics.push(diagnostic(message, origin));
    report.cases.push(result);
    report.aborted |= terminal;
}
