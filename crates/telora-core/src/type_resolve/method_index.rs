//! Declaration-time slot-level method index and read-only pattern matching for
//! RFC 0327 method lookup and associated paths.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub(super) struct InherentMemberSlot {
    pub(super) name: String,
    pub(super) symbol: SymbolId,
    pub(super) is_pub: bool,
    pub(super) method_params: Vec<SymbolId>,
    pub(super) is_receiver_method: bool,
    pub(super) fn_slot: TypeSlotId,
}

#[derive(Clone, Debug)]
pub(super) struct InherentImplSlot {
    pub(super) module: ModuleId,
    pub(super) target: TypeSlotId,
    pub(super) impl_params: Vec<SymbolId>,
    pub(super) bounds: Vec<(SymbolId, SymbolId)>,
    pub(super) members: Vec<InherentMemberSlot>,
}

#[derive(Clone, Debug)]
pub(super) enum TraitImplSlot {
    Explicit {
        trait_sym: SymbolId,
        target: TypeSlotId,
        impl_params: Vec<SymbolId>,
        bounds: Vec<(SymbolId, SymbolId)>,
    },
    AutoImpl {
        trait_sym: SymbolId,
        target_sym: SymbolId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MatchOutcome {
    Matched,
    Deferred,
    NoMatch,
}

fn normalize_match_constructor(c: &TypeConstructor) -> &TypeConstructor {
    match c {
        TypeConstructor::ArrayLiteral => &TypeConstructor::Array,
        TypeConstructor::TupleLiteral => &TypeConstructor::Tuple,
        other => other,
    }
}

impl Solver<'_> {
    pub(super) fn slot_type_owner_package(&self, slot: TypeSlotId) -> Option<&str> {
        let term = self.term(slot)?;
        match &term.constructor {
            TypeConstructor::Nominal(sym) => self.mir.symbols[sym.index()]
                .module
                .map(|m| self.package_of(m)),
            TypeConstructor::Native(id) => self
                .mir
                .modules
                .iter()
                .enumerate()
                .find(|(_, m)| m.native.as_ref().is_some_and(|n| n.id == id.module))
                .map(|(i, _)| self.package_of(ModuleId(i as u32))),
            TypeConstructor::Int
            | TypeConstructor::Float
            | TypeConstructor::String
            | TypeConstructor::Bytes
            | TypeConstructor::Bool
            | TypeConstructor::Never
            | TypeConstructor::Type
            | TypeConstructor::Array
            | TypeConstructor::ArrayLiteral
            | TypeConstructor::Dict
            | TypeConstructor::Option
            | TypeConstructor::Result
            | TypeConstructor::FoldControl => Some("std"),
            _ => None,
        }
    }

    pub(super) fn slot_occurs_param(&self, param: SymbolId, slot: TypeSlotId) -> bool {
        let mut pending = vec![slot];
        let mut seen = BTreeSet::new();
        while let Some(cur) = pending.pop() {
            let root = self.root(cur);
            if !seen.insert(root) {
                continue;
            }
            let Some(term) = self.term(root) else {
                continue;
            };
            if term.constructor == TypeConstructor::Parameter(param) {
                return true;
            }
            pending.extend(term.arguments.iter().copied());
        }
        false
    }

    /// Strict definitional equality over type slots: never unifies or substitutes
    /// rigid parameters.
    pub(super) fn slots_definitionally_equal(&self, a: TypeSlotId, b: TypeSlotId) -> bool {
        let ra = self.root(a);
        let rb = self.root(b);
        if ra == rb {
            return true;
        }
        let (Some(ta), Some(tb)) = (self.term(ra), self.term(rb)) else {
            return false;
        };
        if let (Some(elem), items) = match (&ta.constructor, &tb.constructor) {
            (TypeConstructor::Array, TypeConstructor::ArrayLiteral) => {
                (Some(ta.arguments[0]), tb.arguments.as_slice())
            }
            (TypeConstructor::ArrayLiteral, TypeConstructor::Array) => {
                (Some(tb.arguments[0]), ta.arguments.as_slice())
            }
            _ => (None, &[][..]),
        } {
            return !items.is_empty()
                && items
                    .iter()
                    .all(|&item| self.slots_definitionally_equal(elem, item));
        }
        if ta.constructor == TypeConstructor::ArrayLiteral
            && tb.constructor == TypeConstructor::ArrayLiteral
        {
            return !ta.arguments.is_empty()
                && !tb.arguments.is_empty()
                && tb
                    .arguments
                    .iter()
                    .all(|&item| self.slots_definitionally_equal(ta.arguments[0], item))
                && ta
                    .arguments
                    .iter()
                    .all(|&item| self.slots_definitionally_equal(ta.arguments[0], item));
        }
        if normalize_match_constructor(&ta.constructor)
            != normalize_match_constructor(&tb.constructor)
            || ta.arguments.len() != tb.arguments.len()
        {
            return false;
        }
        ta.arguments
            .iter()
            .copied()
            .zip(tb.arguments.iter().copied())
            .all(|(x, y)| self.slots_definitionally_equal(x, y))
    }

    fn bound_trait_symbol(&self, bound_slot: TypeSlotId) -> Option<SymbolId> {
        let outer = self.term(bound_slot)?;
        let inner_slot = if outer.constructor == TypeConstructor::Meta {
            *outer.arguments.first()?
        } else {
            bound_slot
        };
        let inner = self.term(inner_slot)?;
        match inner.constructor {
            TypeConstructor::Nominal(sym) if self.is_trait(sym) => Some(sym),
            _ => None,
        }
    }

    fn collect_param_trait_bounds(&self, params: &[SymbolId]) -> Vec<(SymbolId, SymbolId)> {
        let mut bounds = Vec::new();
        for &p in params {
            for &decl in &self.mir.symbols[p.index()].declarations {
                for bound in self.children(decl, Role::Bound) {
                    if let Some(trait_sym) = self.bound_trait_symbol(bound.ty()) {
                        bounds.push((p, trait_sym));
                    }
                }
            }
        }
        bounds
    }

    pub(super) fn prepare_method_index(&mut self) {
        self.inherent_impl_slots.clear();
        self.trait_member_receiver_slots.clear();
        self.trait_impl_slots.clear();
        self.inherent_member_impl_param_count.clear();
        self.mir.inherent_member_symbols.clear();

        // 1. Trait member declaration-time receiver eligibility.
        for def_idx in 0..self.mir.type_definitions.len() {
            let symbol = self.mir.type_definitions[def_idx].symbol;
            if !self.is_trait(symbol) {
                continue;
            }
            let Some(&self_param) = self.mir.type_definitions[def_idx].parameters.first() else {
                continue;
            };
            let members: Vec<(String, Option<TypeSlotId>)> = self.mir.type_definitions[def_idx]
                .members
                .iter()
                .map(|m| (m.name.clone(), m.payload))
                .collect();
            for (name, payload) in members {
                let is_recv = payload
                    .and_then(|slot| self.term(slot))
                    .is_some_and(|ty| {
                        ty.constructor == TypeConstructor::Function
                            && ty.arguments.len() >= 2
                            && self
                                .term(ty.arguments[0])
                                .is_some_and(|arg0| {
                                    arg0.constructor == TypeConstructor::Parameter(self_param)
                                })
                    });
                self.trait_member_receiver_slots
                    .insert((symbol, name), is_recv);
            }
        }

        // 2. Explicit trait impl slots.
        for index in 0..self.mir.symbols.len() {
            if self.mir.symbols[index].kind != SymbolKind::Declaration(BindingKind::Impl) {
                continue;
            }
            let Some(trait_term) = self.term(self.mir.symbol_types[index]) else {
                continue;
            };
            let TypeConstructor::Nominal(trait_sym) = trait_term.constructor else {
                continue;
            };
            if !self.is_trait(trait_sym) {
                continue;
            }
            let Some(&target) = trait_term.arguments.first() else {
                continue;
            };
            let impl_params = self.mir.symbol_generics[index].clone();
            let bounds = self.collect_param_trait_bounds(&impl_params);
            self.trait_impl_slots.push(TraitImplSlot::Explicit {
                trait_sym,
                target,
                impl_params,
                bounds,
            });
        }

        // 3. Auto-impl trait slots.
        for record in &self.mir.auto_impls {
            self.trait_impl_slots.push(TraitImplSlot::AutoImpl {
                trait_sym: record.trait_symbol,
                target_sym: record.target_symbol,
            });
        }

        // 4. Inherent impl slots.
        for index in 0..self.mir.symbols.len() {
            if self.mir.symbols[index].kind != SymbolKind::Declaration(BindingKind::InherentImpl) {
                continue;
            }
            let Some(&decl) = self.mir.symbols[index].declarations.first() else {
                continue;
            };
            let Some(impl_module) = self.mir.symbols[index].module else {
                continue;
            };
            let target = self.mir.symbol_types[index];
            let Some(owner_pkg) = self.slot_type_owner_package(target).map(str::to_owned) else {
                continue;
            };
            let impl_pkg = self.package_of(impl_module).to_owned();
            if owner_pkg != impl_pkg {
                continue;
            }
            let impl_params = self.mir.symbol_generics[index].clone();
            if impl_params
                .iter()
                .any(|&p| !self.slot_occurs_param(p, target))
            {
                continue;
            }
            let bounds = self.collect_param_trait_bounds(&impl_params);
            let Some(block) = self.child(decl, Role::Value) else {
                continue;
            };
            let mut members = Vec::new();
            for edge in &self.mir.hir[block.index()].children {
                if !matches!(edge.role, Role::PublicMember | Role::PrivateMember) {
                    continue;
                }
                let member_node = edge.node;
                let Some(member_sym) = self.mir.hir_symbols[member_node.index()] else {
                    continue;
                };
                let name = self.mir.symbols[member_sym.index()].name.clone();
                let is_pub = edge.role == Role::PublicMember;
                let method_params: Vec<SymbolId> = self.mir.hir[member_node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::TypeParameter)
                    .filter_map(|e| self.mir.hir_symbols[e.node.index()])
                    .collect();
                let fn_slot = self.mir.symbol_types[member_sym.index()];
                let is_receiver_method = self.term(fn_slot).is_some_and(|ty| {
                    ty.constructor == TypeConstructor::Function
                        && ty.arguments.len() >= 2
                        && self.slots_definitionally_equal(ty.arguments[0], target)
                });
                self.mir.inherent_member_symbols.insert(member_sym);
                self.inherent_member_impl_param_count
                    .insert(member_sym, (impl_params.len(), name.clone()));
                members.push(InherentMemberSlot {
                    name,
                    symbol: member_sym,
                    is_pub,
                    method_params,
                    is_receiver_method,
                    fn_slot,
                });
            }
            self.inherent_impl_slots.push(InherentImplSlot {
                module: impl_module,
                target,
                impl_params,
                bounds,
                members,
            });
        }
    }

    pub(super) fn match_slot_pattern(
        &self,
        pattern: TypeSlotId,
        actual: TypeSlotId,
        pattern_params: &[SymbolId],
        bindings: &mut BTreeMap<SymbolId, TypeSlotId>,
    ) -> MatchOutcome {
        let Some(pterm) = self.term(pattern) else {
            return MatchOutcome::Deferred;
        };
        if let TypeConstructor::Parameter(param) = pterm.constructor
            && pattern_params.contains(&param)
        {
            if let Some(&existing) = bindings.get(&param) {
                if self.term(existing).is_none() || self.term(actual).is_none() {
                    return MatchOutcome::Deferred;
                }
                return if self.slots_definitionally_equal(existing, actual) {
                    MatchOutcome::Matched
                } else {
                    MatchOutcome::NoMatch
                };
            }
            bindings.insert(param, actual);
            return MatchOutcome::Matched;
        }
        let Some(aterm) = self.term(actual) else {
            return MatchOutcome::Deferred;
        };
        if pterm.constructor == TypeConstructor::Array
            && aterm.constructor == TypeConstructor::ArrayLiteral
        {
            if aterm.arguments.is_empty() {
                return MatchOutcome::Deferred;
            }
            let pa = pterm.arguments[0];
            let mut deferred = false;
            for &aa in &aterm.arguments {
                match self.match_slot_pattern(pa, aa, pattern_params, bindings) {
                    MatchOutcome::Matched => {}
                    MatchOutcome::Deferred => deferred = true,
                    MatchOutcome::NoMatch => return MatchOutcome::NoMatch,
                }
            }
            return if deferred {
                MatchOutcome::Deferred
            } else {
                MatchOutcome::Matched
            };
        }
        if normalize_match_constructor(&pterm.constructor)
            != normalize_match_constructor(&aterm.constructor)
            || pterm.arguments.len() != aterm.arguments.len()
        {
            return MatchOutcome::NoMatch;
        }
        let mut deferred = false;
        for (&pa, &aa) in pterm.arguments.iter().zip(aterm.arguments.iter()) {
            match self.match_slot_pattern(pa, aa, pattern_params, bindings) {
                MatchOutcome::Matched => {}
                MatchOutcome::Deferred => deferred = true,
                MatchOutcome::NoMatch => return MatchOutcome::NoMatch,
            }
        }
        if deferred {
            MatchOutcome::Deferred
        } else {
            MatchOutcome::Matched
        }
    }

    pub(super) fn trait_satisfied_slot(
        &self,
        trait_sym: SymbolId,
        receiver: TypeSlotId,
        depth: usize,
    ) -> MatchOutcome {
        if depth > 8 {
            return MatchOutcome::NoMatch;
        }
        let Some(rterm) = self.term(receiver) else {
            return MatchOutcome::Deferred;
        };
        if let TypeConstructor::Parameter(param) = rterm.constructor {
            for &decl in &self.mir.symbols[param.index()].declarations {
                for bound in self.children(decl, Role::Bound) {
                    if self.bound_trait_symbol(bound.ty()) == Some(trait_sym) {
                        return MatchOutcome::Matched;
                    }
                }
            }
        }
        let mut deferred = false;
        for slot in &self.trait_impl_slots {
            match slot {
                TraitImplSlot::AutoImpl {
                    trait_sym: t,
                    target_sym,
                } => {
                    if *t == trait_sym
                        && rterm.constructor == TypeConstructor::Nominal(*target_sym)
                    {
                        return MatchOutcome::Matched;
                    }
                }
                TraitImplSlot::Explicit {
                    trait_sym: t,
                    target,
                    impl_params,
                    bounds,
                } => {
                    if *t != trait_sym {
                        continue;
                    }
                    let mut bindings = BTreeMap::new();
                    match self.match_slot_pattern(*target, receiver, impl_params, &mut bindings) {
                        MatchOutcome::NoMatch => continue,
                        MatchOutcome::Deferred => {
                            deferred = true;
                            continue;
                        }
                        MatchOutcome::Matched => {}
                    }
                    let mut all_ok = true;
                    let mut sub_deferred = false;
                    for &(bp, bt) in bounds {
                        let Some(&bound_target) = bindings.get(&bp) else {
                            all_ok = false;
                            break;
                        };
                        match self.trait_satisfied_slot(bt, bound_target, depth + 1) {
                            MatchOutcome::Matched => {}
                            MatchOutcome::Deferred => {
                                sub_deferred = true;
                                all_ok = false;
                            }
                            MatchOutcome::NoMatch => {
                                all_ok = false;
                                break;
                            }
                        }
                    }
                    if all_ok && !sub_deferred {
                        return MatchOutcome::Matched;
                    }
                    if sub_deferred {
                        deferred = true;
                    }
                }
            }
        }
        if deferred {
            MatchOutcome::Deferred
        } else {
            MatchOutcome::NoMatch
        }
    }

    pub(super) fn in_scope_traits(&self, node: HirId) -> Vec<SymbolId> {
        let mut traits = Vec::new();
        let mut seen = BTreeSet::new();
        let mut scope = self.mir.hir_scopes[node.index()];
        while let Some(scope_id) = scope {
            let sc = &self.mir.scopes[scope_id.index()];
            for binding in &sc.bindings {
                let sym = self.canonical_symbol(binding.symbol);
                if self.is_trait(sym) && seen.insert(sym) {
                    traits.push(sym);
                }
            }
            for &open_import_idx in &sc.open_imports {
                if let Some(import) = self.mir.imports.get(open_import_idx)
                    && let ModuleTarget::Bound(open_mod) = import.target
                    && let Some(exports) = self.mir.exports.get(open_mod.index())
                {
                    for &exp in exports {
                        let sym = self.canonical_symbol(exp);
                        if self.is_trait(sym) && seen.insert(sym) {
                            traits.push(sym);
                        }
                    }
                }
            }
            scope = sc.parent;
        }
        traits
    }
}
