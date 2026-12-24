use super::*;

impl Solver<'_> {
    pub(super) fn validate_diverging_branches(&mut self) {
        for index in 0..self.mir.hir.len() {
            if !matches!(self.mir.hir[index].kind, HirKind::LetElse) {
                continue;
            }
            let otherwise = self
                .child(HirId(index as u32), Role::Else)
                .expect("let else branch");
            if let Some(ty) = self.known(otherwise.ty())
                && self.mir.types[ty.index()].constructor != TypeConstructor::Never
            {
                self.mir.diagnostics.push(Diagnostic::error(
                    "let else branch must have type Never",
                    self.mir.hir[otherwise.index()].location,
                ));
            }
        }
    }

    pub(super) fn finish_unchecked_fits(&mut self) -> bool {
        let pending = std::mem::take(&mut self.tasks);
        let mut changed = false;
        for task in pending {
            if let Task::Fit {
                node,
                expected,
                actual,
                contract,
            } = task
                && self.mir.ty_slots[self.root(expected).index()] == TypeState::Unknown
                && self
                    .term(actual)
                    .is_some_and(|term| term.constructor == TypeConstructor::Unchecked)
                && !self.has_pending_instance(expected)
            {
                // No independent contract chose a checked owner. A genuinely
                // unconstrained parameter (e.g. identity) keeps Unchecked.
                let previous = self.constraint_origin.replace(node);
                let previous_contract = std::mem::replace(&mut self.constraint_contract, contract);
                self.equal(expected, actual, Some(self.mir.hir[node.index()].location));
                self.constraint_origin = previous;
                self.constraint_contract = previous_contract;
                changed = true;
            } else {
                self.tasks.push(task);
            }
        }
        changed
    }

    pub(super) fn finish_value_equalities(&mut self) -> bool {
        let pending = std::mem::take(&mut self.tasks);
        let mut changed = false;
        for task in pending {
            if let Task::ValueEqual { node, left, right } = task {
                // Let derived expression types settle before comparison
                // supplies evidence to genuinely unconstrained operands.
                let metadata = [left, right].into_iter().any(|slot| {
                    self.term(slot).is_some_and(|term| {
                        matches!(
                            term.constructor,
                            TypeConstructor::Type | TypeConstructor::TypeOf
                        )
                    })
                });
                if metadata {
                    for slot in [left, right] {
                        if self.mir.ty_slots[self.root(slot).index()] == TypeState::Unknown {
                            let ty = self.structure(TypeConstructor::Type, vec![]);
                            self.equal(slot, ty, Some(self.mir.hir[node.index()].location));
                        }
                    }
                    if let Some(task) = self.value_equal(node, left, right) {
                        self.tasks.push(task);
                    }
                } else {
                    if self.term(left).is_some() && self.term(right).is_some() {
                        self.value_equal(node, left, right);
                    } else {
                        self.equal(left, right, Some(self.mir.hir[node.index()].location));
                    }
                }
                changed = true;
            } else {
                self.tasks.push(task);
            }
        }
        changed
    }

    fn value_equal(&mut self, node: HirId, left: TypeSlotId, right: TypeSlotId) -> Option<Task> {
        for slot in [left, right] {
            if matches!(
                self.mir.ty_slots[self.root(slot).index()],
                TypeState::Conflicted(_)
            ) {
                self.same(node, slot);
                return None;
            }
        }
        let (Some(a), Some(b)) = (self.term(left), self.term(right)) else {
            return Some(Task::ValueEqual { node, left, right });
        };
        if matches!(
            a.constructor,
            TypeConstructor::Type | TypeConstructor::TypeOf
        ) && matches!(
            b.constructor,
            TypeConstructor::Type | TypeConstructor::TypeOf
        ) {
            // Metadata values compare represented TypeIds at runtime. Their
            // comparison is not evidence that those TypeIds are identical.
            return None;
        }
        self.comparison_evidence(left, right, Some(self.mir.hir[node.index()].location));
        None
    }

    fn comparison_evidence(
        &mut self,
        left: TypeSlotId,
        right: TypeSlotId,
        location: Option<Location>,
    ) {
        let mut pending = vec![(left, right)];
        let mut seen = std::collections::BTreeSet::new();
        while let Some((left, right)) = pending.pop() {
            let pair = (self.root(left), self.root(right));
            if pair.0 == pair.1 || !seen.insert(pair) {
                continue;
            }
            if let (Some(a), Some(b)) = (self.term(left), self.term(right)) {
                let tuple = |constructor: &TypeConstructor| {
                    matches!(
                        constructor,
                        TypeConstructor::Tuple | TypeConstructor::TupleLiteral
                    )
                };
                if ((a.constructor == b.constructor
                    && a.constructor != TypeConstructor::ArrayLiteral)
                    || (tuple(&a.constructor) && tuple(&b.constructor)))
                    && a.arguments.len() == b.arguments.len()
                    && !a.arguments.is_empty()
                {
                    // Comparison supplies child evidence, not equality of the
                    // parent identities. Canonicalization merges only equal types.
                    pending.extend(a.arguments.iter().copied().zip(b.arguments.iter().copied()));
                    continue;
                }
            }
            self.equal(left, right, location);
        }
    }

    pub(super) fn finish_bottoms(&mut self, literals: bool) -> bool {
        let mut changed = false;
        // Empty array element defaults must wait for scheme materialization:
        // a generic constructor can carry the annotated record field context.
        // Diverging return defaults, conversely, must precede generalization.
        let candidates = if literals {
            std::mem::take(&mut self.literal_bottom_candidates)
        } else {
            std::mem::take(&mut self.bottom_candidates)
        };
        if candidates.is_empty() {
            return false;
        }
        let has_unknown = candidates
            .iter()
            .any(|&slot| self.mir.ty_slots[self.root(slot).index()] == TypeState::Unknown);
        if !has_unknown {
            return false;
        }
        let mut blocked = BTreeSet::new();
        for task in &self.tasks {
            match task {
                Task::Fit {
                    expected, actual, ..
                } => {
                    if !self
                        .term(*actual)
                        .is_some_and(|term| term.constructor == TypeConstructor::Never)
                    {
                        blocked.extend(self.unknown_leaves(*expected));
                    }
                }
                Task::Call { node, .. }
                | Task::Member { node, .. }
                | Task::Projection { node, .. }
                | Task::FieldProjection { node, .. }
                | Task::Join { node, .. } => {
                    blocked.extend(self.unknown_leaves(node.ty()));
                }
                Task::Instantiate { target, .. } | Task::RefineInstance { target, .. } => {
                    blocked.extend(self.unknown_leaves(*target));
                }
                _ => {}
            }
        }
        let mut deferred = Vec::new();
        for slot in candidates {
            let root = self.root(slot);
            if self.mir.ty_slots[root.index()] == TypeState::Unknown {
                // Explicit returns may still await a generalized reference.
                // Their evidence must arrive before a bottom-only tail can
                // default the shared result slot to Never.
                if blocked.contains(&root) {
                    deferred.push(slot);
                    continue;
                }
                let never = self.structure(TypeConstructor::Never, vec![]);
                self.equal(root, never, None);
                changed = true;
            }
        }
        if literals {
            self.literal_bottom_candidates.extend(deferred);
        } else {
            self.bottom_candidates.extend(deferred);
        }
        changed
    }

    pub(super) fn fit(&mut self, node: HirId, expected: TypeSlotId, actual: TypeSlotId) {
        let contract = self.fit_source(node, actual);
        self.tasks.push(Task::Fit {
            node,
            expected,
            actual,
            contract,
        });
    }
    pub(super) fn solve_constraint(&mut self, task: Task) -> Result<Option<Task>, Task> {
        let result = match task {
            Task::TypeFacet { node, source } => self.type_facet(node, source, false),
            Task::ValueEqual { node, left, right } => Some(Task::ValueEqual { node, left, right }),
            Task::Reference { node, symbol } => {
                if self.generalizations[symbol.index()].is_some() {
                    return Ok(Some(Task::Reference { node, symbol }));
                }
                self.pending_references[node.index()] = false;
                self.reference_type(node, symbol);
                self.revision += 1;
                None
            }
            Task::TypeApply { node } => {
                let callee = self.child(node, Role::Callee).unwrap();
                if matches!(
                    self.mir.ty_slots[self.root(callee.ty()).index()],
                    TypeState::Conflicted(_)
                ) {
                    self.same(node, callee.ty());
                    return Ok(None);
                }
                if self.pending_references[callee.index()] {
                    return Ok(Some(Task::TypeApply { node }));
                }
                if self.mir.hir[callee.index()].resolution.is_some_and(|slot| matches!(self.mir.resolve_slots[slot.index()], ResolveState::Bound(symbol) if self.generalizations[symbol.index()].is_some())) {
                    return Ok(Some(Task::TypeApply { node }));
                }
                if self.mir.member_selections[callee.index()].is_none()
                    && self.term(callee.ty()).is_none()
                    && matches!(
                        self.mir.hir[callee.index()].kind,
                        HirKind::MethodTarget | HirKind::Field
                    )
                {
                    return Ok(Some(Task::TypeApply { node }));
                }
                let mut parameters = self.mir.type_instances[callee.index()]
                    .iter()
                    .map(|(_, slot)| *slot)
                    .collect::<Vec<_>>();
                if parameters.is_empty()
                    && let Some(slot) = self.mir.hir[callee.index()].resolution
                    && let ResolveState::Member { receiver, .. } =
                        self.mir.resolve_slots[slot.index()]
                {
                    // A selected constructor retains its receiver's generic
                    // holes. Native constructor families have positional holes
                    // in the selected signature, identified by native rules.
                    let Some(signature) = self.term(callee.ty()).cloned() else {
                        return Ok(Some(Task::TypeApply { node }));
                    };
                    parameters = self.mir.type_instances[receiver.index()]
                        .iter()
                        .map(|(_, slot)| *slot)
                        .collect();
                    if parameters.is_empty()
                        && self.term(receiver.ty()).is_some_and(|term| {
                            matches!(
                                term.constructor,
                                TypeConstructor::TypeFunction(
                                    TypeFunction::Option
                                        | TypeFunction::Result
                                        | TypeFunction::FoldControl
                                )
                            )
                        })
                    {
                        let owner = if signature.constructor == TypeConstructor::Function {
                            *signature.arguments.last().unwrap()
                        } else {
                            callee.ty()
                        };
                        if let Some(owner) = self.term(owner) {
                            parameters = owner.arguments.clone();
                        }
                    }
                }
                let arguments = self.children(node, Role::Argument);
                if let Some(
                    MemberSelection::InherentMethod { symbol }
                    | MemberSelection::InherentAssoc { symbol },
                ) = self.mir.member_selections[callee.index()]
                {
                    let (impl_param_count, member_name) = self
                        .inherent_member_impl_param_count
                        .get(&symbol)
                        .cloned()
                        .unwrap_or((0, String::new()));
                    let method_params: Vec<TypeSlotId> = self.mir.type_instances[callee.index()]
                        .get(impl_param_count..)
                        .unwrap_or(&[])
                        .iter()
                        .map(|(_, slot)| *slot)
                        .collect();
                    if method_params.len() != arguments.len() {
                        let message = if method_params.is_empty() && impl_param_count > 0 {
                            format!(
                                "explicit type application on `{member_name}` expects 0 method type arguments, found {} (specify impl type arguments on the type constructor, e.g. `Type(Args)::{member_name}`)",
                                arguments.len()
                            )
                        } else {
                            format!(
                                "explicit type application expects {} method type arguments, found {}",
                                method_params.len(),
                                arguments.len()
                            )
                        };
                        self.conflict(
                            node.ty(),
                            node.ty(),
                            Some(self.mir.hir[node.index()].location),
                            message,
                        );
                    } else {
                        for (parameter, argument) in method_params.into_iter().zip(arguments) {
                            self.assign(argument, TypeConstructor::Meta, vec![parameter]);
                        }
                        self.same(node, callee.ty());
                    }
                    return Ok(None);
                }
                if parameters.is_empty() || parameters.len() != arguments.len() {
                    let message = if parameters.is_empty() {
                        "explicit type application cannot specialize a monomorphic binding".into()
                    } else {
                        format!(
                            "explicit type application expects {} arguments, found {}",
                            parameters.len(),
                            arguments.len()
                        )
                    };
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        message,
                    );
                } else {
                    for (parameter, argument) in parameters.into_iter().zip(arguments) {
                        self.assign(argument, TypeConstructor::Meta, vec![parameter]);
                    }
                    self.same(node, callee.ty());
                }
                None
            }
            Task::Propagate { node } => self.propagate(node),
            Task::PropagationBottom { body, success } => {
                if self.pending_blocks[body.index()] || self.term(body.ty()).is_none() {
                    return Ok(Some(Task::PropagationBottom { body, success }));
                }
                if self
                    .term(body.ty())
                    .is_some_and(|term| term.constructor == TypeConstructor::Never)
                {
                    self.bottom_candidates.push(success);
                }
                None
            }
            Task::TupleSpread { node } => self.tuple_spread(node),
            Task::RecordSpread { node } => self.record_spread(node),
            Task::StructUpdate { node, left, right } => self.struct_update(node, left, right),
            Task::FieldProjection { node, receiver } => self.field_projection(node, receiver),
            Task::Block {
                node,
                statements,
                result,
            } => {
                let bottom = statements.iter().any(|&slot| {
                    self.term(slot)
                        .is_some_and(|term| term.constructor == TypeConstructor::Never)
                });
                if bottom {
                    self.assign(node, TypeConstructor::Never, vec![]);
                } else if let Some(&slot) = statements.iter().find(|&&slot| {
                    matches!(
                        self.mir.ty_slots[self.root(slot).index()],
                        TypeState::Conflicted(_)
                    )
                }) {
                    self.same(node, slot);
                } else if statements.iter().any(|&slot| self.term(slot).is_none()) {
                    return Ok(Some(Task::Block {
                        node,
                        statements,
                        result,
                    }));
                } else {
                    self.same(node, result);
                }
                self.pending_blocks[node.index()] = false;
                self.revision += 1;
                None
            }
            Task::ShapeEqual {
                left,
                right,
                location,
                ..
            } => {
                self.equal(left, right, location);
                None
            }
            Task::Unchecked { node, argument } => {
                let Some(term) = self.term(argument).cloned() else {
                    return Ok(Some(Task::Unchecked { node, argument }));
                };
                match term.constructor {
                    TypeConstructor::Unchecked | TypeConstructor::Parameter(_) => {}
                    TypeConstructor::Nominal(symbol)
                        if self.nominal_index[symbol.index()].is_some_and(|index| {
                            self.mir.type_definitions[index].operation == TypeOperation::Struct
                        }) => {}
                    _ => self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "Unchecked requires a named-field struct type".into(),
                    ),
                }
                None
            }
            Task::RefineInstance {
                source,
                target,
                arguments,
                location,
                constructor,
                origin,
            } => {
                if self
                    .term(source)
                    .is_some_and(|term| term.constructor == constructor)
                {
                    Some(Task::RefineInstance {
                        source,
                        target,
                        arguments,
                        location,
                        constructor,
                        origin,
                    })
                } else {
                    self.substitute_term(source, target, arguments, location)
                }
            }
            Task::BoundContext {
                node,
                subject,
                bound,
            } => match (self.term(subject).cloned(), self.term(bound).cloned()) {
                (Some(subject_term), Some(bound_term))
                    if subject_term.constructor == TypeConstructor::Meta
                        && bound_term.constructor == TypeConstructor::Meta =>
                {
                    if let Some(raw) = self.term(bound_term.arguments[0]).cloned() {
                        match raw.constructor {
                            TypeConstructor::Nominal(symbol)
                                if self.is_trait(symbol) && raw.arguments.len() == 1 =>
                            {
                                self.equal(
                                    subject_term.arguments[0],
                                    raw.arguments[0],
                                    Some(self.mir.hir[node.index()].location),
                                );
                            }
                            _ => self.conflict(
                                node.ty(),
                                node.ty(),
                                Some(self.mir.hir[node.index()].location),
                                "generic bound must be a trait".into(),
                            ),
                        }
                        None
                    } else {
                        Some(Task::BoundContext {
                            node,
                            subject,
                            bound,
                        })
                    }
                }
                (Some(_), Some(_)) => {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "generic bound must be a type expression".into(),
                    );
                    None
                }
                _ => Some(Task::BoundContext {
                    node,
                    subject,
                    bound,
                }),
            },
            Task::DiagnosticInput { node, input } => {
                if matches!(
                    self.mir.ty_slots[self.root(input).index()],
                    TypeState::Conflicted(_)
                ) {
                    None
                } else if let Some(term) = self.term(input) {
                    if !matches!(
                        term.constructor,
                        TypeConstructor::String | TypeConstructor::Never
                    ) && term.constructor != TypeConstructor::Native(NativeTypeId::BLAME_ERROR)
                    {
                        self.conflict(
                            input,
                            input,
                            Some(self.mir.hir[node.index()].location),
                            "diagnostic error must be String or BlameError".into(),
                        );
                    }
                    None
                } else {
                    Some(Task::DiagnosticInput { node, input })
                }
            }
            Task::Instantiate {
                origin: _,
                source,
                target,
                arguments,
                location,
            } => self.substitute_term(source, target, arguments, location),
            Task::Fit {
                node,
                expected,
                actual,
                contract,
            } => {
                if self
                    .pending_blocks
                    .get(actual.index())
                    .copied()
                    .unwrap_or(false)
                {
                    return Ok(Some(Task::Fit {
                        node,
                        expected,
                        actual,
                        contract,
                    }));
                }
                let expected_root = self.find(expected);
                let actual_root = self.find(actual);
                // A type constructor determines this slot. An argument must
                // wait for that shape rather than become the shared contract.
                if self.mir.ty_slots[expected_root.index()] == TypeState::Unknown
                    && self.type_result_slots[expected_root.index()]
                {
                    return Ok(Some(Task::Fit {
                        node,
                        expected,
                        actual,
                        contract,
                    }));
                }
                // An unresolved instance is not a free inference variable.
                // Its source may still supply an Unchecked/nominal boundary;
                // equality now would erase the directional conversion.
                if (self.term(expected_root).is_none()
                    && self.pending_instance_counts[expected_root.index()] > 0)
                    || (self.term(actual_root).is_none()
                        && self.pending_instance_counts[actual_root.index()] > 0)
                {
                    return Ok(Some(Task::Fit {
                        node,
                        expected,
                        actual,
                        contract,
                    }));
                }
                if self.mir.ty_slots[self.root(expected).index()] == TypeState::Unknown
                    && self
                        .term(actual)
                        .is_some_and(|term| term.constructor == TypeConstructor::Unchecked)
                {
                    return Ok(Some(Task::Fit {
                        node,
                        expected,
                        actual,
                        contract,
                    }));
                }
                if self
                    .term(expected)
                    .is_some_and(|term| matches!(term.constructor, TypeConstructor::Record(_)))
                    && self
                        .term(actual)
                        .is_some_and(|term| term.constructor == TypeConstructor::Unchecked)
                {
                    // A construction can supply fields before its annotation
                    // supplies nominal identity. Keep the completion edge
                    // directional until that identity arrives.
                    return Ok(Some(Task::Fit {
                        node,
                        expected,
                        actual,
                        contract,
                    }));
                }
                if self
                    .term(expected)
                    .is_some_and(|term| term.constructor == TypeConstructor::TypeOf)
                    && self
                        .term(actual)
                        .is_some_and(|term| term.constructor == TypeConstructor::Type)
                {
                    self.conflict(
                        expected,
                        actual,
                        Some(self.mir.hir[node.index()].location),
                        "Type metadata does not establish a specific TypeOf witness".into(),
                    );
                    return Ok(None);
                }
                if let (Some(expected_type), Some(actual_type)) =
                    (self.term(expected).cloned(), self.term(actual).cloned())
                    && matches!(expected_type.constructor, TypeConstructor::Nominal(_))
                    && actual_type.constructor == TypeConstructor::Unchecked
                {
                    self.equal(
                        expected,
                        actual_type.arguments[0],
                        Some(self.mir.hir[node.index()].location),
                    );
                    if actual.index() < self.mir.hir.len() {
                        self.mir.value_adjustments[actual.index()] = Some(expected);
                    } else {
                        self.conflict(
                            expected,
                            actual,
                            Some(self.mir.hir[node.index()].location),
                            "unchecked conversion requires a value boundary".into(),
                        );
                    }
                    None
                } else if self
                    .term(actual)
                    .is_some_and(|t| t.constructor == TypeConstructor::Never)
                {
                    // Bottom supplies a fallback only after other evidence has
                    // reached a fixed point; it must not overwrite an annotation.
                    self.bottom_candidates.push(expected);
                    None
                } else if let (Some(expected_type), Some(actual_type)) =
                    (self.term(expected).cloned(), self.term(actual).cloned())
                    && expected_type.constructor == TypeConstructor::Function
                    && actual_type.constructor == TypeConstructor::Function
                    && expected_type.arguments.len() == actual_type.arguments.len()
                {
                    // A function returning Never fits a declared return type;
                    // that is not equality between the two signatures. Keep
                    // the declared skeleton, and check the return separately
                    // after the body's own constraints have contributed evidence.
                    if actual.index() < self.mir.hir.len() {
                        self.mir.callable_boundaries[actual.index()] = Some(expected);
                    }
                    let last = expected_type.arguments.len() - 1;
                    self.revision += 1;
                    for (index, (expected, actual)) in expected_type
                        .arguments
                        .into_iter()
                        .zip(actual_type.arguments)
                        .enumerate()
                    {
                        if index == last {
                            self.fit(node, expected, actual);
                        } else {
                            self.equal(expected, actual, Some(self.mir.hir[node.index()].location));
                        }
                    }
                    None
                } else {
                    self.equal(expected, actual, Some(self.mir.hir[node.index()].location));
                    None
                }
            }
            Task::Join { node, values } => {
                if values.iter().any(|&value| {
                    self.term(value).is_some_and(|term| {
                        matches!(
                            term.constructor,
                            TypeConstructor::Type | TypeConstructor::TypeOf
                        )
                    })
                }) {
                    return Ok(self.metadata_join(node, values));
                }
                // Completion is directional, not equality between branch slots.
                // Prefer a checked branch as the join target, and leave each
                // unchecked source intact with an explicit value adjustment.
                if values.iter().any(|&value| {
                    self.term(value)
                        .is_some_and(|t| t.constructor == TypeConstructor::Unchecked)
                }) {
                    if values.iter().any(|&value| {
                        self.term(value).is_none()
                            && !matches!(
                                self.mir.ty_slots[self.root(value).index()],
                                TypeState::Conflicted(_)
                            )
                    }) {
                        return Ok(Some(Task::Join { node, values }));
                    }
                    if self.term(node.ty()).is_none() {
                        let target = values
                            .iter()
                            .copied()
                            .find(|&value| {
                                self.term(value).is_some_and(|t| {
                                    matches!(t.constructor, TypeConstructor::Nominal(_))
                                })
                            })
                            .or_else(|| {
                                values.iter().copied().find(|&value| {
                                    self.term(value)
                                        .is_some_and(|t| t.constructor != TypeConstructor::Never)
                                })
                            });
                        if let Some(target) = target {
                            self.same(node, target);
                        }
                    }
                    for value in values {
                        self.fit(node, node.ty(), value);
                    }
                    return Ok(None);
                }
                let mut unknown = false;
                let mut live = false;
                for &value in &values {
                    match self.term(value) {
                        Some(t) if t.constructor == TypeConstructor::Never => {}
                        Some(_) => {
                            self.same(node, value);
                            live = true;
                        }
                        None if matches!(
                            self.mir.ty_slots[self.root(value).index()],
                            TypeState::Conflicted(_)
                        ) =>
                        {
                            self.same(node, value);
                            live = true;
                        }
                        None => {
                            unknown = true;
                        }
                    }
                }
                if !unknown && !live {
                    self.assign(node, TypeConstructor::Never, vec![]);
                }
                if unknown {
                    Some(Task::Join { node, values })
                } else {
                    None
                }
            }
            Task::Call {
                node,
                callee,
                arguments,
            } => self.call(node, callee, arguments),
            Task::Projection {
                node,
                receiver,
                index,
            } => {
                let Some(term) = self.term(receiver).cloned() else {
                    return Ok(Some(Task::Projection {
                        node,
                        receiver,
                        index,
                    }));
                };
                match (index, &term.constructor) {
                    (Some(0), TypeConstructor::Nominal(symbol)) => {
                        if let Some((TypeOperation::Newtype, members)) =
                            self.nominal_members(*symbol, &term.arguments)
                            && let Some((_, Some(payload))) = members.first()
                        {
                            self.same(node, *payload);
                        } else {
                            self.conflict(
                                node.ty(),
                                node.ty(),
                                Some(self.mir.hir[node.index()].location),
                                format!(
                                    "{} has no item at index 0",
                                    self.diagnostic_type(receiver)
                                ),
                            );
                        }
                    }
                    (Some(i), TypeConstructor::Tuple | TypeConstructor::TupleLiteral)
                        if i < term.arguments.len() =>
                    {
                        self.same(node, term.arguments[i])
                    }
                    (
                        None,
                        TypeConstructor::Array
                        | TypeConstructor::ArrayLiteral
                        | TypeConstructor::Dict,
                    ) => {
                        let key = self.child(node, Role::Index).expect("index");
                        if term.constructor == TypeConstructor::Dict {
                            self.same(key, term.arguments[1]);
                        } else {
                            self.assign(key, TypeConstructor::Int, vec![]);
                        }
                        self.same(node, term.arguments[0]);
                    }
                    _ => self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        match index {
                            Some(index) => format!(
                                "{} has no item at index {index}",
                                self.diagnostic_type(receiver)
                            ),
                            None => format!(
                                "indexing requires an Array or Dict, found {}",
                                self.diagnostic_type(receiver)
                            ),
                        },
                    ),
                }
                None
            }
            Task::ConstructorPattern {
                node,
                constructor,
                payload,
            } => {
                let Some(term) = self.term(constructor).cloned() else {
                    return Ok(Some(Task::ConstructorPattern {
                        node,
                        constructor,
                        payload,
                    }));
                };
                if term.constructor == TypeConstructor::Function {
                    if term.arguments.len() != 2 || payload.is_none() {
                        self.conflict(
                            node.ty(),
                            node.ty(),
                            Some(self.mir.hir[node.index()].location),
                            if payload.is_none() {
                                "constructor pattern requires a payload pattern".into()
                            } else {
                                "constructor pattern requires a single payload argument".into()
                            },
                        );
                    } else {
                        self.equal(
                            payload.unwrap(),
                            term.arguments[0],
                            Some(self.mir.hir[node.index()].location),
                        );
                        self.same(node, term.arguments[1]);
                    }
                } else if payload.is_some() {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "nullary constructor has no payload".into(),
                    );
                } else {
                    self.same(node, constructor);
                }
                None
            }
            task => return Err(task),
        };
        Ok(result)
    }

    fn call(
        &mut self,
        node: HirId,
        callee: TypeSlotId,
        arguments: Vec<TypeSlotId>,
    ) -> Option<Task> {
        if matches!(
            self.mir.ty_slots[self.root(callee).index()],
            TypeState::Conflicted(_)
        ) {
            self.same(node, callee);
            return None;
        }
        let Some(term) = self.term(callee).cloned() else {
            if self
                .term(node.ty())
                .is_some_and(|term| term.constructor == TypeConstructor::Meta)
                || arguments.iter().any(|&argument| {
                    self.term(argument)
                        .is_some_and(|term| term.constructor == TypeConstructor::Meta)
                })
            {
                let raw = self.fresh();
                let meta = self.structure(TypeConstructor::Meta, vec![raw]);
                self.equal(callee, meta, Some(self.mir.hir[node.index()].location));
                return Some(Task::Call {
                    node,
                    callee,
                    arguments,
                });
            }
            if self.value_slots[self.root(callee).index()] {
                let mut signature = arguments;
                signature.push(node.ty());
                let signature = self.structure(TypeConstructor::Function, signature);
                self.equal(callee, signature, Some(self.mir.hir[node.index()].location));
                return None;
            }
            return Some(Task::Call {
                node,
                callee,
                arguments,
            });
        };
        match term.constructor {
            TypeConstructor::Function => {
                if term.arguments.len() != arguments.len() + 1 {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        format!(
                            "call expects {} arguments, found {}",
                            term.arguments.len().saturating_sub(1),
                            arguments.len()
                        ),
                    );
                } else {
                    for (&expected, &actual) in term.arguments.iter().zip(&arguments) {
                        self.fit(node, expected, actual);
                    }
                    self.same(node, *term.arguments.last().unwrap());
                }
            }
            TypeConstructor::StagedTypeFn(tf_id) => {
                return self.solve_staged_type_fn_call(node, callee, tf_id, arguments);
            }
            TypeConstructor::StagedFn(sf_id) => {
                return self.solve_staged_fn_call(node, callee, sf_id, arguments);
            }
            TypeConstructor::TypeFunction(function) => {
                if matches!(function, TypeFunction::Tuple | TypeFunction::Func) {
                    let expected = if function == TypeFunction::Tuple {
                        1
                    } else {
                        2
                    };
                    if arguments.len() != expected {
                        self.conflict(
                            node.ty(),
                            node.ty(),
                            Some(self.mir.hir[node.index()].location),
                            format!(
                                "type constructor expected {expected} arguments, got {}",
                                arguments.len()
                            ),
                        );
                        return None;
                    }
                }
                if matches!(function, TypeFunction::Tuple | TypeFunction::Func)
                    && !arguments.is_empty()
                    && let Some(list) = self.term(arguments[0]).cloned()
                    && list.constructor == TypeConstructor::ArrayLiteral
                {
                    let mut raw = vec![];
                    for argument in list.arguments {
                        let ty = self.fresh();
                        let meta = self.structure(TypeConstructor::Meta, vec![ty]);
                        self.equal(argument, meta, Some(self.mir.hir[node.index()].location));
                        raw.push(ty);
                    }
                    let list = self.structure(TypeConstructor::TypeList, raw.clone());
                    self.link_proxy(arguments[0], list);
                    if function == TypeFunction::Func && arguments.len() == 2 {
                        let result = self.fresh();
                        let meta = self.structure(TypeConstructor::Meta, vec![result]);
                        self.equal(
                            arguments[1],
                            meta,
                            Some(self.mir.hir[node.index()].location),
                        );
                        raw.push(result);
                    } else if function != TypeFunction::Tuple || arguments.len() != 1 {
                        self.conflict(
                            node.ty(),
                            node.ty(),
                            Some(self.mir.hir[node.index()].location),
                            "type constructor arity mismatch".into(),
                        );
                        return None;
                    }
                    let ty = self.structure(
                        if function == TypeFunction::Tuple {
                            TypeConstructor::Tuple
                        } else {
                            TypeConstructor::Function
                        },
                        raw,
                    );
                    self.assign(node, TypeConstructor::Meta, vec![ty]);
                    return None;
                }
                if matches!(function, TypeFunction::Tuple | TypeFunction::Func) {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "type constructor requires a static type list as its first argument".into(),
                    );
                    return None;
                }
                let (cons, arity) = match function {
                    TypeFunction::Array => (TypeConstructor::Array, 1),
                    TypeFunction::Map => (TypeConstructor::Dict, 2),
                    TypeFunction::Option => (TypeConstructor::Option, 1),
                    TypeFunction::Result => (TypeConstructor::Result, 2),
                    TypeFunction::FoldControl => (TypeConstructor::FoldControl, 2),
                    TypeFunction::TypeOf => (TypeConstructor::TypeOf, 1),
                    TypeFunction::Unchecked => (TypeConstructor::Unchecked, 1),
                    TypeFunction::Tuple | TypeFunction::Func => {
                        unreachable!("list constructors handled above")
                    }
                };
                if arguments.len() != arity {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        "type constructor arity mismatch".into(),
                    );
                } else {
                    let mut raw = vec![];
                    for argument in arguments {
                        let slot = self.fresh();
                        let meta = self.structure(TypeConstructor::Meta, vec![slot]);
                        self.equal(argument, meta, Some(self.mir.hir[node.index()].location));
                        raw.push(slot);
                    }
                    if function == TypeFunction::Unchecked {
                        self.tasks.push(Task::Unchecked {
                            node,
                            argument: raw[0],
                        });
                    }
                    // Column maps store value first internally, preserving the collection element convention.
                    if function == TypeFunction::Map {
                        raw.swap(0, 1);
                    }
                    let ty = self.structure(cons, raw);
                    self.assign(node, TypeConstructor::Meta, vec![ty]);
                }
            }
            TypeConstructor::Meta => {
                // A generic alias can expand to any type constructor. Bind
                // its declared parameter instances, not the shape of its body.
                let instances = self
                    .child(node, Role::Callee)
                    .map(|syntax| self.mir.type_instances[syntax.index()].clone())
                    .unwrap_or_default();
                if !instances.is_empty() && arguments.len() != instances.len() {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        format!(
                            "type constructor expected {} arguments, got {}",
                            instances.len(),
                            arguments.len()
                        ),
                    );
                    return None;
                }
                if !instances.is_empty()
                    && arguments
                        .iter()
                        .any(|&argument| self.term(argument).is_none())
                {
                    return Some(Task::Call {
                        node,
                        callee,
                        arguments,
                    });
                }
                if !instances.is_empty()
                    && arguments.len() == instances.len()
                    && arguments.iter().all(|&argument| {
                        self.term(argument)
                            .is_some_and(|ty| ty.constructor == TypeConstructor::Meta)
                    })
                {
                    for ((_, parameter), argument) in instances.into_iter().zip(arguments) {
                        let meta = self.structure(TypeConstructor::Meta, vec![parameter]);
                        self.equal(argument, meta, Some(self.mir.hir[node.index()].location));
                    }
                    self.type_result(node, callee);
                    return None;
                }
                let Some(raw) = self.term(term.arguments[0]).cloned() else {
                    return Some(Task::Call {
                        node,
                        callee,
                        arguments,
                    });
                };
                if let TypeConstructor::Nominal(symbol) = raw.constructor {
                    let definition =
                        &self.mir.type_definitions[self.nominal_index[symbol.index()].unwrap()];
                    if !definition.parameters.is_empty()
                        && arguments.len() == definition.parameters.len()
                        && arguments.iter().all(|&a| {
                            self.term(a)
                                .is_some_and(|t| t.constructor == TypeConstructor::Meta)
                        })
                    {
                        for (&parameter, &argument) in raw.arguments.iter().zip(&arguments) {
                            let meta = self.structure(TypeConstructor::Meta, vec![parameter]);
                            self.equal(argument, meta, Some(self.mir.hir[node.index()].location));
                        }
                        self.type_result(node, callee);
                    } else if arguments.iter().any(|&a| self.term(a).is_none()) {
                        return Some(Task::Call {
                            node,
                            callee,
                            arguments,
                        });
                    } else {
                        self.conflict(
                            node.ty(),
                            node.ty(),
                            Some(self.mir.hir[node.index()].location),
                            "invalid nominal type application".into(),
                        );
                    }
                } else {
                    self.conflict(
                        node.ty(),
                        node.ty(),
                        Some(self.mir.hir[node.index()].location),
                        format!("cannot call value of type {}", self.diagnostic_type(callee)),
                    );
                }
            }
            _ => self.conflict(
                node.ty(),
                node.ty(),
                Some(self.mir.hir[node.index()].location),
                format!("cannot call value of type {}", self.diagnostic_type(callee)),
            ),
        }
        None
    }

    /// Contextual record construction and metadata widening. This is static
    /// evidence, not a runtime conversion or a second attempt at inference.
    pub(super) fn compatible_structure(
        &mut self,
        left: TypeSlotId,
        right: TypeSlotId,
        location: Option<Location>,
        pending: &mut std::collections::VecDeque<(TypeSlotId, TypeSlotId)>,
    ) -> bool {
        let a = self.term(left).unwrap().clone();
        let b = self.term(right).unwrap().clone();
        if (a.constructor == TypeConstructor::Tuple
            && b.constructor == TypeConstructor::TupleLiteral)
            || (b.constructor == TypeConstructor::Tuple
                && a.constructor == TypeConstructor::TupleLiteral)
        {
            let (expected, actual, target, items) = if a.constructor == TypeConstructor::Tuple {
                (left, right, a.arguments, b.arguments)
            } else {
                (right, left, b.arguments, a.arguments)
            };
            if target.len() != items.len() {
                return false;
            }
            for (expected, actual) in target.into_iter().zip(items) {
                if actual.index() < self.mir.hir.len() {
                    self.fit(HirId(actual.0), expected, actual);
                } else {
                    pending.push_back((expected, actual));
                }
            }
            self.link_proxy(actual, expected);
            self.revision += 1;
            return true;
        }
        if a.constructor == TypeConstructor::ArrayLiteral
            && b.constructor == TypeConstructor::ArrayLiteral
        {
            let mut elements = vec![];
            for items in [a.arguments, b.arguments] {
                let element = self.fresh();
                for item in items {
                    if self
                        .term(item)
                        .is_some_and(|term| term.constructor == TypeConstructor::Never)
                    {
                        self.bottom_candidates.push(element);
                    } else {
                        pending.push_back((element, item));
                    }
                }
                elements.push(element);
            }
            pending.push_back((elements[0], elements[1]));
            let left_array = self.structure(TypeConstructor::Array, vec![elements[0]]);
            let right_array = self.structure(TypeConstructor::Array, vec![elements[1]]);
            self.link_proxy(left, left_array);
            self.link_proxy(right, right_array);
            self.revision += 1;
            return true;
        }
        if (a.constructor == TypeConstructor::Array
            && b.constructor == TypeConstructor::ArrayLiteral)
            || (b.constructor == TypeConstructor::Array
                && a.constructor == TypeConstructor::ArrayLiteral)
        {
            let (actual, element, items) = if a.constructor == TypeConstructor::Array {
                (right, a.arguments[0], b.arguments)
            } else {
                (left, b.arguments[0], a.arguments)
            };
            for &item in &items {
                if item.index() < self.mir.hir.len() {
                    self.fit(HirId(item.0), element, item);
                } else {
                    pending.push_back((element, item));
                }
            }
            let own_element = self.fresh();
            for item in items {
                // Fit may still be queued. An explicit checked boundary owns
                // the resulting element type; the fit task installs its check.
                let item = if self
                    .term(item)
                    .is_some_and(|term| term.constructor == TypeConstructor::TypeOf)
                    && self
                        .term(element)
                        .is_some_and(|term| term.constructor == TypeConstructor::Type)
                {
                    element
                } else if self
                    .term(item)
                    .is_some_and(|term| term.constructor == TypeConstructor::Unchecked)
                    && self
                        .term(element)
                        .is_some_and(|term| term.constructor != TypeConstructor::Unchecked)
                {
                    element
                } else {
                    self.mir
                        .value_adjustments
                        .get(item.index())
                        .copied()
                        .flatten()
                        .unwrap_or(item)
                };
                if self
                    .term(item)
                    .is_some_and(|term| term.constructor == TypeConstructor::Never)
                {
                    self.bottom_candidates.push(own_element);
                } else {
                    pending.push_back((own_element, item));
                }
            }
            pending.push_back((own_element, element));
            let array = self.structure(TypeConstructor::Array, vec![own_element]);
            self.link_proxy(actual, array);
            self.revision += 1;
            return true;
        }
        if a.constructor == TypeConstructor::Never || b.constructor == TypeConstructor::Never {
            return true;
        }
        if (a.constructor == TypeConstructor::Type && b.constructor == TypeConstructor::TypeOf)
            || (b.constructor == TypeConstructor::Type && a.constructor == TypeConstructor::TypeOf)
        {
            return true;
        }
        let (expected, actual, nominal, record) =
            if matches!(b.constructor, TypeConstructor::Record(_)) {
                (left, right, a, b)
            } else if matches!(a.constructor, TypeConstructor::Record(_)) {
                (right, left, b, a)
            } else {
                return false;
            };
        let TypeConstructor::Record(names) = record.constructor else {
            unreachable!()
        };
        let fields = match nominal.constructor {
            TypeConstructor::Unchecked => {
                let Some(owner) = self.term(nominal.arguments[0]).cloned() else {
                    self.tasks.push(Task::ShapeEqual {
                        left,
                        right,
                        location,
                        origin: self.constraint_origin,
                    });
                    return true;
                };
                if matches!(owner.constructor, TypeConstructor::Record(_)) {
                    // Other constructions may have supplied provisional
                    // fields to this owner before its nominal annotation.
                    self.tasks.push(Task::ShapeEqual {
                        left,
                        right,
                        location,
                        origin: self.constraint_origin,
                    });
                    return true;
                }
                let TypeConstructor::Nominal(symbol) = owner.constructor else {
                    return false;
                };
                let Some((TypeOperation::Struct, members)) =
                    self.nominal_members(symbol, &owner.arguments)
                else {
                    return false;
                };
                members
                    .into_iter()
                    .map(|(name, ty)| (name, ty.unwrap()))
                    .collect::<Vec<_>>()
            }
            TypeConstructor::Nominal(symbol) => {
                let Some((TypeOperation::Struct, members)) =
                    self.nominal_members(symbol, &nominal.arguments)
                else {
                    return false;
                };
                members
                    .into_iter()
                    .map(|(n, t)| (n, t.unwrap()))
                    .collect::<Vec<_>>()
            }
            TypeConstructor::Dict => names
                .iter()
                .map(|name| (name.clone(), nominal.arguments[0]))
                .collect(),
            _ => return false,
        };
        if fields.len() != names.len() || fields.iter().any(|(name, _)| !names.contains(name)) {
            return false;
        }
        for (name, ty) in fields {
            let index = names.iter().position(|n| n == &name).unwrap();
            let value = record.arguments[index];
            if value.index() < self.mir.hir.len() {
                self.fit(HirId(value.0), ty, value);
            } else {
                pending.push_back((ty, value));
            }
        }
        self.link_proxy(actual, expected);
        self.revision += 1;
        true
    }

    pub(super) fn finish_literals(&mut self) -> bool {
        let mut changed = false;
        let count = self.mir.ty_slots.len();
        let mut slot_locations: Option<Vec<Option<Location>>> = None;
        for index in 0..count {
            let slot = TypeSlotId(index as u32);
            let TypeState::Structure(term_id) = self.mir.ty_slots[index] else {
                continue;
            };
            let constructor = &self.mir.type_terms[term_id.index()].constructor;
            if *constructor != TypeConstructor::TupleLiteral
                && *constructor != TypeConstructor::ArrayLiteral
            {
                continue;
            }
            let term = self.mir.type_terms[term_id.index()].clone();
            if term.constructor == TypeConstructor::TupleLiteral {
                let tuple = self.structure(TypeConstructor::Tuple, term.arguments);
                self.link_proxy(slot, tuple);
                self.revision += 1;
                changed = true;
                continue;
            }
            let element = if term.arguments.is_empty() {
                // Empty literals contribute no element evidence. A delayed
                // member or generic call may still supply the concrete type.
                let element = self.fresh();
                self.literal_bottom_candidates.push(element);
                element
            } else {
                self.fresh()
            };
            let location = if term.arguments.is_empty() {
                None
            } else {
                let locs = slot_locations.get_or_insert_with(|| {
                    let mut locs = vec![None; self.mir.ty_slots.len()];
                    for i in 0..self.mir.hir.len() {
                        let root = self.find(TypeSlotId(i as u32));
                        if locs[root.index()].is_none() {
                            locs[root.index()] = Some(self.mir.hir[i].location);
                        }
                    }
                    locs
                });
                locs.get(slot.index()).copied().flatten()
            };
            for item in term.arguments {
                if self
                    .term(item)
                    .is_some_and(|term| term.constructor == TypeConstructor::Never)
                {
                    self.bottom_candidates.push(element);
                } else {
                    self.equal(element, item, location);
                }
            }
            let array = self.structure(TypeConstructor::Array, vec![element]);
            self.link_proxy(slot, array);
            self.revision += 1;
            changed = true;
        }
        changed
    }
}
