//! Deferred test execution protocol on WasmGC (`Collector::Copying` + `OwnedRooted`).
use crate::{
    artifact::GcDataFormat,
    host::{GcDebugEvent, StoreState},
    host_json::parse_data_bytes_to_value_ref,
    host_util::SourceLines,
    loc,
    output::{GcDiagnostic, GcSourceLoc, GcSourcePoint, GcValue, decode_anyref, decode_diagnostics},
    session::{GcCompiled, GcDataInput, GcEngine, inject_data_inputs, instantiate_store},
    types::SourceInfo,
};
use telora_data::source::LineIndex;
use wasmtime::{AnyRef, AsContext, Instance, OwnedRooted, RootScope, Store, Val};

#[derive(Clone)]
pub struct GcTestValue(pub OwnedRooted<AnyRef>);

#[derive(Clone)]
pub enum GcTestDescriptionKind {
    ShouldOk {
        callable: GcTestValue,
        fn_ty: u32,
    },
    ShouldFail {
        callable: GcTestValue,
        fn_ty: u32,
    },
    ShouldFailWith {
        callable: GcTestValue,
        fn_ty: u32,
        text: String,
    },
    Fixtures {
        sources: Vec<String>,
        factory: GcTestValue,
        fn_ty: u32,
    },
}

#[derive(Clone)]
pub struct GcTestDescription {
    pub origin: Option<GcSourceLoc>,
    pub kind: GcTestDescriptionKind,
}

pub struct GcTestInvocation {
    pub value: Option<GcTestValue>,
    pub diagnostics: Vec<GcDiagnostic>,
    pub terminal: Option<String>,
}

pub struct GcTestSession {
    pub compiled: GcCompiled,
    store: Store<StoreState>,
    instance: Instance,
    failed: bool,
}

impl GcTestSession {
    pub fn new(engine: &GcEngine, compiled: GcCompiled) -> Result<Self, String> {
        let (store, instance) = instantiate_store(engine, &compiled.module, &compiled.manifest)?;
        Ok(Self {
            compiled,
            store,
            instance,
            failed: false,
        })
    }

    pub fn inject_json_data(&mut self, inputs: &[GcDataInput<'_>]) -> Result<(), String> {
        inject_data_inputs(&mut self.store, &self.instance, inputs)
    }

    pub fn initialize_roots(&mut self) -> Result<Vec<GcDiagnostic>, String> {
        let check_fn = self
            .instance
            .get_func(&mut self.store, "__telora_check")
            .ok_or("WasmGC test module missing __telora_check export")?;
        let mut results = [Val::I32(0)];
        let trap = check_fn.call(&mut self.store, &[], &mut results);
        let mut diags = decode_diagnostics(self.store.data());
        match trap {
            Ok(()) if results[0].i32() == Some(1) && !diags.iter().any(|d| d.severity == 0) => {
                Ok(diags)
            }
            Ok(()) => {
                if !diags.iter().any(|d| d.severity == 0) {
                    diags.push(GcDiagnostic {
                        severity: 0,
                        message: "WasmGC test initialization failed".into(),
                        locs: vec![],
                        initialization: None,
                    });
                }
                Ok(diags)
            }
            Err(err) => {
                if !diags.iter().any(|d| d.severity == 0) {
                    diags.push(GcDiagnostic {
                        severity: 0,
                        message: format!("{err:?}"),
                        locs: vec![],
                        initialization: None,
                    });
                }
                Ok(diags)
            }
        }
    }

    pub fn diagnostics(&self) -> Vec<GcDiagnostic> {
        decode_diagnostics(self.store.data())
    }

    pub fn take_debug_events(&mut self) -> Vec<GcDebugEvent> {
        std::mem::take(&mut self.store.data_mut().debug_events)
    }

    pub fn collect_garbage(&mut self) -> Result<(), String> {
        self.store
            .gc(None)
            .map_err(|e| format!("WasmGC collect_garbage: {e}"))
    }

    pub fn global_value(&mut self, symbol: u32) -> Result<GcTestValue, String> {
        if self.failed {
            return Err("WasmGC: test session has terminated".into());
        }
        let get_fn = self
            .instance
            .get_func(&mut self.store, "__telora_get_global")
            .ok_or("WasmGC test module missing __telora_get_global export")?;
        let mut results = [Val::I32(0)];
        let mut scope = RootScope::new(&mut self.store);
        get_fn
            .call(&mut scope, &[Val::I32(symbol as i32)], &mut results)
            .map_err(|e| format!("WasmGC global {symbol} evaluation failed: {e}"))?;
        let any_ref = results[0]
            .anyref()
            .flatten()
            .copied()
            .ok_or_else(|| format!("WasmGC global {symbol} returned null"))?;
        let owned = any_ref
            .to_owned_rooted(&mut scope)
            .map_err(|e| format!("WasmGC pin global: {e}"))?;
        Ok(GcTestValue(owned))
    }

    pub fn parse_json_fixture(
        &mut self,
        name: &str,
        src_id: Option<u32>,
        bytes: &[u8],
    ) -> Result<Result<GcTestValue, String>, String> {
        self.parse_data_fixture(name, GcDataFormat::Json, src_id, bytes)
    }

    pub fn parse_data_fixture(
        &mut self,
        name: &str,
        format: GcDataFormat,
        src_id: Option<u32>,
        bytes: &[u8],
    ) -> Result<Result<GcTestValue, String>, String> {
        if let Some(id) = src_id
            && !self.store.data().manifest.sources.iter().any(|s| s.id == id)
            && let Ok(text) = core::str::from_utf8(bytes)
        {
            let lines = LineIndex::new(text)
                .map(|idx| idx.ranges().collect())
                .unwrap_or_default();
            if let Ok(idx) = LineIndex::new(text) {
                self.store.data_mut().line_indices.push((id, SourceLines::Text(idx)));
            }
            self.store.data_mut().manifest.sources.push(SourceInfo {
                id,
                name: name.to_owned(),
                lines,
                module: None,
            });
        }
        let mut scope = RootScope::new(&mut self.store);
        let parsed = parse_data_bytes_to_value_ref(
            &mut scope,
            format.to_data_plan(),
            bytes,
            name,
            src_id,
            0,
        )
        .map_err(|e| format!("WasmGC parse fixture {name:?}: {e}"))?;
        match parsed {
            Ok(sref) => {
                let owned = sref
                    .to_anyref()
                    .to_owned_rooted(&mut scope)
                    .map_err(|e| format!("WasmGC pin fixture: {e}"))?;
                Ok(Ok(GcTestValue(owned)))
            }
            Err(msg) => Ok(Err(msg)),
        }
    }

    pub fn describe(&mut self, value: &GcTestValue) -> Result<GcTestDescription, String> {
        let manifest = self.compiled.manifest.clone();
        let mut scope = RootScope::new(&mut self.store);
        let any_ref = value.0.to_rooted(&mut scope);
        let sref = any_ref
            .unwrap_struct(&scope)
            .map_err(|e| format!("WasmGC test requires Test struct: {e}"))?;
        let packed_loc = sref
            .field(&mut scope, 0)
            .and_then(|v| Ok(v.unwrap_i64()))
            .map_err(|e| format!("WasmGC invalid Test loc: {e}"))?;
        let origin = unpack_loc(scope.as_context().data(), packed_loc);
        let op = sref
            .field(&mut scope, 1)
            .map_err(|e| e.to_string())?
            .unwrap_i32();
        let arg0 = *sref
            .field(&mut scope, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .ok_or("WasmGC Test missing arg0")?;
        let ty0 = sref
            .field(&mut scope, 3)
            .map_err(|e| e.to_string())?
            .unwrap_i32() as u32;
        let arg1_opt = sref
            .field(&mut scope, 4)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .copied();
        let ty1 = sref
            .field(&mut scope, 5)
            .map_err(|e| e.to_string())?
            .unwrap_i32() as u32;

        let kind = match op {
            0 => GcTestDescriptionKind::ShouldOk {
                callable: GcTestValue(
                    arg0.to_owned_rooted(&mut scope)
                        .map_err(|e| e.to_string())?,
                ),
                fn_ty: ty0,
            },
            1 => GcTestDescriptionKind::ShouldFail {
                callable: GcTestValue(
                    arg0.to_owned_rooted(&mut scope)
                        .map_err(|e| e.to_string())?,
                ),
                fn_ty: ty0,
            },
            2 => {
                let arg1 = arg1_opt.ok_or("WasmGC should_fail_with missing expectation")?;
                let text = match decode_anyref(&mut scope, &manifest, ty1, arg1)
                    .map_err(|e| e.to_string())?
                {
                    GcValue::String(s) => s,
                    other => return Err(format!("WasmGC should_fail_with expected String, got {other:?}")),
                };
                GcTestDescriptionKind::ShouldFailWith {
                    callable: GcTestValue(
                        arg0.to_owned_rooted(&mut scope)
                            .map_err(|e| e.to_string())?,
                    ),
                    fn_ty: ty0,
                    text,
                }
            }
            3 => {
                let arg1 = arg1_opt.ok_or("WasmGC with_fixtures missing factory")?;
                let sources = match decode_anyref(&mut scope, &manifest, ty0, arg0)
                    .map_err(|e| e.to_string())?
                {
                    GcValue::Array(items) => items
                        .into_iter()
                        .map(|it| match it {
                            GcValue::String(s) => Ok(s),
                            _ => Err("WasmGC fixture source must be String".into()),
                        })
                        .collect::<Result<Vec<_>, String>>()?,
                    other => return Err(format!("WasmGC with_fixtures expected Array(String), got {other:?}")),
                };
                GcTestDescriptionKind::Fixtures {
                    sources,
                    factory: GcTestValue(
                        arg1.to_owned_rooted(&mut scope)
                            .map_err(|e| e.to_string())?,
                    ),
                    fn_ty: ty1,
                }
            }
            _ => return Err(format!("WasmGC unknown Test op {op}")),
        };
        Ok(GcTestDescription { origin, kind })
    }

    pub fn invoke(
        &mut self,
        callable: &GcTestValue,
        fn_ty: u32,
        arg: Option<&GcTestValue>,
    ) -> Result<GcTestInvocation, String> {
        if self.failed {
            return Err("WasmGC: test session has terminated".into());
        }
        let invoke_fn = self
            .instance
            .get_func(
                &mut self.store,
                if arg.is_some() {
                    "__telora_invoke1"
                } else {
                    "__telora_invoke0"
                },
            )
            .ok_or("WasmGC test module missing __telora_invoke export")?;

        let before = self.store.data().diagnostics.len();
        self.failed = true;
        let mut results = [Val::I32(0)];
        let (value, terminal) = {
            let mut scope = RootScope::new(&mut self.store);
            let fn_ref = callable.0.to_rooted(&mut scope);
            let call_res = if let Some(a) = arg {
                let arg_ref = a.0.to_rooted(&mut scope);
                invoke_fn.call(
                    &mut scope,
                    &[
                        Val::AnyRef(Some(fn_ref)),
                        Val::I32(fn_ty as i32),
                        Val::AnyRef(Some(arg_ref)),
                    ],
                    &mut results,
                )
            } else {
                invoke_fn.call(
                    &mut scope,
                    &[Val::AnyRef(Some(fn_ref)), Val::I32(fn_ty as i32)],
                    &mut results,
                )
            };
            match call_res {
                Ok(()) => match results[0].anyref() {
                    Some(Some(res_ref)) => (
                        Some(GcTestValue(
                            res_ref
                                .to_owned_rooted(&mut scope)
                                .map_err(|e| e.to_string())?,
                        )),
                        None,
                    ),
                    _ => (None, None),
                },
                Err(err) => (None, Some(format!("{err:?}"))),
            }
        };

        let diagnostics: Vec<GcDiagnostic> = decode_diagnostics(self.store.data())
            .into_iter()
            .skip(before)
            .collect();

        if let Some(trap_msg) = terminal {
            return Ok(GcTestInvocation {
                value: None,
                diagnostics,
                terminal: Some(trap_msg),
            });
        }
        if value.is_none() && !diagnostics.iter().any(|d| d.severity == 0) {
            return Ok(GcTestInvocation {
                value: None,
                diagnostics,
                terminal: Some("WasmGC: test failed without a language diagnostic".into()),
            });
        }
        self.failed = false;
        Ok(GcTestInvocation {
            value,
            diagnostics,
            terminal: None,
        })
    }
}

fn unpack_loc(state: &StoreState, packed: i64) -> Option<GcSourceLoc> {
    if packed == 0 {
        return None;
    }
    let (src_id, start_off, end_off) = loc::unpack(packed);
    if src_id == 0 {
        return None;
    }
    let source = state
        .manifest
        .sources
        .iter()
        .find(|s| s.id == src_id)
        .map(|s| s.name.clone())?;
    let (_, idx) = state.line_indices.iter().find(|(id, _)| *id == src_id)?;
    let pt = |off: u32| -> GcSourcePoint {
        let (line, column) = idx.line_col(off);
        GcSourcePoint {
            line: line as usize,
            column: column as usize,
            offset: off,
        }
    };
    Some(GcSourceLoc {
        source,
        start: pt(start_off),
        end: pt(end_off),
    })
}
