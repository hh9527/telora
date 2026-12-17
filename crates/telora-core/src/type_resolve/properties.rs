use super::*;
use std::collections::BTreeMap;

impl Solver<'_> {
    pub(super) fn prepare_properties(&mut self) {
        for index in 0..self.mir.type_definitions.len() {
            let definition = &self.mir.type_definitions[index];
            let symbol = definition.symbol;
            let operation = definition.operation;
            let members = definition
                .members
                .iter()
                .map(|m| (m.syntax, m.payload))
                .collect::<Vec<_>>();
            for declaration in self.mir.symbols[symbol.index()].declarations.clone() {
                let Some(value) = self.child(declaration, Role::Value) else {
                    continue;
                };
                let Some(owner) = self.term(value.ty()).map(|t| t.arguments[0]) else {
                    continue;
                };
                self.attach_properties(declaration, symbol, owner, PropertySite::Type);
                for (index, &(member, _payload)) in members.iter().enumerate() {
                    let site = if operation == TypeOperation::Enum {
                        PropertySite::Variant(index as u32)
                    } else {
                        PropertySite::Field(index as u32)
                    };
                    self.attach_properties(member, symbol, owner, site);
                }
            }
        }
    }

    fn attach_properties(
        &mut self,
        syntax: HirId,
        type_symbol: SymbolId,
        owner: TypeSlotId,
        site: PropertySite,
    ) {
        for decorator in self.children(syntax, Role::Decorator) {
            if self.auto_impl_decorators[decorator.index()] {
                continue;
            }
            if matches!(
                self.mir.hir[decorator.index()].kind,
                HirKind::ConstructionCheck { .. }
            ) {
                let previous = self.constraint_origin.replace(decorator);
                self.attach_check(decorator, owner, site);
                self.constraint_origin = previous;
                continue;
            }
            let HirKind::Decorator { configured } = self.mir.hir[decorator.index()].kind else {
                continue;
            };
            let Some(callee) = self.child(decorator, Role::Callee) else {
                continue;
            };
            let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                continue;
            };
            let info = &self.mir.symbols[callee_sym.index()];
            let module_id = info
                .module
                .and_then(|m| self.mir.modules[m.index()].native.as_ref().map(|n| n.id));
            let name = info.name.clone();
            let loc = self.mir.hir[decorator.index()].location;
            let arguments = self.children(decorator, Role::Argument);

            match (module_id, name.as_str()) {
                (Some(4), "rename_all") => {
                    self.builtin_type_decorators[decorator.index()] = true;
                    if site != PropertySite::Type {
                        self.mark_subtree_administrative(decorator);
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@json::rename_all is only valid on type declarations",
                            loc,
                        ));
                        continue;
                    }
                    if !configured || arguments.len() != 1 {
                        self.mark_subtree_administrative(decorator);
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@json::rename_all expects one RenameCase argument",
                            loc,
                        ));
                        continue;
                    }
                    self.mark_subtree_administrative(callee);
                    self.mir.required_types[decorator.index()] = false;
                    if let Some(rename_case) = self.builtin_symbol(4, "RenameCase", BindingKind::Type)
                    {
                        let expected =
                            self.structure(TypeConstructor::Nominal(rename_case), vec![]);
                        self.builtin_decorator_arg_types[decorator.index()] = Some(expected);
                    }
                    let attrs = self.mir.codec_attrs.entry(type_symbol).or_default();
                    attrs.rename_all = true;
                    attrs.marker_nodes.push(decorator);
                }
                (Some(4), "untagged") | (Some(7), "encode_by_display" | "decode_by_parse") => {
                    self.builtin_type_decorators[decorator.index()] = true;
                    self.mark_subtree_administrative(decorator);
                    if site != PropertySite::Type {
                        self.mir.diagnostics.push(Diagnostic::error(
                            format!("@{name} is only valid on type declarations"),
                            loc,
                        ));
                        continue;
                    }
                    if configured || !arguments.is_empty() {
                        self.mir.diagnostics.push(Diagnostic::error(
                            format!("@{name} takes no arguments"),
                            loc,
                        ));
                        continue;
                    }
                    let attrs = self.mir.codec_attrs.entry(type_symbol).or_default();
                    match name.as_str() {
                        "untagged" => attrs.untagged = true,
                        "encode_by_display" => attrs.encode_by_display = true,
                        "decode_by_parse" => attrs.decode_by_parse = true,
                        _ => unreachable!(),
                    }
                    attrs.marker_nodes.push(decorator);
                }
                (Some(19), "parse_by") => {
                    self.builtin_type_decorators[decorator.index()] = true;
                    if site != PropertySite::Type {
                        self.mark_subtree_administrative(decorator);
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@regex::parse_by is only valid on type declarations",
                            loc,
                        ));
                        continue;
                    }
                    if !configured || arguments.len() != 1 {
                        self.mark_subtree_administrative(decorator);
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@regex::parse_by expects one Regex argument",
                            loc,
                        ));
                        continue;
                    }
                    if self
                        .regex_parser_declarations
                        .iter()
                        .any(|(other, _, _)| *other == owner)
                    {
                        self.mark_subtree_administrative(decorator);
                        self.mir.diagnostics.push(Diagnostic::error(
                            "duplicate @regex::parse_by on the same type declaration",
                            loc,
                        ));
                        continue;
                    }
                    self.mark_subtree_administrative(callee);
                    self.mir.required_types[decorator.index()] = false;
                    let expected = self.structure(
                        TypeConstructor::Native(NativeTypeId { module: 19, slot: 0 }),
                        vec![],
                    );
                    self.builtin_decorator_arg_types[decorator.index()] = Some(expected);
                    self.regex_parser_declarations
                        .push((owner, decorator, arguments[0]));
                }
                _ => {}
            }
        }
    }

    fn attach_check(&mut self, decorator: HirId, owner: TypeSlotId, site: PropertySite) {
        let Some(term) = self.term(owner).cloned() else {
            return;
        };
        let TypeConstructor::Nominal(symbol) = term.constructor else {
            return;
        };
        let Some((operation, members)) = self.nominal_members(symbol, &term.arguments) else {
            return;
        };
        let input = match (operation, site) {
            (TypeOperation::Struct, PropertySite::Type) => {
                self.structure(TypeConstructor::Unchecked, vec![owner])
            }
            (TypeOperation::Newtype, PropertySite::Type) => members[0].1.expect("newtype payload"),
            (TypeOperation::Enum, PropertySite::Variant(index)) => {
                let Some(payload) = members[index as usize].1 else {
                    return;
                };
                payload
            }
            _ => return,
        };
        let arguments = self.children(decorator, Role::Argument);
        if arguments.len() != 1 {
            return;
        }
        if self
            .check_declarations
            .iter()
            .any(|(other, other_site, _)| *other == owner && *other_site == site)
        {
            self.mir.diagnostics.push(Diagnostic::error(
                "duplicate @check on the same construction boundary",
                self.mir.hir[decorator.index()].location,
            ));
        }
        let unit = self.structure(TypeConstructor::Tuple, vec![]);
        let blame = self.structure(TypeConstructor::Native(NativeTypeId::BLAME_ERROR), vec![]);
        let result = self.structure(TypeConstructor::Result, vec![unit, blame]);
        let signature = self.structure(TypeConstructor::Function, vec![input, result]);
        self.equal(
            arguments[0].ty(),
            signature,
            Some(self.mir.hir[decorator.index()].location),
        );
        self.same(decorator, arguments[0].ty());
        self.check_declarations.push((owner, site, decorator));
    }

    pub(super) fn finalize_checks(&mut self) {
        let mut described = std::collections::BTreeSet::new();
        for &(owner, site, decorator) in &self.check_declarations {
            for id in self.mir.type_conflicts_in(decorator) {
                if !described.insert(id) {
                    continue;
                }
                let conflict = &self.mir.type_conflicts[id.index()];
                // Preserve the diagnostic emitted with the original evidence.
                // A failed name resolution already has its own explanation.
                if conflict.resolve_origin.is_none()
                    && let Some(diagnostic) = conflict
                        .diagnostic
                        .and_then(|index| self.mir.diagnostics.get_mut(index))
                {
                    diagnostic.message = format!(
                        "invalid @check function: {}; expected one construction input and Result((), BlameError)",
                        diagnostic.message
                    );
                    let location = self.mir.hir[decorator.index()].location;
                    if !diagnostic.locs.contains(&location) {
                        diagnostic.message.push_str(&format!(
                            "; @check contract required here (locs[{}])",
                            diagnostic.locs.len()
                        ));
                        diagnostic.locs.push(location);
                    }
                }
            }
            let (Some(owner), Some(signature)) = (self.known(owner), self.known(decorator.ty()))
            else {
                continue;
            };
            let checker = self
                .child(decorator, Role::Argument)
                .expect("check argument");
            let concrete = !self.contains_parameter(owner) && !self.contains_parameter(signature);
            self.mir.construction_checks.push(ConstructionCheck {
                owner,
                site,
                checker,
                signature,
                concrete,
                instance: None,
            });
        }
    }

    pub(super) fn known(&self, slot: TypeSlotId) -> Option<TypeId> {
        match self.mir.ty_slots[slot.index()] {
            TypeState::Known(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn meta_type(&self, id: TypeId) -> Option<TypeId> {
        let ty = &self.mir.types[id.index()];
        (ty.constructor == TypeConstructor::Meta && ty.arguments.len() == 1)
            .then(|| ty.arguments[0])
    }

    pub(super) fn finalize_regex_parsers(&mut self) {
        self.mir.regex_parsers.clear();
        for &(owner, decorator, regex_expr) in &self.regex_parser_declarations {
            let Some(owner) = self.known(owner) else {
                continue;
            };
            let concrete = !self.contains_parameter(owner);
            self.mir.regex_parsers.push(RegexParseBinding {
                owner,
                decorator,
                regex_expr,
                concrete,
                instance: None,
            });
        }
    }

    pub(super) fn direct_evidence(&self, subject: TypeId, bound: TypeId) -> Option<BoundState> {
        if let TypeConstructor::Parameter(parameter) = self.mir.types[subject.index()].constructor {
            for &declaration in &self.mir.symbols[parameter.index()].declarations {
                for assumption in self.children(declaration, Role::Bound) {
                    if self.known(assumption.ty()) == Some(bound) {
                        return Some(BoundState::Assumed(parameter));
                    }
                }
            }
        }
        None
    }

    /// Match a declaration skeleton, retaining equality of repeated parameters.
    /// This never binds an inference slot or manufactures evidence on failure.
    pub(super) fn match_type(
        &self,
        template: TypeId,
        actual: TypeId,
        substitutions: &mut BTreeMap<SymbolId, TypeId>,
    ) -> bool {
        let mut pending = vec![(template, actual)];
        let mut seen = BTreeSet::new();
        while let Some((template, actual)) = pending.pop() {
            if !seen.insert((template, actual)) {
                continue;
            }
            let template = &self.mir.types[template.index()];
            if let TypeConstructor::Parameter(parameter) = template.constructor {
                match substitutions.get(&parameter) {
                    Some(&bound) if bound != actual => return false,
                    Some(_) => {}
                    None => {
                        substitutions.insert(parameter, actual);
                    }
                }
                continue;
            }
            let actual = &self.mir.types[actual.index()];
            if template.constructor != actual.constructor
                || template.arguments.len() != actual.arguments.len()
            {
                return false;
            }
            pending.extend(
                template
                    .arguments
                    .iter()
                    .copied()
                    .zip(actual.arguments.iter().copied())
                    .rev(),
            );
        }
        true
    }
}
