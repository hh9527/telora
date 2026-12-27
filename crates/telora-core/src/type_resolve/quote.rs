use super::*;

const STD_META_MODULE_ID: u32 = 42;

impl Solver<'_> {
    pub(super) fn meta_nominal_symbol(&self, name: &str) -> Option<SymbolId> {
        self.mir.symbols.iter().enumerate().find_map(|(idx, sym)| {
            (sym.name == name
                && matches!(
                    sym.kind,
                    SymbolKind::Declaration(BindingKind::Type | BindingKind::NativeType)
                )
                && sym.module.is_some_and(|m| {
                    self.mir.modules[m.index()]
                        .native
                        .as_ref()
                        .is_some_and(|n| n.id == STD_META_MODULE_ID)
                }))
            .then_some(SymbolId(idx as u32))
        })
    }

    pub(super) fn mark_quote_templates_administrative(&mut self) {
        let quoted = self.mir.quote_template_nodes();
        for (idx, is_quoted) in quoted.into_iter().enumerate() {
            if is_quoted {
                self.administrative[idx] = true;
                self.mir.required_types[idx] = false;
            }
        }
    }

    pub(super) fn generate_quote(&mut self, node: HirId) {
        let loc = self.mir.hir[node.index()].location;
        let Some(expr_sym) = self.meta_nominal_symbol("Expr") else {
            self.mir.diagnostics.push(Diagnostic::error(
                "`quote!` requires `use std::meta` in scope",
                loc,
            ));
            self.mir.required_types[node.index()] = false;
            return;
        };
        let raw_expr = self.structure(TypeConstructor::Nominal(expr_sym), vec![]);
        self.same(node, raw_expr);

        let string_ty = self.structure(TypeConstructor::String, vec![]);
        let array_expr_ty = self.structure(TypeConstructor::Array, vec![raw_expr]);
        let array_string_ty = self.structure(TypeConstructor::Array, vec![string_ty]);
        let pair_str_expr_ty = self.structure(TypeConstructor::Tuple, vec![string_ty, raw_expr]);
        let array_named_expr_ty = self.structure(TypeConstructor::Array, vec![pair_str_expr_ty]);
        let type_ref_ty = self
            .meta_nominal_symbol("TypeRef")
            .map(|sym_id| self.structure(TypeConstructor::Nominal(sym_id), vec![]));
        let sym_ty = self
            .meta_nominal_symbol("Sym")
            .map(|sym_id| self.structure(TypeConstructor::Nominal(sym_id), vec![]));

        let Some(template) = self.child(node, Role::Template) else {
            return;
        };
        let mut stack = vec![template];
        while let Some(cur) = stack.pop() {
            match &self.mir.hir[cur.index()].kind {
                HirKind::Splice => {
                    if let Some(val) = self.child(cur, Role::Value) {
                        self.generate(val);
                        self.quote_splice_nodes.push(val);
                    }
                }
                HirKind::SpliceSpread => {
                    if let Some(val) = self.child(cur, Role::Value) {
                        self.generate(val);
                        self.fit(val, array_expr_ty, val.ty());
                    }
                }
                HirKind::SpliceField => {
                    if let Some(val) = self.child(cur, Role::Value) {
                        self.generate(val);
                        self.fit(val, string_ty, val.ty());
                    }
                    if let Some(recv) = self.child(cur, Role::Receiver) {
                        stack.push(recv);
                    }
                }
                HirKind::SplicePath(_) => {
                    if let Some(recv) = self.child(cur, Role::Receiver) {
                        self.generate(recv);
                        if let Some(sym_ty) = sym_ty {
                            self.fit(recv, sym_ty, recv.ty());
                        }
                    }
                }
                HirKind::Binding { .. } => {
                    let edges = self.mir.hir[cur.index()].children.clone();
                    for edge in edges {
                        if edge.role == Role::Name {
                            if matches!(self.mir.hir[edge.node.index()].kind, HirKind::Splice)
                                && let Some(val) = self.child(edge.node, Role::Value)
                            {
                                self.generate(val);
                                self.fit(val, string_ty, val.ty());
                            }
                        } else {
                            stack.push(edge.node);
                        }
                    }
                }
                HirKind::Closure => {
                    let edges = self.mir.hir[cur.index()].children.clone();
                    for edge in edges {
                        match edge.role {
                            Role::Parameter => {
                                match &self.mir.hir[edge.node.index()].kind {
                                    HirKind::SpliceSpread => {
                                        if let Some(val) = self.child(edge.node, Role::Value) {
                                            self.generate(val);
                                            self.fit(val, array_string_ty, val.ty());
                                        }
                                    }
                                    HirKind::Parameter => {
                                        if let Some(name) = self.child(edge.node, Role::Name)
                                            && matches!(
                                                self.mir.hir[name.index()].kind,
                                                HirKind::Splice
                                            )
                                            && let Some(val) = self.child(name, Role::Value)
                                        {
                                            self.generate(val);
                                            self.fit(val, string_ty, val.ty());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            Role::Body => stack.push(edge.node),
                            _ => {}
                        }
                    }
                }
                HirKind::Dict => {
                    let edges = self.mir.hir[cur.index()].children.clone();
                    for edge in edges {
                        if edge.role != Role::Field {
                            continue;
                        }
                        if matches!(self.mir.hir[edge.node.index()].kind, HirKind::SpliceSpread) {
                            if let Some(val) = self.child(edge.node, Role::Value) {
                                self.generate(val);
                                self.fit(val, array_named_expr_ty, val.ty());
                            }
                        } else {
                            if let Some(name) = self.child(edge.node, Role::Name)
                                && matches!(self.mir.hir[name.index()].kind, HirKind::Splice)
                                && let Some(val) = self.child(name, Role::Value)
                            {
                                self.generate(val);
                                self.fit(val, string_ty, val.ty());
                            }
                            if let Some(val) = self.child(edge.node, Role::Value) {
                                stack.push(val);
                            }
                        }
                    }
                }
                HirKind::TypeAscription => {
                    if let Some(val) = self.child(cur, Role::Value) {
                        stack.push(val);
                    }
                    if let Some(target) = self.child(cur, Role::Target) {
                        let mut ty_stack = vec![target];
                        while let Some(tn) = ty_stack.pop() {
                            match &self.mir.hir[tn.index()].kind {
                                HirKind::Splice => {
                                    if let Some(val) = self.child(tn, Role::Value) {
                                        self.generate(val);
                                        if let Some(type_ref_ty) = type_ref_ty {
                                            self.fit(val, type_ref_ty, val.ty());
                                        }
                                    }
                                }
                                HirKind::SpliceSpread => {
                                    self.mir.diagnostics.push(Diagnostic::error(
                                        "`$(...expr)` spread splice is not supported inside type syntax",
                                        self.mir.hir[tn.index()].location,
                                    ));
                                }
                                _ => {
                                    let children: Vec<_> = self.mir.hir[tn.index()]
                                        .children
                                        .iter()
                                        .map(|e| e.node)
                                        .collect();
                                    ty_stack.extend(children);
                                }
                            }
                        }
                    }
                }
                HirKind::Quote => {
                    self.mir.diagnostics.push(Diagnostic::error(
                        "nested `quote!` inside `quote!` is not supported",
                        self.mir.hir[cur.index()].location,
                    ));
                }
                _ => {
                    let children: Vec<_> = self.mir.hir[cur.index()]
                        .children
                        .iter()
                        .map(|e| e.node)
                        .collect();
                    stack.extend(children);
                }
            }
        }
    }

    pub(super) fn finalize_quotes(&mut self) {
        if self.quote_splice_nodes.is_empty() {
            return;
        }
        let expr_sym = self.meta_nominal_symbol("Expr");
        let splices = self.quote_splice_nodes.clone();
        for splice_val in splices {
            let Some(ty) = self.known(splice_val.ty()) else {
                continue;
            };
            let valid = match self.mir.types[ty.index()].constructor {
                TypeConstructor::String
                | TypeConstructor::Bytes
                | TypeConstructor::Int
                | TypeConstructor::Float
                | TypeConstructor::Bool
                | TypeConstructor::Never => true,
                TypeConstructor::Nominal(sym) => Some(sym) == expr_sym,
                _ => false,
            };
            if !valid {
                self.mir.diagnostics.push(Diagnostic::error(
                    format!(
                        "`$(...)` splice expects `meta::Expr`, `String`, `Bytes`, `Int`, `Float`, or `Bool`, found `{}`",
                        self.diagnostic_resolved_type(ty)
                    ),
                    self.mir.hir[splice_val.index()].location,
                ));
            }
        }
    }
}
