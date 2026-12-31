use super::*;
use crate::mir::TypeOperation;
use crate::syntax::kinds::{BindingKind as B, DeclaredInitializerKind as D};

impl Lower<'_> {
    pub(super) fn declaration(&self, node: NodeRef) -> Result<Shape, ()> {
        let rule = self
            .rule(node)
            .ok_or_else(|| self.error(node, "invalid binding"))?;
        let name = if rule == Rule::ImplBinding {
            let prefix = if self.token(node, Token::For).is_some() {
                "\0trait_impl_"
            } else {
                "\0inherent_impl_"
            };
            self.synthetic(
                Role::Name,
                node,
                HirKind::Name(format!("{prefix}{}", self.location(node).start)),
                vec![],
            )
        } else {
            Input::with(
                Role::Name,
                self.required_token(node, Token::Identifier)?,
                Mode::Name,
            )
        };
        let mut inputs = vec![name];
        let scheme = self.child(node, Rule::TypeScheme).ok();
        let parameters = self
            .child(scheme.unwrap_or(node), Rule::TypeParameters)
            .ok();
        if let Some(parameters) = parameters {
            inputs.extend(
                self.cst
                    .children(parameters)
                    .filter(|child| self.rule(*child) == Some(Rule::TypeParameter))
                    .map(|node| Input::with(Role::TypeParameter, node, Mode::TypeParameter)),
            );
        }
        inputs.extend(self.decorators(node));
        let mut initializer = None;
        let kind = match rule {
            Rule::DeclBinding | Rule::NativeBinding | Rule::DefBinding | Rule::StaticBinding => {
                let is_def_like = matches!(rule, Rule::DefBinding | Rule::StaticBinding);
                if let Some(scheme) = scheme {
                    let contract = self.contract_child(scheme)?;
                    inputs.push(Input::with(Role::Annotation, contract, Mode::Contract));
                    if !is_def_like {
                        inputs.push(Input::with(Role::Value, contract, Mode::Contract));
                    }
                } else if !is_def_like {
                    return Err(self.error(node, "declaration has no type scheme"));
                }
                if is_def_like {
                    let equal = self.required_token(node, Token::Equal)?;
                    let value = self
                        .expressions(node)
                        .into_iter()
                        .find(|child| child.0 > equal.0);
                    inputs.push(self.optional_expression(Role::Value, node, value));
                }
                match rule {
                    Rule::DefBinding | Rule::StaticBinding => B::Def,
                    Rule::DeclBinding => B::Decl,
                    _ => B::Native,
                }
            }
            Rule::NativeTypeBinding => {
                let slot = self.required_token(node, Token::Int)?;
                let value = self
                    .text(slot)
                    .parse()
                    .map_err(|_| self.error(slot, "native type slot is outside the i64 range"))?;
                inputs.push(self.synthetic(
                    Role::Value,
                    slot,
                    HirKind::NativeTypeSlot(value),
                    vec![],
                ));
                B::NativeType
            }
            Rule::TypeBinding => {
                if let Some(value) = self.cst.children(node).find(|child| {
                    matches!(
                        self.rule(*child),
                        Some(Rule::StructInitializer | Rule::EnumInitializer)
                    )
                }) {
                    initializer = Some(match self.rule(value).unwrap() {
                        Rule::EnumInitializer => D::Enum,
                        _ if self.token(value, Token::LParen).is_some() => D::Newtype,
                        _ => D::Struct,
                    });
                    inputs.push(Input::with(Role::Value, value, Mode::TypeInitializer));
                } else {
                    let value = self.first_expression(node)?;
                    inputs.push(Input::with(Role::Value, value, Mode::Type));
                }
                B::Type
            }
            Rule::TraitBinding => {
                initializer = Some(D::Struct);
                let name = self.synthetic(Role::Name, node, HirKind::Name("Self".into()), vec![]);
                inputs.push(self.synthetic(
                    Role::TypeParameter,
                    node,
                    HirKind::TypeParameter,
                    vec![name],
                ));
                inputs.push(Input::with(Role::Value, node, Mode::TypeInitializer));
                for member in self
                    .cst
                    .children(node)
                    .filter(|child| self.rule(*child) == Some(Rule::TraitMember))
                {
                    if !self.decorators(member).is_empty() {
                        inputs.push(Input::with(Role::Attribute, member, Mode::TraitAttribute));
                    }
                }
                B::Trait
            }
            Rule::ImplBinding => {
                if self.token(node, Token::For).is_none() {
                    let contracts = self.contract_parts(node);
                    let [target] = contracts.as_slice() else {
                        return Err(self.error(node, "inherent impl requires a target type"));
                    };
                    inputs.push(Input::with(Role::Annotation, *target, Mode::Contract));
                    let self_name =
                        self.synthetic(Role::Name, *target, HirKind::Name("Self".into()), vec![]);
                    let self_alias = self.synthetic(
                        Role::Binding,
                        *target,
                        HirKind::Binding {
                            kind: B::Type,
                            initializer: None,
                            imported: None,
                        },
                        vec![self_name, Input::with(Role::Value, *target, Mode::Contract)],
                    );
                    let mut block_children = vec![self_alias];
                    let mut names = std::collections::HashSet::new();
                    for member in self
                        .cst
                        .children(node)
                        .filter(|child| self.rule(*child) == Some(Rule::ImplMember))
                    {
                        let is_pub = self.child(member, Rule::Visibility).is_ok();
                        let is_native = self.token(member, Token::Native).is_some();
                        let name = self.required_token(member, Token::Identifier)?;
                        if !names.insert(self.text(name).into_owned()) {
                            return Err(self.error(
                                name,
                                format!("duplicate impl member {:?}", self.text(name)),
                            ));
                        }
                        let Ok(scheme) = self.child(member, Rule::TypeScheme) else {
                            return Err(self.error(
                                member,
                                "inherent impl member requires an explicit type annotation",
                            ));
                        };
                        let mut member_inputs = self
                            .cst
                            .children(member)
                            .filter(|child| self.rule(*child) == Some(Rule::Decorator))
                            .map(|decor| Input::with(Role::Decorator, decor, Mode::Decorator))
                            .collect::<Vec<_>>();
                        member_inputs.push(Input::with(Role::Name, name, Mode::Name));
                        if let Ok(params) = self.child(scheme, Rule::TypeParameters) {
                            member_inputs.extend(
                                self.cst
                                    .children(params)
                                    .filter(|child| self.rule(*child) == Some(Rule::TypeParameter))
                                    .map(|p| {
                                        Input::with(Role::TypeParameter, p, Mode::TypeParameter)
                                    }),
                            );
                        }
                        let contract = self.contract_child(scheme)?;
                        member_inputs.push(Input::with(
                            Role::Annotation,
                            contract,
                            Mode::Contract,
                        ));
                        if is_native {
                            member_inputs.push(Input::with(
                                Role::Value,
                                contract,
                                Mode::Contract,
                            ));
                        } else {
                            let equal = self.required_token(member, Token::Equal)?;
                            let value = self
                                .expressions(member)
                                .into_iter()
                                .find(|child| child.0 > equal.0)
                                .ok_or_else(|| {
                                    self.error(member, "expected expression after '='")
                                })?;
                            member_inputs.push(Input::expr(Role::Value, value));
                        }
                        block_children.push(self.synthetic(
                            if is_pub {
                                Role::PublicMember
                            } else {
                                Role::PrivateMember
                            },
                            member,
                            HirKind::Binding {
                                kind: if is_native { B::Native } else { B::Def },
                                initializer: None,
                                imported: None,
                            },
                            member_inputs,
                        ));
                    }
                    inputs.push(self.synthetic(
                        Role::Value,
                        node,
                        HirKind::Block,
                        block_children,
                    ));
                    B::InherentImpl
                } else {
                let contracts = self.contract_parts(node);
                let [trait_type, target] = contracts.as_slice() else {
                    return Err(self.error(node, "impl requires a trait and target type"));
                };
                inputs.push(self.synthetic(
                    Role::Annotation,
                    node,
                    HirKind::Call,
                    vec![
                        Input::with(Role::Callee, *trait_type, Mode::Contract),
                        Input::with(Role::Argument, *target, Mode::Contract),
                    ],
                ));
                let mut fields = vec![];
                let mut names = std::collections::HashSet::new();
                for member in self
                    .cst
                    .children(node)
                    .filter(|child| self.rule(*child) == Some(Rule::ImplMember))
                {
                    if let Some(decor) = self
                        .cst
                        .children(member)
                        .find(|child| self.rule(*child) == Some(Rule::Decorator))
                    {
                        return Err(
                            self.error(decor, "decorators are not allowed on trait impl members")
                        );
                    }
                    if let Ok(vis) = self.child(member, Rule::Visibility) {
                        return Err(self.error(vis, "pub is not allowed on trait impl members"));
                    }
                    if let Some(nat) = self.token(member, Token::Native) {
                        return Err(
                            self.error(nat, "native members are not allowed in trait impl blocks")
                        );
                    }
                    let name = self.required_token(member, Token::Identifier)?;
                    if !names.insert(self.text(name).into_owned()) {
                        return Err(self
                            .error(name, format!("duplicate impl member {:?}", self.text(name))));
                    }
                    let equal = self.required_token(member, Token::Equal)?;
                    let value = self
                        .expressions(member)
                        .into_iter()
                        .find(|child| child.0 > equal.0)
                        .ok_or_else(|| self.error(member, "expected expression after '='"))?;
                    let value_input = if let Ok(scheme) = self.child(member, Rule::TypeScheme) {
                        let tmp_name = "\0impl_member_check";
                        let mut def_inputs = vec![self.synthetic(
                            Role::Name,
                            member,
                            HirKind::Name(tmp_name.into()),
                            vec![],
                        )];
                        if let Ok(params) = self.child(scheme, Rule::TypeParameters) {
                            def_inputs.extend(
                                self.cst
                                    .children(params)
                                    .filter(|child| self.rule(*child) == Some(Rule::TypeParameter))
                                    .map(|p| Input::with(Role::TypeParameter, p, Mode::TypeParameter)),
                            );
                        }
                        let contract = self.contract_child(scheme)?;
                        def_inputs.push(Input::with(Role::Annotation, contract, Mode::Contract));
                        def_inputs.push(Input::expr(Role::Value, value));
                        let def_node = self.synthetic(
                            Role::Binding,
                            member,
                            HirKind::Binding {
                                kind: B::Def,
                                initializer: None,
                                imported: None,
                            },
                            def_inputs,
                        );
                        let res_node = self.synthetic(
                            Role::Result,
                            member,
                            HirKind::Variable(tmp_name.into()),
                            vec![],
                        );
                        self.synthetic(Role::Value, member, HirKind::Block, vec![def_node, res_node])
                    } else {
                        Input::expr(Role::Value, value)
                    };
                    fields.push(self.synthetic(
                        Role::Field,
                        member,
                        HirKind::DictField,
                        vec![
                            Input::with(Role::Name, name, Mode::Name),
                            value_input,
                        ],
                    ));
                }
                // Self is a lexical type alias in an implementation body, not
                // a new generic parameter or a runtime value.
                let self_name =
                    self.synthetic(Role::Name, *target, HirKind::Name("Self".into()), vec![]);
                let self_alias = self.synthetic(
                    Role::Binding,
                    *target,
                    HirKind::Binding {
                        kind: B::Type,
                        initializer: None,
                        imported: None,
                    },
                    vec![self_name, Input::with(Role::Value, *target, Mode::Contract)],
                );
                let body = self.synthetic(Role::Result, node, HirKind::Dict, fields);
                inputs.push(self.synthetic(
                    Role::Value,
                    node,
                    HirKind::Block,
                    vec![self_alias, body],
                ));
                B::Impl
                }
            }
            _ => return Err(self.error(node, "unexpected binding rule")),
        };
        Ok(Shape::Node(
            HirKind::Binding {
                kind,
                initializer,
                imported: None,
            },
            inputs,
        ))
    }

    pub(super) fn type_parameter(&self, node: NodeRef) -> Result<Shape, ()> {
        let name = self.required_token(node, Token::Identifier)?;
        let mut inputs = vec![Input::with(Role::Name, name, Mode::Name)];
        for bound in self
            .cst
            .children(node)
            .filter(|child| self.rule(*child) == Some(Rule::TraitBound))
        {
            let contract = self.contract_child(bound)?;
            if self.token(bound, Token::Question).is_some() {
                inputs.push(self.synthetic(
                    Role::Bound,
                    bound,
                    HirKind::OptionalBound,
                    vec![Input::with(Role::Operand, contract, Mode::Contract)],
                ));
            } else {
                inputs.push(Input::with(Role::Bound, contract, Mode::Contract));
            }
        }
        Ok(Shape::Node(HirKind::TypeParameter, inputs))
    }

    pub(super) fn type_initializer(&self, node: NodeRef) -> Result<Shape, ()> {
        let operation = match self.rule(node) {
            Some(Rule::StructInitializer) if self.token(node, Token::LParen).is_some() => {
                let payload = self.first_expression(node)?;
                let member = self.synthetic(
                    Role::Field,
                    payload,
                    HirKind::TypeMember {
                        name: "payload".into(),
                        nullary: false,
                    },
                    vec![Input::with(Role::Annotation, payload, Mode::Type)],
                );
                return Ok(Shape::Desugared(
                    HirKind::TypeOperation(TypeOperation::Newtype),
                    vec![member],
                ));
            }
            Some(Rule::StructInitializer | Rule::TraitBinding) => TypeOperation::Struct,
            Some(Rule::EnumInitializer) => TypeOperation::Enum,
            _ => return Err(self.error(node, "invalid type initializer")),
        };
        let mut names = std::collections::HashSet::new();
        let mut inputs = vec![];
        for member in self.cst.children(node).filter(|child| {
            matches!(
                self.rule(*child),
                Some(
                    Rule::StructInitializerField | Rule::EnumInitializerVariant | Rule::TraitMember
                )
            )
        }) {
            if self.rule(member) == Some(Rule::TraitMember) && !self.decorators(member).is_empty() {
                continue;
            }
            let name = self.required_token(member, Token::Identifier)?;
            if !names.insert(self.text(name).into_owned()) {
                let label = match self.rule(member).unwrap() {
                    Rule::TraitMember => "trait member",
                    Rule::EnumInitializerVariant => "Enum variant",
                    _ => "Struct field",
                };
                return Err(self.error(name, format!("duplicate {label} {:?}", self.text(name))));
            }
            inputs.push(Input::with(Role::Field, member, Mode::TypeMember));
        }
        Ok(Shape::Desugared(HirKind::TypeOperation(operation), inputs))
    }

    pub(super) fn type_member(&self, node: NodeRef) -> Result<Shape, ()> {
        let name = self.required_token(node, Token::Identifier)?;
        let nullary = self.rule(node) == Some(Rule::EnumInitializerVariant)
            && self.token(node, Token::LParen).is_none();
        let mut inputs = self.decorators(node);
        if !nullary {
            let (value, mode) = if self.rule(node) == Some(Rule::TraitMember) {
                (self.contract_child(node)?, Mode::Contract)
            } else {
                (self.first_expression(node)?, Mode::Type)
            };
            inputs.push(Input::with(Role::Annotation, value, mode));
        }
        Ok(Shape::Node(
            HirKind::TypeMember {
                name: self.text(name).into_owned(),
                nullary,
            },
            inputs,
        ))
    }

    pub(super) fn trait_attribute(&self, node: NodeRef) -> Result<Shape, ()> {
        let name = self.required_token(node, Token::Identifier)?;
        let mut inputs = self.decorators(node);
        let nullary = if let Ok(contract) = self.contract_child(node) {
            let mut target = contract;
            while self.rule(target) == Some(Rule::Contract) {
                if let Some(child) = self
                    .cst
                    .children(target)
                    .find(|child| self.rule(*child).is_some())
                {
                    target = child;
                } else {
                    break;
                }
            }
            if self.rule(target) == Some(Rule::FunctionContract) {
                let parts = self.contract_parts(target);
                let arrow = self.token(target, Token::Arrow);
                if !arrow.is_some_and(|arrow| parts.iter().any(|part| part.0 > arrow.0)) {
                    let mut fn_args: Vec<_> = parts
                        .into_iter()
                        .map(|part| Input::with(Role::Argument, part, Mode::Contract))
                        .collect();
                    fn_args.push(self.synthetic(
                        Role::Argument,
                        target,
                        HirKind::TypeOperation(TypeOperation::Unit),
                        vec![],
                    ));
                    let fn_op = self.synthetic(
                        Role::Operand,
                        target,
                        HirKind::TypeOperation(TypeOperation::Function),
                        fn_args,
                    );
                    inputs.push(self.synthetic(
                        Role::Annotation,
                        contract,
                        HirKind::TypeSyntax,
                        vec![fn_op],
                    ));
                } else {
                    inputs.push(Input::with(Role::Annotation, contract, Mode::Contract));
                }
            } else {
                inputs.push(Input::with(Role::Annotation, contract, Mode::Contract));
            }
            false
        } else {
            true
        };
        Ok(Shape::Node(
            HirKind::TraitAttribute {
                name: self.text(name).into_owned(),
                nullary,
            },
            inputs,
        ))
    }
}
