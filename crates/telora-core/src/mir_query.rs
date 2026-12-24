//! Read-only queries over the passes' authoritative graph, including invalid
//! programs. No alternate symbol/type graph, inference, sealing or VM access.
use crate::{mir::*, source::Location, syntax::kinds::BindingKind};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub struct MirQuery<'a> {
    mir: &'a Mir,
}

pub struct Reference<'a> {
    pub node: HirId,
    pub location: Location,
    pub resolution: &'a ResolveState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord)]
pub enum MemberKind {
    ModuleExport,
    StructField,
    InherentMethod,
    InherentAssoc,
    TraitMethod,
    EnumVariant,
}

pub struct Member<'a> {
    pub name: &'a str,
    pub kind: MemberKind,
    pub ty: TypeState,
    pub symbol: Option<SymbolId>,
    pub container: Option<String>,
}

pub struct Completion<'a> {
    pub replacement: crate::source::TextRange,
    pub candidates: Vec<Member<'a>>,
}

impl<'a> MirQuery<'a> {
    pub fn new(mir: &'a Mir) -> Self {
        Self { mir }
    }

    pub fn mir(self) -> &'a Mir {
        self.mir
    }

    pub fn expressions(self) -> impl Iterator<Item = (HirId, &'a HirNode)> {
        self.mir
            .hir
            .iter()
            .enumerate()
            .filter(|(index, _)| self.mir.required_types[*index])
            .map(|(index, node)| (HirId(index as u32), node))
    }

    pub fn symbols(self) -> impl Iterator<Item = (SymbolId, &'a Symbol)> {
        self.mir
            .symbols
            .iter()
            .enumerate()
            .map(|(index, symbol)| (SymbolId(index as u32), symbol))
    }

    pub fn definition_locations(self, symbol: SymbolId) -> impl Iterator<Item = Location> + 'a {
        self.mir.symbols[symbol.index()]
            .declarations
            .iter()
            .map(move |&node| {
                let declaration = &self.mir.hir[node.index()];
                declaration
                    .children
                    .iter()
                    .find(|edge| edge.role == Role::Name)
                    .map(|edge| self.mir.hir[edge.node.index()].location)
                    .unwrap_or(declaration.location)
            })
    }

    pub fn definition_at(self, location: Location) -> Option<SymbolId> {
        self.symbols()
            .filter(|(_, symbol)| {
                symbol.kind != SymbolKind::Export && !symbol.name.starts_with('\0')
            })
            .flat_map(|(symbol, _)| {
                self.definition_locations(symbol)
                    .map(move |span| (symbol, span))
            })
            .filter(|(_, span)| contains(*span, location))
            .min_by_key(|(_, span)| span.end - span.start)
            .map(|(symbol, _)| symbol)
    }

    pub fn references(self) -> impl Iterator<Item = Reference<'a>> {
        self.mir
            .hir
            .iter()
            .enumerate()
            .filter_map(move |(index, node)| {
                let resolution = &self.mir.resolve_slots[node.resolution?.index()];
                // A field reference covers the member name, not its receiver.
                let location = if matches!(node.kind, HirKind::Field | HirKind::MethodTarget) {
                    node.children
                        .iter()
                        .find(|edge| edge.role == Role::Name)
                        .map(|edge| self.mir.hir[edge.node.index()].location)
                        .unwrap_or(node.location)
                } else {
                    node.location
                };
                Some(Reference {
                    node: HirId(index as u32),
                    location,
                    resolution,
                })
            })
    }

    pub fn reference_at(self, location: Location) -> Option<Reference<'a>> {
        self.references()
            .filter(|reference| contains(reference.location, location))
            .min_by_key(|reference| reference.location.end - reference.location.start)
    }

    pub fn reference_target(self, node: HirId) -> Option<SymbolId> {
        let slot = self.mir.hir.get(node.index())?.resolution?;
        match self.mir.resolve_slots.get(slot.index())? {
            ResolveState::Bound(symbol) => Some(*symbol),
            ResolveState::Member { .. } => match self.mir.member_selections.get(node.index()) {
                Some(Some(
                    MemberSelection::InherentMethod { symbol }
                    | MemberSelection::InherentAssoc { symbol },
                )) => Some(*symbol),
                _ => None,
            },
            _ => None,
        }
    }

    fn trait_member_info(self, node: HirId) -> Option<(SymbolId, &'a TypeMember, Option<SymbolId>)> {
        let (index, implementation) = match self.mir.member_selections.get(node.index())? {
            Some(
                MemberSelection::TraitMethod {
                    index,
                    implementation,
                }
                | MemberSelection::TraitMember {
                    index,
                    implementation,
                },
            ) => (*index as usize, *implementation),
            _ => return None,
        };
        let req = self
            .mir
            .bound_requirements
            .iter()
            .find(|r| r.reference == node)?;
        let TypeState::Known(bound_ty) = self.mir.ty_slots.get(req.bound.index())? else {
            return None;
        };
        let inner_ty = match self.mir.types.get(bound_ty.index()) {
            Some(t) if t.constructor == TypeConstructor::Meta => *t.arguments.first()?,
            _ => *bound_ty,
        };
        let TypeConstructor::Nominal(trait_sym) = self.mir.types.get(inner_ty.index())?.constructor
        else {
            return None;
        };
        if !self.is_trait_symbol(trait_sym) {
            return None;
        }
        let def = self
            .mir
            .type_definitions
            .iter()
            .find(|d| d.symbol == trait_sym)?;
        let member = def.members.get(index)?;
        Some((trait_sym, member, implementation))
    }

    pub fn member_definition_location(self, node: HirId) -> Option<Location> {
        let (_trait_sym, member, implementation) = self.trait_member_info(node)?;
        if let Some(impl_sym) = implementation {
            for &decl in &self.mir.symbols[impl_sym.index()].declarations {
                let Some(value_block) = self.mir.hir[decl.index()]
                    .children
                    .iter()
                    .find(|e| e.role == Role::Value)
                    .map(|e| e.node)
                else {
                    continue;
                };
                let container = self.mir.hir[value_block.index()]
                    .children
                    .iter()
                    .find(|e| e.role == Role::Result)
                    .map(|e| e.node)
                    .unwrap_or(value_block);
                for edge in &self.mir.hir[container.index()].children {
                    if let Some(name_node) = self.mir.hir[edge.node.index()]
                        .children
                        .iter()
                        .find(|e| e.role == Role::Name)
                        .map(|e| e.node)
                        && matches!(&self.mir.hir[name_node.index()].kind, HirKind::Name(n) if n == &member.name)
                    {
                        return Some(self.mir.hir[name_node.index()].location);
                    }
                }
            }
        }
        let syntax = &self.mir.hir[member.syntax.index()];
        Some(
            syntax
                .children
                .iter()
                .find(|e| e.role == Role::Name)
                .map(|e| self.mir.hir[e.node.index()].location)
                .unwrap_or(syntax.location),
        )
    }

    pub fn definition_location_at(self, location: Location) -> Option<Location> {
        if let Some(sym) = self.target_at(location) {
            if !matches!(self.mir.symbols[sym.index()].kind, SymbolKind::Namespace(_)) {
                return self.definition_locations(sym).next();
            }
            return None;
        }
        self.reference_at(location)
            .and_then(|reference| self.member_definition_location(reference.node))
    }

    pub fn trait_member_hover(self, node: HirId) -> Option<(String, String)> {
        let (_trait_sym, member, _impl) = self.trait_member_info(node)?;
        let sig = member
            .payload
            .and_then(|slot| match self.mir.ty_slots.get(slot.index()) {
                Some(TypeState::Known(ty)) => Some(self.type_name(*ty)),
                _ => None,
            })
            .or_else(|| match self.mir.ty_slots.get(node.ty().index()) {
                Some(TypeState::Known(ty)) => Some(self.type_name(*ty)),
                _ => None,
            })?;
        Some((member.name.clone(), sig))
    }

    /// Unresolved/Conflicted are final pass outcomes, never a request to search
    /// names again or to pick one declaration from ambiguous candidates.
    pub fn target_at(self, location: Location) -> Option<SymbolId> {
        if let Some(reference) = self.reference_at(location) {
            return self.reference_target(reference.node);
        }
        match &self.mir.symbols[self.definition_at(location)?.index()].resolution {
            ResolveState::Bound(symbol) => Some(*symbol),
            _ => None,
        }
    }

    pub fn references_of(self, symbol: SymbolId) -> Vec<Reference<'a>> {
        let mut references = self
            .references()
            .filter(|reference| self.reference_target(reference.node) == Some(symbol))
            .collect::<Vec<_>>();
        references.sort_by_key(|reference| {
            (
                reference.location.source,
                reference.location.start,
                reference.location.end,
            )
        });
        // Lowering can use the same source reference in an export and its
        // generated module result. Both edges have the same authoritative ID.
        references.dedup_by_key(|reference| reference.location);
        references
    }

    pub fn expression_at(self, location: Location) -> Option<HirId> {
        self.mir
            .hir
            .iter()
            .enumerate()
            .filter(|(index, node)| {
                self.mir
                    .required_types
                    .get(*index)
                    .copied()
                    .unwrap_or(false)
                    && contains(node.location, location)
            })
            .min_by_key(|(_, node)| node.location.end - node.location.start)
            .map(|(index, _)| HirId(index as u32))
    }

    pub fn symbol_type(self, symbol: SymbolId) -> TypeState {
        let target = match self.mir.symbols[symbol.index()].resolution {
            ResolveState::Bound(target) => target,
            _ => symbol,
        };
        self.mir.ty_slots[self.mir.symbol_types[target.index()].index()]
    }

    pub fn type_at(self, location: Location) -> Option<TypeState> {
        if let Some(reference) = self.reference_at(location) {
            return Some(self.mir.ty_slots[reference.node.ty().index()]);
        }
        if let Some(symbol) = self.definition_at(location) {
            return Some(self.symbol_type(symbol));
        }
        self.expression_at(location)
            .map(|node| self.mir.ty_slots[node.ty().index()])
    }

    pub fn type_name(self, id: TypeId) -> String {
        self.display_type(id, 0)
    }

    pub fn symbol_signature(self, symbol: SymbolId) -> Option<String> {
        let symbol = match self.mir.symbols[symbol.index()].resolution {
            ResolveState::Bound(target) => target,
            _ => symbol,
        };
        let TypeState::Known(ty) = self.symbol_type(symbol) else {
            return None;
        };
        let parameters = &self.mir.symbol_generics[symbol.index()];
        let signature = self.type_name(ty);
        if parameters.is_empty() {
            return Some(signature);
        }
        let parameters = parameters
            .iter()
            .map(|&parameter| {
                let symbol = &self.mir.symbols[parameter.index()];
                let mut bounds = vec![];
                for &declaration in &symbol.declarations {
                    for edge in &self.mir.hir[declaration.index()].children {
                        if edge.role == Role::Bound {
                            let location = self.mir.hir[edge.node.index()].location;
                            if let Ok(text) = self.mir.sources.get(location.source).text().slice(
                                crate::source::TextRange::from_usize(location.range())
                                    .expect("HIR range"),
                            ) {
                                bounds.push(text.into_owned());
                            }
                        }
                    }
                }
                if bounds.is_empty() {
                    symbol.name.clone()
                } else {
                    format!("{}: {}", symbol.name, bounds.join(" + "))
                }
            })
            .collect::<Vec<_>>();
        Some(format!("for({}) {signature}", parameters.join(", ")))
    }

    pub fn completion_at(self, location: Location) -> Option<Completion<'a>> {
        use crate::syntax::telora::Token;
        use crate::syntax::telora::{ast::SyntaxNode, cst::NodeRef};
        if location.start != location.end {
            return None;
        }
        let file = self.mir.sources.get(location.source);
        let cursor = location.start as usize;
        if cursor > file.text().byte_len() {
            return None;
        }
        let (cursor_module, cst) = self.mir.modules.iter().enumerate().find_map(|(i, module)| {
            match &module.state {
                ModuleState::Source { source, cst, .. } if *source == location.source => {
                    Some((ModuleId(i as u32), cst))
                }
                _ => None,
            }
        })?;
        // Consume the frontend's existing token boundaries, including recovered
        // syntax. Completion must not run a second, potentially different lexer.
        let significant = SyntaxNode::new(cst, NodeRef::ROOT)
            .descendants_and_self()
            .filter_map(|node| node.token())
            .map(|token| {
                let range = token.range();
                (token.kind(), range.start as usize..range.end as usize)
            })
            .filter(|(token, _)| !token.is_trivia() && *token != Token::EOF)
            .take_while(|(_, span)| span.end <= cursor)
            .collect::<Vec<_>>();
        let (is_assoc, sep, prev_kind, replacement, prefix) = match significant.as_slice() {
            [rest @ .., (Token::Dot, dot)] if dot.end == cursor => (
                false,
                dot.clone(),
                rest.last().map(|(k, _)| *k),
                crate::source::TextRange::at(location.start),
                String::new(),
            ),
            [rest @ .., (Token::Dot, dot), (Token::Identifier, prefix)]
                if dot.end == prefix.start && prefix.end == cursor =>
            {
                let replacement = crate::source::TextRange::from_usize((*prefix).clone()).ok()?;
                (
                    false,
                    dot.clone(),
                    rest.last().map(|(k, _)| *k),
                    replacement,
                    file.text().slice(replacement).ok()?.into_owned(),
                )
            }
            [rest @ .., (Token::DoubleColon, col)] if col.end == cursor => (
                true,
                col.clone(),
                rest.last().map(|(k, _)| *k),
                crate::source::TextRange::at(location.start),
                String::new(),
            ),
            [rest @ .., (Token::DoubleColon, col), (Token::Identifier, prefix)]
                if col.end == prefix.start && prefix.end == cursor =>
            {
                let replacement = crate::source::TextRange::from_usize((*prefix).clone()).ok()?;
                (
                    true,
                    col.clone(),
                    rest.last().map(|(k, _)| *k),
                    replacement,
                    file.text().slice(replacement).ok()?.into_owned(),
                )
            }
            _ => return None,
        };
        let sep_start = u32::try_from(sep.start).ok()?;
        let receiver_pos = sep_start.checked_sub(1)?;
        let cursor_scope = self
            .mir
            .hir
            .iter()
            .enumerate()
            .filter(|(_, node)| {
                node.location.source == location.source
                    && node.location.start <= receiver_pos
                    && receiver_pos < node.location.end
            })
            .min_by_key(|(_, node)| node.location.end - node.location.start)
            .and_then(|(i, _)| self.mir.hir_scopes.get(i).copied().flatten())
            .or_else(|| self.mir.module_scopes[cursor_module.index()]);
        let node_ending_at = || {
            self.mir
                .hir
                .iter()
                .enumerate()
                .filter(|(i, node)| {
                    node.location.source == location.source
                        && node.location.end == sep_start
                        && matches!(self.mir.ty_slots.get(*i), Some(TypeState::Known(_)))
                })
                .min_by_key(|(_, node)| node.location.end - node.location.start)
                .map(|(i, _)| self.mir.ty_slots[i])
        };
        let ty = if matches!(prev_kind, Some(Token::RParen | Token::RBracket)) {
            node_ending_at().or_else(|| {
                self.type_at(Location {
                    source: location.source,
                    start: receiver_pos,
                    end: receiver_pos,
                })
            })
        } else {
            let recv_loc = Location {
                source: location.source,
                start: receiver_pos,
                end: receiver_pos,
            };
            self.type_at(recv_loc)
                .filter(|s| matches!(s, TypeState::Known(_)))
                .or_else(node_ending_at)
                .or_else(|| {
                    is_assoc
                        .then(|| self.target_at(recv_loc).map(|sym| self.symbol_type(sym)))
                        .flatten()
                })
        };
        let mut candidates = match ty {
            Some(TypeState::Known(id)) => {
                if is_assoc {
                    self.assoc_completion_members(id, cursor_module)
                } else {
                    self.dot_completion_members(id, cursor_module, cursor_scope)
                }
            }
            _ => vec![],
        };
        candidates.retain(|member| member.name.starts_with(&prefix));
        candidates.sort_by_key(|member| (member.name, member.kind));
        candidates.dedup_by_key(|member| (member.name, member.kind));
        Some(Completion {
            replacement,
            candidates,
        })
    }

    fn canonical_sym(self, mut sym: SymbolId) -> SymbolId {
        for _ in 0..16 {
            match self.mir.symbols.get(sym.index()).map(|s| &s.resolution) {
                Some(ResolveState::Bound(target)) if *target != sym => sym = *target,
                _ => break,
            }
        }
        sym
    }

    fn is_trait_symbol(self, sym: SymbolId) -> bool {
        self.mir
            .symbols
            .get(sym.index())
            .is_some_and(|s| s.kind == SymbolKind::Declaration(BindingKind::Trait))
    }

    fn match_resolved_pattern(
        self,
        pattern: TypeId,
        actual: TypeId,
        params: &[SymbolId],
        bindings: &mut BTreeMap<SymbolId, TypeId>,
    ) -> bool {
        let pty = &self.mir.types[pattern.index()];
        if let TypeConstructor::Parameter(param) = pty.constructor
            && params.contains(&param)
        {
            return match bindings.get(&param) {
                Some(&existing) => self.resolved_types_equal(existing, actual),
                None => {
                    bindings.insert(param, actual);
                    true
                }
            };
        }
        let aty = &self.mir.types[actual.index()];
        if pty.constructor == TypeConstructor::Array
            && aty.constructor == TypeConstructor::ArrayLiteral
        {
            return !aty.arguments.is_empty()
                && aty
                    .arguments
                    .iter()
                    .all(|&item| self.match_resolved_pattern(pty.arguments[0], item, params, bindings));
        }
        if normalize_ctor(&pty.constructor) != normalize_ctor(&aty.constructor)
            || pty.arguments.len() != aty.arguments.len()
        {
            return false;
        }
        pty.arguments
            .iter()
            .zip(&aty.arguments)
            .all(|(&p, &a)| self.match_resolved_pattern(p, a, params, bindings))
    }

    fn resolved_types_equal(self, a: TypeId, b: TypeId) -> bool {
        if a == b {
            return true;
        }
        let ta = &self.mir.types[a.index()];
        let tb = &self.mir.types[b.index()];
        if let (Some(elem), items) = match (&ta.constructor, &tb.constructor) {
            (TypeConstructor::Array, TypeConstructor::ArrayLiteral) => {
                (Some(ta.arguments[0]), tb.arguments.as_slice())
            }
            (TypeConstructor::ArrayLiteral, TypeConstructor::Array) => {
                (Some(tb.arguments[0]), ta.arguments.as_slice())
            }
            _ => (None, &[][..]),
        } {
            return !items.is_empty()
                && items
                    .iter()
                    .all(|&item| self.resolved_types_equal(elem, item));
        }
        if ta.constructor == TypeConstructor::ArrayLiteral
            && tb.constructor == TypeConstructor::ArrayLiteral
        {
            return !ta.arguments.is_empty()
                && !tb.arguments.is_empty()
                && ta
                    .arguments
                    .iter()
                    .chain(&tb.arguments)
                    .all(|&item| self.resolved_types_equal(ta.arguments[0], item));
        }
        normalize_ctor(&ta.constructor) == normalize_ctor(&tb.constructor)
            && ta.arguments.len() == tb.arguments.len()
            && ta
                .arguments
                .iter()
                .zip(&tb.arguments)
                .all(|(&x, &y)| self.resolved_types_equal(x, y))
    }

    fn trait_from_bound_type(self, bound_ty: TypeId) -> Option<SymbolId> {
        let outer = &self.mir.types[bound_ty.index()];
        let inner = if outer.constructor == TypeConstructor::Meta {
            *outer.arguments.first()?
        } else {
            bound_ty
        };
        match self.mir.types[inner.index()].constructor {
            TypeConstructor::Nominal(sym) if self.is_trait_symbol(sym) => Some(sym),
            _ => None,
        }
    }

    fn trait_satisfied_resolved(self, trait_sym: SymbolId, receiver: TypeId, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        let rty = &self.mir.types[receiver.index()];
        if let TypeConstructor::Parameter(param) = rty.constructor {
            for &decl in &self.mir.symbols[param.index()].declarations {
                for edge in &self.mir.hir[decl.index()].children {
                    if edge.role == Role::Bound
                        && let TypeState::Known(bound_ty) = self.mir.ty_slots[edge.node.ty().index()]
                        && self.trait_from_bound_type(bound_ty) == Some(trait_sym)
                    {
                        return true;
                    }
                }
            }
        }
        if self
            .mir
            .auto_impls
            .iter()
            .any(|rec| rec.trait_symbol == trait_sym && rty.constructor == TypeConstructor::Nominal(rec.target_symbol))
        {
            return true;
        }
        if self.mir.evidence.iter().any(|ev| {
            ev.state.is_proven()
                && self.trait_from_bound_type(ev.bound) == Some(trait_sym)
                && self.resolved_types_equal(ev.subject, receiver)
        }) {
            return true;
        }
        for imp in &self.mir.trait_implementations {
            let t = &self.mir.types[imp.trait_type.index()];
            if t.constructor != TypeConstructor::Nominal(trait_sym) || t.arguments.is_empty() {
                continue;
            }
            let impl_params = &self.mir.symbol_generics[imp.symbol.index()];
            let mut bindings = BTreeMap::new();
            if !self.match_resolved_pattern(t.arguments[0], receiver, impl_params, &mut bindings) {
                continue;
            }
            let reqs_ok = imp.requirements.iter().all(|&(param, req_bound)| {
                let Some(req_trait) = self.trait_from_bound_type(req_bound) else {
                    return false;
                };
                let Some(&bound_target) = bindings.get(&param) else {
                    return false;
                };
                self.trait_satisfied_resolved(req_trait, bound_target, depth + 1)
            });
            if reqs_ok {
                return true;
            }
        }
        false
    }

    fn in_scope_traits_at(self, mut scope: Option<ScopeId>) -> Vec<SymbolId> {
        let mut traits = Vec::new();
        let mut seen = BTreeSet::new();
        while let Some(scope_id) = scope {
            let sc = &self.mir.scopes[scope_id.index()];
            for binding in &sc.bindings {
                let sym = self.canonical_sym(binding.symbol);
                if self.is_trait_symbol(sym) && seen.insert(sym) {
                    traits.push(sym);
                }
            }
            for &open_import_idx in &sc.open_imports {
                if let Some(import) = self.mir.imports.get(open_import_idx)
                    && let ModuleTarget::Bound(open_mod) = import.target
                    && let Some(exports) = self.mir.exports.get(open_mod.index())
                {
                    for &exp in exports {
                        let sym = self.canonical_sym(exp);
                        if self.is_trait_symbol(sym) && seen.insert(sym) {
                            traits.push(sym);
                        }
                    }
                }
            }
            scope = sc.parent;
        }
        traits
    }

    fn push_inherent_members_for_impl(
        self,
        imp: &'a InherentImplementation,
        cursor_module: ModuleId,
        receiver_only: bool,
        out: &mut Vec<Member<'a>>,
    ) {
        let container = Some(self.type_name(imp.target_type));
        for member in &imp.members {
            if !(member.is_pub || imp.module == cursor_module) {
                continue;
            }
            if receiver_only && !member.is_receiver_method {
                continue;
            }
            out.push(Member {
                name: &member.name,
                kind: if member.is_receiver_method {
                    MemberKind::InherentMethod
                } else {
                    MemberKind::InherentAssoc
                },
                ty: self.symbol_type(member.symbol),
                symbol: Some(member.symbol),
                container: container.clone(),
            });
        }
    }

    fn push_enum_and_trait_meta_members(self, inner: TypeId, out: &mut Vec<Member<'a>>) {
        match self.mir.types[inner.index()].constructor {
            TypeConstructor::Nominal(sym) => {
                if let Some(def) = self.mir.type_definitions.iter().find(|d| d.symbol == sym) {
                    if self.is_trait_symbol(sym) {
                        let trait_name = self.mir.symbols[sym.index()].name.clone();
                        for m in &def.members {
                            out.push(Member {
                                name: &m.name,
                                kind: MemberKind::TraitMethod,
                                ty: m
                                    .payload
                                    .map(|s| self.mir.ty_slots[s.index()])
                                    .unwrap_or(TypeState::Unknown),
                                symbol: None,
                                container: Some(trait_name.clone()),
                            });
                        }
                    } else if def.operation == TypeOperation::Enum {
                        for m in &def.members {
                            out.push(Member {
                                name: &m.name,
                                kind: MemberKind::EnumVariant,
                                ty: m
                                    .payload
                                    .map(|s| self.mir.ty_slots[s.index()])
                                    .unwrap_or(TypeState::Known(inner)),
                                symbol: None,
                                container: None,
                            });
                        }
                    }
                }
            }
            TypeConstructor::Bool => {
                for name in ["True", "False"] {
                    out.push(Member {
                        name,
                        kind: MemberKind::EnumVariant,
                        ty: TypeState::Known(inner),
                        symbol: None,
                        container: None,
                    });
                }
            }
            TypeConstructor::Option => {
                for name in ["Some", "None"] {
                    out.push(Member {
                        name,
                        kind: MemberKind::EnumVariant,
                        ty: TypeState::Known(inner),
                        symbol: None,
                        container: None,
                    });
                }
            }
            TypeConstructor::Result => {
                for name in ["Ok", "Err"] {
                    out.push(Member {
                        name,
                        kind: MemberKind::EnumVariant,
                        ty: TypeState::Known(inner),
                        symbol: None,
                        container: None,
                    });
                }
            }
            TypeConstructor::FoldControl => {
                for name in ["Continue", "Break"] {
                    out.push(Member {
                        name,
                        kind: MemberKind::EnumVariant,
                        ty: TypeState::Known(inner),
                        symbol: None,
                        container: None,
                    });
                }
            }
            _ => {}
        }
    }

    fn dot_completion_members(
        self,
        mut id: TypeId,
        cursor_module: ModuleId,
        cursor_scope: Option<ScopeId>,
    ) -> Vec<Member<'a>> {
        let mut ty = &self.mir.types[id.index()];
        if ty.constructor == TypeConstructor::Unchecked {
            id = ty.arguments[0];
            ty = &self.mir.types[id.index()];
        }
        if matches!(ty.constructor, TypeConstructor::Namespace(_)) {
            return self.members(id);
        }
        if ty.constructor == TypeConstructor::Meta && ty.arguments.len() == 1 {
            let mut out = Vec::new();
            self.push_enum_and_trait_meta_members(ty.arguments[0], &mut out);
            return out;
        }
        let mut out = self.members(id);
        for imp in &self.mir.inherent_implementations {
            let mut bindings = BTreeMap::new();
            if !self.match_resolved_pattern(imp.target_type, id, &imp.impl_params, &mut bindings) {
                continue;
            }
            let reqs_ok = imp.requirements.iter().all(|&(param, req_bound)| {
                let Some(req_trait) = self.trait_from_bound_type(req_bound) else {
                    return false;
                };
                let Some(&bound_target) = bindings.get(&param) else {
                    return false;
                };
                self.trait_satisfied_resolved(req_trait, bound_target, 0)
            });
            if reqs_ok {
                self.push_inherent_members_for_impl(imp, cursor_module, true, &mut out);
            }
        }
        for trait_sym in self.in_scope_traits_at(cursor_scope) {
            if !self.trait_satisfied_resolved(trait_sym, id, 0) {
                continue;
            }
            let Some(def) = self
                .mir
                .type_definitions
                .iter()
                .find(|d| d.symbol == trait_sym)
            else {
                continue;
            };
            let trait_name = self.mir.symbols[trait_sym.index()].name.clone();
            for member in &def.members {
                if self
                    .mir
                    .trait_member_is_receiver
                    .get(&(trait_sym, member.name.clone()))
                    == Some(&true)
                {
                    out.push(Member {
                        name: &member.name,
                        kind: MemberKind::TraitMethod,
                        ty: member
                            .payload
                            .map(|s| self.mir.ty_slots[s.index()])
                            .unwrap_or(TypeState::Unknown),
                        symbol: None,
                        container: Some(trait_name.clone()),
                    });
                }
            }
        }
        out
    }

    fn assoc_completion_members(self, id: TypeId, cursor_module: ModuleId) -> Vec<Member<'a>> {
        let ty = &self.mir.types[id.index()];
        match &ty.constructor {
            TypeConstructor::Namespace(_) => self.members(id),
            TypeConstructor::Meta if ty.arguments.len() == 1 => {
                let inner = ty.arguments[0];
                let inner_ty = &self.mir.types[inner.index()];
                let mut out = Vec::new();
                self.push_enum_and_trait_meta_members(inner, &mut out);
                let is_unapplied_nominal = match inner_ty.constructor {
                    TypeConstructor::Nominal(sym) => self
                        .mir
                        .type_definitions
                        .iter()
                        .find(|d| d.symbol == sym)
                        .is_some_and(|def| {
                            !def.parameters.is_empty()
                                && inner_ty.arguments.len() == def.parameters.len()
                                && inner_ty
                                    .arguments
                                    .iter()
                                    .zip(&def.parameters)
                                    .all(|(&arg, &param)| {
                                        self.mir.types[arg.index()].constructor
                                            == TypeConstructor::Parameter(param)
                                    })
                        }),
                    _ => false,
                };
                for imp in &self.mir.inherent_implementations {
                    let matched = if is_unapplied_nominal {
                        matches!(
                            (&self.mir.types[imp.target_type.index()].constructor, &inner_ty.constructor),
                            (TypeConstructor::Nominal(a), TypeConstructor::Nominal(b)) if a == b
                        )
                    } else {
                        let mut bindings = BTreeMap::new();
                        self.match_resolved_pattern(
                            imp.target_type,
                            inner,
                            &imp.impl_params,
                            &mut bindings,
                        )
                    };
                    if matched {
                        self.push_inherent_members_for_impl(imp, cursor_module, false, &mut out);
                    }
                }
                out
            }
            TypeConstructor::TypeFunction(tf) => {
                let target_ctor = match tf {
                    TypeFunction::Array => TypeConstructor::Array,
                    TypeFunction::Map => TypeConstructor::Dict,
                    TypeFunction::Option => TypeConstructor::Option,
                    TypeFunction::Result => TypeConstructor::Result,
                    TypeFunction::FoldControl => TypeConstructor::FoldControl,
                    _ => return vec![],
                };
                let mut out = Vec::new();
                match target_ctor {
                    TypeConstructor::Option => {
                        for name in ["Some", "None"] {
                            out.push(Member {
                                name,
                                kind: MemberKind::EnumVariant,
                                ty: TypeState::Unknown,
                                symbol: None,
                                container: None,
                            });
                        }
                    }
                    TypeConstructor::Result => {
                        for name in ["Ok", "Err"] {
                            out.push(Member {
                                name,
                                kind: MemberKind::EnumVariant,
                                ty: TypeState::Unknown,
                                symbol: None,
                                container: None,
                            });
                        }
                    }
                    TypeConstructor::FoldControl => {
                        for name in ["Continue", "Break"] {
                            out.push(Member {
                                name,
                                kind: MemberKind::EnumVariant,
                                ty: TypeState::Unknown,
                                symbol: None,
                                container: None,
                            });
                        }
                    }
                    _ => {}
                }
                for imp in &self.mir.inherent_implementations {
                    if self.mir.types[imp.target_type.index()].constructor == target_ctor {
                        self.push_inherent_members_for_impl(imp, cursor_module, false, &mut out);
                    }
                }
                out
            }
            _ => vec![],
        }
    }

    /// Completion reads the solved skeleton, including concrete generic member
    /// layouts. It never instantiates a type or evaluates property metadata.
    pub fn members(self, mut id: TypeId) -> Vec<Member<'a>> {
        let mut ty = &self.mir.types[id.index()];
        if ty.constructor == TypeConstructor::Unchecked {
            id = ty.arguments[0];
            ty = &self.mir.types[id.index()];
        }
        match &ty.constructor {
            TypeConstructor::Namespace(module) => self.mir.exports[module.index()]
                .iter()
                .map(|&symbol| Member {
                    name: &self.mir.symbols[symbol.index()].name,
                    kind: MemberKind::ModuleExport,
                    ty: self.symbol_type(symbol),
                    symbol: match self.mir.symbols[symbol.index()].resolution {
                        ResolveState::Bound(target) => Some(target),
                        _ => None,
                    },
                    container: None,
                })
                .collect(),
            TypeConstructor::Record(names) => names
                .iter()
                .zip(&ty.arguments)
                .map(|(name, &ty)| Member {
                    name,
                    kind: MemberKind::StructField,
                    ty: TypeState::Known(ty),
                    symbol: None,
                    container: None,
                })
                .collect(),
            TypeConstructor::Nominal(symbol) => {
                let Some(definition) = self.mir.type_definitions.iter().find(|definition| {
                    definition.symbol == *symbol && definition.operation == TypeOperation::Struct
                }) else {
                    return vec![];
                };
                let layout = self
                    .mir
                    .type_layouts
                    .get(id.index())
                    .and_then(Option::as_ref);
                definition
                    .members
                    .iter()
                    .enumerate()
                    .map(|(index, member)| Member {
                        name: &member.name,
                        kind: MemberKind::StructField,
                        symbol: None,
                        container: None,
                        ty: layout
                            .and_then(|layout| layout.members[index])
                            .map(TypeState::Known)
                            .unwrap_or_else(|| {
                                if definition.parameters.is_empty() {
                                    member
                                        .payload
                                        .map(|slot| self.mir.ty_slots[slot.index()])
                                        .unwrap_or(TypeState::Unknown)
                                } else {
                                    TypeState::Unknown
                                }
                            }),
                    })
                    .collect()
            }
            _ => vec![],
        }
    }

    fn display_type(self, id: TypeId, depth: usize) -> String {
        if depth == 256 {
            return "…".into();
        }
        let ty = &self.mir.types[id.index()];
        let args = ty
            .arguments
            .iter()
            .map(|&id| self.display_type(id, depth + 1))
            .collect::<Vec<_>>();
        match &ty.constructor {
            TypeConstructor::Dict => {
                let value = &args[0];
                let key = ty.arguments.get(1).copied();
                if key.is_none_or(|key| {
                    self.mir.types[key.index()].constructor == TypeConstructor::String
                }) {
                    format!("Dict({value})")
                } else {
                    format!("Map({}, {value})", args[1])
                }
            }
            TypeConstructor::Tuple => format!(
                "({}{})",
                args.join(", "),
                if args.len() == 1 { "," } else { "" }
            ),
            TypeConstructor::Function => {
                let (result, params) = args.split_last().expect("function result");
                format!("Fn({}) -> {result}", params.join(", "))
            }
            TypeConstructor::Record(names) => format!(
                "{{ {} }}",
                names
                    .iter()
                    .zip(&args)
                    .map(|(name, ty)| format!("{name}: {ty}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            TypeConstructor::Namespace(module) => {
                format!("module {}", self.mir.modules[module.index()].name)
            }
            TypeConstructor::Parameter(symbol) => self.mir.symbols[symbol.index()].name.clone(),
            TypeConstructor::Native(native) => {
                let declaration = self
                    .mir
                    .symbols
                    .iter()
                    .find(|symbol| symbol.native_type == Some(*native));
                if let Some(symbol) = declaration
                    && let Some(module) = symbol.module
                {
                    format!(
                        "opaque({}#{})",
                        self.mir.modules[module.index()].name,
                        symbol.name
                    )
                } else {
                    // Even incomplete diagnostic graphs retain the admitted
                    // numeric identity; do not expose Rust's debug encoding.
                    format!("opaque(native:{}#{})", native.module, native.slot)
                }
            }
            TypeConstructor::Nominal(symbol) => {
                let name = &self.mir.symbols[symbol.index()].name;
                if args.is_empty() {
                    name.clone()
                } else {
                    format!("{name}({})", args.join(", "))
                }
            }
            TypeConstructor::Meta => format!("TypeOf({})", args.join(", ")),
            TypeConstructor::StagedTypeFn(id) => self
                .mir
                .type_fns
                .get(id.index())
                .map(|spec| format!("type_fn {}", self.mir.symbols[spec.symbol.index()].name))
                .unwrap_or_else(|| format!("staged type fn #{id:?}")),
            TypeConstructor::StagedFn(id) => self
                .mir
                .staged_fns
                .get(id.index())
                .map(|spec| format!("staged_fn {}", self.mir.symbols[spec.symbol.index()].name))
                .unwrap_or_else(|| format!("staged fn #{id:?}")),
            TypeConstructor::TypeIndex(id) => self
                .mir
                .type_indices
                .get(id.index())
                .map(|idx| format!("#{}", idx.canonical_json))
                .unwrap_or_else(|| format!("#{id:?}")),
            cons if args.is_empty() => format!("{cons:?}"),
            cons => format!("{cons:?}({})", args.join(", ")),
        }
    }
}

fn normalize_ctor(c: &TypeConstructor) -> &TypeConstructor {
    match c {
        TypeConstructor::ArrayLiteral => &TypeConstructor::Array,
        TypeConstructor::TupleLiteral => &TypeConstructor::Tuple,
        other => other,
    }
}

fn contains(span: Location, location: Location) -> bool {
    span.source == location.source
        && span.start <= location.start
        && location.start < span.end
        && location.end <= span.end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position(mir: &Mir, module: &str, needle: &str) -> Location {
        let ModuleState::Source { source, .. } =
            mir.modules.iter().find(|m| m.name == module).unwrap().state
        else {
            panic!("source");
        };
        let file = mir.sources.get(source);
        let start = file.text().to_string().rfind(needle).unwrap() as u32;
        Location {
            source,
            start,
            end: start,
        }
    }

    #[test]
    fn opaque_names_and_generic_arguments_come_from_the_solved_graph() {
        let mir = crate::test_graph::graph(
            "use std::test as test; type Box(T) = struct {value: T}; pub def deferred: test.Test = test.should_ok(fn() { 42 }); pub def pair: Box((Int, String)) = {value: (1, \"x\")};",
            "",
        );
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let query = MirQuery::new(&mir);
        let signature = |name| {
            let symbol = query
                .symbols()
                .find(|(_, symbol)| {
                    symbol.name == name && matches!(symbol.kind, SymbolKind::Declaration(_))
                })
                .unwrap()
                .0;
            query.symbol_signature(symbol).unwrap()
        };
        assert_eq!(signature("deferred"), "opaque(std/test#Test)");
        assert_eq!(signature("pair"), "Box((Int, String))");
        assert_eq!(signature("Box"), "for(T) TypeOf(Box(T))");
    }

    #[test]
    fn references_and_hover_use_the_resolved_cross_module_identity() {
        let mir = crate::test_graph::graph(
            "use self::math::{value as renamed}; pub def answer: Int = renamed + renamed;",
            "pub def value: Int = 42;",
        );
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let query = MirQuery::new(&mir);
        let usage = position(&mir, "@src/main", "renamed;");
        let target = query.target_at(usage).unwrap();
        assert_eq!(mir.symbols[target.index()].name, "value");
        let declaration = query.definition_locations(target).next().unwrap();
        assert_eq!(
            mir.sources.get(declaration.source).name.as_ref(),
            "@src/main/math"
        );
        let TypeState::Known(ty) = query.type_at(usage).unwrap() else {
            panic!("known");
        };
        assert_eq!(query.type_name(ty), "Int");
        let references = query.references_of(target);
        assert!(references.iter().any(|r| contains(r.location, usage)));
        assert!(references.len() >= 2);
        assert!(std::ptr::eq(query.mir(), &mir));
    }

    #[test]
    fn shadowed_locals_keep_distinct_symbol_ids() {
        let mir = crate::test_graph::graph(
            "def x: Int = 1; pub def answer: String = do { let x = \"inner\"; x }; pub def outer: Int = x;",
            "",
        );
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let query = MirQuery::new(&mir);
        let inner = query.target_at(position(&mir, "@src/main", "x }")).unwrap();
        let outer = query.target_at(position(&mir, "@src/main", "x;")).unwrap();
        assert_ne!(inner, outer);
        let TypeState::Known(ty) = query.symbol_type(inner) else {
            panic!("known");
        };
        assert_eq!(query.type_name(ty), "String");
    }

    #[test]
    fn member_queries_use_export_ids_and_precomputed_generic_layouts() {
        let mir = crate::test_graph::graph(
            "use self::math as math; type Box(T) = struct { item: T }; def box: Box(Int) = {item: 42}; pub def answer: (Int, Int) = (math.value, box.item);",
            "pub def value: Int = 7; def private_value: Int = 9;",
        );
        assert!(mir.diagnostics.is_empty(), "{:?}", mir.diagnostics);
        let query = MirQuery::new(&mir);
        let TypeState::Known(namespace) = query
            .type_at(position(&mir, "@src/main", "math.value"))
            .unwrap()
        else {
            panic!("namespace");
        };
        let exports = query.members(namespace);
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].name, "value");
        let member = position(&mir, "@src/main", "value,");
        assert_eq!(exports[0].symbol, query.target_at(member));
        let TypeState::Known(owner) = query
            .type_at(position(&mir, "@src/main", "box.item"))
            .unwrap()
        else {
            panic!("owner");
        };
        let fields = query.members(owner);
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "item");
        let TypeState::Known(field_type) = fields[0].ty else {
            panic!("concrete member");
        };
        assert_eq!(query.type_name(field_type), "Int");
        assert_eq!(
            query.type_at(position(&mir, "@src/main", "item);")),
            Some(TypeState::Known(field_type))
        );
    }

    #[test]
    fn invalid_program_queries_do_not_recover_or_guess_names() {
        let mir = crate::test_graph::graph(
            "def duplicated = 1; def duplicated = 2; pub def first = duplicated; pub def second = missing; pub def bad: Int = \"wrong\";",
            "",
        );
        assert!(!mir.diagnostics.is_empty());
        let query = MirQuery::new(&mir);
        let duplicate = position(&mir, "@src/main", "duplicated;");
        assert!(matches!(
            query.reference_at(duplicate).unwrap().resolution,
            ResolveState::Conflicted(_)
        ));
        assert!(query.target_at(duplicate).is_none());
        assert!(matches!(
            query.type_at(duplicate),
            Some(TypeState::Conflicted(_))
        ));
        let missing = position(&mir, "@src/main", "missing;");
        assert!(matches!(
            query.reference_at(missing).unwrap().resolution,
            ResolveState::Unresolved
        ));
        assert!(query.target_at(missing).is_none());
        let Some(TypeState::Conflicted(failure)) = query.type_at(missing) else {
            panic!("type query must retain the unresolved reference as its failure cause");
        };
        assert!(matches!(
            mir.type_conflicts[failure.index()].resolve_origin,
            Some(crate::mir::ResolveFailure::Reference(_))
        ));
    }

    #[test]
    fn inherent_and_trait_method_queries_resolve_targets_references_and_completions() {
        let mir = crate::test_graph::graph(
            r#"
use self::math::{ Hidden };
trait Tag {
    decl tag: Fn(Self) -> String;
};
type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
    pub def get: Fn(Self) -> A = fn(b) { b.value };
    def secret: Fn(Self) -> Int = fn(_b) { 1 };
};
impl(A) Tag for Box(A) {
    def tag = fn(_b) { "box" };
};
def b: Box(Int) = Box(Int)::wrap(7);
pub def out: (Int, String, Int, Int) = (b.get(), b.tag(), b.secret(), [1, 2].length());
pub def dot_box: Int = b.g;
pub def dot_arr: Int = [1, 2].le;
pub def assoc_box: Int = Box::wr;
pub def assoc_box_int: Int = Box(Int)::se;
pub def assoc_arr: Int = Array::em;
"#,
            r#"
pub trait Hidden {
    decl hidden: Fn(Self) -> Int;
};
"#,
        );
        let query = MirQuery::new(&mir);
        let get_call = position(&mir, "@src/main", "get()");
        let get_sym = query.target_at(get_call).expect("inherent method target");
        assert_eq!(mir.symbols[get_sym.index()].name, "get");
        assert!(query.definition_location_at(get_call).is_some());
        assert!(
            query
                .references_of(get_sym)
                .iter()
                .any(|r| contains(r.location, get_call))
        );

        let tag_call = position(&mir, "@src/main", "tag()");
        let tag_loc = query
            .definition_location_at(tag_call)
            .expect("trait method def loc");
        assert_eq!(
            mir.sources
                .get(tag_loc.source)
                .text()
                .slice(crate::source::TextRange::from_usize(tag_loc.range()).unwrap())
                .unwrap(),
            "tag"
        );
        assert_eq!(
            query.trait_member_hover(query.reference_at(tag_call).unwrap().node).map(|(n, _)| n),
            Some("tag".into())
        );

        let pos_after = |needle: &str| {
            let loc = position(&mir, "@src/main", needle);
            let at = loc.start + needle.len() as u32;
            Location {
                source: loc.source,
                start: at,
                end: at,
            }
        };

        // Dot completion on b.g -> inherent `get`
        let dot_b = query.completion_at(pos_after("b.g")).unwrap();
        let names_b: Vec<_> = dot_b.candidates.iter().map(|c| c.name).collect();
        assert!(names_b.contains(&"get"), "{names_b:?}");

        // Dot completion on array literal [1, 2].le -> `length`
        let dot_arr = query.completion_at(pos_after("[1, 2].le")).unwrap();
        assert!(
            dot_arr.candidates.iter().any(|c| c.name == "length" && c.kind == MemberKind::InherentMethod),
            "{:?}",
            dot_arr.candidates.iter().map(|c| (c.name, c.kind)).collect::<Vec<_>>()
        );

        // Assoc completion on Box::wr -> `wrap`
        let assoc_box = query.completion_at(pos_after("Box::wr")).unwrap();
        assert!(
            assoc_box.candidates.iter().any(|c| c.name == "wrap" && c.kind == MemberKind::InherentAssoc),
            "{:?}",
            assoc_box.candidates.iter().map(|c| (c.name, c.kind)).collect::<Vec<_>>()
        );

        // Assoc completion on Box(Int)::se -> `secret` (visible in declaring module)
        let assoc_box_int = query.completion_at(pos_after("Box(Int)::se")).unwrap();
        assert!(
            assoc_box_int.candidates.iter().any(|c| c.name == "secret" && c.kind == MemberKind::InherentMethod),
            "{:?}",
            assoc_box_int.candidates.iter().map(|c| (c.name, c.kind)).collect::<Vec<_>>()
        );

        // Assoc completion on Array::em -> `empty`
        let assoc_arr = query.completion_at(pos_after("Array::em")).unwrap();
        assert!(
            assoc_arr.candidates.iter().any(|c| c.name == "empty" && c.kind == MemberKind::InherentAssoc),
            "{:?}",
            assoc_arr.candidates.iter().map(|c| (c.name, c.kind)).collect::<Vec<_>>()
        );
    }
}
