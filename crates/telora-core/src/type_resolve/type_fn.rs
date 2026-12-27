use super::*;
use crate::mir::{
    CanonicalTypeIndex, MetaNamedTypeRef, MetaOpaqueFieldDecl, MetaOpaqueTypeDecl, MetaOpaqueTypeRef,
    MetaOpaqueVariantDecl, MetaTypeAttrArg, MetaTypeAttrInstance, MetaTypeData, MetaTypeDiagnostic,
    MetaTypeEvalArg, MetaTypeEvalInput, MetaTypeIndex, MetaTypeKind, MetaTypeLoc, MetaTypeSym,
    Stage0Target, TypeFnEvalRequest, TypeFnId, TypeFnSpec, TypeIndexId, canonicalize_json,
};
use crate::source::TextRange;
use std::collections::{BTreeMap, BTreeSet};

use crate::syntax::kinds::UnaryOperator;

const STD_VALUE_MODULE_ID: u32 = 23;

pub(super) enum GroundCheck {
    Ground,
    Pending,
    HasParameter,
    Conflicted,
}

#[derive(Default)]
pub(super) struct OpaqueRegistry {
    next_id: i64,
    id_by_sym: BTreeMap<SymbolId, i64>,
    pub(super) sym_by_id: BTreeMap<i64, SymbolId>,
    pub(super) decls: BTreeMap<String, MetaOpaqueTypeDecl>,
    in_progress: BTreeSet<SymbolId>,
}

impl OpaqueRegistry {
    pub(super) fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    fn alloc_id(&mut self, sym: SymbolId) -> i64 {
        if let Some(&id) = self.id_by_sym.get(&sym) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.id_by_sym.insert(sym, id);
        self.sym_by_id.insert(id, sym);
        id
    }
}

impl Solver<'_> {
    pub(super) fn is_meta_abi_symbol(&self, symbol: SymbolId, name: &str) -> bool {
        let mut sym = symbol;
        for _ in 0..self.mir.symbols.len() {
            match self.mir.symbols[sym.index()].resolution {
                ResolveState::Bound(next) if next != sym => sym = next,
                _ => break,
            }
        }
        let def = &self.mir.symbols[sym.index()];
        def.name == name
            && def.module.is_some_and(|module| {
                self.mir.modules[module.index()]
                    .native
                    .as_ref()
                    .is_some_and(|native| native.id == 42)
            })
    }

    pub(super) fn canonical_sym(&self, mut sym: SymbolId) -> SymbolId {
        for _ in 0..self.mir.symbols.len() {
            match self.mir.symbols[sym.index()].resolution {
                ResolveState::Bound(next) if next != sym => sym = next,
                _ => break,
            }
        }
        sym
    }

    pub(super) fn resolve_static_symbol(&self, mut node: HirId) -> Option<SymbolId> {
        while matches!(self.mir.hir[node.index()].kind, HirKind::TypeSyntax) {
            node = self.child(node, Role::Operand)?;
        }
        if let Some(sym) = self.resolve_bound_symbol(node) {
            return Some(self.canonical_sym(sym));
        }
        if matches!(
            self.mir.hir[node.index()].kind,
            HirKind::Field | HirKind::MethodTarget
        ) {
            let receiver = self.child(node, Role::Receiver)?;
            let name_node = self.child(node, Role::Name)?;
            let HirKind::Name(field_name) = &self.mir.hir[name_node.index()].kind else {
                return None;
            };
            let recv_sym = self.resolve_static_symbol(receiver)?;
            if let SymbolKind::Namespace(mod_id) = self.mir.symbols[recv_sym.index()].kind {
                return self.mir.exports[mod_id.index()]
                    .iter()
                    .copied()
                    .find(|&exp| self.mir.symbols[exp.index()].name == *field_name)
                    .map(|exp| self.canonical_sym(exp));
            }
        }
        None
    }

    pub(super) fn is_std_value_symbol(&self, sym: SymbolId) -> bool {
        let sym = self.canonical_sym(sym);
        let def = &self.mir.symbols[sym.index()];
        def.name == "Value"
            && def.module.is_some_and(|m| {
                self.mir.modules[m.index()]
                    .native
                    .as_ref()
                    .is_some_and(|n| n.id == STD_VALUE_MODULE_ID)
            })
    }

    pub(super) fn find_std_value_symbol(&self) -> Option<SymbolId> {
        for idx in 0..self.mir.symbols.len() {
            let sym = SymbolId(idx as u32);
            if self.nominal_index[idx].is_some() && self.is_std_value_symbol(sym) {
                return Some(sym);
            }
        }
        None
    }

    pub(super) fn find_meta_abi_type_symbol(&self, name: &str) -> Option<SymbolId> {
        for idx in 0..self.mir.symbols.len() {
            let sym = SymbolId(idx as u32);
            if self.nominal_index[idx].is_some() && self.is_meta_abi_symbol(sym, name) {
                return Some(sym);
            }
        }
        None
    }

    pub(super) fn parse_stage0_target(
        &mut self,
        arg_node: HirId,
        attr_name: &str,
        input_type_name: &str,
        ok_type_name: &str,
    ) -> Option<Stage0Target> {
        let arg_loc = self.mir.hir[arg_node.index()].location;
        if let HirKind::String(s) = &self.mir.hir[arg_node.index()].kind {
            if let Some(entry) = s.strip_prefix("sdk_stage0:") {
                if entry.is_empty() {
                    self.mir.diagnostics.push(Diagnostic::error(
                        format!("{attr_name} `sdk_stage0:` target requires an entry name"),
                        arg_loc,
                    ));
                    return None;
                }
                return Some(Stage0Target::SdkEntry(entry.to_owned()));
            }
            if !s.is_empty() && s.contains(':') && s.contains('/') {
                return Some(Stage0Target::ExternalPlugin(s.clone()));
            }
            self.mir.diagnostics.push(Diagnostic::error(
                format!(
                    "{attr_name} first argument must be `\"crate/module:export\"`, `\"sdk_stage0:<entry>\"`, or a visible Stage 0 function"
                ),
                arg_loc,
            ));
            return None;
        }
        let Some(stage0_sym) = self.resolve_static_symbol(arg_node) else {
            self.mir.diagnostics.push(Diagnostic::error(
                format!(
                    "{attr_name} first argument must be `\"crate/module:export\"`, `\"sdk_stage0:<entry>\"`, or a visible Stage 0 function"
                ),
                arg_loc,
            ));
            return None;
        };
        if !matches!(
            self.mir.symbols[stage0_sym.index()].kind,
            SymbolKind::Declaration(
                BindingKind::Def | BindingKind::Let | BindingKind::Decl | BindingKind::Native
            )
        ) {
            self.mir.diagnostics.push(Diagnostic::error(
                format!("{attr_name} Stage 0 function target must refer to a value/function declaration"),
                arg_loc,
            ));
            return None;
        }
        if !self.mir.symbol_generics[stage0_sym.index()].is_empty() {
            self.mir.diagnostics.push(Diagnostic::error(
                format!(
                    "{attr_name} Stage 0 function must not be generic; it must have type `Fn(meta::{input_type_name}) -> Result(meta::{ok_type_name}, meta::Diagnostic)`"
                ),
                arg_loc,
            ));
            return None;
        }
        let (Some(input_sym), Some(ok_sym), Some(diag_sym)) = (
            self.find_meta_abi_type_symbol(input_type_name),
            self.find_meta_abi_type_symbol(ok_type_name),
            self.find_meta_abi_type_symbol("Diagnostic"),
        ) else {
            self.mir.diagnostics.push(Diagnostic::error(
                format!("{attr_name} requires std::meta types in compilation unit"),
                arg_loc,
            ));
            return None;
        };
        let input_ty = self.structure(TypeConstructor::Nominal(input_sym), vec![]);
        let ok_ty = self.structure(TypeConstructor::Nominal(ok_sym), vec![]);
        let diag_ty = self.structure(TypeConstructor::Nominal(diag_sym), vec![]);
        let res_ty = self.structure(TypeConstructor::Result, vec![ok_ty, diag_ty]);
        let expected_fn_ty = self.structure(TypeConstructor::Function, vec![input_ty, res_ty]);
        self.equal(
            self.mir.symbol_types[stage0_sym.index()],
            expected_fn_ty,
            Some(arg_loc),
        );
        Some(Stage0Target::Local(stage0_sym))
    }

    fn mark_type_fn_const_subtree(&mut self, root: HirId) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            self.mir.type_fn_const_nodes[node.index()] = true;
            self.administrative[node.index()] = true;
            self.type_uses[node.index()] = false;
            self.mir.required_types[node.index()] = false;
            stack.extend(self.mir.hir[node.index()].children.iter().map(|e| e.node));
        }
    }

    pub(super) fn prepare_type_fns(&mut self) {
        self.mir.type_fn_const_nodes.resize(self.mir.hir.len(), false);
        let mut type_fn_symbols = BTreeSet::<SymbolId>::new();

        for index in 0..self.mir.hir.len() {
            let node = HirId(index as u32);
            let HirKind::Binding {
                kind: BindingKind::Type,
                ..
            } = self.mir.hir[index].kind
            else {
                continue;
            };
            let Some(type_sym) = self.mir.hir_symbols[index] else {
                continue;
            };
            let type_sym = self.canonical_sym(type_sym);
            let module = self.mir.hir[index].module;
            let type_loc = self.mir.hir[index].location;

            let decorators = self.children(node, Role::Decorator);
            for decor in decorators {
                let Some(callee) = self.child(decor, Role::Callee) else {
                    continue;
                };
                let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                    continue;
                };
                let is_indexed = self.is_meta_abi_symbol(callee_sym, "indexed");
                let is_type_fn = self.is_meta_abi_symbol(callee_sym, "type_fn");
                if !is_indexed && !is_type_fn {
                    continue;
                }
                self.type_fn_decorators[decor.index()] = true;
                self.mark_subtree_administrative(decor);
                let decor_loc = self.mir.hir[decor.index()].location;
                let args = self.children(decor, Role::Argument);

                if is_indexed {
                    if !args.is_empty() {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::indexed takes no arguments",
                            decor_loc,
                        ));
                        continue;
                    }
                    let valid_target = self
                        .child(node, Role::Value)
                        .is_some_and(|v| {
                            matches!(
                                self.mir.hir[v.index()].kind,
                                HirKind::TypeOperation(
                                    TypeOperation::Struct | TypeOperation::Newtype | TypeOperation::Enum
                                )
                            )
                        });
                    if !valid_target {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "@meta::indexed requires a struct, newtype, or enum type declaration",
                            type_loc,
                        ));
                        continue;
                    }
                    if self.mir.indexed_types.contains_key(&type_sym) {
                        self.mir.diagnostics.push(Diagnostic::error(
                            "duplicate @meta::indexed on type declaration",
                            decor_loc,
                        ));
                        continue;
                    }
                    self.mir.indexed_types.insert(type_sym, decor);
                    continue;
                }

                // Handle @meta::type_fn(plugin_or_local[, { Alias: Type, ... }])
                if !(1..=2).contains(&args.len()) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::type_fn requires 1 or 2 arguments: (\"crate/module:export\" | stage0_fn[, vocab])",
                        decor_loc,
                    ));
                    continue;
                }
                let Some(stage0_target) =
                    self.parse_stage0_target(args[0], "@meta::type_fn", "TypeEvalInput", "TypeData")
                else {
                    continue;
                };

                let Some(vocab) = args
                    .get(1)
                    .map(|&vocab_arg| self.parse_vocab_dict(vocab_arg, "@meta::type_fn"))
                    .unwrap_or_else(|| Some(BTreeMap::new()))
                else {
                    continue;
                };

                let Some(rhs_node) = self.child(node, Role::Value) else {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::type_fn declaration must end with `= meta::TypeFn`",
                        type_loc,
                    ));
                    continue;
                };
                let rhs_ok = self
                    .resolve_static_symbol(rhs_node)
                    .is_some_and(|sym| self.is_meta_abi_symbol(sym, "TypeFn"));
                if !rhs_ok {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "@meta::type_fn declaration must have right-hand side `meta::TypeFn`",
                        self.mir.hir[rhs_node.index()].location,
                    ));
                    continue;
                }
                if type_fn_symbols.contains(&type_sym) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "duplicate @meta::type_fn on type declaration",
                        decor_loc,
                    ));
                    continue;
                }

                let param_count = self.mir.symbol_generics[type_sym.index()].len();
                self.mir.symbol_generics[type_sym.index()].clear();
                self.mark_subtree_administrative(rhs_node);
                let tf_id = TypeFnId(self.mir.type_fns.len() as u32);
                self.mir.type_fns.push(TypeFnSpec {
                    symbol: type_sym,
                    declaring_module: module,
                    stage0_target,
                    param_count,
                    vocab,
                    rhs_node: Some(rhs_node),
                    marker_node: decor,
                    location: type_loc,
                });
                type_fn_symbols.insert(type_sym);
                let slot = self.mir.symbol_types[type_sym.index()];
                let ty = self.structure(TypeConstructor::StagedTypeFn(tf_id), vec![]);
                self.equal(slot, ty, Some(type_loc));
            }
        }

        if type_fn_symbols.is_empty() {
            return;
        }
        // Mark compile-time constant argument subtrees inside type_fn calls
        // administrative before contract generation so literals/arrays/dicts/bools
        // do not trigger type-position data checks or record seal rejections.
        for index in 0..self.mir.hir.len() {
            let call = HirId(index as u32);
            if !self.type_uses[index] || !matches!(self.mir.hir[index].kind, HirKind::Call) {
                continue;
            }
            let Some(callee) = self.child(call, Role::Callee) else {
                continue;
            };
            let Some(callee_sym) = self.resolve_static_symbol(callee) else {
                continue;
            };
            if !type_fn_symbols.contains(&callee_sym) {
                continue;
            }
            for arg in self.children(call, Role::Argument) {
                if self.extract_const_value(arg).is_some() {
                    self.mark_type_fn_const_subtree(arg);
                }
            }
        }
    }

    pub(super) fn parse_vocab_dict(
        &mut self,
        vocab_arg: HirId,
        attr_name: &str,
    ) -> Option<BTreeMap<String, SymbolId>> {
        if !matches!(self.mir.hir[vocab_arg.index()].kind, HirKind::Dict) {
            self.mir.diagnostics.push(Diagnostic::error(
                format!("{attr_name} vocabulary argument must be a dictionary `{{ Name: Type, ... }}`"),
                self.mir.hir[vocab_arg.index()].location,
            ));
            return None;
        }
        let mut vocab = BTreeMap::<String, SymbolId>::new();
        let mut seen_vocab_syms = BTreeSet::<SymbolId>::new();
        for field in self.children(vocab_arg, Role::Field) {
            let Some(name_node) = self.child(field, Role::Name) else {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("{attr_name} vocabulary does not support spreads"),
                    self.mir.hir[field.index()].location,
                ));
                return None;
            };
            let HirKind::Name(alias) = &self.mir.hir[name_node.index()].kind else {
                return None;
            };
            let Some(val_node) = self.child(field, Role::Value) else {
                return None;
            };
            let Some(target_sym) = self.resolve_static_symbol(val_node) else {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("{attr_name} vocabulary entry `{alias}` must name a visible type"),
                    self.mir.hir[val_node.index()].location,
                ));
                return None;
            };
            if !matches!(
                self.mir.symbols[target_sym.index()].kind,
                SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType)
            ) {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("{attr_name} vocabulary entry `{alias}` must refer to a type declaration"),
                    self.mir.hir[val_node.index()].location,
                ));
                return None;
            }
            if vocab.contains_key(alias) {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("duplicate {attr_name} vocabulary key `{alias}`"),
                    self.mir.hir[name_node.index()].location,
                ));
                return None;
            }
            if !seen_vocab_syms.insert(target_sym) {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!("duplicate type mapped in {attr_name} vocabulary for `{alias}`"),
                    self.mir.hir[val_node.index()].location,
                ));
                return None;
            }
            vocab.insert(alias.clone(), target_sym);
        }
        Some(vocab)
    }

    pub(super) fn extract_const_value(&self, mut node: HirId) -> Option<serde_json::Value> {
        while matches!(self.mir.hir[node.index()].kind, HirKind::TypeSyntax) {
            node = self.child(node, Role::Operand)?;
        }
        let hir = &self.mir.hir[node.index()];
        match &hir.kind {
            HirKind::Int(v) => Some(serde_json::Value::Number((*v).into())),
            HirKind::Float(v) => serde_json::Number::from_f64(*v).map(serde_json::Value::Number),
            HirKind::Unary(UnaryOperator::Negate) => {
                let operand = self.child(node, Role::Operand)?;
                match self.extract_const_value(operand)? {
                    serde_json::Value::Number(n) => {
                        if let Some(i) = n.as_i64().and_then(i64::checked_neg) {
                            Some(serde_json::Value::Number(i.into()))
                        } else if let Some(f) = n.as_f64() {
                            serde_json::Number::from_f64(-f).map(serde_json::Value::Number)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            HirKind::String(s) => Some(serde_json::Value::String(s.clone())),
            HirKind::Variable(name) => {
                if let Some(sym) = self.resolve_bound_symbol(node)
                    && matches!(
                        self.mir.symbols[sym.index()].kind,
                        SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType)
                            | SymbolKind::TypeParameter
                    )
                {
                    return None;
                }
                match name.as_str() {
                    "True" => Some(serde_json::Value::Bool(true)),
                    "False" => Some(serde_json::Value::Bool(false)),
                    "None" => Some(serde_json::Value::Null),
                    _ => None,
                }
            }
            HirKind::Tuple => {
                if hir.children.is_empty() {
                    Some(serde_json::Value::Null)
                } else {
                    None
                }
            }
            HirKind::Array => {
                let mut items = Vec::new();
                for edge in &hir.children {
                    if edge.role != Role::Item {
                        return None;
                    }
                    items.push(self.extract_const_value(edge.node)?);
                }
                Some(serde_json::Value::Array(items))
            }
            HirKind::Dict => {
                let mut map = serde_json::Map::new();
                for edge in &hir.children {
                    if edge.role != Role::Field {
                        return None;
                    }
                    let name_node = self.child(edge.node, Role::Name)?;
                    let val_node = self.child(edge.node, Role::Value)?;
                    let HirKind::Name(key) = &self.mir.hir[name_node.index()].kind else {
                        return None;
                    };
                    map.insert(key.clone(), self.extract_const_value(val_node)?);
                }
                Some(serde_json::Value::Object(map))
            }
            _ => None,
        }
    }

    pub(super) fn is_staged_type_fn_rhs(&self, value: HirId) -> bool {
        self.mir
            .type_fns
            .iter()
            .any(|spec| spec.rhs_node == Some(value))
    }

    pub(super) fn meta_loc(&self, loc: Location) -> MetaTypeLoc {
        MetaTypeLoc {
            source: self.mir.sources.get(loc.source).name.to_string(),
            start: i64::from(loc.start),
            end: i64::from(loc.end),
        }
    }

    pub(super) fn resolve_meta_loc(&self, loc: Option<&MetaTypeLoc>, fallback: Location) -> Location {
        let Some(loc) = loc else {
            return fallback;
        };
        let Some(file) = self
            .mir
            .sources
            .files()
            .find(|f| f.name.as_ref() == loc.source)
        else {
            return fallback;
        };
        let (Ok(start), Ok(end)) = (u32::try_from(loc.start), u32::try_from(loc.end)) else {
            return fallback;
        };
        let Ok(range) = TextRange::new(start, end) else {
            return fallback;
        };
        if file.text().slice(range).is_ok() {
            Location {
                source: file.id(),
                start,
                end,
            }
        } else {
            fallback
        }
    }

    fn unwrap_meta_slot(&self, slot: TypeSlotId) -> Option<TypeSlotId> {
        let root = self.root(slot);
        let term = self.term(root)?;
        if term.constructor == TypeConstructor::Meta {
            term.arguments.first().copied()
        } else {
            Some(root)
        }
    }

    pub(super) fn check_ground_type(&mut self, slot: TypeSlotId) -> GroundCheck {
        let mut pending = vec![slot];
        let mut seen_slots = BTreeSet::new();
        let mut seen_nominal = BTreeSet::new();
        while let Some(cur) = pending.pop() {
            let root = self.root(cur);
            if matches!(self.mir.ty_slots[root.index()], TypeState::Conflicted(_)) {
                return GroundCheck::Conflicted;
            }
            if !seen_slots.insert(root) {
                continue;
            }
            let Some(term) = self.term(root).cloned() else {
                return GroundCheck::Pending;
            };
            match &term.constructor {
                TypeConstructor::Parameter(_) => return GroundCheck::HasParameter,
                TypeConstructor::ArrayLiteral
                | TypeConstructor::TupleLiteral
                | TypeConstructor::TypeFunction(_)
                | TypeConstructor::StagedTypeFn(_)
                | TypeConstructor::StagedFn(_) => return GroundCheck::Pending,
                TypeConstructor::Nominal(sym) => {
                    pending.extend(term.arguments.iter().copied());
                    if seen_nominal.insert(*sym)
                        && let Some(def_idx) = self.nominal_index[sym.index()]
                    {
                        let def = &self.mir.type_definitions[def_idx];
                        let real_arity = def.parameters.len();
                        let real_args = term
                            .arguments
                            .iter()
                            .copied()
                            .take(real_arity)
                            .collect::<Vec<_>>();
                        if real_args.len() != real_arity {
                            return GroundCheck::Pending;
                        }
                        if real_arity == 0 {
                            let member_slots: Vec<TypeSlotId> =
                                def.members.iter().filter_map(|m| m.payload).collect();
                            pending.extend(member_slots);
                        } else if let Some((_, members)) = self.nominal_members(*sym, &real_args) {
                            pending.extend(members.into_iter().filter_map(|(_, s)| s));
                        }
                    }
                }
                _ => pending.extend(term.arguments.iter().copied()),
            }
        }
        GroundCheck::Ground
    }

    fn extract_decorators_for_node(&self, node: HirId) -> Vec<MetaTypeAttrInstance> {
        let mut out = Vec::new();
        for decor in self.children(node, Role::Decorator) {
            let Some(callee) = self.child(decor, Role::Callee) else {
                continue;
            };
            let attr = self
                .resolve_bound_symbol(callee)
                .map(|sym| self.meta_sym_for_symbol(sym))
                .unwrap_or_else(|| MetaTypeSym {
                    module: String::new(),
                    name: self.path_text(callee),
                });
            let args = self
                .children(decor, Role::Argument)
                .into_iter()
                .map(|a| self.extract_attr_arg(a))
                .collect();
            out.push(MetaTypeAttrInstance {
                attr,
                args,
                loc: self.meta_loc(self.mir.hir[decor.index()].location),
            });
        }
        out
    }

    fn meta_sym_for_symbol(&self, sym: SymbolId) -> MetaTypeSym {
        let sym = self.canonical_sym(sym);
        let info = &self.mir.symbols[sym.index()];
        let module = info
            .module
            .map(|m| self.mir.modules[m.index()].name.clone())
            .unwrap_or_default();
        MetaTypeSym {
            module,
            name: info.name.clone(),
        }
    }

    fn path_text(&self, node: HirId) -> String {
        match &self.mir.hir[node.index()].kind {
            HirKind::Variable(s) => s.clone(),
            HirKind::StaticPath(parts) => parts.join("::"),
            _ => String::new(),
        }
    }

    fn extract_attr_arg(&self, node: HirId) -> MetaTypeAttrArg {
        let hir = &self.mir.hir[node.index()];
        match &hir.kind {
            HirKind::Int(v) => MetaTypeAttrArg::Int(*v),
            HirKind::Float(v) => MetaTypeAttrArg::Float(*v),
            HirKind::String(s) => MetaTypeAttrArg::String(s.clone()),
            HirKind::Variable(name) => match name.as_str() {
                "True" => MetaTypeAttrArg::Bool(true),
                "False" => MetaTypeAttrArg::Bool(false),
                _ => MetaTypeAttrArg::Ident(name.clone()),
            },
            HirKind::StaticPath(parts) => {
                if parts.len() == 1 {
                    MetaTypeAttrArg::Ident(parts[0].clone())
                } else {
                    MetaTypeAttrArg::Path(parts.clone())
                }
            }
            HirKind::Array => MetaTypeAttrArg::List(
                self.children(node, Role::Item)
                    .into_iter()
                    .map(|item| self.extract_attr_arg(item))
                    .collect(),
            ),
            _ => {
                let loc = hir.location;
                let text = TextRange::new(loc.start, loc.end)
                    .ok()
                    .and_then(|r| self.mir.sources.get(loc.source).text().slice(r).ok())
                    .map(|s| s.into_owned())
                    .unwrap_or_default();
                MetaTypeAttrArg::ExprRef(text)
            }
        }
    }

    pub(super) fn lower_type_to_meta(
        &mut self,
        slot: TypeSlotId,
        vocab_by_sym: &BTreeMap<SymbolId, String>,
        registry: &mut OpaqueRegistry,
    ) -> Result<MetaTypeData, String> {
        let root = self.root(slot);
        let term = self
            .term(root)
            .cloned()
            .ok_or_else(|| "cannot lower unresolved type".to_string())?;
        match term.constructor {
            TypeConstructor::Int => Ok(MetaTypeData::Int),
            TypeConstructor::Float => Ok(MetaTypeData::Float),
            TypeConstructor::String => Ok(MetaTypeData::String),
            TypeConstructor::Bool => Ok(MetaTypeData::Bool),
            TypeConstructor::Bytes => Ok(MetaTypeData::Bytes),
            TypeConstructor::Never => Ok(MetaTypeData::Never),
            TypeConstructor::Tuple if term.arguments.is_empty() => Ok(MetaTypeData::Unit),
            TypeConstructor::Tuple => {
                let items = term
                    .arguments
                    .into_iter()
                    .map(|a| self.lower_type_to_meta(a, vocab_by_sym, registry))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(MetaTypeData::Tuple(items))
            }
            TypeConstructor::Array => {
                let elem = self.lower_type_to_meta(term.arguments[0], vocab_by_sym, registry)?;
                Ok(MetaTypeData::Array(Box::new(elem)))
            }
            TypeConstructor::Option => {
                let elem = self.lower_type_to_meta(term.arguments[0], vocab_by_sym, registry)?;
                Ok(MetaTypeData::Option(Box::new(elem)))
            }
            TypeConstructor::Result => {
                let ok_ty = self.lower_type_to_meta(term.arguments[0], vocab_by_sym, registry)?;
                let err_ty = self.lower_type_to_meta(term.arguments[1], vocab_by_sym, registry)?;
                Ok(MetaTypeData::Result((Box::new(ok_ty), Box::new(err_ty))))
            }
            TypeConstructor::Dict => {
                let val_ty = self.lower_type_to_meta(term.arguments[0], vocab_by_sym, registry)?;
                let key_term = self.term(term.arguments[1]);
                if key_term.is_none_or(|t| t.constructor != TypeConstructor::String) {
                    return Err("TypeData::Dict only supports String keys".into());
                }
                Ok(MetaTypeData::Dict(Box::new(val_ty)))
            }
            TypeConstructor::Record(names) => {
                let fields = names
                    .into_iter()
                    .zip(term.arguments)
                    .map(|(name, fslot)| {
                        Ok((
                            name,
                            self.lower_type_to_meta(fslot, vocab_by_sym, registry)?,
                        ))
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                Ok(MetaTypeData::Record(fields))
            }
            TypeConstructor::Function => {
                let (&ret_slot, param_slots) = term
                    .arguments
                    .split_last()
                    .ok_or_else(|| "invalid Fn type without return".to_string())?;
                let params = param_slots
                    .iter()
                    .map(|&p| self.lower_type_to_meta(p, vocab_by_sym, registry))
                    .collect::<Result<Vec<_>, _>>()?;
                let ret = self.lower_type_to_meta(ret_slot, vocab_by_sym, registry)?;
                Ok(MetaTypeData::Fn((params, Box::new(ret))))
            }
            TypeConstructor::Nominal(sym) => {
                if self.is_std_value_symbol(sym) {
                    return Ok(MetaTypeData::Value);
                }
                let def_arity = self.nominal_index[sym.index()]
                    .map(|idx| self.mir.type_definitions[idx].parameters.len())
                    .unwrap_or(0);
                let real_arg_slots = term
                    .arguments
                    .iter()
                    .copied()
                    .take(def_arity)
                    .collect::<Vec<_>>();
                let index = if term.arguments.len() > def_arity {
                    let idx_slot = term.arguments[def_arity];
                    match self.term(idx_slot).map(|t| t.constructor.clone()) {
                        Some(TypeConstructor::TypeIndex(idx_id)) => {
                            MetaTypeIndex::Data(self.mir.type_indices[idx_id.index()].value.clone())
                        }
                        _ => MetaTypeIndex::Unindexed,
                    }
                } else {
                    MetaTypeIndex::Unindexed
                };
                let lowered_args = real_arg_slots
                    .iter()
                    .map(|&a| self.lower_type_to_meta(a, vocab_by_sym, registry))
                    .collect::<Result<Vec<_>, _>>()?;
                if let Some(vocab_name) = vocab_by_sym.get(&sym) {
                    return Ok(MetaTypeData::Named(MetaNamedTypeRef {
                        name: vocab_name.clone(),
                        type_args: lowered_args,
                        index,
                    }));
                }
                let id = registry.alloc_id(sym);
                let display_name = self.mir.symbols[sym.index()].name.clone();
                if !registry.decls.contains_key(&id.to_string()) && registry.in_progress.insert(sym)
                {
                    let decl = self.build_opaque_decl(
                        id,
                        sym,
                        &display_name,
                        &real_arg_slots,
                        vocab_by_sym,
                        registry,
                    )?;
                    registry.in_progress.remove(&sym);
                    registry.decls.insert(id.to_string(), decl);
                }
                Ok(MetaTypeData::Opaque(MetaOpaqueTypeRef {
                    id,
                    display_name,
                    type_args: lowered_args,
                }))
            }
            other => Err(format!(
                "type `{other:?}` cannot cross the Stage 0 type_fn ABI boundary"
            )),
        }
    }

    fn build_opaque_decl(
        &mut self,
        id: i64,
        sym: SymbolId,
        name: &str,
        real_args: &[TypeSlotId],
        vocab_by_sym: &BTreeMap<SymbolId, String>,
        registry: &mut OpaqueRegistry,
    ) -> Result<MetaOpaqueTypeDecl, String> {
        let type_attrs = self.mir.symbols[sym.index()]
            .declarations
            .first()
            .map(|&decl_node| self.extract_decorators_for_node(decl_node))
            .unwrap_or_default();
        let Some(def_idx) = self.nominal_index[sym.index()] else {
            return Ok(MetaOpaqueTypeDecl {
                id,
                name: name.to_owned(),
                kind: MetaTypeKind::Struct,
                fields: vec![],
                variants: vec![],
                attrs: type_attrs,
            });
        };
        let member_syntaxes: Vec<(String, HirId, Option<TypeSlotId>)> = {
            let def = &self.mir.type_definitions[def_idx];
            def.members
                .iter()
                .map(|m| (m.name.clone(), m.syntax, m.payload))
                .collect()
        };
        let (operation, instantiated) = if real_args.is_empty() {
            let op = self.mir.type_definitions[def_idx].operation;
            let pairs = member_syntaxes
                .iter()
                .map(|(n, _, s)| (n.clone(), *s))
                .collect();
            (op, pairs)
        } else {
            self.nominal_members(sym, real_args)
                .ok_or_else(|| format!("missing nominal members for `{name}`"))?
        };
        let kind = match operation {
            TypeOperation::Struct => MetaTypeKind::Struct,
            TypeOperation::Newtype => MetaTypeKind::Newtype,
            TypeOperation::Enum => MetaTypeKind::Enum,
            TypeOperation::Function
            | TypeOperation::Tuple
            | TypeOperation::Unit
            | TypeOperation::Record => {
                return Err(format!("unsupported nominal operation on `{name}`"));
            }
        };
        let mut fields = Vec::new();
        let mut variants = Vec::new();
        for ((fname, syntax, _), (_, fslot)) in member_syntaxes.into_iter().zip(instantiated) {
            let attrs = self.extract_decorators_for_node(syntax);
            match kind {
                MetaTypeKind::Struct | MetaTypeKind::Newtype => {
                    let fslot = fslot.ok_or_else(|| format!("missing field type `{fname}`"))?;
                    let ty = self.lower_type_to_meta(fslot, vocab_by_sym, registry)?;
                    fields.push(MetaOpaqueFieldDecl {
                        name: fname,
                        ty,
                        attrs,
                    });
                }
                MetaTypeKind::Enum => {
                    let payload = match fslot {
                        Some(s) => Some(self.lower_type_to_meta(s, vocab_by_sym, registry)?),
                        None => None,
                    };
                    variants.push(MetaOpaqueVariantDecl {
                        name: fname,
                        payload,
                        attrs,
                    });
                }
            }
        }
        Ok(MetaOpaqueTypeDecl {
            id,
            name: name.to_owned(),
            kind,
            fields,
            variants,
            attrs: type_attrs,
        })
    }

    pub(super) fn verify_and_materialize_meta_type(
        &mut self,
        data: &MetaTypeData,
        spec: &TypeFnSpec,
        registry: &OpaqueRegistry,
    ) -> Result<TypeSlotId, String> {
        self.verify_and_materialize_meta_type_with_vocab(
            data,
            &spec.vocab,
            registry,
            "@meta::type_fn",
        )
    }

    pub(super) fn verify_and_materialize_meta_type_with_vocab(
        &mut self,
        data: &MetaTypeData,
        vocab: &BTreeMap<String, SymbolId>,
        registry: &OpaqueRegistry,
        attr_name: &str,
    ) -> Result<TypeSlotId, String> {
        Ok(match data {
            MetaTypeData::Int => self.structure(TypeConstructor::Int, vec![]),
            MetaTypeData::Float => self.structure(TypeConstructor::Float, vec![]),
            MetaTypeData::String => self.structure(TypeConstructor::String, vec![]),
            MetaTypeData::Bool => self.structure(TypeConstructor::Bool, vec![]),
            MetaTypeData::Bytes => self.structure(TypeConstructor::Bytes, vec![]),
            MetaTypeData::Never => self.structure(TypeConstructor::Never, vec![]),
            MetaTypeData::Unit => self.structure(TypeConstructor::Tuple, vec![]),
            MetaTypeData::Value => {
                let val_sym = vocab
                    .values()
                    .copied()
                    .find(|&s| self.is_std_value_symbol(s))
                    .or_else(|| self.find_std_value_symbol())
                    .ok_or_else(|| {
                        "TypeData::Value requires std::value::Value in compilation unit".to_string()
                    })?;
                self.structure(TypeConstructor::Nominal(val_sym), vec![])
            }
            MetaTypeData::Tuple(items) => {
                let slots = items
                    .iter()
                    .map(|item| {
                        self.verify_and_materialize_meta_type_with_vocab(
                            item, vocab, registry, attr_name,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.structure(TypeConstructor::Tuple, slots)
            }
            MetaTypeData::Array(inner) => {
                let s = self.verify_and_materialize_meta_type_with_vocab(
                    inner, vocab, registry, attr_name,
                )?;
                self.structure(TypeConstructor::Array, vec![s])
            }
            MetaTypeData::Option(inner) => {
                let s = self.verify_and_materialize_meta_type_with_vocab(
                    inner, vocab, registry, attr_name,
                )?;
                self.structure(TypeConstructor::Option, vec![s])
            }
            MetaTypeData::Result((ok_ty, err_ty)) => {
                let ok_s = self.verify_and_materialize_meta_type_with_vocab(
                    ok_ty, vocab, registry, attr_name,
                )?;
                let err_s = self.verify_and_materialize_meta_type_with_vocab(
                    err_ty, vocab, registry, attr_name,
                )?;
                self.structure(TypeConstructor::Result, vec![ok_s, err_s])
            }
            MetaTypeData::Dict(val_ty) => {
                let val_s = self.verify_and_materialize_meta_type_with_vocab(
                    val_ty, vocab, registry, attr_name,
                )?;
                let key_s = self.structure(TypeConstructor::String, vec![]);
                self.structure(TypeConstructor::Dict, vec![val_s, key_s])
            }
            MetaTypeData::Record(fields) => {
                if fields.is_empty() {
                    return Err("TypeData::Record must declare at least one field".into());
                }
                let mut seen = BTreeSet::new();
                let mut pairs = Vec::with_capacity(fields.len());
                for (name, fty) in fields {
                    if name.is_empty() {
                        return Err("TypeData::Record field name must not be empty".into());
                    }
                    if !seen.insert(name.as_str()) {
                        return Err(format!("TypeData::Record has duplicate field `{name}`"));
                    }
                    let fslot = self.verify_and_materialize_meta_type_with_vocab(
                        fty, vocab, registry, attr_name,
                    )?;
                    pairs.push((name.clone(), fslot));
                }
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                let names = pairs.iter().map(|(n, _)| n.clone()).collect();
                let args = pairs.into_iter().map(|(_, s)| s).collect();
                let slot = self.structure(TypeConstructor::Record(names), args);
                self.computed_record_slots.push(slot);
                slot
            }
            MetaTypeData::Fn((params, ret)) => {
                let mut slots = params
                    .iter()
                    .map(|p| {
                        self.verify_and_materialize_meta_type_with_vocab(
                            p, vocab, registry, attr_name,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                slots.push(self.verify_and_materialize_meta_type_with_vocab(
                    ret, vocab, registry, attr_name,
                )?);
                self.structure(TypeConstructor::Function, slots)
            }
            MetaTypeData::Named(named) => {
                let Some(&sym) = vocab.get(&named.name) else {
                    return Err(format!(
                        "TypeData::Named `{}` is not declared in {attr_name} vocabulary",
                        named.name
                    ));
                };
                let expected_arity = self.nominal_index[sym.index()]
                    .map(|idx| self.mir.type_definitions[idx].parameters.len())
                    .unwrap_or(0);
                if named.type_args.len() != expected_arity {
                    return Err(format!(
                        "TypeData::Named `{}` expected {} type arguments, got {}",
                        named.name,
                        expected_arity,
                        named.type_args.len()
                    ));
                }
                let mut args = named
                    .type_args
                    .iter()
                    .map(|a| {
                        self.verify_and_materialize_meta_type_with_vocab(
                            a, vocab, registry, attr_name,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if let MetaTypeIndex::Data(ref val) = named.index {
                    if !self.mir.indexed_types.contains_key(&sym) {
                        return Err(format!(
                            "TypeData::Named `{}` returned a TypeIndex but `{}` is not marked @meta::indexed",
                            named.name, self.mir.symbols[sym.index()].name
                        ));
                    }
                    let idx_id = self.intern_type_index(val)?;
                    args.push(self.structure(TypeConstructor::TypeIndex(idx_id), vec![]));
                }
                self.structure(TypeConstructor::Nominal(sym), args)
            }
            MetaTypeData::Opaque(opaque) => {
                let Some(&sym) = registry.sym_by_id.get(&opaque.id) else {
                    return Err(format!(
                        "TypeData::Opaque handle id {} is not in the input type handle table",
                        opaque.id
                    ));
                };
                let expected_arity = self.nominal_index[sym.index()]
                    .map(|idx| self.mir.type_definitions[idx].parameters.len())
                    .unwrap_or(0);
                if opaque.type_args.len() != expected_arity {
                    return Err(format!(
                        "TypeData::Opaque handle {} (`{}`) expected {} type arguments, got {}",
                        opaque.id,
                        self.mir.symbols[sym.index()].name,
                        expected_arity,
                        opaque.type_args.len()
                    ));
                }
                let args = opaque
                    .type_args
                    .iter()
                    .map(|a| {
                        self.verify_and_materialize_meta_type_with_vocab(
                            a, vocab, registry, attr_name,
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.structure(TypeConstructor::Nominal(sym), args)
            }
        })
    }

    fn intern_type_index(&mut self, value: &serde_json::Value) -> Result<TypeIndexId, String> {
        let (canonical_json, sha256) = canonicalize_json(value)?;
        if let Some(pos) = self
            .mir
            .type_indices
            .iter()
            .position(|existing| existing.sha256 == sha256)
        {
            return Ok(TypeIndexId(pos as u32));
        }
        let id = TypeIndexId(self.mir.type_indices.len() as u32);
        self.mir.type_indices.push(CanonicalTypeIndex {
            canonical_json,
            sha256,
            value: value.clone(),
        });
        Ok(id)
    }

    pub(super) fn solve_staged_type_fn_call(
        &mut self,
        node: HirId,
        callee: TypeSlotId,
        tf_id: TypeFnId,
        arguments: Vec<TypeSlotId>,
    ) -> Option<Task> {
        let spec = self.mir.type_fns[tf_id.index()].clone();
        let tf_name = self.mir.symbols[spec.symbol.index()].name.clone();
        let call_loc = self.mir.hir[node.index()].location;
        let result_slot = self.unwrap_meta_slot(node.ty()).unwrap_or(node.ty());

        if arguments.len() != spec.param_count {
            self.conflict(
                result_slot,
                result_slot,
                Some(call_loc),
                format!(
                    "type function `{tf_name}` expected {} arguments, got {}",
                    spec.param_count,
                    arguments.len()
                ),
            );
            return None;
        }

        let arg_nodes = self.children(node, Role::Argument);
        if arg_nodes.len() != arguments.len() {
            return Some(Task::Call {
                node,
                callee,
                arguments,
            });
        }

        let mut eval_items: Vec<(Option<serde_json::Value>, Option<TypeSlotId>, Location)> =
            Vec::with_capacity(arguments.len());
        for (&arg_node, &arg_slot) in arg_nodes.iter().zip(&arguments) {
            let loc = self.mir.hir[arg_node.index()].location;
            if let Some(const_val) = self.extract_const_value(arg_node) {
                self.mark_type_fn_const_subtree(arg_node);
                eval_items.push((Some(const_val), None, loc));
                continue;
            }
            if matches!(
                self.mir.ty_slots[self.root(arg_slot).index()],
                TypeState::Conflicted(_)
            ) {
                return None;
            }
            let Some(inner) = self.unwrap_meta_slot(arg_slot) else {
                return Some(Task::Call {
                    node,
                    callee,
                    arguments,
                });
            };
            match self.check_ground_type(inner) {
                GroundCheck::Ground => eval_items.push((None, Some(inner), loc)),
                GroundCheck::Pending | GroundCheck::HasParameter => {
                    return Some(Task::Call {
                        node,
                        callee,
                        arguments,
                    });
                }
                GroundCheck::Conflicted => return None,
            }
        }

        let vocab_by_sym: BTreeMap<SymbolId, String> =
            spec.vocab.iter().map(|(k, &v)| (v, k.clone())).collect();
        let mut registry = OpaqueRegistry::new();
        let mut args = Vec::with_capacity(eval_items.len());
        let mut arg_locs = Vec::with_capacity(eval_items.len());
        for (const_opt, type_opt, loc) in eval_items {
            arg_locs.push(self.meta_loc(loc));
            if let Some(val) = const_opt {
                args.push(MetaTypeEvalArg::Value(val));
            } else {
                let inner = type_opt.unwrap();
                match self.lower_type_to_meta(inner, &vocab_by_sym, &mut registry) {
                    Ok(td) => args.push(MetaTypeEvalArg::Type(td)),
                    Err(msg) => {
                        self.conflict(result_slot, result_slot, Some(loc), msg);
                        return None;
                    }
                }
            }
        }

        let plugin_entry_str = match &spec.stage0_target {
            Stage0Target::ExternalPlugin(entry) => entry.clone(),
            Stage0Target::SdkEntry(entry) => format!("sdk_stage0:{entry}"),
            Stage0Target::Local(sym) => {
                self.conflict(
                    result_slot,
                    result_slot,
                    Some(call_loc),
                    format!(
                        "type function `{tf_name}` uses in-SDK Stage 0 function `{}` and must be called from a downstream module via a built SDK artifact (`telora build --sdk`)",
                        self.mir.symbols[sym.index()].name
                    ),
                );
                return None;
            }
        };

        let cache_payload = serde_json::json!({
            "entry": plugin_entry_str,
            "vocab": vocab_by_sym.values().collect::<Vec<_>>(),
            "args": args,
            "decls": registry.decls,
        });
        let cache_key = match canonicalize_json(&cache_payload) {
            Ok((_, sha)) => sha,
            Err(msg) => {
                self.conflict(result_slot, result_slot, Some(call_loc), msg);
                return None;
            }
        };

        let call_meta_loc = self.meta_loc(call_loc);
        let outcome = if let Some(cached) = self.type_fn_memo.get(&cache_key) {
            Ok(cached.clone())
        } else if let Some(evaluator) = self.type_fn_evaluator.as_deref_mut() {
            let declaring_crate = self.mir.modules[spec.declaring_module.index()]
                .name
                .split('/')
                .next()
                .unwrap_or("")
                .to_owned();
            let req = TypeFnEvalRequest {
                declaring_crate,
                plugin_entry: plugin_entry_str,
                input: MetaTypeEvalInput {
                    args,
                    arg_locs,
                    decls: registry.decls.clone(),
                    call_loc: call_meta_loc,
                },
                cache_key: cache_key.clone(),
            };
            let res = evaluator.eval_type_fn(&req);
            if let Ok(ref ok_ty) = res {
                self.type_fn_memo.insert(cache_key, ok_ty.clone());
            }
            res
        } else {
            Err(MetaTypeDiagnostic {
                message: format!(
                    "type function `{tf_name}` ({plugin_entry_str}) requires a Stage 0 evaluator",
                ),
                loc: None,
            })
        };

        match outcome {
            Ok(meta_ty) => match self.verify_and_materialize_meta_type(&meta_ty, &spec, &registry) {
                Ok(materialized) => {
                    let meta = self.structure(TypeConstructor::Meta, vec![materialized]);
                    self.same(node, meta);
                }
                Err(msg) => {
                    self.conflict(
                        result_slot,
                        result_slot,
                        Some(call_loc),
                        format!("invalid TypeData returned by `{tf_name}`: {msg}"),
                    );
                }
            },
            Err(diag) => {
                let loc = self.resolve_meta_loc(diag.loc.as_ref(), call_loc);
                self.conflict(result_slot, result_slot, Some(loc), diag.message);
            }
        }
        None
    }

    pub(super) fn finish_unreduced_type_fns(&mut self) {
        let pending = std::mem::take(&mut self.tasks);
        for task in pending {
            if let Task::Call {
                node,
                callee,
                arguments: _,
            } = task
                && let Some(term) = self.term(callee).cloned()
                && let TypeConstructor::StagedTypeFn(tf_id) = term.constructor
            {
                let tf_name = self.mir.symbols[self.mir.type_fns[tf_id.index()].symbol.index()]
                    .name
                    .clone();
                let call_loc = self.mir.hir[node.index()].location;
                let result_slot = self.unwrap_meta_slot(node.ty()).unwrap_or(node.ty());
                self.conflict(
                    result_slot,
                    result_slot,
                    Some(call_loc),
                    format!(
                        "type function `{tf_name}` requires concrete (ground) type arguments and compile-time constants"
                    ),
                );
            } else {
                self.tasks.push(task);
            }
        }
    }

    pub(super) fn populate_computed_record_types(&mut self) {
        let mut queue = Vec::new();
        for &slot in &self.computed_record_slots {
            if let TypeState::Known(ty) = self.mir.ty_slots[self.root(slot).index()] {
                queue.push(ty);
            }
        }
        let mut visited = BTreeSet::new();
        while let Some(ty) = queue.pop() {
            if !visited.insert(ty) {
                continue;
            }
            let shape = &self.mir.types[ty.index()];
            if matches!(shape.constructor, TypeConstructor::Record(_)) {
                self.mir.computed_record_types.insert(ty);
            }
            queue.extend(shape.arguments.iter().copied());
        }
    }
}
