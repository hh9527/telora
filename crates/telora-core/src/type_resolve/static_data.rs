//! Validation and registration for module-level `static` bindings.
use super::*;
use std::collections::BTreeSet;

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

/// Checks whether `ty` is a concrete, pure, static-data-encodable type.
/// Rejects closures, type metadata, generics, opaque native handles, and `Never`.
pub(crate) fn check_static_safe_type(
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
        TypeConstructor::Tuple
        | TypeConstructor::Newtype
        | TypeConstructor::Array
        | TypeConstructor::Dict
        | TypeConstructor::Option
        | TypeConstructor::Result
        | TypeConstructor::FoldControl
        | TypeConstructor::Record(_)
        | TypeConstructor::Enum(_) => {
            for &arg in &shape.arguments {
                check_static_safe_type(mir, arg, visiting)?;
            }
            Ok(())
        }
        TypeConstructor::Nominal(sym) => {
            let _ = canonical_symbol(mir, *sym);
            if !visiting.insert(ty) {
                return Ok(());
            }
            for &arg in &shape.arguments {
                if matches!(mir.types[arg.index()].constructor, TypeConstructor::TypeIndex(_)) {
                    continue;
                }
                check_static_safe_type(mir, arg, visiting)?;
            }
            if let Some(Some(layout)) = mir.type_layouts.get(ty.index()) {
                for member_ty in layout.members.iter().flatten().copied() {
                    check_static_safe_type(mir, member_ty, visiting)?;
                }
            }
            Ok(())
        }
        TypeConstructor::Function => {
            Err("closure type `Fn(...)` cannot be stored in a `static` binding".into())
        }
        TypeConstructor::Type | TypeConstructor::TypeOf | TypeConstructor::Meta => {
            Err("type metadata (`Type`/`TypeOf`) cannot be stored in a `static` binding".into())
        }
        TypeConstructor::Parameter(sym) => Err(format!(
            "generic type parameter `{}` cannot be stored in a `static` binding",
            mir.symbols[sym.index()].name
        )),
        TypeConstructor::Never => {
            Err("diverging type `Never` cannot be stored in a `static` binding".into())
        }
        TypeConstructor::Native(_) => {
            Err("opaque native type cannot be stored in a `static` binding".into())
        }
        TypeConstructor::Namespace(_) => {
            Err("module namespace cannot be stored in a `static` binding".into())
        }
        TypeConstructor::TypeFunction(_)
        | TypeConstructor::StagedTypeFn(_)
        | TypeConstructor::StagedFn(_)
        | TypeConstructor::TypeIndex(_)
        | TypeConstructor::TypeList
        | TypeConstructor::ArrayLiteral
        | TypeConstructor::TupleLiteral
        | TypeConstructor::Quantified(_)
        | TypeConstructor::Bound(_)
        | TypeConstructor::Unchecked => {
            Err("non-concrete or compile-time-only type cannot be stored in a `static` binding".into())
        }
    }
}

impl Solver<'_> {
    pub(super) fn finalize_static_bindings(&mut self) {
        if self.mir.static_binding_nodes.is_empty() {
            return;
        }
        let nodes: Vec<HirId> = self.mir.static_binding_nodes.iter().copied().collect();
        let mut diagnostics = Vec::new();
        for node in nodes {
            let loc = self.mir.hir[node.index()].location;
            let Some(raw_sym) = self.mir.hir_symbols[node.index()] else {
                diagnostics.push(Diagnostic::error(
                    "static binding has no resolved symbol",
                    loc,
                ));
                continue;
            };
            let sym = canonical_symbol(self.mir, raw_sym);
            let name = self.mir.symbols[sym.index()].name.clone();
            self.mir.static_bindings.insert(sym);
            if !self.mir.symbol_generics[sym.index()].is_empty() {
                diagnostics.push(Diagnostic::error(
                    format!("static binding `{name}` must not be generic"),
                    loc,
                ));
                continue;
            }
            let slot = self.mir.symbol_types[sym.index()];
            let Some(ty) = resolve_known_type(self.mir, slot) else {
                continue;
            };
            let mut visiting = BTreeSet::new();
            if let Err(reason) = check_static_safe_type(self.mir, ty, &mut visiting) {
                diagnostics.push(Diagnostic::error(
                    format!("static binding `{name}` has invalid type: {reason}"),
                    loc,
                ));
            }
        }
        self.mir.diagnostics.extend(diagnostics);
    }
}
