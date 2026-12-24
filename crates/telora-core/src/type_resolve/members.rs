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
}
