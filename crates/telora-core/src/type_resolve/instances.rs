//! Close generic declaration instances while the static pass still owns MIR.
//! This substitutes solved IDs; it neither re-resolves symbols nor evaluates
//! source code. Codegen receives the completed per-instance node type table.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

type Key = (SymbolId, Vec<(SymbolId, TypeId)>);
type Canonical = BTreeMap<(TypeConstructor, Vec<TypeId>), TypeId>;

impl Solver<'_> {
    pub(super) fn materialize_instances(&mut self) {
        // Only lexical enclosing binders belong to a local instance's context.
        // A caller/alias's own binders must not create duplicate target instances.
        let mut parents = vec![None; self.mir.hir.len()];
        for (index, node) in self.mir.hir.iter().enumerate() {
            for edge in &node.children {
                parents[edge.node.index()] = Some(HirId(index as u32));
            }
        }
        let enclosing_parameters = self
            .mir
            .symbols
            .iter()
            .map(|symbol| {
                let mut parameters = vec![];
                let mut parent = symbol
                    .declarations
                    .last()
                    .and_then(|node| parents[node.index()]);
                while let Some(node) = parent {
                    if let Some(owner) = self.mir.hir_symbols[node.index()] {
                        for &parameter in &self.mir.symbol_generics[owner.index()] {
                            if !parameters.contains(&parameter) {
                                parameters.push(parameter);
                            }
                        }
                    }
                    parent = parents[node.index()];
                }
                parameters
            })
            .collect::<Vec<_>>();
        self.mir.generic_references.resize(self.mir.hir.len(), None);
        let mut canonical: Canonical = self
            .mir
            .types
            .iter()
            .enumerate()
            .map(|(i, ty)| {
                (
                    (ty.constructor.clone(), ty.arguments.clone()),
                    TypeId(i as u32),
                )
            })
            .collect();
        let mut indices = BTreeMap::<Key, GenericInstanceId>::new();
        self.mir
            .implementation_instances
            .resize(self.mir.hir.len(), None);
        for index in 0..self.mir.evidence.len() {
            let evidence = &self.mir.evidence[index];
            if evidence.auto_impl.is_some() {
                continue;
            }
            let Some(symbol) = evidence.implementation else {
                continue;
            };
            if self.mir.symbol_generics[symbol.index()].is_empty() {
                continue;
            }
            let key = (symbol, evidence.arguments.clone());
            let instance = self.admit_instance(key, &mut indices, &mut canonical);
            self.mir.evidence[index].instance = instance;
        }
        for index in 0..self.mir.bound_requirements.len() {
            let requirement = &self.mir.bound_requirements[index];
            let reference = requirement.reference;
            if !matches!(
                self.mir.member_selections[reference.index()],
                Some(MemberSelection::TraitMember { .. } | MemberSelection::TraitMethod { .. })
            ) {
                continue;
            }
            let Some(evidence) = requirement.evidence.map(|id| &self.mir.evidence[id]) else {
                continue;
            };
            self.mir.implementation_instances[reference.index()] = evidence.instance;
        }
        for index in 0..self.mir.hir.len() {
            if let Some(key) = self.instance_key(
                HirId(index as u32),
                &BTreeMap::new(),
                &enclosing_parameters,
                &mut canonical,
            ) {
                self.mir.generic_references[index] = self
                    .admit_instance(key, &mut indices, &mut canonical)
                    .map(GenericReference::Instance);
            }
        }
        let mut requirements = vec![vec![]; self.mir.hir.len()];
        for requirement in &self.mir.bound_requirements {
            if let Some(evidence) = requirement.evidence {
                requirements[requirement.reference.index()].push(evidence);
            }
        }
        let mut next = 0;
        let mut next_type = 0;
        let mut check_templates = BTreeMap::<SymbolId, Vec<ConstructionCheck>>::new();
        let mut regex_parser_templates = BTreeMap::<SymbolId, Vec<RegexParseBinding>>::new();
        for binding in &self.mir.regex_parsers {
            if !binding.concrete
                && let TypeConstructor::Nominal(symbol) =
                    self.mir.types[binding.owner.index()].constructor
            {
                regex_parser_templates
                    .entry(symbol)
                    .or_default()
                    .push(binding.clone());
            }
        }
        for check in &self.mir.construction_checks {
            if !check.concrete {
                if let TypeConstructor::Nominal(symbol) =
                    self.mir.types[check.owner.index()].constructor
                {
                    check_templates
                        .entry(symbol)
                        .or_default()
                        .push(check.clone());
                }
            }
        }
        loop {
            if !self.check_type_expansion(None) {
                return;
            }
            // Applied member skeletons can discover decorated types that do not
            // occur directly in source references (e.g. Envelope(Int).item).
            let previous_types = self.mir.types.len();
            self.materialize_layouts();
            if self.mir.type_layouts.len() != self.mir.types.len() {
                return;
            }
            for index in previous_types..self.mir.types.len() {
                let ty = &self.mir.types[index];
                canonical.insert(
                    (ty.constructor.clone(), ty.arguments.clone()),
                    TypeId(index as u32),
                );
            }
            while next_type < self.mir.types.len() {
                if !self.check_type_expansion(None) {
                    return;
                }
                let owner = TypeId(next_type as u32);
                next_type += 1;
                let TypeConstructor::Nominal(symbol) = self.mir.types[owner.index()].constructor
                else {
                    continue;
                };
                if !check_templates.contains_key(&symbol)
                    && !regex_parser_templates.contains_key(&symbol)
                {
                    continue;
                }
                if self.contains_parameter(owner) {
                    continue;
                }
                let definition = &self.mir.type_definitions
                    [self.nominal_index[symbol.index()].expect("decorated owner definition")];
                let arguments = definition
                    .parameters
                    .iter()
                    .copied()
                    .zip(self.mir.types[owner.index()].arguments.iter().copied())
                    .collect::<Vec<_>>();
                let Some(instance) =
                    self.admit_instance((symbol, arguments.clone()), &mut indices, &mut canonical)
                else {
                    continue;
                };
                let substitutions = arguments.into_iter().collect();
                for binding in regex_parser_templates.get(&symbol).into_iter().flatten() {
                    self.mir.regex_parsers.push(RegexParseBinding {
                        owner,
                        decorator: binding.decorator,
                        regex_expr: binding.regex_expr,
                        concrete: true,
                        instance: Some(instance),
                    });
                }
                for check in check_templates.get(&symbol).into_iter().flatten() {
                    let signature =
                        self.substitute_resolved(check.signature, &substitutions, &mut canonical);
                    self.mir.construction_checks.push(ConstructionCheck {
                        owner,
                        signature,
                        concrete: true,
                        instance: Some(instance),
                        ..check.clone()
                    });
                }
            }
            if next == self.mir.generic_instances.len() {
                // Property/check signatures may have appended types after the layout pass.
                if self.mir.type_layouts.len() == self.mir.types.len() {
                    break;
                }
                continue;
            }
            while next < self.mir.generic_instances.len() {
                let symbol = self.mir.generic_instances[next].symbol;
                let origin = self.mir.symbols[symbol.index()]
                    .declarations
                    .first()
                    .map(|node| self.mir.hir[node.index()].location);
                if !self.check_type_expansion(origin) {
                    return;
                }
                let substitutions = self.mir.generic_instances[next]
                    .arguments
                    .iter()
                    .copied()
                    .collect();
                let mut pending = self.mir.symbols[symbol.index()].declarations.clone();
                let mut nodes = BTreeSet::new();
                while let Some(node) = pending.pop() {
                    if !nodes.insert(node) {
                        continue;
                    }
                    pending.extend(self.mir.hir[node.index()].children.iter().map(|e| e.node));
                }
                let mut types = vec![];
                let mut references = vec![];
                let mut implementations = vec![];
                let mut evidence_records = vec![];
                let mut adjustments = vec![];
                let mut translated = BTreeMap::new();
                for node in nodes {
                    let mut node_evidence = vec![];
                    for (position, &template) in requirements[node.index()].iter().enumerate() {
                        let template = &self.mir.evidence[template];
                        let (subject, bound) = (template.subject, template.bound);
                        let subject =
                            self.substitute_resolved(subject, &substitutions, &mut canonical);
                        let bound = self.substitute_resolved(bound, &substitutions, &mut canonical);
                        let evidence_id = self.request_evidence(subject, bound);
                        let origin = Some(self.mir.hir[node.index()].location);
                        if !self.solve_pending_evidence(&mut canonical, origin) {
                            return;
                        }
                        let evidence = &self.mir.evidence[evidence_id];
                        if !evidence.state.is_proven() {
                            if self.mir.generic_instances[next].concrete {
                                let message = format!(
                                    "instantiated generic constraint is not satisfied: {} requires {}",
                                    self.diagnostic_resolved_type(subject),
                                    self.diagnostic_resolved_type(
                                        self.meta_type(bound).unwrap_or(bound)
                                    )
                                );
                                let location = self.mir.hir[node.index()].location;
                                if !self.mir.diagnostics.iter().any(|d| {
                                    d.message == message && d.locs.first() == Some(&location)
                                }) {
                                    self.mir
                                        .diagnostics
                                        .push(Diagnostic::error(message, location));
                                }
                            }
                            continue;
                        }
                        node_evidence.push(evidence_id);
                        if position == 0
                            && matches!(
                                self.mir.member_selections[node.index()],
                                Some(
                                    MemberSelection::TraitMember { .. }
                                        | MemberSelection::TraitMethod { .. }
                                )
                            )
                            && evidence.auto_impl.is_none()
                            && let Some(symbol) = evidence.implementation
                        {
                            let arguments = evidence.arguments.clone();
                            if let Some(instance) = self.admit_instance(
                                (symbol, arguments),
                                &mut indices,
                                &mut canonical,
                            ) {
                                implementations.push((node, instance));
                            }
                        }
                    }
                    if !node_evidence.is_empty() {
                        evidence_records.push((node, node_evidence));
                    }
                    if let Some(slot) = self.mir.value_adjustments[node.index()] {
                        if let TypeState::Known(ty) = self.mir.ty_slots[slot.index()] {
                            adjustments.push((
                                node,
                                self.substitute_resolved(ty, &substitutions, &mut canonical),
                            ));
                        }
                    }
                    if let TypeState::Known(ty) = self.mir.ty_slots[node.ty().index()] {
                        let ty = *translated.entry(ty).or_insert_with(|| {
                            self.substitute_resolved(ty, &substitutions, &mut canonical)
                        });
                        types.push((node, ty));
                    }
                    if let Some(key) = self.instance_key(
                        node,
                        &substitutions,
                        &enclosing_parameters,
                        &mut canonical,
                    ) && let Some(instance) =
                        self.admit_instance(key, &mut indices, &mut canonical)
                    {
                        references.push((node, instance));
                    }
                }
                self.mir.generic_instances[next].types = types;
                self.mir.generic_instances[next].references = references;
                self.mir.generic_instances[next].implementations = implementations;
                self.mir.generic_instances[next].evidence = evidence_records;
                self.mir.generic_instances[next].adjustments = adjustments;
                next += 1;
            }
        }
    }

    fn instance_key(
        &mut self,
        node: HirId,
        substitutions: &BTreeMap<SymbolId, TypeId>,
        enclosing_parameters: &[Vec<SymbolId>],
        canonical: &mut Canonical,
    ) -> Option<Key> {
        if self.scheme_references[node.index()] || self.mir.type_instances[node.index()].is_empty()
        {
            return None;
        }
        let slot = self.mir.hir[node.index()].resolution?;
        let symbol = match self.mir.resolve_slots[slot.index()] {
            ResolveState::Bound(symbol) => symbol,
            ResolveState::Member { .. } => match self.mir.member_selections[node.index()] {
                Some(
                    MemberSelection::InherentMethod { symbol }
                    | MemberSelection::InherentAssoc { symbol },
                ) => symbol,
                _ => return None,
            },
            _ => return None,
        };
        let mut arguments = vec![];
        let mut complete = true;
        for (parameter, slot) in self.mir.type_instances[node.index()].clone() {
            let TypeState::Known(ty) = self.mir.ty_slots[slot.index()] else {
                // Keep the original Unknown/Conflicted outcome. It must prevent
                // publication, never become a downstream inference request.
                if self.mir.ty_slots[slot.index()] == TypeState::Unknown
                    && !self.mir.type_unknowns.contains(&slot)
                {
                    self.mir.type_unknowns.push(slot);
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!(
                            "unknown generic argument for parameter {:?}",
                            self.mir.symbols[parameter.index()].name
                        ),
                        self.mir.hir[node.index()].location,
                    ));
                }
                complete = false;
                continue;
            };
            arguments.push((
                parameter,
                self.substitute_resolved(ty, substitutions, canonical),
            ));
        }
        if !complete {
            return None;
        }
        let declaration = &self.mir.symbols[symbol.index()];
        if declaration
            .module
            .is_some_and(|_| !self.mir.is_global_symbol(symbol))
        {
            // Local instances also close captured enclosing binders. Preserve
            // these substitutions in the static instance key, never in codegen.
            for (&parameter, &ty) in substitutions {
                if enclosing_parameters[symbol.index()].contains(&parameter)
                    && !arguments.iter().any(|(existing, _)| *existing == parameter)
                {
                    arguments.push((parameter, ty));
                }
            }
            arguments.sort_by_key(|(parameter, _)| *parameter);
        }
        Some((symbol, arguments))
    }

    fn admit_instance(
        &mut self,
        mut key: Key,
        indices: &mut BTreeMap<Key, GenericInstanceId>,
        canonical: &mut Canonical,
    ) -> Option<GenericInstanceId> {
        // Evidence and reference paths may enumerate the same bindings in a
        // different order. Ordering is not part of an instance's identity.
        key.1.sort_by_key(|(parameter, _)| *parameter);
        // A nominal definition with conflicted member evidence cannot produce
        // instances. In particular, do not restart an argument-growth cycle
        // already rejected before layout materialization.
        if let Some(definition) = self.nominal_index[key.0.index()]
            && self.mir.type_definitions[definition]
                .members
                .iter()
                .any(|member| {
                    member.payload.is_some_and(|slot| {
                        !matches!(self.mir.ty_slots[slot.index()], TypeState::Known(_))
                    })
                })
        {
            return None;
        }
        if let Some(&id) = indices.get(&key) {
            return Some(id);
        }
        let TypeState::Known(signature) =
            self.mir.ty_slots[self.mir.symbol_types[key.0.index()].index()]
        else {
            return None;
        };
        let signature =
            self.substitute_resolved(signature, &key.1.iter().copied().collect(), canonical);
        let id = GenericInstanceId(self.mir.generic_instances.len() as u32);
        let concrete = key.1.iter().all(|(_, ty)| !self.contains_parameter(*ty));
        self.mir.generic_instances.push(GenericInstance {
            symbol: key.0,
            concrete,
            arguments: key.1.clone(),
            signature,
            types: vec![],
            references: vec![],
            implementations: vec![],
            evidence: vec![],
            adjustments: vec![],
        });
        indices.insert(key, id);
        Some(id)
    }
}
