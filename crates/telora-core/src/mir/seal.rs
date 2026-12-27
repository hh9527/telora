use super::*;
use crate::{source::Severity, type_image::TypeImage};

/// A read-only borrow of the solved graph and its detached type image. The
/// borrow prevents mutation while a consumer holds this publication capability.
/// Dropping it leaves the original MIR available to diagnostic/query consumers.
/// Identical full-build inputs must produce identical IDs and graph content,
/// independently of inventory enumeration order. Sealing never renumbers IDs.
pub struct SealedMir<'a> {
    mir: &'a Mir,
    types: TypeImage,
}

impl Mir {
    /// A callable which cannot return needs no result conversion. Only its
    /// value's exposed signature changes; parameter identities must be exact.
    pub(crate) fn never_callable_view(&self, source: TypeId, target: TypeId) -> bool {
        let (Some(source), Some(target)) = (
            self.types.get(source.index()),
            self.types.get(target.index()),
        ) else {
            return false;
        };
        if source.constructor != TypeConstructor::Function
            || target.constructor != TypeConstructor::Function
            || source.arguments.is_empty()
            || source.arguments.len() != target.arguments.len()
        {
            return false;
        }
        let last = source.arguments.len() - 1;
        source.arguments[..last] == target.arguments[..last]
            && self
                .types
                .get(source.arguments[last].index())
                .is_some_and(|ty| ty.constructor == TypeConstructor::Never)
    }

    fn valid_callable_boundaries(&self) -> bool {
        self.callable_boundaries.len() == self.hir.len()
            && self
                .callable_boundaries
                .iter()
                .enumerate()
                .all(|(node, expected)| {
                    let Some(expected) = expected else {
                        return true;
                    };
                    let (Some(TypeState::Known(source)), Some(TypeState::Known(target))) =
                        (self.ty_slots.get(node), self.ty_slots.get(expected.index()))
                    else {
                        return false;
                    };
                    if source == target || !self.never_callable_view(*source, *target) {
                        return true;
                    }
                    self.value_adjustments
                        .get(node)
                        .copied()
                        .flatten()
                        .and_then(|slot| self.ty_slots.get(slot.index()))
                        == Some(&TypeState::Known(*target))
                })
    }

    fn valid_parse_adapters(&self) -> bool {
        self.parse_adapters.iter().all(|adapter| {
            let Some(parser) = self.regex_parsers.get(adapter.parser) else {
                return false;
            };
            let Some(requirement) = self.bound_requirements.get(adapter.requirement) else {
                return false;
            };
            let (Some(TypeState::Known(subject)), Some(evidence)) = (
                self.ty_slots.get(requirement.subject.index()),
                requirement.evidence.and_then(|id| self.evidence.get(id)),
            ) else {
                return false;
            };
            if !parser.concrete
                || *subject != adapter.target
                || adapter.target.index() >= self.types.len()
                || !requirement.state.is_proven()
                || !evidence.state.is_proven()
                || evidence.subject != adapter.target
            {
                return false;
            }
            match (evidence.implementation, evidence.instance) {
                (_, None) => true,
                (Some(symbol), Some(instance)) => self
                    .generic_instances
                    .get(instance.index())
                    .is_some_and(|instance| instance.concrete && instance.symbol == symbol),
                (None, Some(_)) => false,
            }
        })
    }
    pub(crate) fn record_construction_inputs(&self) -> Vec<bool> {
        let mut inputs = vec![false; self.hir.len()];
        let mut pending = Vec::new();
        for node in &self.hir {
            if matches!(
                node.kind,
                HirKind::Binary(crate::syntax::kinds::BinaryOperator::StructUpdate)
            ) {
                pending.extend(
                    node.children
                        .iter()
                        .filter(|edge| edge.role == Role::Right)
                        .map(|edge| edge.node),
                );
            }
        }
        while let Some(node) = pending.pop() {
            if inputs[node.index()] {
                continue;
            }
            match self.hir[node.index()].kind {
                HirKind::Dict => {
                    inputs[node.index()] = true;
                    for field in self.hir[node.index()]
                        .children
                        .iter()
                        .filter(|edge| edge.role == Role::Field)
                    {
                        for value in self.hir[field.node.index()]
                            .children
                            .iter()
                            .filter(|edge| edge.role == Role::Value)
                        {
                            if matches!(self.hir[value.node.index()].kind, HirKind::Spread) {
                                pending.extend(
                                    self.hir[value.node.index()]
                                        .children
                                        .iter()
                                        .filter(|edge| edge.role == Role::Operand)
                                        .map(|edge| edge.node),
                                );
                            }
                        }
                    }
                }
                HirKind::FieldProjection => inputs[node.index()] = true,
                _ => {}
            }
        }
        for module in &self.modules {
            if let ModuleState::Source { body, .. } | ModuleState::Data { body } = module.state {
                for edge in self.hir[body.index()]
                    .children
                    .iter()
                    .filter(|edge| edge.role == Role::Result)
                {
                    inputs[edge.node.index()] = true;
                }
            }
        }
        inputs
    }
    fn valid_value_adjustment(
        &self,
        node: HirId,
        source: TypeId,
        target: TypeId,
        instance: Option<&GenericInstance>,
    ) -> bool {
        if self.never_callable_view(source, target) {
            return true;
        }
        let source = &self.types[source.index()];
        if source.constructor == TypeConstructor::Unchecked {
            return source.arguments == [target];
        }
        let target = &self.types[target.index()];
        if !matches!(self.hir[node.index()].kind, HirKind::Closure)
            || source.constructor != TypeConstructor::Function
            || target.constructor != TypeConstructor::Function
            || source.arguments.is_empty()
            || source.arguments.len() != target.arguments.len()
        {
            return false;
        }
        let last = source.arguments.len() - 1;
        if source.arguments[..last] != target.arguments[..last] {
            return false;
        }
        let result = &self.types[source.arguments[last].index()];
        if result.constructor != TypeConstructor::Unchecked
            || result.arguments != [target.arguments[last]]
        {
            return false;
        }
        let Some(boundary) = self.hir[node.index()]
            .children
            .iter()
            .find(|edge| edge.role == Role::ReturnType)
            .map(|edge| edge.node)
        else {
            return false;
        };
        let adjusted = if let Some(instance) = instance {
            instance.adjustment(boundary)
        } else {
            self.value_adjustments[boundary.index()].and_then(|slot| {
                match self.ty_slots[slot.index()] {
                    TypeState::Known(ty) => Some(ty),
                    _ => None,
                }
            })
        };
        adjusted == Some(target.arguments[last])
    }
    /// These source forms have a fixed runtime representation. Check their
    /// solved skeleton before publishing MIR, including specialized bodies.
    pub(crate) fn value_shape_error(
        &self,
        node: HirId,
        ty: TypeId,
        construction_inputs: &[bool],
    ) -> Option<&'static str> {
        let shape = &self.types[ty.index()];
        match self.hir[node.index()].kind {
            HirKind::Binding {
                kind: crate::syntax::kinds::BindingKind::Native,
                ..
            } if shape.constructor != TypeConstructor::Function => {
                Some("native declaration requires a function signature")
            }
            HirKind::Dict | HirKind::FieldProjection => {
                if self
                    .type_fn_const_nodes
                    .get(node.index())
                    .copied()
                    .unwrap_or(false)
                {
                    return None;
                }
                let inner_ty = if shape.constructor == TypeConstructor::Unchecked {
                    shape.arguments[0]
                } else {
                    ty
                };
                if matches!(shape.constructor, TypeConstructor::Record(_))
                    && construction_inputs[node.index()]
                {
                    return None;
                }
                let shape = if shape.constructor == TypeConstructor::Unchecked {
                    &self.types[shape.arguments[0].index()]
                } else {
                    shape
                };
                if matches!(shape.constructor, TypeConstructor::Record(_))
                    && self.computed_record_types.contains(&inner_ty)
                {
                    return None;
                }
                let supported = match shape.constructor {
                    TypeConstructor::Dict => true,
                    TypeConstructor::Nominal(symbol) => {
                        self.type_definitions.iter().any(|definition| {
                            definition.symbol == symbol
                                && definition.operation == TypeOperation::Struct
                        })
                    }
                    _ => false,
                };
                (!supported)
                    .then_some("record construction requires a Dict or named-field struct type")
            }
            _ => None,
        }
    }

    fn valid_pattern_selection(&self, node: HirId, ty: TypeId) -> bool {
        let hir = &self.hir[node.index()];
        if matches!(hir.kind, HirKind::PatternName(_)) {
            if self.hir_symbols[node.index()].is_some_and(|symbol| {
                self.symbols[symbol.index()].resolution == ResolveState::Bound(symbol)
            }) {
                return true;
            }
        } else if !matches!(hir.kind, HirKind::ConstructorPattern) {
            return true;
        }
        let Some(shape) = self.types.get(ty.index()) else {
            return false;
        };
        let payload = hir.children.iter().find(|edge| edge.role == Role::Pattern);
        match self.member_selections[node.index()] {
            Some(MemberSelection::NewtypePattern) => {
                self.valid_newtype_selection(node, ty) && payload.is_some()
            }
            Some(MemberSelection::Boolean(_)) => {
                shape.constructor == TypeConstructor::Bool && payload.is_none()
            }
            Some(MemberSelection::EnumVariant { index }) => {
                let has_payload = if let Some((_, payload)) =
                    crate::type_image::builtin_variant(&shape.constructor, index)
                {
                    Some(payload)
                } else if let TypeConstructor::Nominal(symbol) = shape.constructor {
                    self.type_definitions
                        .iter()
                        .find(|definition| {
                            definition.symbol == symbol
                                && definition.operation == TypeOperation::Enum
                        })
                        .and_then(|definition| definition.members.get(index as usize))
                        .map(|member| member.payload.is_some())
                } else {
                    None
                };
                has_payload == Some(payload.is_some())
            }
            _ => false,
        }
    }

    fn valid_check_coverage(&self) -> bool {
        let mut expected = vec![false; self.hir.len()];
        for node in &self.hir {
            let HirKind::ConstructionCheck { configured } = node.kind else {
                continue;
            };
            if !configured {
                return false;
            }
            let mut arguments = node
                .children
                .iter()
                .filter(|edge| edge.role == Role::Argument);
            let Some(argument) = arguments.next() else {
                return false;
            };
            if arguments.next().is_some() {
                return false;
            }
            let Some(slot) = expected.get_mut(argument.node.index()) else {
                return false;
            };
            *slot = true;
        }
        let mut recorded = vec![false; self.hir.len()];
        for check in &self.construction_checks {
            if expected.get(check.checker.index()) != Some(&true) {
                return false;
            }
            recorded[check.checker.index()] = true;
        }
        expected == recorded
    }

    fn valid_decorators_and_regex_parsers(&self) -> bool {
        let mut owners = std::collections::BTreeSet::new();
        let mut recorded = vec![false; self.hir.len()];
        for binding in &self.regex_parsers {
            if binding.owner.index() >= self.types.len()
                || !owners.insert(binding.owner)
            {
                return false;
            }
            let Some(node) = self.hir.get(binding.decorator.index()) else {
                return false;
            };
            if !matches!(node.kind, HirKind::Decorator { .. }) {
                return false;
            }
            if self.hir.get(binding.regex_expr.index()).is_none() {
                return false;
            }
            recorded[binding.decorator.index()] = true;
            let mut pending = vec![binding.owner];
            let mut seen = std::collections::BTreeSet::new();
            let mut concrete = true;
            while let Some(ty) = pending.pop() {
                if !seen.insert(ty) {
                    continue;
                }
                let Some(ty) = self.types.get(ty.index()) else {
                    return false;
                };
                concrete &= !matches!(ty.constructor, TypeConstructor::Parameter(_));
                pending.extend(ty.arguments.iter().copied());
            }
            if concrete != binding.concrete {
                return false;
            }
            if let Some(id) = binding.instance {
                let Some(instance) = self.generic_instances.get(id.index()) else {
                    return false;
                };
                let Some(signature) = self.types.get(instance.signature.index()) else {
                    return false;
                };
                if !instance.concrete
                    || signature.constructor != TypeConstructor::Meta
                    || signature.arguments != [binding.owner]
                {
                    return false;
                }
            }
        }
        for attrs in self.codec_attrs.values() {
            for &node in &attrs.marker_nodes {
                let Some(hir) = self.hir.get(node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[node.index()] = true;
            }
        }
        for spec in &self.auto_impl_traits {
            for &node in &spec.marker_nodes {
                let Some(hir) = self.hir.get(node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[node.index()] = true;
            }
        }
        for spec in &self.auto_inherent_traits {
            for &node in &spec.marker_nodes {
                let Some(hir) = self.hir.get(node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[node.index()] = true;
            }
        }
        for spec in &self.auto_impl_attrs {
            for &node in &spec.marker_nodes {
                let Some(hir) = self.hir.get(node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[node.index()] = true;
            }
        }
        for record in &self.auto_impls {
            for attr_use in &record.attr_uses {
                let Some(hir) = self.hir.get(attr_use.decorator_node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[attr_use.decorator_node.index()] = true;
            }
        }
        for record in &self.auto_inherents {
            for attr_use in &record.attr_uses {
                let Some(hir) = self.hir.get(attr_use.decorator_node.index()) else {
                    return false;
                };
                if !matches!(hir.kind, HirKind::Decorator { .. }) {
                    return false;
                }
                recorded[attr_use.decorator_node.index()] = true;
            }
        }
        for spec in &self.type_fns {
            let Some(hir) = self.hir.get(spec.marker_node.index()) else {
                return false;
            };
            if !matches!(hir.kind, HirKind::Decorator { .. }) {
                return false;
            }
            recorded[spec.marker_node.index()] = true;
        }
        for spec in &self.staged_fns {
            let Some(hir) = self.hir.get(spec.marker_node.index()) else {
                return false;
            };
            if !matches!(hir.kind, HirKind::Decorator { .. }) {
                return false;
            }
            recorded[spec.marker_node.index()] = true;
        }
        for &marker_node in self.indexed_types.values() {
            let Some(hir) = self.hir.get(marker_node.index()) else {
                return false;
            };
            if !matches!(hir.kind, HirKind::Decorator { .. }) {
                return false;
            }
            recorded[marker_node.index()] = true;
        }
        for record in &self.abi_exports {
            let Some(hir) = self.hir.get(record.marker_node.index()) else {
                return false;
            };
            if !matches!(hir.kind, HirKind::Decorator { .. }) {
                return false;
            }
            recorded[record.marker_node.index()] = true;
        }
        for spec in self.abi_imports.values() {
            let Some(hir) = self.hir.get(spec.marker_node.index()) else {
                return false;
            };
            if !matches!(hir.kind, HirKind::Decorator { .. }) {
                return false;
            }
            recorded[spec.marker_node.index()] = true;
        }
        if self
            .hir
            .iter()
            .enumerate()
            .any(|(index, node)| matches!(node.kind, HirKind::Decorator { .. }) && !recorded[index])
        {
            return false;
        }
        for template in self
            .regex_parsers
            .iter()
            .filter(|binding| !binding.concrete && binding.instance.is_none())
        {
            let TypeConstructor::Nominal(symbol) = self.types[template.owner.index()].constructor
            else {
                return false;
            };
            for instance in self
                .generic_instances
                .iter()
                .filter(|instance| instance.concrete && instance.symbol == symbol)
            {
                let signature = &self.types[instance.signature.index()];
                if signature.constructor != TypeConstructor::Meta || signature.arguments.len() != 1
                {
                    return false;
                }
                if !self.regex_parsers.iter().any(|binding| {
                    binding.concrete
                        && binding.owner == signature.arguments[0]
                        && binding.decorator == template.decorator
                }) {
                    return false;
                }
            }
        }
        true
    }

    fn valid_newtype_selection(&self, node: HirId, ty: TypeId) -> bool {
        let (owner, payload) = match self.member_selections.get(node.index()) {
            Some(Some(MemberSelection::NewtypeConstructor)) => {
                let Some(signature) = self.types.get(ty.index()) else {
                    return false;
                };
                if signature.constructor != TypeConstructor::Function
                    || signature.arguments.len() != 2
                {
                    return false;
                }
                (signature.arguments[1], Some(signature.arguments[0]))
            }
            Some(Some(MemberSelection::NewtypePattern)) => (ty, None),
            _ => return true,
        };
        let Some(TypeConstructor::Nominal(symbol)) =
            self.types.get(owner.index()).map(|ty| &ty.constructor)
        else {
            return false;
        };
        self.type_definitions.iter().any(|definition| {
            definition.symbol == *symbol && definition.operation == TypeOperation::Newtype
        }) && self
            .type_layouts
            .get(owner.index())
            .and_then(Option::as_ref)
            .is_some_and(|layout| {
                layout.members.len() == 1
                    && layout.members[0].is_some()
                    && payload.is_none_or(|payload| layout.members[0] == Some(payload))
            })
    }

    pub fn seal(&self) -> Result<SealedMir<'_>, Vec<Diagnostic>> {
        if self.types_solved && self.type_unknowns.is_empty() && self.type_conflicts.is_empty() {
            let invalid = self.record_boundary_diagnostics();
            if !invalid.is_empty() {
                return Err(invalid);
            }
        }
        if self.value_materializations.len() == self.hir.len() {
            let mut invalid = Vec::new();
            for (index, fact) in self.value_materializations.iter().enumerate() {
                let node = HirId(index as u32);
                if fact.is_some()
                    && let Some(TypeState::Known(ty)) = self.ty_slots.get(index)
                    && !self.valid_materialization_type(node, *ty)
                {
                    invalid.push(Diagnostic::error(
                        format!(
                            "invalid materialization {fact:?} for {:?}",
                            self.types.get(ty.index())
                        ),
                        self.hir[index].location,
                    ));
                }
            }
            for instance in &self.generic_instances {
                for &(node, ty) in &instance.types {
                    if !self.valid_materialization_type(node, ty) {
                        invalid.push(Diagnostic::error(
                            format!(
                                "invalid instantiated materialization {:?} for {:?}",
                                self.value_materializations[node.index()],
                                self.types.get(ty.index())
                            ),
                            self.hir[node.index()].location,
                        ));
                    }
                }
            }
            if !invalid.is_empty() {
                return Err(invalid);
            }
        }
        let construction_inputs = self.record_construction_inputs();
        let quoted_nodes = self.quote_template_nodes();
        if !self.symbols_closed
            || !self.types_solved
            || self
                .hir
                .iter()
                .any(|node| matches!(node.kind, HirKind::Missing))
            || !self.validate_declaration_contracts()
            || !self.type_unknowns.is_empty()
            || !self.type_conflicts.is_empty()
            || self.types.iter().any(|ty| {
                matches!(
                    ty.constructor,
                    TypeConstructor::ArrayLiteral | TypeConstructor::TupleLiteral
                )
            })
            || self.generic_references.len() != self.hir.len()
            || self.implementation_instances.len() != self.hir.len()
            || self.type_layouts.len() != self.types.len()
            || self.member_selections.len() != self.hir.len()
            || self.value_materializations.len() != self.hir.len()
            || self
                .value_materializations
                .iter()
                .enumerate()
                .any(|(node, fact)| {
                    let node = HirId(node as u32);
                    *fact != self.materialization_identity(node)
                })
            || !self.valid_type_schemes()
            || !self.valid_generic_references()
            || !self.valid_decorators_and_regex_parsers()
            || !self.valid_parse_adapters()
            || !self.valid_check_coverage()
            || self.hir.iter().enumerate().any(|(node, _)| {
                matches!(self.ty_slots.get(node), Some(TypeState::Known(ty))
                if self.value_shape_error(HirId(node as u32), *ty, &construction_inputs).is_some())
            })
            || self.generic_instances.iter().any(|instance| {
                instance.types.iter().any(|(node, ty)| {
                    self.value_shape_error(*node, *ty, &construction_inputs)
                        .is_some()
                })
            })
            || self.hir.iter().any(|node| {
                matches!(node.kind, HirKind::LetElse)
                && node.children.iter().find(|edge| edge.role == Role::Else).is_none_or(|edge|
                    !matches!(self.ty_slots.get(edge.node.index()), Some(TypeState::Known(ty))
                        if self.types[ty.index()].constructor == TypeConstructor::Never))
            })
            || self
                .member_selections
                .iter()
                .enumerate()
                .any(|(node, selection)| {
                    if !matches!(
                        selection,
                        Some(MemberSelection::NewtypeConstructor | MemberSelection::NewtypePattern)
                    ) {
                        return false;
                    }
                    let Some(TypeState::Known(ty)) = self.ty_slots.get(node) else {
                        return true;
                    };
                    !self.valid_newtype_selection(HirId(node as u32), *ty)
                })
            || self.generic_instances.iter().any(|instance| {
                instance.types.iter().any(|(node, ty)| {
                    !self.valid_newtype_selection(*node, *ty)
                        || !self.valid_pattern_selection(*node, *ty)
                })
            })
            || self.hir.iter().enumerate().any(|(node, _)| {
                matches!(self.ty_slots.get(node), Some(TypeState::Known(ty))
                if !self.valid_pattern_selection(HirId(node as u32), *ty))
            })
            || self.value_adjustments.len() != self.hir.len()
            || !self.valid_callable_boundaries()
            || self.propagation_boundaries.len() != self.hir.len()
            || self.hir.iter().enumerate().any(|(node, hir)| {
                !quoted_nodes[node]
                    && matches!(hir.kind, HirKind::Propagate)
                    && self.propagation_boundaries[node]
                        .is_none_or(|boundary| boundary.index() >= self.hir.len())
            })
            || self.generic_instances.iter().any(|instance| {
                instance.types.iter().any(|(node, source)| {
                    if self
                        .value_adjustments
                        .get(node.index())
                        .is_none_or(Option::is_none)
                    {
                        return false;
                    }
                    let Some(target) = instance.adjustment(*node) else {
                        return true;
                    };
                    !self.valid_value_adjustment(*node, *source, target, Some(instance))
                })
            })
            || self
                .value_adjustments
                .iter()
                .enumerate()
                .any(|(node, slot)| {
                    let Some(slot) = slot else {
                        return false;
                    };
                    let (Some(TypeState::Known(source)), Some(TypeState::Known(target))) =
                        (self.ty_slots.get(node), self.ty_slots.get(slot.index()))
                    else {
                        return true;
                    };
                    !self.valid_value_adjustment(HirId(node as u32), *source, *target, None)
                })
            || self.construction_checks.iter().any(|check| {
                let signature = if let Some(instance) = check.instance {
                    self.generic_instances
                        .get(instance.index())
                        .filter(|instance| instance.concrete)
                        .and_then(|instance| instance.ty(check.checker))
                } else {
                    match self.ty_slots.get(check.checker.index()) {
                        Some(TypeState::Known(ty)) => Some(*ty),
                        _ => None,
                    }
                };
                check.owner.index() >= self.types.len()
                    || check.signature.index() >= self.types.len()
                    || signature != Some(check.signature)
            })
            || self.type_layouts.iter().flatten().any(|layout| {
                layout.body.index() >= self.types.len()
                    || layout
                        .members
                        .iter()
                        .flatten()
                        .any(|id| id.index() >= self.types.len())
            })
            || self
                .type_instances
                .iter()
                .enumerate()
                .any(|(node, arguments)| {
                    !arguments.is_empty()
                        && (arguments.iter().any(|(_, slot)| {
                            !matches!(self.ty_slots[slot.index()], TypeState::Known(_))
                        }) || !matches!(
                            self.generic_references[node],
                            Some(GenericReference::Instance(_))
                        ))
                })
            || self.bound_requirements.iter().any(|b| !b.state.is_proven())
            || self
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error)
            || self
                .required_types
                .iter()
                .enumerate()
                .any(|(index, required)| {
                    *required && !matches!(self.ty_slots[index], TypeState::Known(_))
                })
        {
            return Err(vec![Diagnostic {
                severity: Severity::Error,
                message: "sealing requires a closed, valid MIR".into(),
                locs: vec![],
            }]);
        }
        Ok(SealedMir {
            mir: self,
            types: TypeImage::from_mir(self)?,
        })
    }
}

impl<'a> SealedMir<'a> {
    pub fn mir(&self) -> &'a Mir {
        self.mir
    }
    pub fn types(&self) -> &TypeImage {
        &self.types
    }
}
