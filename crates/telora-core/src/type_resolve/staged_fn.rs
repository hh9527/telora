use super::type_fn::{GroundCheck, OpaqueRegistry};
use super::*;
use crate::mir::{
    MetaStagedCallArg, MetaStagedCallInput, MetaTypeDiagnostic, Stage0Target, StagedCallRecord,
    StagedFnEvalRequest, StagedFnId, StagedFnSpec, StagedRuntimeTarget, canonicalize_json,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct PendingStagedCall {
    pub(super) node: HirId,
    pub(super) staged_fn: StagedFnId,
    pub(super) runtime_target: StagedRuntimeTarget,
    pub(super) plan: serde_json::Value,
    pub(super) arg_slots: Vec<TypeSlotId>,
    pub(super) arg_is_type: Vec<bool>,
    pub(super) value_slot: TypeSlotId,
    pub(super) result_slot: TypeSlotId,
    pub(super) location: Location,
}

impl Solver<'_> {
    pub(super) fn prepare_staged_fns(&mut self) {
        let mut staged_fn_symbols = BTreeSet::<SymbolId>::new();

        for index in 0..self.mir.hir.len() {
            let node = HirId(index as u32);
            let HirKind::Binding {
                kind: BindingKind::Type,
                ..
            } = self.mir.hir[index].kind
            else {
                continue;
            };
            let Some(sym) = self.mir.hir_symbols[index] else {
                continue;
            };
            let sym = self.canonical_sym(sym);
            let module = self.mir.hir[index].module;
            let type_loc = self.mir.hir[index].location;

            let decorators = self.children(node, Role::Decorator);
            for decor in decorators {
                let Some(callee) = self.child(decor, Role::Callee) else {
                    continue;
                };
                let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                    continue;
                };
                if !self.is_meta_abi_symbol(callee_sym, "staged_fn") {
                    continue;
                }
                self.type_fn_decorators[decor.index()] = true;
                self.mark_subtree_administrative(decor);
                let decor_loc = self.mir.hir[decor.index()].location;
                let args = self.children(decor, Role::Argument);

                if !(2..=3).contains(&args.len()) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::staged_fn requires 2 or 3 arguments: (\"crate/module:export\" | stage0_fn, runtime_fn[, vocab])",
                        decor_loc,
                    ));
                    continue;
                }
                let Some(stage0_target) = self.parse_stage0_target(
                    args[0],
                    "@meta::staged_fn",
                    "StagedCallInput",
                    "StagedCallOutput",
                ) else {
                    continue;
                };

                let runtime_loc = self.mir.hir[args[1].index()].location;
                let runtime_target = if let HirKind::String(s) = &self.mir.hir[args[1].index()].kind {
                    match s.strip_prefix("sdk:") {
                        Some(op_name) if !op_name.is_empty() => {
                            StagedRuntimeTarget::External(op_name.to_owned())
                        }
                        _ => {
                            self.mir.diagnostics.push(Diagnostic::error(
                                "@meta::staged_fn string runtime target must have form `\"sdk:<op_name>\"`",
                                runtime_loc,
                            ));
                            continue;
                        }
                    }
                } else {
                    let Some(runtime_symbol) = self.resolve_static_symbol(args[1]) else {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::staged_fn second argument must name a visible runtime function or `\"sdk:<op_name>\"`",
                            runtime_loc,
                        ));
                        continue;
                    };
                    if !matches!(
                        self.mir.symbols[runtime_symbol.index()].kind,
                        SymbolKind::Declaration(
                            BindingKind::Def
                                | BindingKind::Let
                                | BindingKind::Decl
                                | BindingKind::Native
                        )
                    ) {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::staged_fn second argument must refer to a value/function declaration",
                            runtime_loc,
                        ));
                        continue;
                    }
                    if !self.mir.symbol_generics[runtime_symbol.index()].is_empty() {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::staged_fn runtime function must not be generic; it must have type `Fn(Value, Array(Value)) -> Value`",
                            runtime_loc,
                        ));
                        continue;
                    }
                    StagedRuntimeTarget::Local(runtime_symbol)
                };

                let Some(vocab) = args
                    .get(2)
                    .map(|&vocab_arg| self.parse_vocab_dict(vocab_arg, "@meta::staged_fn"))
                    .unwrap_or_else(|| Some(BTreeMap::new()))
                else {
                    continue;
                };

                if !self.mir.symbol_generics[sym.index()].is_empty() {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::staged_fn declaration must not declare type parameters: use `pub type name = meta::StagedFn;`",
                        type_loc,
                    ));
                    continue;
                }

                let Some(rhs_node) = self.child(node, Role::Value) else {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::staged_fn declaration must end with `= meta::StagedFn`",
                        type_loc,
                    ));
                    continue;
                };
                let rhs_ok = self
                    .resolve_static_symbol(rhs_node)
                    .is_some_and(|s| self.is_meta_abi_symbol(s, "StagedFn"));
                if !rhs_ok {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::staged_fn declaration must have right-hand side `meta::StagedFn`",
                        self.mir.hir[rhs_node.index()].location,
                    ));
                    continue;
                }
                if staged_fn_symbols.contains(&sym)
                    || self.mir.type_fns.iter().any(|spec| spec.symbol == sym)
                {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "duplicate @meta::staged_fn / @meta::type_fn on declaration",
                        decor_loc,
                    ));
                    continue;
                }

                let Some(val_sym) = self.find_std_value_symbol() else {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::staged_fn requires std::value::Value in compilation unit",
                        decor_loc,
                    ));
                    continue;
                };
                let val_ty = self.structure(TypeConstructor::Nominal(val_sym), vec![]);
                let arr_val_ty = self.structure(TypeConstructor::Array, vec![val_ty]);
                if let StagedRuntimeTarget::Local(runtime_symbol) = runtime_target {
                    let expected_rt_ty =
                        self.structure(TypeConstructor::Function, vec![val_ty, arr_val_ty, val_ty]);
                    self.equal(
                        self.mir.symbol_types[runtime_symbol.index()],
                        expected_rt_ty,
                        Some(runtime_loc),
                    );
                }

                self.mark_subtree_administrative(rhs_node);
                let sf_id = StagedFnId(self.mir.staged_fns.len() as u32);
                self.mir.staged_fns.push(StagedFnSpec {
                    symbol: sym,
                    declaring_module: module,
                    stage0_target,
                    runtime_target,
                    vocab,
                    rhs_node: Some(rhs_node),
                    marker_node: decor,
                    location: type_loc,
                });
                staged_fn_symbols.insert(sym);
                let slot = self.mir.symbol_types[sym.index()];
                let ty = self.structure(TypeConstructor::StagedFn(sf_id), vec![]);
                self.equal(slot, ty, Some(type_loc));
            }
        }
    }

    pub(super) fn is_staged_fn_rhs(&self, value: HirId) -> bool {
        self.mir
            .staged_fns
            .iter()
            .any(|spec| spec.rhs_node == Some(value))
    }

    pub(super) fn solve_staged_fn_call(
        &mut self,
        node: HirId,
        callee: TypeSlotId,
        sf_id: StagedFnId,
        arguments: Vec<TypeSlotId>,
    ) -> Option<Task> {
        let spec = self.mir.staged_fns[sf_id.index()].clone();
        let sf_name = self.mir.symbols[spec.symbol.index()].name.clone();
        let call_loc = self.mir.hir[node.index()].location;
        let arg_nodes = self.children(node, Role::Argument);
        if arg_nodes.len() != arguments.len() {
            return Some(Task::Call {
                node,
                callee,
                arguments,
            });
        }

        // Each argument is either a static type (`Meta(inner)`, `is_type = true`)
        // or a ground runtime expression (`is_type = false`, optional folded constant).
        let mut eval_items: Vec<(TypeSlotId, bool, Option<serde_json::Value>, TypeSlotId, Location)> =
            Vec::with_capacity(arguments.len());
        for (&arg_node, &arg_slot) in arg_nodes.iter().zip(&arguments) {
            let loc = self.mir.hir[arg_node.index()].location;
            let root_slot = self.root(arg_slot);
            if matches!(self.mir.ty_slots[root_slot.index()], TypeState::Conflicted(_)) {
                return None;
            }
            let Some(term) = self.term(root_slot).cloned() else {
                return Some(Task::Call {
                    node,
                    callee,
                    arguments,
                });
            };
            if term.constructor == TypeConstructor::Meta {
                let Some(inner) = term.arguments.first().copied() else {
                    return Some(Task::Call {
                        node,
                        callee,
                        arguments,
                    });
                };
                match self.check_ground_type(inner) {
                    GroundCheck::Ground => {
                        eval_items.push((inner, true, None, arg_slot, loc));
                    }
                    GroundCheck::Pending | GroundCheck::HasParameter => {
                        return Some(Task::Call {
                            node,
                            callee,
                            arguments,
                        });
                    }
                    GroundCheck::Conflicted => return None,
                }
            } else {
                match self.check_ground_type(arg_slot) {
                    GroundCheck::Ground => {
                        let const_val = self.extract_const_value(arg_node);
                        eval_items.push((arg_slot, false, const_val, arg_slot, loc));
                    }
                    GroundCheck::Pending | GroundCheck::HasParameter => {
                        return Some(Task::Call {
                            node,
                            callee,
                            arguments,
                        });
                    }
                    GroundCheck::Conflicted => return None,
                }
            }
        }

        let vocab_by_sym: BTreeMap<SymbolId, String> =
            spec.vocab.iter().map(|(k, &v)| (v, k.clone())).collect();
        let mut registry = OpaqueRegistry::new();
        let mut args = Vec::with_capacity(eval_items.len());
        let mut arg_locs = Vec::with_capacity(eval_items.len());
        let mut arg_slots = Vec::with_capacity(eval_items.len());
        let mut arg_is_type = Vec::with_capacity(eval_items.len());
        for (ty_slot, is_type, const_val, raw_arg_slot, loc) in eval_items {
            arg_locs.push(self.meta_loc(loc));
            arg_slots.push(raw_arg_slot);
            arg_is_type.push(is_type);
            match self.lower_type_to_meta(ty_slot, &vocab_by_sym, &mut registry) {
                Ok(ty) => args.push(MetaStagedCallArg {
                    ty,
                    is_type,
                    const_val,
                }),
                Err(msg) => {
                    self.conflict(node.ty(), node.ty(), Some(loc), msg);
                    return None;
                }
            }
        }

        let plugin_entry_str = match &spec.stage0_target {
            Stage0Target::ExternalPlugin(entry) => entry.clone(),
            Stage0Target::SdkEntry(entry) => format!("sdk_stage0:{entry}"),
            Stage0Target::Local(sym) => {
                self.conflict(
                    node.ty(),
                    node.ty(),
                    Some(call_loc),
                    format!(
                        "staged_fn `{sf_name}` uses in-SDK Stage 0 function `{}` and must be called from a downstream module via a built SDK artifact (`telora build --sdk`)",
                        self.mir.symbols[sym.index()].name
                    ),
                );
                return None;
            }
        };

        let cache_payload = serde_json::json!({
            "entry": plugin_entry_str,
            "vocab": vocab_by_sym.values().collect::<Vec<_>>(),
            "args": args,
            "decls": registry.decls,
        });
        let cache_key = match canonicalize_json(&cache_payload) {
            Ok((_, sha)) => sha,
            Err(msg) => {
                self.conflict(node.ty(), node.ty(), Some(call_loc), msg);
                return None;
            }
        };

        let call_meta_loc = self.meta_loc(call_loc);
        let outcome = if let Some(cached) = self.staged_fn_memo.get(&cache_key) {
            Ok(cached.clone())
        } else if let Some(evaluator) = self.type_fn_evaluator.as_deref_mut() {
            let declaring_crate = self.mir.modules[spec.declaring_module.index()]
                .name
                .split('/')
                .next()
                .unwrap_or("")
                .to_owned();
            let req = StagedFnEvalRequest {
                declaring_crate,
                plugin_entry: plugin_entry_str,
                input: MetaStagedCallInput {
                    args,
                    arg_locs,
                    decls: registry.decls.clone(),
                    call_loc: call_meta_loc,
                },
                cache_key: cache_key.clone(),
            };
            let res = evaluator.eval_staged_fn(&req);
            if let Ok(ref ok_out) = res {
                self.staged_fn_memo.insert(cache_key, ok_out.clone());
            }
            res
        } else {
            Err(MetaTypeDiagnostic {
                message: format!(
                    "staged_fn `{sf_name}` ({plugin_entry_str}) requires a Stage 0 evaluator",
                ),
                loc: None,
            })
        };

        let Some(val_sym) = self.find_std_value_symbol() else {
            self.conflict(
                node.ty(),
                node.ty(),
                Some(call_loc),
                "@meta::staged_fn requires std::value::Value in compilation unit".into(),
            );
            return None;
        };
        let value_slot = self.structure(TypeConstructor::Nominal(val_sym), vec![]);
        let _ = self.structure(TypeConstructor::Array, vec![value_slot]);

        match outcome {
            Ok(output) => match self.verify_and_materialize_meta_type_with_vocab(
                &output.result_type,
                &spec.vocab,
                &registry,
                "@meta::staged_fn",
            ) {
                Ok(materialized) => {
                    self.same(node, materialized);
                    self.pending_staged_calls.push(PendingStagedCall {
                        node,
                        staged_fn: sf_id,
                        runtime_target: spec.runtime_target,
                        plan: output.plan,
                        arg_slots,
                        arg_is_type,
                        value_slot,
                        result_slot: materialized,
                        location: call_loc,
                    });
                }
                Err(msg) => {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(call_loc),
                        format!("invalid result_type returned by staged_fn `{sf_name}`: {msg}"),
                    );
                }
            },
            Err(diag) => {
                let loc = self.resolve_meta_loc(diag.loc.as_ref(), call_loc);
                self.conflict(node.ty(), node.ty(), Some(loc), diag.message);
            }
        }
        None
    }

    pub(super) fn finish_unreduced_staged_fns(&mut self) {
        let pending = std::mem::take(&mut self.tasks);
        for task in pending {
            if let Task::Call {
                node,
                callee,
                arguments: _,
            } = task
                && let Some(term) = self.term(callee).cloned()
                && let TypeConstructor::StagedFn(sf_id) = term.constructor
            {
                let sf_name = self.mir.symbols[self.mir.staged_fns[sf_id.index()].symbol.index()]
                    .name
                    .clone();
                let call_loc = self.mir.hir[node.index()].location;
                self.conflict(
                    node.ty(),
                    node.ty(),
                    Some(call_loc),
                    format!(
                        "staged_fn `{sf_name}` requires concrete (ground) argument types"
                    ),
                );
            } else {
                self.tasks.push(task);
            }
        }
    }

    pub(super) fn finalize_staged_calls(&mut self) {
        let pending = std::mem::take(&mut self.pending_staged_calls);
        for call in pending {
            let TypeState::Known(result_type) = self.mir.ty_slots[self.root(call.result_slot).index()]
            else {
                continue;
            };
            let TypeState::Known(value_type) = self.mir.ty_slots[self.root(call.value_slot).index()]
            else {
                continue;
            };
            let mut arg_types = Vec::with_capacity(call.arg_slots.len());
            let mut all_known = true;
            for slot in call.arg_slots {
                if let TypeState::Known(ty) = self.mir.ty_slots[self.root(slot).index()] {
                    arg_types.push(ty);
                } else {
                    all_known = false;
                    break;
                }
            }
            if !all_known {
                continue;
            }
            self.mir.staged_calls.insert(
                call.node,
                StagedCallRecord {
                    staged_fn: call.staged_fn,
                    runtime_target: call.runtime_target,
                    plan: call.plan,
                    arg_types,
                    arg_is_type: call.arg_is_type,
                    value_type,
                    result_type,
                    location: call.location,
                },
            );
        }
    }
}
