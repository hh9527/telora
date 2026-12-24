use super::*;
use std::collections::BTreeMap;

type Canonical = BTreeMap<(TypeConstructor, Vec<TypeId>), TypeId>;
mod queue;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CodecBridge {
    Display,
    FromStr,
}

impl Solver<'_> {
    pub(in crate::type_resolve::evidence) fn impl_head_key(
        &self,
        trait_type: TypeId,
    ) -> Option<(SymbolId, Option<TypeConstructor>)> {
        let ty = &self.mir.types[trait_type.index()];
        let TypeConstructor::Nominal(trait_symbol) = ty.constructor else {
            return None;
        };
        let head = match ty.arguments.first() {
            Some(&arg0) => {
                let ctor = &self.mir.types[arg0.index()].constructor;
                if matches!(ctor, TypeConstructor::Parameter(_)) {
                    None
                } else {
                    Some(ctor.clone())
                }
            }
            None => None,
        };
        Some((trait_symbol, head))
    }

    pub(super) fn is_trait(&self, symbol: SymbolId) -> bool {
        self.mir.symbols[symbol.index()].kind == SymbolKind::Declaration(BindingKind::Trait)
    }

    fn collect_implementations(&mut self) {
        for index in 0..self.mir.symbols.len() {
            if self.mir.symbols[index].kind != SymbolKind::Declaration(BindingKind::Impl) {
                continue;
            }
            let Some(trait_type) = self.known(self.mir.symbol_types[index]) else {
                continue;
            };
            let valid = matches!(self.mir.types[trait_type.index()].constructor, TypeConstructor::Nominal(symbol) if self.is_trait(symbol));
            if !valid {
                let declaration = self.mir.symbols[index].declarations[0];
                self.mir.diagnostics.push(Diagnostic::error(
                    "impl target must be a trait application",
                    self.mir.hir[declaration.index()].location,
                ));
                continue;
            }
            let mut requirements = vec![];
            for &parameter in &self.mir.symbol_generics[index] {
                for &declaration in &self.mir.symbols[parameter.index()].declarations {
                    for bound in self.children(declaration, Role::Bound) {
                        if let Some(bound) = self.known(bound.ty()) {
                            requirements.push((parameter, bound));
                        }
                    }
                }
            }
            let compiler_fallback =
                self.compiler_codec_fallback(SymbolId(index as u32), trait_type, &requirements)
                    || self.is_auto_impl_default_blanket(
                        SymbolId(index as u32),
                        trait_type,
                        &requirements,
                    );
            self.mir.trait_implementations.push(TraitImplementation {
                symbol: SymbolId(index as u32),
                trait_type,
                requirements,
                compiler_fallback,
                auto_impl: None,
            });
        }
        self.inject_auto_impl_implementations();
        if self.mir.type_layouts.len() < self.mir.types.len() {
            self.materialize_layouts();
        }
        let mut concrete_seen: BTreeMap<(u8, SymbolId, TypeConstructor), Vec<usize>> =
            BTreeMap::new();
        let mut wildcard_seen: BTreeMap<(u8, SymbolId), Vec<usize>> = BTreeMap::new();
        let mut all_seen: BTreeMap<(u8, SymbolId), Vec<usize>> = BTreeMap::new();
        let mut candidates = Vec::new();
        for (index, implementation) in self.mir.trait_implementations.iter().enumerate() {
            let rank = self.fallback_rank(implementation);
            let head = self.impl_head_key(implementation.trait_type);
            candidates.clear();
            match &head {
                Some((trait_sym, Some(arg0_ctor))) => {
                    if let Some(bucket) = concrete_seen.get(&(rank, *trait_sym, arg0_ctor.clone()))
                    {
                        candidates.extend_from_slice(bucket);
                    }
                    if let Some(bucket) = wildcard_seen.get(&(rank, *trait_sym)) {
                        candidates.extend_from_slice(bucket);
                    }
                    candidates.sort_unstable();
                }
                Some((trait_sym, None)) => {
                    if let Some(bucket) = all_seen.get(&(rank, *trait_sym)) {
                        candidates.extend_from_slice(bucket);
                    }
                }
                None => {
                    candidates.extend(0..index);
                }
            }
            for &other_index in &candidates {
                let other = &self.mir.trait_implementations[other_index];
                if self.fallback_rank(other) == rank
                    && self.overlapping_patterns(implementation.trait_type, other.trait_type)
                {
                    let here = self.mir.symbols[implementation.symbol.index()].declarations[0];
                    let previous = self.mir.symbols[other.symbol.index()].declarations[0];
                    let format_impl = |item: &TraitImplementation| -> String {
                        if item.auto_impl.is_some() {
                            format!("{} (auto-impl)", self.diagnostic_resolved_type(item.trait_type))
                        } else {
                            self.diagnostic_type(self.mir.symbol_types[item.symbol.index()])
                        }
                    };
                    self.mir.diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "overlapping trait implementations: {} and {}",
                                format_impl(implementation),
                                format_impl(other)
                            ),
                            self.mir.hir[here.index()].location,
                        )
                        .with_secondary(
                            "other implementation",
                            self.mir.hir[previous.index()].location,
                        ),
                    );
                }
            }
            if let Some((trait_sym, arg0_ctor)) = head {
                all_seen.entry((rank, trait_sym)).or_default().push(index);
                match arg0_ctor {
                    Some(ctor) => concrete_seen
                        .entry((rank, trait_sym, ctor))
                        .or_default()
                        .push(index),
                    None => wildcard_seen
                        .entry((rank, trait_sym))
                        .or_default()
                        .push(index),
                }
            }
        }
        self.collect_trait_receiver_flags();
        self.check_trait_impl_orphans();
        self.collect_inherent_implementations();
    }

    pub(super) fn package_of(&self, module: ModuleId) -> &str {
        self.mir.modules[module.index()]
            .name
            .split('/')
            .next()
            .unwrap_or("")
    }

    pub(super) fn type_owner_package(&self, ty: TypeId) -> Option<&str> {
        match &self.mir.types[ty.index()].constructor {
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
            | TypeConstructor::Dict
            | TypeConstructor::Option
            | TypeConstructor::Result
            | TypeConstructor::FoldControl => Some("std"),
            _ => None,
        }
    }

    /// Strict definitional equality over resolved types: no unification or
    /// substitution of rigid parameters.
    pub(super) fn types_definitionally_equal(&self, a: TypeId, b: TypeId) -> bool {
        if a == b {
            return true;
        }
        let ta = &self.mir.types[a.index()];
        let tb = &self.mir.types[b.index()];
        if ta.constructor != tb.constructor || ta.arguments.len() != tb.arguments.len() {
            return false;
        }
        ta.arguments
            .iter()
            .copied()
            .zip(tb.arguments.iter().copied())
            .all(|(x, y)| self.types_definitionally_equal(x, y))
    }

    fn is_receiver_fn(&self, fn_ty: TypeId, self_ty: TypeId) -> bool {
        let ty = &self.mir.types[fn_ty.index()];
        ty.constructor == TypeConstructor::Function
            && ty.arguments.len() >= 2
            && self.types_definitionally_equal(ty.arguments[0], self_ty)
    }

    fn collect_trait_receiver_flags(&mut self) {
        self.mir.trait_member_is_receiver.clear();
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
                let Some(fn_slot) = payload else {
                    self.mir
                        .trait_member_is_receiver
                        .insert((symbol, name), false);
                    continue;
                };
                let Some(fn_ty) = self.known(fn_slot) else {
                    continue;
                };
                let ty = &self.mir.types[fn_ty.index()];
                let is_recv = ty.constructor == TypeConstructor::Function
                    && ty.arguments.len() >= 2
                    && self.mir.types[ty.arguments[0].index()].constructor
                        == TypeConstructor::Parameter(self_param);
                self.mir
                    .trait_member_is_receiver
                    .insert((symbol, name), is_recv);
            }
        }
    }

    fn check_trait_impl_orphans(&mut self) {
        let mut diagnostics = Vec::new();
        for implementation in &self.mir.trait_implementations {
            if implementation.auto_impl.is_some() {
                continue;
            }
            let Some(impl_module) = self.mir.symbols[implementation.symbol.index()].module else {
                continue;
            };
            let impl_pkg = self.package_of(impl_module);
            let trait_ty = &self.mir.types[implementation.trait_type.index()];
            let TypeConstructor::Nominal(trait_sym) = trait_ty.constructor else {
                continue;
            };
            let trait_pkg = self.mir.symbols[trait_sym.index()]
                .module
                .map(|m| self.package_of(m));
            let target_pkg = trait_ty
                .arguments
                .first()
                .and_then(|&arg0| self.type_owner_package(arg0));
            if trait_pkg != Some(impl_pkg) && target_pkg != Some(impl_pkg) {
                let decl = self.mir.symbols[implementation.symbol.index()].declarations[0];
                diagnostics.push(Diagnostic::error(
                    format!(
                        "orphan trait impl: neither trait nor target type belongs to package `{impl_pkg}`"
                    ),
                    self.mir.hir[decl.index()].location,
                ));
            }
        }
        self.mir.diagnostics.extend(diagnostics);
    }

    fn collect_inherent_implementations(&mut self) {
        self.mir.inherent_implementations.clear();
        let mut collected = Vec::new();
        for index in 0..self.mir.symbols.len() {
            if self.mir.symbols[index].kind != SymbolKind::Declaration(BindingKind::InherentImpl) {
                continue;
            }
            let impl_sym = SymbolId(index as u32);
            let Some(&decl) = self.mir.symbols[index].declarations.first() else {
                continue;
            };
            let Some(impl_module) = self.mir.symbols[index].module else {
                continue;
            };
            let Some(target_type) = self.known(self.mir.symbol_types[index]) else {
                continue;
            };
            let Some(owner_pkg) = self.type_owner_package(target_type).map(str::to_owned) else {
                self.mir.diagnostics.push(Diagnostic::error(
                    "inherent impl target must be a concrete nominal or built-in type",
                    self.mir.hir[decl.index()].location,
                ));
                continue;
            };
            let impl_pkg = self.package_of(impl_module).to_owned();
            if owner_pkg != impl_pkg {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!(
                        "orphan inherent impl: cannot define inherent impl for type from package `{owner_pkg}` in package `{impl_pkg}`"
                    ),
                    self.mir.hir[decl.index()].location,
                ));
                continue;
            }
            let impl_params = self.mir.symbol_generics[index].clone();
            let mut requirements = Vec::new();
            let mut unconstrained = false;
            for &parameter in &impl_params {
                if !self.pattern_occurs(parameter, target_type, &BTreeMap::new()) {
                    unconstrained = true;
                    let param_name = self.mir.symbols[parameter.index()].name.clone();
                    let loc = self.mir.symbols[parameter.index()]
                        .declarations
                        .first()
                        .map_or(self.mir.hir[decl.index()].location, |d| {
                            self.mir.hir[d.index()].location
                        });
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!(
                            "unconstrained type parameter `{param_name}` in inherent impl (every impl type parameter must appear in the target type)"
                        ),
                        loc,
                    ));
                }
                for &param_decl in &self.mir.symbols[parameter.index()].declarations {
                    for bound in self.children(param_decl, Role::Bound) {
                        if let Some(bound) = self.known(bound.ty()) {
                            requirements.push((parameter, bound));
                        }
                    }
                }
            }
            if unconstrained {
                continue;
            }
            let enum_variants: Vec<String> = match &self.mir.types[target_type.index()].constructor
            {
                TypeConstructor::Nominal(sym) => self.nominal_index[sym.index()]
                    .map(|idx| &self.mir.type_definitions[idx])
                    .filter(|def| def.operation == TypeOperation::Enum)
                    .map(|def| def.members.iter().map(|m| m.name.clone()).collect())
                    .unwrap_or_default(),
                TypeConstructor::Bool => vec!["False".into(), "True".into()],
                TypeConstructor::Option => vec!["None".into(), "Some".into()],
                TypeConstructor::Result => vec!["Err".into(), "Ok".into()],
                TypeConstructor::FoldControl => vec!["Break".into(), "Continue".into()],
                _ => vec![],
            };
            let Some(block) = self.child(decl, Role::Value) else {
                continue;
            };
            let mut members = Vec::new();
            for edge in self.mir.hir[block.index()].children.clone() {
                if !matches!(edge.role, Role::PublicMember | Role::PrivateMember) {
                    continue;
                }
                let member_node = edge.node;
                let Some(member_sym) = self.mir.hir_symbols[member_node.index()] else {
                    continue;
                };
                let name = self.mir.symbols[member_sym.index()].name.clone();
                if enum_variants.iter().any(|v| v == &name) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!(
                            "inherent impl member `{name}` conflicts with enum variant `{name}`"
                        ),
                        self.mir.hir[member_node.index()].location,
                    ));
                    continue;
                }
                let is_pub = edge.role == Role::PublicMember;
                let is_native = matches!(
                    self.mir.hir[member_node.index()].kind,
                    HirKind::Binding {
                        kind: BindingKind::Native,
                        ..
                    }
                );
                let method_params: Vec<SymbolId> = self
                    .children(member_node, Role::TypeParameter)
                    .into_iter()
                    .filter_map(|p| self.mir.hir_symbols[p.index()])
                    .collect();
                let is_receiver_method = self
                    .known(self.mir.symbol_types[member_sym.index()])
                    .is_some_and(|fn_ty| self.is_receiver_fn(fn_ty, target_type));
                members.push(InherentMember {
                    name,
                    symbol: member_sym,
                    node: member_node,
                    is_pub,
                    is_native,
                    method_params,
                    is_receiver_method,
                });
            }
            collected.push(InherentImplementation {
                symbol: impl_sym,
                module: impl_module,
                target_type,
                impl_params,
                requirements,
                members,
            });
        }
        // Check overlapping inherent impls for duplicate member names (no specialization override).
        for i in 0..collected.len() {
            for j in (i + 1)..collected.len() {
                if !self.overlapping_patterns(collected[i].target_type, collected[j].target_type)
                {
                    continue;
                }
                for ma in &collected[i].members {
                    if let Some(mb) = collected[j].members.iter().find(|mb| mb.name == ma.name) {
                        self.mir.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "overlapping inherent impls both define member `{}`",
                                    ma.name
                                ),
                                self.mir.hir[mb.node.index()].location,
                            )
                            .with_secondary(
                                "other definition",
                                self.mir.hir[ma.node.index()].location,
                            ),
                        );
                    }
                }
            }
        }
        self.mir.inherent_implementations = collected;
    }

    pub(super) fn prove_bounds(&mut self) {
        self.collect_implementations();
        for index in 0..self.mir.hir.len() {
            if !matches!(self.mir.hir[index].kind, HirKind::TypeParameter) {
                continue;
            }
            let mut seen = BTreeMap::new();
            for bound in self.children(HirId(index as u32), Role::Bound) {
                if let Some(ty) = self.known(bound.ty())
                    && let Some(previous) = seen.insert(ty, bound)
                {
                    self.mir.diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "duplicate generic bound {}",
                                self.diagnostic_bound(bound.ty())
                            ),
                            self.mir.hir[bound.index()].location,
                        )
                        .with_secondary("previous bound", self.mir.hir[previous.index()].location),
                    );
                }
            }
        }
        let mut canonical = self
            .mir
            .types
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    (t.constructor.clone(), t.arguments.clone()),
                    TypeId(i as u32),
                )
            })
            .collect::<Canonical>();
        let requirements = self
            .mir
            .bound_requirements
            .iter()
            .map(|r| self.known(r.subject).zip(self.known(r.bound)))
            .collect::<Vec<_>>();
        let roots = requirements
            .into_iter()
            .map(|types| types.map(|(subject, bound)| self.request_evidence(subject, bound)))
            .collect::<Vec<_>>();
        self.solve_pending_evidence(&mut canonical, None);
        for (index, root) in roots.into_iter().enumerate() {
            let state = root.map_or(BoundState::Unresolved, |root| self.mir.evidence[root].state);
            self.mir.bound_requirements[index].state = state;
            self.mir.bound_requirements[index].evidence = root;
            let reference = self.mir.bound_requirements[index].reference;
            match self.mir.member_selections[reference.index()] {
                Some(MemberSelection::TraitMember { index, .. }) => {
                    self.mir.member_selections[reference.index()] =
                        Some(MemberSelection::TraitMember {
                            index,
                            implementation: root.and_then(|root| {
                                if self.mir.evidence[root].auto_impl.is_some() {
                                    None
                                } else {
                                    self.mir.evidence[root].implementation
                                }
                            }),
                        });
                }
                Some(MemberSelection::TraitMethod { index, .. }) => {
                    self.mir.member_selections[reference.index()] =
                        Some(MemberSelection::TraitMethod {
                            index,
                            implementation: root.and_then(|root| {
                                if self.mir.evidence[root].auto_impl.is_some() {
                                    None
                                } else {
                                    self.mir.evidence[root].implementation
                                }
                            }),
                        });
                }
                _ => {}
            }
            if matches!(
                state,
                BoundState::Rejected | BoundState::Unresolved | BoundState::Ambiguous
            ) && !self.expansion_exhausted
            {
                let requirement = &self.mir.bound_requirements[index];
                let subject = self.diagnostic_type(requirement.subject);
                let bound = self.diagnostic_bound(requirement.bound);
                let message = match state {
                    BoundState::Rejected => {
                        format!("{subject} does not implement {bound}: no static evidence")
                    }
                    BoundState::Unresolved => {
                        format!("cannot establish {bound} for {subject}: unresolved type evidence")
                    }
                    BoundState::Ambiguous => {
                        format!("{subject} has overlapping implementations of {bound}")
                    }
                    _ => unreachable!(),
                };
                let node = requirement.reference;
                self.mir.diagnostics.push(Diagnostic::error(
                    message,
                    self.mir.hir[node.index()].location,
                ));
            }
        }
    }

    /// Exact substitution of already resolved IDs during static evidence
    /// elaboration. No fresh inference variable or value evaluation is involved.
    pub(super) fn substitute_resolved(
        &mut self,
        ty: TypeId,
        substitutions: &BTreeMap<SymbolId, TypeId>,
        canonical: &mut Canonical,
    ) -> TypeId {
        self.mir
            .substitute_resolved_type(ty, substitutions, canonical)
    }

    pub(super) fn contains_parameter(&self, ty: TypeId) -> bool {
        let mut pending = vec![(ty, None)];
        let mut seen = BTreeSet::new();
        while let Some((ty, binder)) = pending.pop() {
            if !seen.insert((ty, binder)) {
                continue;
            }
            let ty = &self.mir.types[ty.index()];
            let binder = match ty.constructor {
                TypeConstructor::Parameter(_) => return true,
                TypeConstructor::Bound(index) => {
                    if binder.is_none_or(|count| index >= count) {
                        return true;
                    }
                    continue;
                }
                TypeConstructor::Quantified(count) => Some(count),
                _ => binder,
            };
            pending.extend(ty.arguments.iter().map(|&child| (child, binder)));
        }
        false
    }

    fn concrete_implementation(&self, implementation: &TraitImplementation) -> bool {
        !self.contains_parameter(implementation.trait_type)
    }

    pub(super) fn compiler_codec_bridge(
        &self,
        implementation: &TraitImplementation,
    ) -> Option<CodecBridge> {
        let module = self.mir.symbols[implementation.symbol.index()].module?;
        if self.mir.modules[module.index()]
            .native
            .as_ref()
            .map(|native| native.id)
            != Some(13)
        {
            return None;
        }
        let ty = &self.mir.types[implementation.trait_type.index()];
        let TypeConstructor::Nominal(trait_symbol) = ty.constructor else {
            return None;
        };
        if ty.arguments.len() != 1
            || !matches!(
                self.mir.types[ty.arguments[0].index()].constructor,
                TypeConstructor::Parameter(_)
            )
            || implementation.requirements.len() != 1
        {
            return None;
        }
        let req_meta = self.meta_type(implementation.requirements[0].1)?;
        let TypeConstructor::Nominal(req_trait) = self.mir.types[req_meta.index()].constructor
        else {
            return None;
        };
        let req_module = self.mir.symbols[req_trait.index()]
            .module
            .and_then(|m| self.mir.modules[m.index()].native.as_ref().map(|n| n.id));
        match (
            self.mir.symbols[trait_symbol.index()].name.as_str(),
            req_module,
            self.mir.symbols[req_trait.index()].name.as_str(),
        ) {
            ("Encode", Some(20), "Display") => Some(CodecBridge::Display),
            ("Decode", Some(27), "FromStr") => Some(CodecBridge::FromStr),
            _ => None,
        }
    }

    pub(super) fn compiler_regex_parse_bridge(
        &self,
        implementation: &TraitImplementation,
    ) -> bool {
        if !implementation.requirements.is_empty() {
            return false;
        }
        let Some(module) = self.mir.symbols[implementation.symbol.index()].module else {
            return false;
        };
        if self.mir.modules[module.index()]
            .native
            .as_ref()
            .map(|native| native.id)
            != Some(19)
        {
            return false;
        }
        let ty = &self.mir.types[implementation.trait_type.index()];
        let TypeConstructor::Nominal(trait_symbol) = ty.constructor else {
            return false;
        };
        self.mir.symbols[trait_symbol.index()].name == "FromStr"
            && ty.arguments.len() == 1
            && matches!(
                self.mir.types[ty.arguments[0].index()].constructor,
                TypeConstructor::Parameter(_)
            )
    }

    fn compiler_codec_fallback(
        &self,
        symbol: SymbolId,
        trait_type: TypeId,
        requirements: &[(SymbolId, TypeId)],
    ) -> bool {
        if !requirements.is_empty() {
            return false;
        }
        let Some(module) = self.mir.symbols[symbol.index()].module else {
            return false;
        };
        if self.mir.modules[module.index()]
            .native
            .as_ref()
            .map(|native| native.id)
            != Some(13)
        {
            return false;
        }
        let ty = &self.mir.types[trait_type.index()];
        let TypeConstructor::Nominal(trait_symbol) = ty.constructor else {
            return false;
        };
        matches!(
            self.mir.symbols[trait_symbol.index()].name.as_str(),
            "Encode" | "Decode"
        ) && ty.arguments.len() == 1
            && matches!(
                self.mir.types[ty.arguments[0].index()].constructor,
                TypeConstructor::Parameter(_)
            )
    }

    fn is_auto_impl_default_blanket(
        &self,
        impl_symbol: SymbolId,
        trait_type: TypeId,
        requirements: &[(SymbolId, TypeId)],
    ) -> bool {
        if !requirements.is_empty() {
            return false;
        }
        let ty = &self.mir.types[trait_type.index()];
        let TypeConstructor::Nominal(trait_symbol) = ty.constructor else {
            return false;
        };
        if ty.arguments.len() != 1
            || !matches!(
                self.mir.types[ty.arguments[0].index()].constructor,
                TypeConstructor::Parameter(_)
            )
        {
            return false;
        }
        let trait_module = self.mir.symbols[trait_symbol.index()].module;
        let impl_module = self.mir.symbols[impl_symbol.index()].module;
        trait_module.is_some()
            && trait_module == impl_module
            && self
                .mir
                .auto_impl_traits
                .iter()
                .any(|spec| spec.trait_symbol == trait_symbol)
    }

    fn fallback_rank(&self, implementation: &TraitImplementation) -> u8 {
        if implementation.compiler_fallback {
            0
        } else if self.compiler_codec_bridge(implementation).is_some()
            || self.compiler_regex_parse_bridge(implementation)
        {
            1
        } else {
            2
        }
    }

    fn pattern_root(&self, mut ty: TypeId, substitutions: &BTreeMap<SymbolId, TypeId>) -> TypeId {
        while let TypeConstructor::Parameter(parameter) = self.mir.types[ty.index()].constructor {
            let Some(&next) = substitutions.get(&parameter) else {
                break;
            };
            ty = next;
        }
        ty
    }

    fn pattern_occurs(
        &self,
        parameter: SymbolId,
        ty: TypeId,
        substitutions: &BTreeMap<SymbolId, TypeId>,
    ) -> bool {
        let mut pending = vec![ty];
        let mut seen = BTreeSet::new();
        while let Some(ty) = pending.pop() {
            let ty = self.pattern_root(ty, substitutions);
            if !seen.insert(ty) {
                continue;
            }
            let ty = &self.mir.types[ty.index()];
            if ty.constructor == TypeConstructor::Parameter(parameter) {
                return true;
            }
            pending.extend(ty.arguments.iter().copied());
        }
        false
    }

    /// Pure overlap predicate over two declaration skeletons. This scratch
    /// substitution never touches the inference graph or its solved evidence.
    fn overlapping_patterns(&self, left: TypeId, right: TypeId) -> bool {
        let mut substitutions = BTreeMap::new();
        let mut pending = vec![(left, right)];
        while let Some((left, right)) = pending.pop() {
            let left = self.pattern_root(left, &substitutions);
            let right = self.pattern_root(right, &substitutions);
            if left == right {
                continue;
            }
            let a = &self.mir.types[left.index()];
            let b = &self.mir.types[right.index()];
            let binding = match (&a.constructor, &b.constructor) {
                (TypeConstructor::Parameter(p), _) => Some((*p, right)),
                (_, TypeConstructor::Parameter(p)) => Some((*p, left)),
                _ => None,
            };
            if let Some((parameter, ty)) = binding {
                if self.pattern_occurs(parameter, ty, &substitutions) {
                    return false;
                }
                substitutions.insert(parameter, ty);
            } else {
                if a.constructor != b.constructor || a.arguments.len() != b.arguments.len() {
                    return false;
                }
                pending.extend(a.arguments.iter().copied().zip(b.arguments.iter().copied()));
            }
        }
        true
    }
}
