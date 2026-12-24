use super::*;
use std::collections::BTreeMap;

impl Solver<'_> {
    pub(super) fn native_type(&mut self, symbol: SymbolId) -> Option<TypeSlotId> {
        let declaration = &self.mir.symbols[symbol.index()];
        let id = declaration.native_type?;
        let native = self.mir.modules[declaration.module?.index()]
            .native
            .as_ref()?;
        let rule = native
            .types
            .iter()
            .find(|(slot, _)| *slot == id.slot)?
            .1
            .clone();
        Some(match rule {
            NativeTypeRule::Constructor(function) => {
                self.structure(TypeConstructor::TypeFunction(function), vec![])
            }
            NativeTypeRule::Primitive(constructor) => {
                let raw = self.structure(constructor, vec![]);
                self.structure(TypeConstructor::Meta, vec![raw])
            }
            NativeTypeRule::Opaque => {
                let raw = self.structure(TypeConstructor::Native(id), vec![]);
                self.structure(TypeConstructor::Meta, vec![raw])
            }
        })
    }
    pub(super) fn prepare_definitions(&mut self) {
        for symbol in &self.mir.symbols {
            if symbol.kind != SymbolKind::Export {
                continue;
            }
            for &declaration in &symbol.declarations {
                if let Some(value) = self.child(declaration, Role::Value) {
                    // A public alias publishes a scheme; it is not a
                    // monomorphic use of the exported function.
                    self.scheme_references[value.index()] = true;
                }
            }
        }
        for index in 0..self.mir.hir.len() {
            let administrative = match &self.mir.hir[index].kind {
                HirKind::Binding {
                    kind: BindingKind::Export,
                    ..
                } => true,
                HirKind::Binding {
                    kind: BindingKind::Import,
                    imported,
                    ..
                } => imported.as_deref() != Some("data"),
                _ => false,
            };
            if administrative {
                let root = HirId(index as u32);
                let export = matches!(
                    self.mir.hir[index].kind,
                    HirKind::Binding {
                        kind: BindingKind::Export,
                        ..
                    }
                );
                let mut pending = vec![root];
                while let Some(node) = pending.pop() {
                    self.administrative[node.index()] = true;
                    pending.extend(
                        self.mir.hir[node.index()]
                            .children
                            .iter()
                            .filter(|edge| !(export && node == root && edge.role == Role::Value))
                            .map(|edge| edge.node),
                    );
                }
            }
        }
        self.mir
            .symbol_generics
            .resize_with(self.mir.symbols.len(), Vec::new);
        for index in 0..self.mir.symbols.len() {
            let declarations = self.mir.symbols[index].declarations.clone();
            for declaration in declarations {
                let parameters = self
                    .children(declaration, Role::TypeParameter)
                    .into_iter()
                    .filter_map(|node| self.mir.hir_symbols[node.index()])
                    .collect::<Vec<_>>();
                if !parameters.is_empty() {
                    self.mir.symbol_generics[index] = parameters.clone();
                }
                if let Some(value) = self.child(declaration, Role::Value)
                    && let HirKind::TypeOperation(
                        operation @ (TypeOperation::Struct
                        | TypeOperation::Enum
                        | TypeOperation::Newtype),
                    ) = self.mir.hir[value.index()].kind
                {
                    let symbol = SymbolId(index as u32);
                    let mut members = vec![];
                    for field in self.children(value, Role::Field) {
                        let HirKind::TypeMember { name, nullary } =
                            &self.mir.hir[field.index()].kind
                        else {
                            unreachable!()
                        };
                        let name = name.clone();
                        let payload = if *nullary { None } else { Some(self.fresh()) };
                        members.push(TypeMember {
                            name,
                            syntax: field,
                            payload,
                        });
                    }
                    members.sort_by(|a, b| a.name.cmp(&b.name));
                    self.nominal_index[index] = Some(self.mir.type_definitions.len());
                    self.nominal_owner[value.index()] = Some(symbol);
                    self.mir.type_definitions.push(TypeDefinition {
                        symbol,
                        operation,
                        parameters: parameters.clone(),
                        members,
                    });
                    let arguments = parameters
                        .iter()
                        .map(|&p| self.structure(TypeConstructor::Parameter(p), vec![]))
                        .collect();
                    let raw = self.structure(TypeConstructor::Nominal(symbol), arguments);
                    self.assign(value, TypeConstructor::Meta, vec![raw]);
                }
            }
        }
        for index in 0..self.mir.symbols.len() {
            if let ResolveState::Bound(target) = self.mir.symbols[index].resolution {
                self.mir.symbol_generics[index] = self.mir.symbol_generics[target.index()].clone();
            }
        }
        // Merge impl-level type parameters ahead of each inherent impl member's own parameters.
        for index in 0..self.mir.symbols.len() {
            if self.mir.symbols[index].kind != SymbolKind::Declaration(BindingKind::InherentImpl) {
                continue;
            }
            let impl_params = self.mir.symbol_generics[index].clone();
            let impl_param_names: Vec<String> = impl_params
                .iter()
                .map(|p| self.mir.symbols[p.index()].name.clone())
                .collect();
            let Some(&decl) = self.mir.symbols[index].declarations.first() else {
                continue;
            };
            let Some(block) = self.child(decl, Role::Value) else {
                continue;
            };
            for member_node in self.mir.hir[block.index()]
                .children
                .iter()
                .filter(|e| matches!(e.role, Role::PublicMember | Role::PrivateMember))
                .map(|e| e.node)
                .collect::<Vec<_>>()
            {
                let Some(member_sym) = self.mir.hir_symbols[member_node.index()] else {
                    continue;
                };
                let method_params = self.mir.symbol_generics[member_sym.index()].clone();
                let mut merged = impl_params.clone();
                for mp in method_params {
                    let mp_name = self.mir.symbols[mp.index()].name.clone();
                    if impl_param_names.iter().any(|n| n == &mp_name) {
                        let loc = self.mir.symbols[mp.index()]
                            .declarations
                            .first()
                            .map_or(self.mir.hir[member_node.index()].location, |d| {
                                self.mir.hir[d.index()].location
                            });
                        self.mir.diagnostics.push(Diagnostic::error(
                            format!("method type parameter `{mp_name}` shadows impl type parameter"),
                            loc,
                        ));
                    } else {
                        merged.push(mp);
                    }
                }
                self.mir.symbol_generics[member_sym.index()] = merged;
            }
        }
        // Parent relationships are syntax facts; returns never search environments.
        self.mir.propagation_boundaries = vec![None; self.mir.hir.len()];
        let mut pending = self
            .mir
            .modules
            .iter()
            .filter_map(|m| match m.state {
                ModuleState::Source { body, .. } | ModuleState::Data { body } => {
                    Some((body, None, body))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        while let Some((node, inherited, boundary)) = pending.pop() {
            let boundary = if matches!(self.mir.hir[node.index()].kind, HirKind::Closure) {
                node
            } else {
                boundary
            };
            let target = if matches!(self.mir.hir[node.index()].kind, HirKind::Closure) {
                self.child(node, Role::ReturnType).map(HirId::ty)
            } else {
                inherited
            };
            self.return_slots[node.index()] = target;
            if matches!(self.mir.hir[node.index()].kind, HirKind::Propagate) {
                self.mir.propagation_boundaries[node.index()] = Some(boundary);
            }
            pending.extend(
                self.mir.hir[node.index()]
                    .children
                    .iter()
                    .map(|edge| (edge.node, target, boundary)),
            );
        }
    }

    pub(super) fn reference_type(&mut self, node: HirId, symbol: SymbolId) {
        if self.scheme_references[node.index()] {
            self.same(node, self.mir.symbol_types[symbol.index()]);
            return;
        }
        if self
            .generalizations
            .get(symbol.index())
            .is_some_and(Option::is_some)
        {
            self.pending_references[node.index()] = true;
            self.tasks.push(Task::Reference { node, symbol });
            return;
        }
        if matches!(self.mir.hir[node.index()].kind, HirKind::PatternName(_))
            && self.mir.symbols[symbol.index()].kind != SymbolKind::Pattern
            && self
                .term(self.mir.symbol_types[symbol.index()])
                .is_some_and(|term| term.constructor == TypeConstructor::Function)
        {
            self.conflict(
                node.ty(),
                node.ty(),
                Some(self.mir.hir[node.index()].location),
                "constructor pattern requires a payload pattern".into(),
            );
            return;
        }
        let parameters = self.mir.symbol_generics[symbol.index()].clone();
        let target = if !self.type_uses[node.index()]
            && matches!(
                self.mir.symbols[symbol.index()].kind,
                SymbolKind::Declaration(BindingKind::Type)
            ) {
            let source = self.fresh();
            self.tasks.push(Task::TypeFacet { node, source });
            source
        } else {
            node.ty()
        };
        if parameters.is_empty() {
            self.equal(
                target,
                self.mir.symbol_types[symbol.index()],
                Some(self.mir.hir[node.index()].location),
            );
            return;
        }
        let arguments = parameters
            .into_iter()
            .map(|p| (p, self.fresh()))
            .collect::<Vec<_>>();
        self.mir.type_instances[node.index()] = arguments.clone();
        for &(parameter, subject) in &arguments {
            let declarations = self.mir.symbols[parameter.index()].declarations.clone();
            for declaration in declarations {
                for bound in self.children(declaration, Role::Bound) {
                    let bound = self.instantiate(
                        bound.ty(),
                        &arguments,
                        Some(self.mir.hir[node.index()].location),
                    );
                    self.mir.bound_requirements.push(BoundRequirement {
                        subject,
                        bound,
                        reference: node,
                        state: BoundState::Pending,
                        evidence: None,
                    });
                }
            }
        }
        self.add_pending_instance(target);
        self.tasks.push(Task::Instantiate {
            origin: self.constraint_origin,
            source: self.mir.symbol_types[symbol.index()],
            target,
            arguments,
            location: Some(self.mir.hir[node.index()].location),
        });
    }

    pub(super) fn instantiate(
        &mut self,
        source: TypeSlotId,
        arguments: &[(SymbolId, TypeSlotId)],
        location: Option<Location>,
    ) -> TypeSlotId {
        let target = self.fresh();
        self.add_pending_instance(target);
        self.tasks.push(Task::Instantiate {
            origin: self.constraint_origin,
            source,
            target,
            arguments: arguments.to_vec(),
            location,
        });
        target
    }

    pub(super) fn nominal_members(
        &mut self,
        symbol: SymbolId,
        arguments: &[TypeSlotId],
    ) -> Option<(TypeOperation, Vec<(String, Option<TypeSlotId>)>)> {
        let definition = &self.mir.type_definitions[self.nominal_index[symbol.index()]?];
        let operation = definition.operation;
        let substitutions = definition
            .parameters
            .iter()
            .copied()
            .zip(arguments.iter().copied())
            .collect::<Vec<_>>();
        let members = definition
            .members
            .iter()
            .map(|m| {
                (
                    m.name.clone(),
                    m.payload,
                    self.mir.hir[m.syntax.index()].location,
                )
            })
            .collect::<Vec<_>>();
        Some((
            operation,
            members
                .into_iter()
                .map(|(name, payload, location)| {
                    (
                        name,
                        payload.map(|slot| self.instantiate(slot, &substitutions, Some(location))),
                    )
                })
                .collect(),
        ))
    }

    pub(super) fn type_operation(&mut self, node: HirId) {
        let Some(owner) = self.nominal_owner[node.index()] else {
            self.unsupported(node);
            return;
        };
        let definition = &self.mir.type_definitions[self.nominal_index[owner.index()].unwrap()];
        let members = definition
            .members
            .iter()
            .map(|m| (m.syntax, m.payload))
            .collect::<Vec<_>>();
        for (syntax, payload) in members {
            if let Some(payload) = payload {
                let annotation = self
                    .child(syntax, Role::Annotation)
                    .expect("payload annotation");
                self.assign(annotation, TypeConstructor::Meta, vec![payload]);
                self.same(syntax, annotation.ty());
            } else {
                self.assign(syntax, TypeConstructor::Tuple, vec![]);
            }
        }
    }

    pub(super) fn substitute_term(
        &mut self,
        source: TypeSlotId,
        target: TypeSlotId,
        arguments: Vec<(SymbolId, TypeSlotId)>,
        location: Option<Location>,
    ) -> Option<Task> {
        if let TypeState::Conflicted(id) = self.mir.ty_slots[self.root(source).index()] {
            self.remove_pending_instance(target);
            let root = self.root(target);
            self.mir.ty_slots[root.index()] = TypeState::Conflicted(id);
            self.revision += 1;
            return None;
        }
        let Some(term) = self.term(source).cloned() else {
            return Some(Task::Instantiate {
                origin: self.constraint_origin,
                source,
                target,
                arguments,
                location,
            });
        };
        if self.remove_pending_instance(target) {
            // Retiring the producer can unblock a directional constraint even
            // when its parameter already aliases the same unknown slot.
            self.revision += 1;
        }
        if let TypeConstructor::Parameter(parameter) = term.constructor {
            if let Some((_, argument)) = arguments.iter().find(|(p, _)| *p == parameter) {
                self.equal(target, *argument, location);
                return None;
            }
        }
        // Preserve sharing within this constructor; child templates are filled later.
        let mut children = BTreeMap::new();
        let mut result = vec![];
        for child in term.arguments {
            let root = self.root(child);
            let next = if let Some(&slot) = children.get(&root) {
                slot
            } else {
                let slot = self.instantiate(root, &arguments, location);
                children.insert(root, slot);
                slot
            };
            result.push(next);
        }
        let provisional = matches!(
            term.constructor,
            TypeConstructor::Record(_)
                | TypeConstructor::ArrayLiteral
                | TypeConstructor::TupleLiteral
        );
        let constructor = term.constructor;
        let instance = self.structure(constructor.clone(), result);
        self.equal(target, instance, location);
        // An inferred record/array literal can later receive its declared
        // nominal/collection identity. Keep that evidence edge alive: copying
        // only its initial fields loses phantom generic arguments on refinement.
        provisional.then_some(Task::RefineInstance {
            source,
            target,
            arguments,
            location,
            constructor,
            origin: self.constraint_origin,
        })
    }
}
