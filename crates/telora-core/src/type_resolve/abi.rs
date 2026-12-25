//! Validation and registration for `@meta::abi_export` and `@meta::abi_import` (RFC 0329).
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn is_exported_symbol(mir: &Mir, sym: SymbolId) -> bool {
    let canonical = canonical_symbol(mir, sym);
    let Some(mod_id) = mir.symbols[canonical.index()].module else {
        return false;
    };
    mir.exports
        .get(mod_id.index())
        .is_some_and(|exps| exps.iter().any(|&e| canonical_symbol(mir, e) == canonical))
}

fn canonical_symbol(mir: &Mir, mut sym: SymbolId) -> SymbolId {
    for _ in 0..mir.symbols.len() {
        match mir.symbols[sym.index()].resolution {
            ResolveState::Bound(next) if next != sym => sym = next,
            _ => break,
        }
    }
    sym
}

fn resolve_known_type(mir: &Mir, mut slot: TypeSlotId) -> Option<TypeId> {
    for _ in 0..mir.ty_slots.len() {
        match mir.ty_slots.get(slot.index())? {
            TypeState::Known(ty) => return Some(*ty),
            TypeState::ProxyTo(next) => slot = *next,
            _ => return None,
        }
    }
    None
}

fn is_std_value(mir: &Mir, sym: SymbolId) -> bool {
    let canon = canonical_symbol(mir, sym);
    let info = &mir.symbols[canon.index()];
    info.name == "Value"
        && info
            .module
            .is_some_and(|m| mir.modules[m.index()].name == "std/value")
}

/// Checks whether `ty` is a concrete, codec-serializable type that can cross the
/// RPC/Bridge ABI boundary (RFC 0329). Rejects closures, type metadata, generics,
/// opaque native handles, and `Never`.
pub(crate) fn check_rpc_safe_type(
    mir: &Mir,
    ty: TypeId,
    visiting: &mut BTreeSet<TypeId>,
) -> Result<(), String> {
    let shape = &mir.types[ty.index()];
    match &shape.constructor {
        TypeConstructor::Int
        | TypeConstructor::Float
        | TypeConstructor::String
        | TypeConstructor::Bool
        | TypeConstructor::Bytes => Ok(()),
        TypeConstructor::Dict => {
            if let Some(&key_ty) = shape.arguments.get(1)
                && mir.types[key_ty.index()].constructor != TypeConstructor::String
            {
                return Err(
                    "Map with non-String keys is not RPC-safe; use Dict(V) or Array((K, V))".into(),
                );
            }
            for &arg in &shape.arguments {
                check_rpc_safe_type(mir, arg, visiting)?;
            }
            Ok(())
        }
        TypeConstructor::Tuple
        | TypeConstructor::Array
        | TypeConstructor::Option
        | TypeConstructor::Result
        | TypeConstructor::Record(_) => {
            for &arg in &shape.arguments {
                check_rpc_safe_type(mir, arg, visiting)?;
            }
            Ok(())
        }
        TypeConstructor::Nominal(sym) => {
            let sym = canonical_symbol(mir, *sym);
            if is_std_value(mir, sym) {
                return Ok(());
            }
            if !visiting.insert(ty) {
                return Ok(());
            }
            for &arg in &shape.arguments {
                if matches!(mir.types[arg.index()].constructor, TypeConstructor::TypeIndex(_)) {
                    continue;
                }
                check_rpc_safe_type(mir, arg, visiting)?;
            }
            if let Some(Some(layout)) = mir.type_layouts.get(ty.index()) {
                for member_ty in layout.members.iter().flatten().copied() {
                    check_rpc_safe_type(mir, member_ty, visiting)?;
                }
            }
            Ok(())
        }
        TypeConstructor::Function => Err("closure type `Fn(...)` cannot cross the ABI boundary".into()),
        TypeConstructor::Type | TypeConstructor::TypeOf | TypeConstructor::Meta => {
            Err("type metadata (`Type`/`TypeOf`) cannot cross the ABI boundary".into())
        }
        TypeConstructor::Parameter(sym) => Err(format!(
            "generic type parameter `{}` cannot cross the ABI boundary",
            mir.symbols[sym.index()].name
        )),
        TypeConstructor::Never => Err("diverging type `Never` cannot cross the ABI boundary".into()),
        TypeConstructor::Native(_) => {
            Err("opaque native type cannot cross the ABI boundary".into())
        }
        TypeConstructor::Namespace(_) => {
            Err("module namespace cannot cross the ABI boundary".into())
        }
        TypeConstructor::TypeFunction(_)
        | TypeConstructor::StagedTypeFn(_)
        | TypeConstructor::StagedFn(_) => {
            Err("type-level function cannot cross the ABI boundary".into())
        }
        TypeConstructor::TypeIndex(_) => Ok(()),
        other => Err(format!("type `{other:?}` cannot cross the ABI boundary")),
    }
}

impl Solver<'_> {
    pub(super) fn prepare_abi_markers(&mut self) {
        // Index all top-level module bindings and inherent impl member bindings.
        let mut top_level_bindings = BTreeSet::<HirId>::new();
        for module in &self.mir.modules {
            let ModuleState::Source { body, .. } = module.state else {
                continue;
            };
            for edge in &self.mir.hir[body.index()].children {
                if edge.role == Role::Binding {
                    top_level_bindings.insert(edge.node);
                }
            }
        }
        let mut inherent_member_bindings = BTreeSet::<HirId>::new();
        for index in 0..self.mir.hir.len() {
            let HirKind::Binding {
                kind: BindingKind::InherentImpl,
                ..
            } = self.mir.hir[index].kind
            else {
                continue;
            };
            let Some(val) = self.child(HirId(index as u32), Role::Value) else {
                continue;
            };
            for edge in &self.mir.hir[val.index()].children {
                if matches!(edge.role, Role::PublicMember | Role::PrivateMember) {
                    inherent_member_bindings.insert(edge.node);
                }
            }
        }

        // Map every decorator node to its direct owning HIR node.
        let mut decorator_owner = BTreeMap::<HirId, HirId>::new();
        for index in 0..self.mir.hir.len() {
            let owner = HirId(index as u32);
            for edge in &self.mir.hir[index].children {
                if edge.role == Role::Decorator {
                    decorator_owner.insert(edge.node, owner);
                }
            }
        }

        let mut seen_export_syms = BTreeSet::<SymbolId>::new();
        let mut seen_import_syms = BTreeSet::<SymbolId>::new();

        for index in 0..self.mir.hir.len() {
            let decor = HirId(index as u32);
            let HirKind::Decorator { .. } = self.mir.hir[index].kind else {
                continue;
            };
            let Some(callee) = self.child(decor, Role::Callee) else {
                continue;
            };
            let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                continue;
            };
            let is_export = self.is_meta_abi_symbol(callee_sym, "abi_export");
            let is_import = !is_export && self.is_meta_abi_symbol(callee_sym, "abi_import");
            if !is_export && !is_import {
                continue;
            }

            self.type_fn_decorators[decor.index()] = true;
            self.mark_subtree_administrative(decor);
            let decor_loc = self.mir.hir[decor.index()].location;
            let args = self.children(decor, Role::Argument);
            let attr_name = if is_export {
                "@meta::abi_export"
            } else {
                "@meta::abi_import"
            };

            let Some(&owner) = decorator_owner.get(&decor) else {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("{attr_name} must annotate a top-level or inherent impl `def`"),
                    decor_loc,
                ));
                continue;
            };
            let is_def = matches!(
                self.mir.hir[owner.index()].kind,
                HirKind::Binding {
                    kind: BindingKind::Def,
                    ..
                }
            );
            let is_allowed_site =
                is_def && (top_level_bindings.contains(&owner) || inherent_member_bindings.contains(&owner));
            if !is_allowed_site {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!(
                        "{attr_name} is only allowed on top-level `def` or inherent impl `def` members"
                    ),
                    decor_loc,
                ));
                continue;
            }
            let Some(raw_sym) = self.mir.hir_symbols[owner.index()] else {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("{attr_name} target binding has no symbol"),
                    decor_loc,
                ));
                continue;
            };
            let sym = self.canonical_sym(raw_sym);
            let member_name = self.mir.symbols[sym.index()].name.clone();
            let owner_loc = self.mir.hir[owner.index()].location;

            if is_export {
                if !args.is_empty() {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::abi_export takes no arguments",
                        decor_loc,
                    ));
                    continue;
                }
                if !seen_export_syms.insert(sym) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!("duplicate @meta::abi_export on `{member_name}`"),
                        decor_loc,
                    ));
                    continue;
                }
                self.mir.abi_exports.push(AbiExportRecord {
                    symbol: sym,
                    binding_node: owner,
                    marker_node: decor,
                    inherent_target: None,
                    member_name,
                    location: owner_loc,
                });
            } else {
                if args.len() != 1 {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::abi_import requires a single string literal of the form `\"sdk:<op_name>\"`",
                        decor_loc,
                    ));
                    continue;
                }
                let op_name = match &self.mir.hir[args[0].index()].kind {
                    HirKind::String(s) => match s.strip_prefix("sdk:") {
                        Some(rest) if !rest.is_empty() => rest.to_owned(),
                        _ => {
                            self.mir.diagnostics.push(Diagnostic::error(
                                "@meta::abi_import target must have form `\"sdk:<op_name>\"`",
                                self.mir.hir[args[0].index()].location,
                            ));
                            continue;
                        }
                    },
                    _ => {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::abi_import requires a string literal of the form `\"sdk:<op_name>\"`",
                            self.mir.hir[args[0].index()].location,
                        ));
                        continue;
                    }
                };
                if !seen_import_syms.insert(sym) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!("duplicate @meta::abi_import on `{member_name}`"),
                        decor_loc,
                    ));
                    continue;
                }
                self.mir.abi_imports.insert(
                    sym,
                    AbiImportSpec {
                        symbol: sym,
                        binding_node: owner,
                        marker_node: decor,
                        op_name,
                        inherent_target: None,
                        location: owner_loc,
                    },
                );
            }
        }
    }

    pub(super) fn finalize_abi_markers(&mut self) {
        if self.mir.abi_exports.is_empty() && self.mir.abi_imports.is_empty() {
            return;
        }
        // Map each inherent member symbol -> (impl_index, member_index).
        let mut inherent_by_sym = BTreeMap::<SymbolId, (usize, usize)>::new();
        for (imp_idx, imp) in self.mir.inherent_implementations.iter().enumerate() {
            for (mem_idx, member) in imp.members.iter().enumerate() {
                inherent_by_sym.insert(canonical_symbol(self.mir, member.symbol), (imp_idx, mem_idx));
            }
        }

        let mut export_targets = Vec::with_capacity(self.mir.abi_exports.len());
        let mut diagnostics = Vec::new();
        for record in &self.mir.abi_exports {
            let sym = canonical_symbol(self.mir, record.symbol);
            let mut target_sym_out = None;
            if let Some(&(imp_idx, mem_idx)) = inherent_by_sym.get(&sym) {
                let imp = &self.mir.inherent_implementations[imp_idx];
                let member = &imp.members[mem_idx];
                if !member.is_pub {
                    diagnostics.push(Diagnostic::error(
                        format!(
                            "@meta::abi_export inherent method `{}` must be `pub`",
                            member.name
                        ),
                        record.location,
                    ));
                }
                if !imp.impl_params.is_empty()
                    || !self.mir.types[imp.target_type.index()].arguments.is_empty()
                {
                    diagnostics.push(Diagnostic::error(
                        format!(
                            "@meta::abi_export is not allowed on generic inherent impl method `{}`",
                            member.name
                        ),
                        record.location,
                    ));
                } else if let TypeConstructor::Nominal(target_sym) =
                    self.mir.types[imp.target_type.index()].constructor
                {
                    let target_canon = canonical_symbol(self.mir, target_sym);
                    if !is_exported_symbol(self.mir, target_canon) {
                        diagnostics.push(Diagnostic::error(
                            format!(
                                "@meta::abi_export inherent method `{}` requires a publicly exported nominal target type `{}`",
                                member.name, self.mir.symbols[target_canon.index()].name
                            ),
                            record.location,
                        ));
                    } else {
                        target_sym_out = Some(target_canon);
                    }
                } else {
                    diagnostics.push(Diagnostic::error(
                        format!(
                            "@meta::abi_export inherent method `{}` requires a nominal target type",
                            member.name
                        ),
                        record.location,
                    ));
                }
            } else if !is_exported_symbol(self.mir, sym) {
                diagnostics.push(Diagnostic::error(
                    format!(
                        "@meta::abi_export binding `{}` must be `pub`",
                        record.member_name
                    ),
                    record.location,
                ));
            }
            if !self.mir.symbol_generics[sym.index()].is_empty() {
                diagnostics.push(Diagnostic::error(
                    format!(
                        "@meta::abi_export function `{}` must not be generic",
                        record.member_name
                    ),
                    record.location,
                ));
            } else {
                let slot = self.mir.symbol_types[sym.index()];
                match resolve_known_type(self.mir, slot) {
                    Some(fn_ty)
                        if self.mir.types[fn_ty.index()].constructor == TypeConstructor::Function =>
                    {
                        let args = self.mir.types[fn_ty.index()].arguments.clone();
                        if let Some((&ret_ty, param_tys)) = args.split_last() {
                            let mut visiting = BTreeSet::new();
                            for (i, &param_ty) in param_tys.iter().enumerate() {
                                if let Err(reason) =
                                    check_rpc_safe_type(self.mir, param_ty, &mut visiting)
                                {
                                    diagnostics.push(Diagnostic::error(
                                        format!(
                                            "@meta::abi_export function `{}` parameter {} is invalid: {reason}",
                                            record.member_name,
                                            i + 1
                                        ),
                                        record.location,
                                    ));
                                }
                            }
                            if let Err(reason) = check_rpc_safe_type(self.mir, ret_ty, &mut visiting)
                            {
                                diagnostics.push(Diagnostic::error(
                                    format!(
                                        "@meta::abi_export function `{}` return type is invalid: {reason}",
                                        record.member_name
                                    ),
                                    record.location,
                                ));
                            }
                        }
                    }
                    Some(_) => {
                        diagnostics.push(Diagnostic::error(
                            format!(
                                "@meta::abi_export requires a function binding (`Fn(...) -> ...`), found non-function `{}`",
                                record.member_name
                            ),
                            record.location,
                        ));
                    }
                    None => {}
                }
            }
            export_targets.push(target_sym_out);
        }
        for (record, target) in self.mir.abi_exports.iter_mut().zip(export_targets) {
            record.inherent_target = target;
        }

        let import_keys: Vec<SymbolId> = self.mir.abi_imports.keys().copied().collect();
        for key in import_keys {
            let spec = &self.mir.abi_imports[&key];
            let sym = canonical_symbol(self.mir, spec.symbol);
            let mut target_sym_out = None;
            if let Some(&(imp_idx, _)) = inherent_by_sym.get(&sym) {
                let imp = &self.mir.inherent_implementations[imp_idx];
                if let TypeConstructor::Nominal(target_sym) =
                    self.mir.types[imp.target_type.index()].constructor
                {
                    target_sym_out = Some(canonical_symbol(self.mir, target_sym));
                }
            }
            if !self.mir.symbol_generics[sym.index()].is_empty() {
                diagnostics.push(Diagnostic::error(
                    format!(
                        "@meta::abi_import function `{}` must not be generic",
                        self.mir.symbols[sym.index()].name
                    ),
                    spec.location,
                ));
            } else if let Some(fn_ty) = resolve_known_type(self.mir, self.mir.symbol_types[sym.index()])
            {
                if self.mir.types[fn_ty.index()].constructor != TypeConstructor::Function {
                    diagnostics.push(Diagnostic::error(
                        format!(
                            "@meta::abi_import requires a function binding (`Fn(...) -> ...`)"
                        ),
                        spec.location,
                    ));
                } else {
                    let args = self.mir.types[fn_ty.index()].arguments.clone();
                    if let Some((&ret_ty, param_tys)) = args.split_last() {
                        let mut visiting = BTreeSet::new();
                        for (i, &param_ty) in param_tys.iter().enumerate() {
                            if let Err(reason) =
                                check_rpc_safe_type(self.mir, param_ty, &mut visiting)
                            {
                                diagnostics.push(Diagnostic::error(
                                    format!(
                                        "@meta::abi_import parameter {} is invalid: {reason}",
                                        i + 1
                                    ),
                                    spec.location,
                                ));
                            }
                        }
                        if let Err(reason) = check_rpc_safe_type(self.mir, ret_ty, &mut visiting) {
                            diagnostics.push(Diagnostic::error(
                                format!("@meta::abi_import return type is invalid: {reason}"),
                                spec.location,
                            ));
                        }
                    }
                }
            }
            if let Some(spec_mut) = self.mir.abi_imports.get_mut(&key) {
                spec_mut.inherent_target = target_sym_out;
            }
        }
        self.mir.diagnostics.extend(diagnostics);
    }
}
