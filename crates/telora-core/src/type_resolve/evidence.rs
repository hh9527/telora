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
            if let Some(MemberSelection::TraitMember { index, .. }) =
                self.mir.member_selections[reference.index()]
            {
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
