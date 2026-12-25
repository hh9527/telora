use super::*;
use std::collections::{BTreeMap, BTreeSet};

const STD_META_MODULE_ID: u32 = 42;

impl Solver<'_> {
    pub(super) fn canonical_symbol(&self, mut symbol: SymbolId) -> SymbolId {
        for _ in 0..self.mir.symbols.len() {
            match self.mir.symbols[symbol.index()].resolution {
                ResolveState::Bound(next) if next != symbol => symbol = next,
                _ => break,
            }
        }
        symbol
    }

    pub(super) fn resolve_bound_symbol(&self, node: HirId) -> Option<SymbolId> {
        let slot = self.mir.hir.get(node.index())?.resolution?;
        match self.mir.resolve_slots.get(slot.index())? {
            ResolveState::Bound(symbol) => Some(self.canonical_symbol(*symbol)),
            _ => None,
        }
    }

    fn is_meta_symbol(&self, symbol: SymbolId, name: &str) -> bool {
        let symbol = self.canonical_symbol(symbol);
        let definition = &self.mir.symbols[symbol.index()];
        definition.name == name
            && definition.module.is_some_and(|module| {
                self.mir.modules[module.index()]
                    .native
                    .as_ref()
                    .is_some_and(|native| native.id == STD_META_MODULE_ID)
            })
    }

    pub(super) fn mark_subtree_administrative(&mut self, root: HirId) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if self.administrative[node.index()] {
                continue;
            }
            self.administrative[node.index()] = true;
            self.mir.required_types[node.index()] = false;
            stack.extend(self.mir.hir[node.index()].children.iter().map(|e| e.node));
        }
    }

    fn parse_static_path_tail(&self, node: HirId) -> Option<&str> {
        match &self.mir.hir[node.index()].kind {
            HirKind::StaticPath(parts) => parts.last().map(String::as_str),
            HirKind::Variable(name) => Some(name.as_str()),
            HirKind::Field | HirKind::MethodTarget => {
                let field = self.child(node, Role::Name)?;
                match &self.mir.hir[field.index()].kind {
                    HirKind::Name(name) => Some(name.as_str()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn parse_auto_impl_site(&self, node: HirId) -> Option<AutoImplSite> {
        match self.parse_static_path_tail(node)? {
            "Type" => Some(AutoImplSite::Type),
            "Field" => Some(AutoImplSite::Field),
            "Variant" => Some(AutoImplSite::Variant),
            _ => None,
        }
    }

    fn parse_auto_impl_param_mode(&mut self, node: HirId) -> Option<AutoImplParamMode> {
        if let Some(tail) = self.parse_static_path_tail(node) {
            return match tail {
                "Inherit" => Some(AutoImplParamMode::Inherit),
                "None" => Some(AutoImplParamMode::None),
                _ => None,
            };
        }
        if matches!(self.mir.hir[node.index()].kind, HirKind::Call) {
            let callee = self.child(node, Role::Callee)?;
            if self.parse_static_path_tail(callee) != Some("All") {
                return None;
            }
            let args = self.children(node, Role::Argument);
            let [array_arg] = args.as_slice() else {
                return None;
            };
            if !matches!(self.mir.hir[array_arg.index()].kind, HirKind::Array) {
                return None;
            }
            let mut traits = Vec::new();
            for item in self.children(*array_arg, Role::Item) {
                let Some(sym) = self.resolve_bound_symbol(item) else {
                    return None;
                };
                if !self.is_trait(sym) {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "auto_impl_params(All([...])) expects trait names",
                        self.mir.hir[item.index()].location,
                    ));
                    return None;
                }
                traits.push(sym);
            }
            return Some(AutoImplParamMode::All(traits));
        }
        None
    }

    fn unwrap_expr_arg(&self, slot: TypeSlotId) -> (TypeSlotId, bool) {
        if let Some(term) = self.term(slot)
            && let TypeConstructor::Nominal(sym) = term.constructor
            && self.is_meta_symbol(sym, "ExprArg")
            && term.arguments.len() == 1
        {
            (term.arguments[0], true)
        } else {
            (slot, false)
        }
    }

    fn extract_attr_signature(
        &self,
        attr_symbol: SymbolId,
        location: Location,
    ) -> Result<(Vec<TypeSlotId>, Vec<usize>), Diagnostic> {
        let slot = self.mir.symbol_types[attr_symbol.index()];
        let Some(term) = self.term(slot) else {
            return Err(Diagnostic::error(
                "attribute registered via @meta::attr_for must have an explicit contract (`meta::Attr` or `Fn(...) -> meta::Attr`)",
                location,
            ));
        };
        let is_attr_type = |solver: &Solver<'_>, candidate: TypeSlotId| {
            solver.term(candidate).is_some_and(|t| {
                matches!(t.constructor, TypeConstructor::Nominal(sym) if solver.is_meta_symbol(sym, "Attr"))
            })
        };
        if matches!(term.constructor, TypeConstructor::Nominal(sym) if self.is_meta_symbol(sym, "Attr"))
        {
            return Ok((Vec::new(), Vec::new()));
        }
        if term.constructor == TypeConstructor::Function && !term.arguments.is_empty() {
            let last = term.arguments.len() - 1;
            let ret = term.arguments[last];
            if is_attr_type(self, ret) {
                let mut params = Vec::with_capacity(last);
                let mut expr_positions = Vec::new();
                for (index, &param) in term.arguments[..last].iter().enumerate() {
                    let (unwrapped, is_expr) = self.unwrap_expr_arg(param);
                    if is_expr {
                        expr_positions.push(index);
                    }
                    params.push(unwrapped);
                }
                return Ok((params, expr_positions));
            }
        }
        Err(Diagnostic::error(
            "attribute registered via @meta::attr_for must have contract `meta::Attr` or `Fn(...) -> meta::Attr`",
            location,
        ))
    }

    fn extract_trait_attr_signature(
        &mut self,
        attr_node: HirId,
        nullary: bool,
    ) -> Result<(Vec<TypeSlotId>, Vec<usize>), Diagnostic> {
        if nullary {
            return Ok((Vec::new(), Vec::new()));
        }
        let loc = self.mir.hir[attr_node.index()].location;
        let Some(annotation) = self.child(attr_node, Role::Annotation) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let slot = annotation.ty();
        let Some(term) = self.term(slot).cloned() else {
            return Err(Diagnostic::error(
                "trait attribute contract could not be resolved",
                loc,
            ));
        };
        let raw_slot = if term.constructor == TypeConstructor::Meta && term.arguments.len() == 1 {
            term.arguments[0]
        } else {
            slot
        };
        let Some(raw_term) = self.term(raw_slot).cloned() else {
            return Err(Diagnostic::error(
                "trait attribute contract must be concrete",
                loc,
            ));
        };
        if raw_term.constructor == TypeConstructor::Function && !raw_term.arguments.is_empty() {
            let last = raw_term.arguments.len() - 1;
            let mut params = Vec::with_capacity(last);
            let mut expr_positions = Vec::new();
            for (index, &param) in raw_term.arguments[..last].iter().enumerate() {
                let (unwrapped, is_expr) = self.unwrap_expr_arg(param);
                if is_expr {
                    expr_positions.push(index);
                }
                params.push(unwrapped);
            }
            return Ok((params, expr_positions));
        }
        let (unwrapped, is_expr) = self.unwrap_expr_arg(raw_slot);
        let expr_positions = if is_expr { vec![0] } else { vec![] };
        Ok((vec![unwrapped], expr_positions))
    }

    pub(super) fn prepare_auto_impls(&mut self) {
        let mut param_modes: BTreeMap<SymbolId, (AutoImplParamMode, Vec<HirId>, Location)> =
            BTreeMap::new();
        let mut trait_indices: BTreeMap<SymbolId, usize> = BTreeMap::new();
        let mut inherent_indices: BTreeMap<SymbolId, usize> = BTreeMap::new();
        let mut registered_decl_attrs: BTreeSet<SymbolId> = BTreeSet::new();
        let mut registered_trait_attrs: BTreeSet<(SymbolId, String)> = BTreeSet::new();

        for node_idx in 0..self.mir.hir.len() {
            let node = HirId(node_idx as u32);
            match self.mir.hir[node_idx].kind {
                HirKind::Binding {
                    kind: BindingKind::Trait,
                    ..
                } => {
                    let Some(trait_sym) = self.mir.hir_symbols[node_idx] else {
                        continue;
                    };
                    for decor in self.children(node, Role::Decorator) {
                        let Some(callee) = self.child(decor, Role::Callee) else {
                            continue;
                        };
                        let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                            continue;
                        };
                        let marker = if self.is_meta_symbol(callee_sym, "auto_impl") {
                            "auto_impl"
                        } else if self.is_meta_symbol(callee_sym, "auto_inherent") {
                            "auto_inherent"
                        } else if self.is_meta_symbol(callee_sym, "auto_impl_params") {
                            "auto_impl_params"
                        } else {
                            continue;
                        };
                        self.auto_impl_decorators[decor.index()] = true;
                        self.mark_subtree_administrative(decor);
                        let loc = self.mir.hir[decor.index()].location;
                        let args = self.children(decor, Role::Argument);
                        match marker {
                            "auto_impl" => {
                                let [entry_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl on a trait requires `(\"plugin/module:export\")`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let HirKind::String(plugin_entry) =
                                    &self.mir.hir[entry_arg.index()].kind
                                else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl expects a string literal plugin entry (`\"crate/module:export\"`)",
                                        self.mir.hir[entry_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if let Some(&prev) = trait_indices.get(&trait_sym) {
                                    self.mir.diagnostics.push(
                                        Diagnostic::error(
                                            format!(
                                                "duplicate @meta::auto_impl registration for trait `{}`",
                                                self.mir.symbols[trait_sym.index()].name
                                            ),
                                            loc,
                                        )
                                        .with_secondary(
                                            "previous registration",
                                            self.mir.auto_impl_traits[prev].location,
                                        ),
                                    );
                                    continue;
                                }
                                let spec_idx = self.mir.auto_impl_traits.len();
                                trait_indices.insert(trait_sym, spec_idx);
                                self.mir.auto_impl_traits.push(AutoImplTraitSpec {
                                    trait_symbol: trait_sym,
                                    plugin_entry: plugin_entry.clone(),
                                    param_mode: AutoImplParamMode::Inherit,
                                    spec_node: node,
                                    marker_nodes: vec![decor],
                                    location: loc,
                                });
                            }
                            "auto_inherent" => {
                                let [entry_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_inherent on a trait requires `(\"plugin/module:export\")`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let HirKind::String(plugin_entry) =
                                    &self.mir.hir[entry_arg.index()].kind
                                else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_inherent expects a string literal plugin entry (`\"crate/module:export\"`)",
                                        self.mir.hir[entry_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if let Some(&prev) = inherent_indices.get(&trait_sym) {
                                    self.mir.diagnostics.push(
                                        Diagnostic::error(
                                            format!(
                                                "duplicate @meta::auto_inherent registration for trait `{}`",
                                                self.mir.symbols[trait_sym.index()].name
                                            ),
                                            loc,
                                        )
                                        .with_secondary(
                                            "previous registration",
                                            self.mir.auto_inherent_traits[prev].location,
                                        ),
                                    );
                                    continue;
                                }
                                let spec_idx = self.mir.auto_inherent_traits.len();
                                inherent_indices.insert(trait_sym, spec_idx);
                                self.mir.auto_inherent_traits.push(AutoInherentTraitSpec {
                                    trait_symbol: trait_sym,
                                    plugin_entry: plugin_entry.clone(),
                                    param_mode: AutoImplParamMode::Inherit,
                                    spec_node: node,
                                    marker_nodes: vec![decor],
                                    location: loc,
                                });
                            }
                            "auto_impl_params" => {
                                let [mode_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params requires `(meta::ParamMode::...)`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let Some(mode) = self.parse_auto_impl_param_mode(*mode_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params expects `meta::ParamMode::Inherit`, `meta::ParamMode::None`, or `meta::ParamMode::All([...])`",
                                        self.mir.hir[mode_arg.index()].location,
                                    ));
                                    continue;
                                };
                                param_modes
                                    .entry(trait_sym)
                                    .and_modify(|existing| {
                                        existing.0 = mode.clone();
                                        existing.1.push(decor);
                                    })
                                    .or_insert_with(|| (mode, vec![decor], loc));
                            }
                            _ => unreachable!(),
                        }
                    }

                    for attr_node in self.children(node, Role::Attribute) {
                        let HirKind::TraitAttribute { name, nullary } =
                            &self.mir.hir[attr_node.index()].kind
                        else {
                            continue;
                        };
                        let attr_name = name.clone();
                        let nullary = *nullary;
                        let attr_loc = self.mir.hir[attr_node.index()].location;
                        let mut site = None;
                        let mut marker_nodes = Vec::new();
                        for decor in self.children(attr_node, Role::Decorator) {
                            let Some(callee) = self.child(decor, Role::Callee) else {
                                continue;
                            };
                            let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                                continue;
                            };
                            if !self.is_meta_symbol(callee_sym, "attr") {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    format!(
                                        "trait attribute `{attr_name}` only supports `@meta::attr(Type | Field | Variant)`"
                                    ),
                                    self.mir.hir[decor.index()].location,
                                ));
                                continue;
                            }
                            self.auto_impl_decorators[decor.index()] = true;
                            self.mark_subtree_administrative(decor);
                            marker_nodes.push(decor);
                            let args = self.children(decor, Role::Argument);
                            let [site_arg] = args.as_slice() else {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    "@meta::attr requires `(Type)`, `(Field)`, or `(Variant)`",
                                    self.mir.hir[decor.index()].location,
                                ));
                                continue;
                            };
                            let Some(parsed) = self.parse_auto_impl_site(*site_arg) else {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    "@meta::attr expects `Type`, `Field`, or `Variant`",
                                    self.mir.hir[site_arg.index()].location,
                                ));
                                continue;
                            };
                            if site.is_some() {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    format!("duplicate @meta::attr on trait attribute `{attr_name}`"),
                                    self.mir.hir[decor.index()].location,
                                ));
                                continue;
                            }
                            site = Some(parsed);
                        }
                        let Some(site) = site else {
                            self.mir.diagnostics.push(Diagnostic::error(
                                format!(
                                    "trait attribute `{attr_name}` must be annotated with `@meta::attr(Type | Field | Variant)`"
                                ),
                                attr_loc,
                            ));
                            continue;
                        };
                        if !registered_trait_attrs.insert((trait_sym, attr_name.clone())) {
                            self.mir.diagnostics.push(Diagnostic::error(
                                format!(
                                    "duplicate trait attribute `{}` on `{}`",
                                    attr_name, self.mir.symbols[trait_sym.index()].name
                                ),
                                attr_loc,
                            ));
                            continue;
                        }
                        match self.extract_trait_attr_signature(attr_node, nullary) {
                            Ok((params, expr_arg_positions)) => {
                                self.mir.auto_impl_attrs.push(AutoImplAttrSpec {
                                    attr_symbol: None,
                                    attr_name,
                                    trait_symbol: trait_sym,
                                    site,
                                    expr_arg_positions,
                                    marker_nodes,
                                    location: attr_loc,
                                });
                                self.auto_impl_attr_params.push(params);
                            }
                            Err(diagnostic) => {
                                self.mir.diagnostics.push(diagnostic);
                            }
                        }
                    }
                }
                HirKind::Binding {
                    kind: BindingKind::Type,
                    ..
                } => {
                    for decor in self.children(node, Role::Decorator) {
                        let Some(callee) = self.child(decor, Role::Callee) else {
                            continue;
                        };
                        let Some(callee_sym) = self.resolve_bound_symbol(callee) else {
                            continue;
                        };
                        let marker = if self.is_meta_symbol(callee_sym, "auto_impl") {
                            "auto_impl"
                        } else if self.is_meta_symbol(callee_sym, "auto_impl_params") {
                            "auto_impl_params"
                        } else if self.is_meta_symbol(callee_sym, "attr_for") {
                            "attr_for"
                        } else {
                            continue;
                        };
                        self.auto_impl_decorators[decor.index()] = true;
                        self.mark_subtree_administrative(decor);
                        let loc = self.mir.hir[decor.index()].location;
                        let args = self.children(decor, Role::Argument);

                        match marker {
                            "auto_impl" => {
                                let [trait_arg, entry_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl requires `(Trait, \"plugin/module:export\")`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let Some(trait_sym) = self.resolve_bound_symbol(*trait_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl first argument must name a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if !self.is_trait(trait_sym) {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        format!(
                                            "@meta::auto_impl target `{}` must be a trait",
                                            self.mir.symbols[trait_sym.index()].name
                                        ),
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                };
                                let HirKind::String(plugin_entry) =
                                    &self.mir.hir[entry_arg.index()].kind
                                else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl second argument must be a string literal plugin entry (`\"crate/module:export\"`)",
                                        self.mir.hir[entry_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if let Some(&prev) = trait_indices.get(&trait_sym) {
                                    self.mir.diagnostics.push(
                                        Diagnostic::error(
                                            format!(
                                                "duplicate @meta::auto_impl registration for trait `{}`",
                                                self.mir.symbols[trait_sym.index()].name
                                            ),
                                            loc,
                                        )
                                        .with_secondary(
                                            "previous registration",
                                            self.mir.auto_impl_traits[prev].location,
                                        ),
                                    );
                                    continue;
                                }
                                let spec_idx = self.mir.auto_impl_traits.len();
                                trait_indices.insert(trait_sym, spec_idx);
                                self.mir.auto_impl_traits.push(AutoImplTraitSpec {
                                    trait_symbol: trait_sym,
                                    plugin_entry: plugin_entry.clone(),
                                    param_mode: AutoImplParamMode::Inherit,
                                    spec_node: node,
                                    marker_nodes: vec![decor],
                                    location: loc,
                                });
                            }
                            "auto_inherent" => {
                                let [trait_arg, entry_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_inherent requires `(Trait, \"plugin/module:export\")`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let Some(trait_sym) = self.resolve_bound_symbol(*trait_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_inherent first argument must name a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if !self.is_trait(trait_sym) {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        format!(
                                            "@meta::auto_inherent target `{}` must be a trait",
                                            self.mir.symbols[trait_sym.index()].name
                                        ),
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                }
                                let HirKind::String(plugin_entry) =
                                    &self.mir.hir[entry_arg.index()].kind
                                else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_inherent second argument must be a string literal plugin entry (`\"crate/module:export\"`)",
                                        self.mir.hir[entry_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if let Some(&prev) = inherent_indices.get(&trait_sym) {
                                    self.mir.diagnostics.push(
                                        Diagnostic::error(
                                            format!(
                                                "duplicate @meta::auto_inherent registration for trait `{}`",
                                                self.mir.symbols[trait_sym.index()].name
                                            ),
                                            loc,
                                        )
                                        .with_secondary(
                                            "previous registration",
                                            self.mir.auto_inherent_traits[prev].location,
                                        ),
                                    );
                                    continue;
                                }
                                let spec_idx = self.mir.auto_inherent_traits.len();
                                inherent_indices.insert(trait_sym, spec_idx);
                                self.mir.auto_inherent_traits.push(AutoInherentTraitSpec {
                                    trait_symbol: trait_sym,
                                    plugin_entry: plugin_entry.clone(),
                                    param_mode: AutoImplParamMode::Inherit,
                                    spec_node: node,
                                    marker_nodes: vec![decor],
                                    location: loc,
                                });
                            }
                            "auto_impl_params" => {
                                let [trait_arg, mode_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params requires `(Trait, meta::ParamMode::...)`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let Some(trait_sym) = self.resolve_bound_symbol(*trait_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params first argument must name a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if !self.is_trait(trait_sym) {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params target must be a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                }
                                let Some(mode) = self.parse_auto_impl_param_mode(*mode_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::auto_impl_params expects `meta::ParamMode::Inherit`, `meta::ParamMode::None`, or `meta::ParamMode::All([...])`",
                                        self.mir.hir[mode_arg.index()].location,
                                    ));
                                    continue;
                                };
                                param_modes
                                    .entry(trait_sym)
                                    .and_modify(|existing| {
                                        existing.0 = mode.clone();
                                        existing.1.push(decor);
                                    })
                                    .or_insert_with(|| (mode, vec![decor], loc));
                            }
                            "attr_for" => {
                                let [trait_arg, site_arg, attr_arg] = args.as_slice() else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::attr_for requires `(Trait, meta::TargetSite::..., attr_decl)`",
                                        loc,
                                    ));
                                    continue;
                                };
                                let Some(trait_sym) = self.resolve_bound_symbol(*trait_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::attr_for first argument must name a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if !self.is_trait(trait_sym) {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::attr_for first argument must be a trait",
                                        self.mir.hir[trait_arg.index()].location,
                                    ));
                                    continue;
                                }
                                let Some(site) = self.parse_auto_impl_site(*site_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::attr_for second argument expects `meta::TargetSite::Type`, `Field`, or `Variant`",
                                        self.mir.hir[site_arg.index()].location,
                                    ));
                                    continue;
                                };
                                let Some(attr_sym) = self.resolve_bound_symbol(*attr_arg) else {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "@meta::attr_for third argument must name an attribute declaration",
                                        self.mir.hir[attr_arg.index()].location,
                                    ));
                                    continue;
                                };
                                if !registered_decl_attrs.insert(attr_sym) {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        format!(
                                            "attribute `{}` can only bind to one `(Trait, TargetSite)` via @meta::attr_for",
                                            self.mir.symbols[attr_sym.index()].name
                                        ),
                                        loc,
                                    ));
                                    continue;
                                }
                                match self.extract_attr_signature(attr_sym, loc) {
                                    Ok((params, expr_arg_positions)) => {
                                        let attr_name =
                                            self.mir.symbols[attr_sym.index()].name.clone();
                                        self.mir.auto_impl_attrs.push(AutoImplAttrSpec {
                                            attr_symbol: Some(attr_sym),
                                            attr_name,
                                            trait_symbol: trait_sym,
                                            site,
                                            expr_arg_positions,
                                            marker_nodes: vec![decor],
                                            location: loc,
                                        });
                                        self.auto_impl_attr_params.push(params);
                                    }
                                    Err(diagnostic) => {
                                        self.mir.diagnostics.push(diagnostic);
                                    }
                                }
                            }
                            _ => unreachable!(),
                        }
                    }
                }
                _ => {}
            }
        }

        for (trait_sym, (mode, nodes, loc)) in param_modes {
            let mut attached = false;
            if let Some(&idx) = trait_indices.get(&trait_sym) {
                self.mir.auto_impl_traits[idx].param_mode = mode.clone();
                self.mir.auto_impl_traits[idx].marker_nodes.extend(nodes.iter().copied());
                attached = true;
            }
            if let Some(&idx) = inherent_indices.get(&trait_sym) {
                self.mir.auto_inherent_traits[idx].param_mode = mode;
                self.mir.auto_inherent_traits[idx].marker_nodes.extend(nodes);
                attached = true;
            }
            if !attached {
                self.mir.diagnostics.push(Diagnostic::error(
                    "@meta::auto_impl_params requires a matching @meta::auto_impl or @meta::auto_inherent registration for the same trait",
                    loc,
                ));
            }
        }

        if self.mir.auto_impl_attrs.is_empty()
            && self.mir.auto_impl_traits.is_empty()
            && self.mir.auto_inherent_traits.is_empty()
        {
            return;
        }

        let decl_attr_lookup: BTreeMap<SymbolId, usize> = self
            .mir
            .auto_impl_attrs
            .iter()
            .enumerate()
            .filter_map(|(index, spec)| spec.attr_symbol.map(|sym| (sym, index)))
            .collect();
        let trait_attr_lookup: BTreeMap<(SymbolId, String), usize> = self
            .mir
            .auto_impl_attrs
            .iter()
            .enumerate()
            .filter(|(_, spec)| spec.attr_symbol.is_none())
            .map(|(index, spec)| ((spec.trait_symbol, spec.attr_name.clone()), index))
            .collect();

        let mut grouped: BTreeMap<(SymbolId, SymbolId), (usize, Vec<AutoImplAttrUse>, Location)> =
            BTreeMap::new();
        let mut grouped_inherent: BTreeMap<
            (SymbolId, SymbolId),
            (usize, Vec<AutoImplAttrUse>, Location),
        > = BTreeMap::new();

        for def_idx in 0..self.mir.type_definitions.len() {
            let symbol = self.mir.type_definitions[def_idx].symbol;
            let operation = self.mir.type_definitions[def_idx].operation;
            let members: Vec<(String, HirId)> = self.mir.type_definitions[def_idx]
                .members
                .iter()
                .map(|m| (m.name.clone(), m.syntax))
                .collect();
            let member_site = if operation == TypeOperation::Enum {
                AutoImplSite::Variant
            } else {
                AutoImplSite::Field
            };
            let declarations = self.mir.symbols[symbol.index()].declarations.clone();
            for declaration in declarations {
                let mut visit_sites = vec![(AutoImplSite::Type, None, declaration)];
                for (name, syntax) in &members {
                    visit_sites.push((member_site, Some(name.clone()), *syntax));
                }
                for (site, member_name, syntax) in visit_sites {
                    for decor in self.children(syntax, Role::Decorator) {
                        if self.auto_impl_decorators[decor.index()] {
                            continue;
                        }
                        let Some(callee) = self.child(decor, Role::Callee) else {
                            continue;
                        };
                        let loc = self.mir.hir[decor.index()].location;

                        // Case 1: `@Trait::attr(...)`
                        if matches!(
                            self.mir.hir[callee.index()].kind,
                            HirKind::Field | HirKind::MethodTarget
                        )
                            && let Some(recv) = self.child(callee, Role::Receiver)
                            && let Some(recv_sym) = self.resolve_bound_symbol(recv)
                            && (trait_indices.contains_key(&recv_sym)
                                || inherent_indices.contains_key(&recv_sym))
                            && let Some(name_node) = self.child(callee, Role::Name)
                            && let HirKind::Name(attr_name) = &self.mir.hir[name_node.index()].kind
                        {
                            let attr_name = attr_name.clone();
                            self.auto_impl_decorators[decor.index()] = true;
                            self.mark_subtree_administrative(callee);

                            let Some(&spec_idx) =
                                trait_attr_lookup.get(&(recv_sym, attr_name.clone()))
                            else {
                                let trait_decl_loc = trait_indices
                                    .get(&recv_sym)
                                    .map(|&i| self.mir.auto_impl_traits[i].location)
                                    .or_else(|| {
                                        inherent_indices
                                            .get(&recv_sym)
                                            .map(|&i| self.mir.auto_inherent_traits[i].location)
                                    })
                                    .unwrap_or(loc);
                                self.mir.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "trait `{}` has no compile-time attribute `{attr_name}`",
                                            self.mir.symbols[recv_sym.index()].name
                                        ),
                                        loc,
                                    )
                                    .with_secondary("trait defined here", trait_decl_loc),
                                );
                                continue;
                            };
                            self.auto_impl_attr_uses[decor.index()] = Some(spec_idx);
                            let spec = &self.mir.auto_impl_attrs[spec_idx];
                            if spec.site != site {
                                let expected_label = match spec.site {
                                    AutoImplSite::Type => "type declarations",
                                    AutoImplSite::Field => "struct fields",
                                    AutoImplSite::Variant => "enum variants",
                                };
                                let found_label = match site {
                                    AutoImplSite::Type => "type declaration",
                                    AutoImplSite::Field => "struct field",
                                    AutoImplSite::Variant => "enum variant",
                                };
                                self.mir.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "attribute `@{}::{}` is only valid on {expected_label}, not on a {found_label}",
                                            self.mir.symbols[recv_sym.index()].name,
                                            spec.attr_name
                                        ),
                                        loc,
                                    )
                                    .with_secondary("declared here", spec.location),
                                );
                                continue;
                            }
                            let args = self.children(decor, Role::Argument);
                            let expected_arity = self.auto_impl_attr_params[spec_idx].len();
                            if args.len() != expected_arity {
                                self.mir.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "attribute `@{}::{}` expects {expected_arity} argument(s), found {}",
                                            self.mir.symbols[recv_sym.index()].name,
                                            spec.attr_name,
                                            args.len()
                                        ),
                                        loc,
                                    )
                                    .with_secondary("attribute contract here", spec.location),
                                );
                            }
                            let trait_symbol = spec.trait_symbol;
                            let attr_name = spec.attr_name.clone();
                            let attr_use = AutoImplAttrUse {
                                attr_symbol: None,
                                attr_name,
                                site,
                                member_name: member_name.clone(),
                                decorator_node: decor,
                                args,
                                location: loc,
                            };
                            let decl_loc = self.mir.hir[declaration.index()].location;
                            if let Some(&trait_idx) = trait_indices.get(&trait_symbol) {
                                grouped
                                    .entry((symbol, trait_symbol))
                                    .or_insert_with(|| (trait_idx, Vec::new(), decl_loc))
                                    .1
                                    .push(attr_use.clone());
                            }
                            if let Some(&inherent_idx) = inherent_indices.get(&trait_symbol) {
                                grouped_inherent
                                    .entry((symbol, trait_symbol))
                                    .or_insert_with(|| (inherent_idx, Vec::new(), decl_loc))
                                    .1
                                    .push(attr_use);
                            }
                            continue;
                        }

                        // Case 2: `@Trait` directly on a type declaration (`@Show`)
                        if let Some(callee_sym) = self.resolve_bound_symbol(callee)
                            && (trait_indices.contains_key(&callee_sym)
                                || inherent_indices.contains_key(&callee_sym))
                        {
                            self.auto_impl_decorators[decor.index()] = true;
                            self.mark_subtree_administrative(callee);
                            if site != AutoImplSite::Type {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    format!(
                                        "`@{}` can only decorate type declarations",
                                        self.mir.symbols[callee_sym.index()].name
                                    ),
                                    loc,
                                ));
                                continue;
                            }
                            let args = self.children(decor, Role::Argument);
                            if !args.is_empty() {
                                self.mir.diagnostics.push(Diagnostic::error(
                                    format!(
                                        "`@{}` expects no arguments; use `@{}::attr(...)` for configured attributes",
                                        self.mir.symbols[callee_sym.index()].name,
                                        self.mir.symbols[callee_sym.index()].name
                                    ),
                                    loc,
                                ));
                            }
                            let attr_name = self.mir.symbols[callee_sym.index()].name.clone();
                            let attr_use = AutoImplAttrUse {
                                attr_symbol: None,
                                attr_name,
                                site,
                                member_name: None,
                                decorator_node: decor,
                                args: Vec::new(),
                                location: loc,
                            };
                            let decl_loc = self.mir.hir[declaration.index()].location;
                            if let Some(&trait_idx) = trait_indices.get(&callee_sym) {
                                grouped
                                    .entry((symbol, callee_sym))
                                    .or_insert_with(|| (trait_idx, Vec::new(), decl_loc))
                                    .1
                                    .push(attr_use.clone());
                            }
                            if let Some(&inherent_idx) = inherent_indices.get(&callee_sym) {
                                grouped_inherent
                                    .entry((symbol, callee_sym))
                                    .or_insert_with(|| (inherent_idx, Vec::new(), decl_loc))
                                    .1
                                    .push(attr_use);
                            }
                            continue;
                        }

                        // Case 3: Legacy standalone `@attr_decl` via `@meta::attr_for`
                        let Some(attr_sym) = self.resolve_bound_symbol(callee) else {
                            continue;
                        };
                        let Some(&spec_idx) = decl_attr_lookup.get(&attr_sym) else {
                            continue;
                        };
                        self.auto_impl_decorators[decor.index()] = true;
                        self.mark_subtree_administrative(callee);
                        self.auto_impl_attr_uses[decor.index()] = Some(spec_idx);

                        let spec = &self.mir.auto_impl_attrs[spec_idx];
                        if spec.site != site {
                            let expected_label = match spec.site {
                                AutoImplSite::Type => "type declarations",
                                AutoImplSite::Field => "struct fields",
                                AutoImplSite::Variant => "enum variants",
                            };
                            let found_label = match site {
                                AutoImplSite::Type => "type declaration",
                                AutoImplSite::Field => "struct field",
                                AutoImplSite::Variant => "enum variant",
                            };
                            self.mir.diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "attribute `@{}` is only valid on {expected_label}, not on a {found_label}",
                                        self.mir.symbols[attr_sym.index()].name
                                    ),
                                    loc,
                                )
                                .with_secondary("declared here", spec.location),
                            );
                            continue;
                        }
                        let trait_idx_opt = trait_indices.get(&spec.trait_symbol).copied();
                        let inherent_idx_opt = inherent_indices.get(&spec.trait_symbol).copied();
                        if trait_idx_opt.is_none() && inherent_idx_opt.is_none() {
                            self.mir.diagnostics.push(Diagnostic::error(
                                format!(
                                    "trait `{}` referenced by attribute `@{}` has no @meta::auto_impl or @meta::auto_inherent registration",
                                    self.mir.symbols[spec.trait_symbol.index()].name,
                                    self.mir.symbols[attr_sym.index()].name
                                ),
                                loc,
                            ));
                            continue;
                        }
                        let args = self.children(decor, Role::Argument);
                        let expected_arity = self.auto_impl_attr_params[spec_idx].len();
                        if args.len() != expected_arity {
                            self.mir.diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "attribute `@{}` expects {expected_arity} argument(s), found {}",
                                        self.mir.symbols[attr_sym.index()].name,
                                        args.len()
                                    ),
                                    loc,
                                )
                                .with_secondary("attribute contract here", spec.location),
                            );
                        }
                        let trait_symbol = spec.trait_symbol;
                        let attr_name = spec.attr_name.clone();
                        let attr_use = AutoImplAttrUse {
                            attr_symbol: Some(attr_sym),
                            attr_name,
                            site,
                            member_name: member_name.clone(),
                            decorator_node: decor,
                            args,
                            location: loc,
                        };
                        let decl_loc = self.mir.hir[declaration.index()].location;
                        if let Some(trait_idx) = trait_idx_opt {
                            grouped
                                .entry((symbol, trait_symbol))
                                .or_insert_with(|| (trait_idx, Vec::new(), decl_loc))
                                .1
                                .push(attr_use.clone());
                        }
                        if let Some(inherent_idx) = inherent_idx_opt {
                            grouped_inherent
                                .entry((symbol, trait_symbol))
                                .or_insert_with(|| (inherent_idx, Vec::new(), decl_loc))
                                .1
                                .push(attr_use);
                        }
                    }
                }
            }
        }

        for ((target_symbol, trait_symbol), (trait_idx, attr_uses, location)) in grouped {
            let trait_spec = &self.mir.auto_impl_traits[trait_idx];
            let id = AutoImplId(self.mir.auto_impls.len() as u32);
            self.mir.auto_impls.push(AutoImplRecord {
                id,
                target_symbol,
                trait_symbol,
                plugin_entry: trait_spec.plugin_entry.clone(),
                param_mode: trait_spec.param_mode.clone(),
                attr_uses,
                location,
            });
        }
        for ((target_symbol, trait_symbol), (inherent_idx, attr_uses, location)) in
            grouped_inherent
        {
            let trait_spec = &self.mir.auto_inherent_traits[inherent_idx];
            let id = AutoInherentId(self.mir.auto_inherents.len() as u32);
            self.mir.auto_inherents.push(AutoInherentRecord {
                id,
                target_symbol,
                trait_symbol,
                plugin_entry: trait_spec.plugin_entry.clone(),
                param_mode: trait_spec.param_mode.clone(),
                attr_uses,
                location,
            });
        }
    }

    pub(super) fn check_auto_impl_decorator(&mut self, node: HirId) {
        self.mir.required_types[node.index()] = false;
        let Some(spec_idx) = self.auto_impl_attr_uses[node.index()] else {
            return;
        };
        let expected_params = self.auto_impl_attr_params[spec_idx].clone();
        let args = self.children(node, Role::Argument);
        for (arg, expected) in args.into_iter().zip(expected_params) {
            self.generate(arg);
            self.fit(arg, expected, arg.ty());
        }
    }

    pub(super) fn symbol_canonical_key(mir: &Mir, symbol: SymbolId) -> (String, String) {
        let info = &mir.symbols[symbol.index()];
        let module = info
            .module
            .map(|m| mir.modules[m.index()].name.clone())
            .unwrap_or_default();
        (format!("{module}::{}", info.name), info.name.clone())
    }

    pub(super) fn auto_impl_pair_key(
        mir: &Mir,
        target: SymbolId,
        trait_sym: SymbolId,
    ) -> (String, String) {
        (
            Self::symbol_canonical_key(mir, target).0,
            Self::symbol_canonical_key(mir, trait_sym).0,
        )
    }

    pub(super) fn inject_auto_impl_implementations(&mut self) {
        if self.mir.auto_impls.is_empty() {
            return;
        }
        let mut canonical = self
            .mir
            .types
            .iter()
            .enumerate()
            .map(|(i, ty)| ((ty.constructor.clone(), ty.arguments.clone()), TypeId(i as u32)))
            .collect::<BTreeMap<_, _>>();
        let mut intern = |types: &mut Vec<ResolvedType>,
                          constructor: TypeConstructor,
                          arguments: Vec<TypeId>|
         -> TypeId {
            let key = (constructor.clone(), arguments.clone());
            if let Some(&id) = canonical.get(&key) {
                return id;
            }
            let id = TypeId(types.len() as u32);
            types.push(ResolvedType {
                constructor,
                arguments,
            });
            canonical.insert(key, id);
            id
        };

        let mut added = Vec::new();
        for record in &self.mir.auto_impls {
            let key = Self::auto_impl_pair_key(self.mir, record.target_symbol, record.trait_symbol);
            if self.expanded_auto_impls.contains(&key) {
                continue;
            }
            let params = self.mir.symbol_generics[record.target_symbol.index()].clone();
            let param_types: Vec<(SymbolId, TypeId)> = params
                .iter()
                .map(|&param| {
                    let ty = intern(&mut self.mir.types, TypeConstructor::Parameter(param), vec![]);
                    (param, ty)
                })
                .collect();
            let target_args = param_types.iter().map(|(_, ty)| *ty).collect();
            let target_type = intern(
                &mut self.mir.types,
                TypeConstructor::Nominal(record.target_symbol),
                target_args,
            );
            let trait_type = intern(
                &mut self.mir.types,
                TypeConstructor::Nominal(record.trait_symbol),
                vec![target_type],
            );
            let mut requirements = Vec::new();
            match &record.param_mode {
                AutoImplParamMode::Inherit => {
                    for &(param, param_ty) in &param_types {
                        let bound_inner = intern(
                            &mut self.mir.types,
                            TypeConstructor::Nominal(record.trait_symbol),
                            vec![param_ty],
                        );
                        let bound =
                            intern(&mut self.mir.types, TypeConstructor::Meta, vec![bound_inner]);
                        requirements.push((param, bound));
                    }
                }
                AutoImplParamMode::All(traits) => {
                    for &(param, param_ty) in &param_types {
                        for &bound_trait in traits {
                            let bound_inner = intern(
                                &mut self.mir.types,
                                TypeConstructor::Nominal(bound_trait),
                                vec![param_ty],
                            );
                            let bound = intern(
                                &mut self.mir.types,
                                TypeConstructor::Meta,
                                vec![bound_inner],
                            );
                            requirements.push((param, bound));
                        }
                    }
                }
                AutoImplParamMode::None => {}
            }
            added.push(TraitImplementation {
                symbol: record.target_symbol,
                trait_type,
                requirements,
                compiler_fallback: false,
                auto_impl: Some(record.id),
            });
        }
        self.mir.trait_implementations.extend(added);
    }
}
