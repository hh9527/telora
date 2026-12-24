use super::*;

impl Solver<'_> {
    pub(super) fn member(
        &mut self,
        node: HirId,
        receiver: TypeSlotId,
        name: String,
    ) -> Option<Task> {
        let Some(mut term) = self.term(receiver).cloned() else {
            return Some(Task::Member {
                node,
                receiver,
                name,
            });
        };
        let mut ty = receiver;
        let mut metadata = false;
        if term.constructor == TypeConstructor::Unchecked {
            ty = term.arguments[0];
            let Some(raw) = self.term(ty).cloned() else {
                return Some(Task::Member {
                    node,
                    receiver,
                    name,
                });
            };
            term = raw;
        }
        if term.constructor == TypeConstructor::Meta {
            ty = term.arguments[0];
            let Some(raw) = self.term(ty).cloned() else {
                return Some(Task::Member {
                    node,
                    receiver,
                    name,
                });
            };
            term = raw;
            metadata = true;
        } else if let TypeConstructor::TypeFunction(function) = term.constructor {
            let (cons, arity) = match function {
                TypeFunction::Array => (TypeConstructor::Array, 1),
                TypeFunction::Map => (TypeConstructor::Dict, 2),
                TypeFunction::Option => (TypeConstructor::Option, 1),
                TypeFunction::Result => (TypeConstructor::Result, 2),
                TypeFunction::FoldControl => (TypeConstructor::FoldControl, 2),
                _ => {
                    self.bad_member(node, receiver, &name);
                    return None;
                }
            };
            let args = (0..arity).map(|_| self.fresh()).collect();
            ty = self.structure(cons, args);
            term = self.term(ty).unwrap().clone();
            metadata = true;
        }
        let is_method_target = matches!(self.mir.hir[node.index()].kind, HirKind::MethodTarget);
        if is_method_target && !metadata {
            return self.resolve_method_call(node, receiver, &term, name);
        }
        let payload = match &term.constructor {
            TypeConstructor::Dict if !metadata => {
                let string = self.structure(TypeConstructor::String, vec![]);
                self.equal(
                    term.arguments[1],
                    string,
                    Some(self.mir.hir[node.index()].location),
                );
                self.same(node, term.arguments[0]);
                self.mir.member_selections[node.index()] = Some(MemberSelection::DictField);
                return None;
            }
            TypeConstructor::Record(fields) if !metadata => {
                if let Some(index) = fields.iter().position(|f| f == &name) {
                    self.same(node, term.arguments[index]);
                    self.mir.member_selections[node.index()] = Some(MemberSelection::RecordField);
                } else {
                    self.bad_member(node, receiver, &name);
                }
                return None;
            }
            TypeConstructor::Nominal(symbol) => {
                let Some((operation, members)) = self.nominal_members(*symbol, &term.arguments)
                else {
                    self.bad_member(node, receiver, &name);
                    return None;
                };
                let Some((index, (_, payload))) = members
                    .into_iter()
                    .enumerate()
                    .find(|(_, (n, _))| n == &name)
                else {
                    if metadata && self.resolve_inherent_assoc(node, receiver, ty, &name) {
                        return None;
                    }
                    self.bad_member(node, receiver, &name);
                    return None;
                };
                if metadata && self.is_trait(*symbol) {
                    self.mir.member_selections[node.index()] = Some(MemberSelection::TraitMember {
                        index: index as u32,
                        implementation: None,
                    });
                    self.same(node, payload.unwrap());
                    let bound = self.structure(TypeConstructor::Meta, vec![ty]);
                    self.mir.bound_requirements.push(BoundRequirement {
                        subject: term.arguments[0],
                        bound,
                        reference: node,
                        state: BoundState::Pending,
                        evidence: None,
                    });
                    return None;
                }
                if operation == TypeOperation::Struct && !metadata {
                    self.same(node, payload.unwrap());
                    self.mir.member_selections[node.index()] = Some(MemberSelection::RecordField);
                    return None;
                }
                if operation != TypeOperation::Enum || !metadata {
                    if metadata && self.resolve_inherent_assoc(node, receiver, ty, &name) {
                        return None;
                    }
                    self.bad_member(node, receiver, &name);
                    return None;
                }
                self.mir.member_selections[node.index()] = Some(MemberSelection::EnumVariant {
                    index: index as u32,
                });
                payload
            }
            TypeConstructor::Bool if metadata && matches!(name.as_str(), "True" | "False") => {
                self.mir.member_selections[node.index()] =
                    Some(MemberSelection::Boolean(name == "True"));
                None
            }
            TypeConstructor::Option if metadata => match name.as_str() {
                "Some" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 1 });
                    Some(term.arguments[0])
                }
                "None" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 0 });
                    None
                }
                _ => {
                    self.bad_member(node, receiver, &name);
                    return None;
                }
            },
            TypeConstructor::Result if metadata => match name.as_str() {
                "Ok" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 1 });
                    Some(term.arguments[0])
                }
                "Err" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 0 });
                    Some(term.arguments[1])
                }
                _ => {
                    self.bad_member(node, receiver, &name);
                    return None;
                }
            },
            TypeConstructor::FoldControl if metadata => match name.as_str() {
                "Continue" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 1 });
                    Some(term.arguments[0])
                }
                "Break" => {
                    self.mir.member_selections[node.index()] =
                        Some(MemberSelection::EnumVariant { index: 0 });
                    Some(term.arguments[1])
                }
                _ => {
                    self.bad_member(node, receiver, &name);
                    return None;
                }
            },
            _ => {
                if metadata
                    && self.resolve_inherent_assoc(node, receiver, ty, &name)
                {
                    return None;
                }
                self.bad_member(node, receiver, &name);
                return None;
            }
        };
        if let Some(payload) = payload {
            self.assign(node, TypeConstructor::Function, vec![payload, ty]);
        } else {
            self.same(node, ty);
        }
        None
    }
    fn bad_member(&mut self, node: HirId, receiver: TypeSlotId, name: &str) {
        let mut raw = receiver;
        let mut metadata = false;
        while let Some(term) = self.term(raw) {
            match term.constructor {
                TypeConstructor::Meta | TypeConstructor::Unchecked => {
                    metadata |= term.constructor == TypeConstructor::Meta;
                    raw = term.arguments[0];
                }
                _ => break,
            }
        }
        let ty = self.diagnostic_type(raw);
        let message = match self.term(raw).map(|term| &term.constructor) {
            Some(TypeConstructor::Nominal(symbol))
                if self.nominal_index[symbol.index()].is_some_and(|index| {
                    self.mir.type_definitions[index].operation == TypeOperation::Enum
                }) =>
            {
                format!("enum {ty} has no member {name:?}")
            }
            Some(TypeConstructor::Record(_)) if !metadata => {
                format!("record {ty} has no field {name:?}")
            }
            Some(TypeConstructor::Nominal(_)) if !metadata => format!("{ty} has no field {name:?}"),
            _ if metadata => format!("type {ty} has no member {name:?}"),
            _ => format!("cannot access field {name:?} on {ty}"),
        };
        self.conflict(
            node.ty(),
            node.ty(),
            Some(self.mir.hir[node.index()].location),
            message,
        );
    }

    fn push_generic_bounds_for_args(
        &mut self,
        node: HirId,
        arguments: &[(SymbolId, TypeSlotId)],
    ) {
        let loc = Some(self.mir.hir[node.index()].location);
        for &(parameter, subject) in arguments {
            let declarations = self.mir.symbols[parameter.index()].declarations.clone();
            for declaration in declarations {
                for bound in self.children(declaration, Role::Bound) {
                    let bound = self.instantiate(bound.ty(), arguments, loc);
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
    }

    fn resolve_method_call(
        &mut self,
        node: HirId,
        receiver: TypeSlotId,
        term: &TypeTerm,
        name: String,
    ) -> Option<Task> {
        use method_index::MatchOutcome;
        let call_module = self.mir.hir[node.index()].module;
        let mut deferred = false;

        // 1. Collect matching visible inherent methods (strictly declaration-time receiver).
        let mut inherent_matches: Vec<(usize, usize, std::collections::BTreeMap<SymbolId, TypeSlotId>)> =
            Vec::new();
        for (imp_idx, imp) in self.inherent_impl_slots.iter().enumerate() {
            let Some((mem_idx, _)) = imp.members.iter().enumerate().find(|(_, m)| {
                m.name == name && m.is_receiver_method && (m.is_pub || imp.module == call_module)
            }) else {
                continue;
            };
            let mut bindings = std::collections::BTreeMap::new();
            match self.match_slot_pattern(imp.target, receiver, &imp.impl_params, &mut bindings) {
                MatchOutcome::NoMatch => continue,
                MatchOutcome::Deferred => {
                    deferred = true;
                    continue;
                }
                MatchOutcome::Matched => {}
            }
            let mut ok = true;
            for &(bp, bt) in &imp.bounds {
                let Some(&bound_target) = bindings.get(&bp) else {
                    ok = false;
                    break;
                };
                match self.trait_satisfied_slot(bt, bound_target, 0) {
                    MatchOutcome::Matched => {}
                    MatchOutcome::Deferred => {
                        deferred = true;
                        ok = false;
                    }
                    MatchOutcome::NoMatch => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                inherent_matches.push((imp_idx, mem_idx, bindings));
            }
        }

        // 2. Collect matching in-scope trait receiver methods.
        let mut trait_matches: Vec<SymbolId> = Vec::new();
        for trait_sym in self.in_scope_traits(node) {
            if self
                .trait_member_receiver_slots
                .get(&(trait_sym, name.clone()))
                != Some(&true)
            {
                continue;
            }
            match self.trait_satisfied_slot(trait_sym, receiver, 0) {
                MatchOutcome::Matched => trait_matches.push(trait_sym),
                MatchOutcome::Deferred => deferred = true,
                MatchOutcome::NoMatch => {}
            }
        }

        if deferred {
            return Some(Task::Member {
                node,
                receiver,
                name,
            });
        }

        let total = inherent_matches.len() + trait_matches.len();
        if total == 0 {
            let has_field = match &term.constructor {
                TypeConstructor::Dict => true,
                TypeConstructor::Record(fields) => fields.iter().any(|f| f == &name),
                TypeConstructor::Nominal(symbol) => self
                    .nominal_members(*symbol, &term.arguments)
                    .is_some_and(|(op, members)| {
                        op == TypeOperation::Struct && members.iter().any(|(n, _)| n == &name)
                    }),
                _ => false,
            };
            let ty = self.diagnostic_type(receiver);
            let message = if has_field {
                format!(
                    "field `{name}` cannot be called as a method; use `(receiver.{name})(...)` to call the function stored in the field"
                )
            } else {
                format!("no method named `{name}` found for type {ty}")
            };
            self.conflict(
                node.ty(),
                node.ty(),
                Some(self.mir.hir[node.index()].location),
                message,
            );
            return None;
        }

        if total >= 2 {
            let ty = self.diagnostic_type(receiver);
            let mut labels = Vec::new();
            for (imp_idx, _, _) in &inherent_matches {
                let imp_target = self.diagnostic_type(self.inherent_impl_slots[*imp_idx].target);
                labels.push(format!("inherent method `{imp_target}::{name}`"));
            }
            for trait_sym in &trait_matches {
                let tname = &self.mir.symbols[trait_sym.index()].name;
                labels.push(format!("trait `{tname}::{name}`"));
            }
            let message = format!(
                "ambiguous method call `{name}` on {ty}: multiple candidates found ({}); disambiguate explicitly with `Type::{name}(receiver, ...)` or `Trait::{name}(receiver, ...)`",
                labels.join(", ")
            );
            self.conflict(
                node.ty(),
                node.ty(),
                Some(self.mir.hir[node.index()].location),
                message,
            );
            return None;
        }

        let loc = Some(self.mir.hir[node.index()].location);
        if let Some((imp_idx, mem_idx, bindings)) = inherent_matches.into_iter().next() {
            let imp = self.inherent_impl_slots[imp_idx].clone();
            let member = imp.members[mem_idx].clone();
            let mut arguments: Vec<(SymbolId, TypeSlotId)> = imp
                .impl_params
                .iter()
                .map(|&p| {
                    let slot = bindings.get(&p).copied().unwrap_or_else(|| self.fresh());
                    (p, slot)
                })
                .collect();
            for &mp in &member.method_params {
                arguments.push((mp, self.fresh()));
            }
            self.mir.type_instances[node.index()] = arguments.clone();
            self.push_generic_bounds_for_args(node, &arguments);
            let Some(fn_term) = self.term(member.fn_slot).cloned() else {
                return Some(Task::Member {
                    node,
                    receiver,
                    name,
                });
            };
            let inst_recv = self.instantiate(fn_term.arguments[0], &arguments, loc);
            self.equal(inst_recv, receiver, loc);
            let bound_args: Vec<TypeSlotId> = fn_term.arguments[1..]
                .iter()
                .map(|&a| self.instantiate(a, &arguments, loc))
                .collect();
            self.assign(node, TypeConstructor::Function, bound_args);
            self.mir.member_selections[node.index()] = Some(MemberSelection::InherentMethod {
                symbol: member.symbol,
            });
            return None;
        }

        let trait_sym = trait_matches[0];
        let Some(def_idx) = self.nominal_index[trait_sym.index()] else {
            return None;
        };
        let self_param = self.mir.type_definitions[def_idx].parameters[0];
        let Some((mem_idx, payload_slot)) = self.mir.type_definitions[def_idx]
            .members
            .iter()
            .enumerate()
            .find(|(_, m)| m.name == name)
            .and_then(|(i, m)| Some((i, m.payload?)))
        else {
            return None;
        };
        let Some(fn_term) = self.term(payload_slot).cloned() else {
            return Some(Task::Member {
                node,
                receiver,
                name,
            });
        };
        let subst = vec![(self_param, receiver)];
        let bound_args: Vec<TypeSlotId> = fn_term.arguments[1..]
            .iter()
            .map(|&a| self.instantiate(a, &subst, loc))
            .collect();
        self.assign(node, TypeConstructor::Function, bound_args);
        self.mir.member_selections[node.index()] = Some(MemberSelection::TraitMethod {
            index: mem_idx as u32,
            implementation: None,
        });
        let trait_app = self.structure(TypeConstructor::Nominal(trait_sym), vec![receiver]);
        let bound = self.structure(TypeConstructor::Meta, vec![trait_app]);
        self.mir.bound_requirements.push(BoundRequirement {
            subject: receiver,
            bound,
            reference: node,
            state: BoundState::Pending,
            evidence: None,
        });
        None
    }

    fn resolve_inherent_assoc(
        &mut self,
        node: HirId,
        receiver: TypeSlotId,
        ty: TypeSlotId,
        name: &str,
    ) -> bool {
        let call_module = self.mir.hir[node.index()].module;
        let is_bare_family = self.term(receiver).is_some_and(|t| {
            matches!(t.constructor, TypeConstructor::TypeFunction(_))
                || (t.constructor == TypeConstructor::Meta
                    && self
                        .term(t.arguments[0])
                        .is_some_and(|inner| matches!(inner.constructor, TypeConstructor::Nominal(_))))
        });
        let mut matches: Vec<(usize, usize)> = Vec::new();
        for (imp_idx, imp) in self.inherent_impl_slots.iter().enumerate() {
            let Some((mem_idx, _)) = imp
                .members
                .iter()
                .enumerate()
                .find(|(_, m)| m.name == name && (m.is_pub || imp.module == call_module))
            else {
                continue;
            };
            let Some(pterm) = self.term(imp.target) else {
                continue;
            };
            let Some(aterm) = self.term(ty) else {
                continue;
            };
            let compatible = if is_bare_family
                && self.term(receiver).is_some_and(|r| {
                    matches!(r.constructor, TypeConstructor::TypeFunction(_))
                })
            {
                pterm.constructor == aterm.constructor
                    && pterm.arguments.len() == aterm.arguments.len()
            } else {
                let mut bindings = std::collections::BTreeMap::new();
                matches!(
                    self.match_slot_pattern(imp.target, ty, &imp.impl_params, &mut bindings),
                    method_index::MatchOutcome::Matched
                ) || (is_bare_family
                    && pterm.constructor == aterm.constructor
                    && pterm.arguments.len() == aterm.arguments.len()
                    && aterm.arguments.iter().all(|&a| {
                        self.term(a)
                            .is_some_and(|t| matches!(t.constructor, TypeConstructor::Parameter(_)))
                    }))
            };
            if compatible {
                matches.push((imp_idx, mem_idx));
            }
        }
        if matches.is_empty() {
            return false;
        }
        if matches.len() >= 2 {
            let labels: Vec<String> = matches
                .iter()
                .map(|&(i, _)| {
                    format!("{}::{name}", self.diagnostic_type(self.inherent_impl_slots[i].target))
                })
                .collect();
            self.conflict(
                node.ty(),
                node.ty(),
                Some(self.mir.hir[node.index()].location),
                format!(
                    "ambiguous associated item `{name}`: multiple inherent impls match ({}); qualify explicitly with `Type(Args)::{name}`",
                    labels.join(", ")
                ),
            );
            return true;
        }
        let (imp_idx, mem_idx) = matches[0];
        let imp = self.inherent_impl_slots[imp_idx].clone();
        let member = imp.members[mem_idx].clone();
        let loc = Some(self.mir.hir[node.index()].location);
        let impl_args: Vec<(SymbolId, TypeSlotId)> = imp
            .impl_params
            .iter()
            .map(|&p| (p, self.fresh()))
            .collect();
        let mut arguments = impl_args.clone();
        for &mp in &member.method_params {
            arguments.push((mp, self.fresh()));
        }
        if !impl_args.is_empty() {
            let inst_target = self.instantiate(imp.target, &impl_args, loc);
            // For bare `Box::empty`, `ty` carries rigid declaration params; for
            // concrete `Box(Int)::empty`, `ty` carries `Int`.
            let ty_has_bare_family = self.term(receiver).is_some_and(|r| {
                matches!(r.constructor, TypeConstructor::TypeFunction(_))
            });
            if !ty_has_bare_family {
                let has_rigid_decl_param = self.term(ty).is_some_and(|t| {
                    matches!(t.constructor, TypeConstructor::Nominal(_))
                        && !t.arguments.is_empty()
                        && t.arguments.iter().all(|&a| {
                            self.term(a)
                                .is_some_and(|x| matches!(x.constructor, TypeConstructor::Parameter(_)))
                        })
                }) && self.mir.type_instances[receiver.index()].is_empty();
                if !has_rigid_decl_param {
                    self.equal(inst_target, ty, loc);
                }
            }
        }
        self.mir.type_instances[node.index()] = arguments.clone();
        self.push_generic_bounds_for_args(node, &arguments);
        let inst_fn = self.instantiate(member.fn_slot, &arguments, loc);
        self.same(node, inst_fn);
        self.mir.member_selections[node.index()] = Some(MemberSelection::InherentAssoc {
            symbol: member.symbol,
        });
        true
    }
}
