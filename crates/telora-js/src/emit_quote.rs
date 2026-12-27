//! Staging AST quotation (`quote!`) lowering to JS `std::meta::Expr`.
use crate::{
    emit::{Emitter, format_js_float},
    plan::{child, children_with_role},
};
use telora_core::mir::{HirId, HirKind, ResolveState, Role, SymbolKind, TypeConstructor as T, TypeId};
use telora_core::syntax::kinds::{BinaryOperator, BlameAction, UnaryOperator};

fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

fn js_sym(module: &str, name: &str) -> String {
    format!("{{ module: {}, name: {} }}", js_str(module), js_str(name))
}

fn js_variant(tag: &str, value: &str) -> String {
    format!("{{ tag: {}, value: {value} }}", js_str(tag))
}

impl Emitter<'_> {
    pub fn emit_quote_expression(&mut self, node: HirId) -> Result<String, String> {
        let expr_ty = self.effective_ty(node)?;
        let template = child(self.mir, node, Role::Template)?;
        self.emit_quoted(expr_ty, template)
    }

    fn quote_canonical_module_symbol(&self, node: HirId) -> Option<(String, String)> {
        let slot = self.mir.hir[node.index()].resolution?;
        let ResolveState::Bound(mut sym) = self.mir.resolve_slots[slot.index()] else {
            return None;
        };
        for _ in 0..self.mir.symbols.len() {
            match self.mir.symbols[sym.index()].resolution {
                ResolveState::Bound(next) if next != sym => sym = next,
                _ => break,
            }
        }
        let info = &self.mir.symbols[sym.index()];
        let module = info.module?;
        if info.scope != self.mir.module_scopes[module.index()] {
            return None;
        }
        if !matches!(info.kind, SymbolKind::Declaration(_) | SymbolKind::Export) {
            return None;
        }
        Some((
            self.mir.modules[module.index()].name.clone(),
            info.name.clone(),
        ))
    }

    fn quote_key_js(&mut self, name_node: HirId) -> Result<String, String> {
        match &self.mir.hir[name_node.index()].kind {
            HirKind::Name(s) => Ok(js_str(s)),
            HirKind::Splice => {
                let val_node = child(self.mir, name_node, Role::Value)?;
                self.emit_expr(val_node)
            }
            other => Err(format!("telora-js: quote missing name/splice: {other:?}")),
        }
    }

    fn emit_quoted_type_ref(&mut self, node: HirId) -> Result<String, String> {
        match &self.mir.hir[node.index()].kind {
            HirKind::TypeSyntax => {
                let op = child(self.mir, node, Role::Operand)?;
                self.emit_quoted_type_ref(op)
            }
            HirKind::Splice => {
                let val_node = child(self.mir, node, Role::Value)?;
                self.emit_expr(val_node)
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Unit) => {
                Ok(r#"{ tag: "Unit" }"#.into())
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Tuple) => {
                let items = children_with_role(self.mir, node, Role::Argument);
                let mut js_items = Vec::with_capacity(items.len());
                for item in items {
                    js_items.push(self.emit_quoted_type_ref(item)?);
                }
                Ok(js_variant("Tuple", &format!("[{}]", js_items.join(", "))))
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Function) => {
                let args = children_with_role(self.mir, node, Role::Argument);
                let (ret_node, param_nodes) = args
                    .split_last()
                    .ok_or("telora-js: quote Fn type missing return type")?;
                let mut ps = Vec::with_capacity(param_nodes.len());
                for &p in param_nodes {
                    ps.push(self.emit_quoted_type_ref(p)?);
                }
                let ret_js = self.emit_quoted_type_ref(*ret_node)?;
                Ok(js_variant(
                    "Fn",
                    &format!("[[{}], {ret_js}]", ps.join(", ")),
                ))
            }
            HirKind::Variable(name) => {
                if matches!(
                    name.as_str(),
                    "Int" | "Float" | "String" | "Bool" | "Bytes" | "Unit" | "Never" | "Value"
                ) {
                    return Ok(format!(r#"{{ tag: {} }}"#, js_str(name)));
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    return Ok(js_variant(
                        "Named",
                        &format!("[{}, []]", js_sym(&module, &sym_name)),
                    ));
                }
                Ok(js_variant("Param", &js_str(name)))
            }
            HirKind::Field | HirKind::StaticPath(_) => {
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    return Ok(js_variant(
                        "Named",
                        &format!("[{}, []]", js_sym(&module, &sym_name)),
                    ));
                }
                Err(format!(
                    "telora-js: unresolved type path inside `quote!`: {:?}",
                    self.mir.hir[node.index()].kind
                ))
            }
            HirKind::Call => {
                let callee = child(self.mir, node, Role::Callee)?;
                let args = children_with_role(self.mir, node, Role::Argument);
                if let HirKind::Variable(name) = &self.mir.hir[callee.index()].kind {
                    match (name.as_str(), args.as_slice()) {
                        ("Array" | "Option" | "Dict", [inner]) => {
                            let inner_js = self.emit_quoted_type_ref(*inner)?;
                            return Ok(js_variant(name, &inner_js));
                        }
                        ("Result" | "Map", [a, b]) => {
                            let a_js = self.emit_quoted_type_ref(*a)?;
                            let b_js = self.emit_quoted_type_ref(*b)?;
                            return Ok(js_variant(name, &format!("[{a_js}, {b_js}]")));
                        }
                        _ => {}
                    }
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(callee) {
                    let mut js_args = Vec::with_capacity(args.len());
                    for a in args {
                        js_args.push(self.emit_quoted_type_ref(a)?);
                    }
                    return Ok(js_variant(
                        "Named",
                        &format!("[{}, [{}]]", js_sym(&module, &sym_name), js_args.join(", ")),
                    ));
                }
                Err(format!(
                    "telora-js: unsupported type call inside `quote!`: {:?}",
                    self.mir.hir[callee.index()].kind
                ))
            }
            other => Err(format!(
                "telora-js: unsupported type syntax inside `quote!`: {other:?}"
            )),
        }
    }

    fn quote_expr_array(&mut self, expr_ty: TypeId, items: &[HirId]) -> Result<String, String> {
        let mut parts = Vec::with_capacity(items.len());
        for &item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::SpliceSpread) {
                let val_node = child(self.mir, item, Role::Value)?;
                let spread = self.emit_expr(val_node)?;
                parts.push(format!("...{spread}"));
            } else {
                parts.push(self.emit_quoted(expr_ty, item)?);
            }
        }
        Ok(format!("[{}]", parts.join(", ")))
    }

    fn quote_pattern_ctor_name(&self, node: HirId) -> Result<String, String> {
        if let Some((module, name)) = self.quote_canonical_module_symbol(node) {
            return Ok(if module == "std/prelude" {
                name
            } else {
                format!("{module}::{name}")
            });
        }
        match &self.mir.hir[node.index()].kind {
            HirKind::Variable(v) => Ok(v.clone()),
            HirKind::Field => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let name_node = child(self.mir, node, Role::Name)?;
                let HirKind::Name(field) = &self.mir.hir[name_node.index()].kind else {
                    return Err("telora-js: quote match constructor field missing name".into());
                };
                Ok(format!("{}::{field}", self.quote_pattern_ctor_name(recv)?))
            }
            HirKind::StaticPath(parts) => Ok(parts.join("::")),
            other => Err(format!(
                "telora-js: unsupported constructor pattern in `quote!`: {other:?}"
            )),
        }
    }

    fn quote_match_pattern(&self, pat: HirId) -> Result<(String, Vec<String>), String> {
        match &self.mir.hir[pat.index()].kind {
            HirKind::Wildcard => Ok(("_".into(), vec![])),
            HirKind::PatternName(name) => Ok((name.clone(), vec![])),
            HirKind::ConstructorPattern => {
                let callee = child(self.mir, pat, Role::Callee)?;
                let ctor = self.quote_pattern_ctor_name(callee)?;
                let mut bindings = Vec::new();
                if let Ok(payload) = child(self.mir, pat, Role::Pattern) {
                    match &self.mir.hir[payload.index()].kind {
                        HirKind::PatternName(s) => bindings.push(s.clone()),
                        HirKind::Wildcard => bindings.push("_".into()),
                        HirKind::TuplePattern => {
                            for item in children_with_role(self.mir, payload, Role::Item) {
                                match &self.mir.hir[item.index()].kind {
                                    HirKind::PatternName(s) => bindings.push(s.clone()),
                                    HirKind::Wildcard => bindings.push("_".into()),
                                    other => {
                                        return Err(format!(
                                            "telora-js: unsupported tuple pattern item in `quote!`: {other:?}"
                                        ));
                                    }
                                }
                            }
                        }
                        other => {
                            return Err(format!(
                                "telora-js: unsupported constructor pattern payload in `quote!`: {other:?}"
                            ));
                        }
                    }
                }
                Ok((ctor, bindings))
            }
            other => Err(format!(
                "telora-js: unsupported pattern in `quote!`: {other:?}"
            )),
        }
    }

    fn emit_quoted(&mut self, expr_ty: TypeId, node: HirId) -> Result<String, String> {
        match &self.mir.hir[node.index()].kind {
            HirKind::Splice => {
                let val_node = child(self.mir, node, Role::Value)?;
                let val_ty = self.effective_ty(val_node)?;
                let val = self.emit_expr(val_node)?;
                if val_ty == expr_ty || self.mir.types[val_ty.index()].constructor == T::Never {
                    return Ok(val);
                }
                let variant = match self.mir.types[val_ty.index()].constructor {
                    T::String => "LitString",
                    T::Bytes => "LitBytes",
                    T::Int => "LitInt",
                    T::Float => "LitFloat",
                    T::Bool => "LitBool",
                    _ => return Err("telora-js: unsupported quote splice type".into()),
                };
                let payload = if self.mir.types[val_ty.index()].constructor == T::Bytes {
                    format!("Array.from({val}, (_x) => _x.toString(16).padStart(2, \"0\")).join(\"\")")
                } else {
                    val
                };
                Ok(js_variant(variant, &payload))
            }
            HirKind::Int(v) => Ok(js_variant("LitInt", &format!("{v}"))),
            HirKind::Float(v) => Ok(js_variant("LitFloat", &format_js_float(*v))),
            HirKind::String(s) => Ok(js_variant("LitString", &js_str(s))),
            HirKind::Bytes(b) => {
                let mut hex = String::with_capacity(b.len() * 2);
                for &byte in b {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{byte:02x}");
                }
                Ok(js_variant("LitBytes", &js_str(&hex)))
            }
            HirKind::Variable(name) => {
                if name == "True" || name == "False" {
                    let b = if name == "True" { "true" } else { "false" };
                    return Ok(js_variant("LitBool", b));
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    return Ok(js_variant(
                        "SymRef",
                        &format!("[{}, []]", js_sym(&module, &sym_name)),
                    ));
                }
                Ok(js_variant("Var", &js_str(name)))
            }
            HirKind::Field | HirKind::MethodTarget | HirKind::StaticPath(_) => {
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    return Ok(js_variant(
                        "SymRef",
                        &format!("[{}, []]", js_sym(&module, &sym_name)),
                    ));
                }
                let recv = child(self.mir, node, Role::Receiver)?;
                let name_node = child(self.mir, node, Role::Name)?;
                let HirKind::Name(field) = &self.mir.hir[name_node.index()].kind else {
                    return Err("telora-js: quote field missing name".into());
                };
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    return Ok(js_variant("SelfField", &js_str(field)));
                }
                let recv_val = self.emit_quoted(expr_ty, recv)?;
                Ok(js_variant(
                    "FieldAccess",
                    &format!("[{recv_val}, {}]", js_str(field)),
                ))
            }
            HirKind::SpliceField => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let val_node = child(self.mir, node, Role::Value)?;
                let field_str = self.emit_expr(val_node)?;
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    return Ok(js_variant("SelfField", &field_str));
                }
                let recv_val = self.emit_quoted(expr_ty, recv)?;
                Ok(js_variant("FieldAccess", &format!("[{recv_val}, {field_str}]")))
            }
            HirKind::Call => {
                let callee = child(self.mir, node, Role::Callee)?;
                let args = children_with_role(self.mir, node, Role::Argument);

                if let HirKind::SplicePath(method) = &self.mir.hir[callee.index()].kind {
                    let method = method.clone();
                    let sym_node = child(self.mir, callee, Role::Receiver)?;
                    let sym_val = self.emit_expr(sym_node)?;
                    let args_arr = self.quote_expr_array(expr_ty, &args)?;
                    return Ok(js_variant(
                        "TraitMethod",
                        &format!("[{sym_val}, {}, [], {args_arr}]", js_str(&method)),
                    ));
                }

                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(callee) {
                    if args.is_empty() {
                        let sym_ref = js_variant(
                            "SymRef",
                            &format!("[{}, []]", js_sym(&module, &sym_name)),
                        );
                        return Ok(js_variant("Call", &format!("[{sym_ref}, []]")));
                    }
                    let args_arr = self.quote_expr_array(expr_ty, &args)?;
                    return Ok(js_variant(
                        "SymRef",
                        &format!("[{}, {args_arr}]", js_sym(&module, &sym_name)),
                    ));
                }

                let callee_val = self.emit_quoted(expr_ty, callee)?;
                let args_arr = self.quote_expr_array(expr_ty, &args)?;
                Ok(js_variant("Call", &format!("[{callee_val}, {args_arr}]")))
            }
            HirKind::Array => {
                let items = children_with_role(self.mir, node, Role::Item);
                let arr = self.quote_expr_array(expr_ty, &items)?;
                Ok(js_variant("ArrayLit", &arr))
            }
            HirKind::Tuple => {
                let items = children_with_role(self.mir, node, Role::Item);
                if items.is_empty() {
                    return Ok(r#"{ tag: "LitUnit" }"#.into());
                }
                let arr = self.quote_expr_array(expr_ty, &items)?;
                Ok(js_variant("TupleLit", &arr))
            }
            HirKind::Binary(op) => {
                let op_str = binary_op_text(*op);
                let left = child(self.mir, node, Role::Left)?;
                let right = child(self.mir, node, Role::Right)?;
                let lhs_val = self.emit_quoted(expr_ty, left)?;
                let rhs_val = self.emit_quoted(expr_ty, right)?;
                Ok(js_variant(
                    "Binary",
                    &format!("[{}, {lhs_val}, {rhs_val}]", js_str(op_str)),
                ))
            }
            HirKind::Unary(op) => {
                let op_str = unary_op_text(*op);
                let operand = child(self.mir, node, Role::Operand)?;
                let op_val = self.emit_quoted(expr_ty, operand)?;
                Ok(js_variant("Unary", &format!("[{}, {op_val}]", js_str(op_str))))
            }
            HirKind::Index => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let idx = child(self.mir, node, Role::Index)?;
                let recv_val = self.emit_quoted(expr_ty, recv)?;
                let idx_val = self.emit_quoted(expr_ty, idx)?;
                Ok(js_variant("Index", &format!("[{recv_val}, {idx_val}]")))
            }
            HirKind::TupleProjection(idx) => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let recv_val = self.emit_quoted(expr_ty, recv)?;
                Ok(js_variant("TupleProj", &format!("[{recv_val}, {idx}]")))
            }
            HirKind::If => {
                let cond = child(self.mir, node, Role::Condition)?;
                let then_b = child(self.mir, node, Role::Then)?;
                let else_b = child(self.mir, node, Role::Else)?;
                let c_val = self.emit_quoted(expr_ty, cond)?;
                let t_val = self.emit_quoted(expr_ty, then_b)?;
                let e_val = self.emit_quoted(expr_ty, else_b)?;
                Ok(js_variant("If", &format!("[{c_val}, {t_val}, {e_val}]")))
            }
            HirKind::Closure => {
                let param_nodes = children_with_role(self.mir, node, Role::Parameter);
                let mut params = Vec::with_capacity(param_nodes.len());
                for p in param_nodes {
                    if matches!(self.mir.hir[p.index()].kind, HirKind::SpliceSpread) {
                        let val_node = child(self.mir, p, Role::Value)?;
                        let spread = self.emit_expr(val_node)?;
                        params.push(format!("...{spread}"));
                    } else if let Ok(name_node) = child(self.mir, p, Role::Name) {
                        params.push(self.quote_key_js(name_node)?);
                    }
                }
                let body = child(self.mir, node, Role::Body)?;
                let body_val = self.emit_quoted(expr_ty, body)?;
                Ok(js_variant(
                    "Lambda",
                    &format!("[[{}], {body_val}]", params.join(", ")),
                ))
            }
            HirKind::Block => {
                let bindings = children_with_role(self.mir, node, Role::Binding);
                let result = child(self.mir, node, Role::Result)?;
                if bindings.is_empty() {
                    return self.emit_quoted(expr_ty, result);
                }
                let mut pairs = Vec::with_capacity(bindings.len());
                for b in bindings {
                    let name_node = child(self.mir, b, Role::Name)?;
                    let key_js = self.quote_key_js(name_node)?;
                    let val_node = child(self.mir, b, Role::Value)?;
                    let val_expr = self.emit_quoted(expr_ty, val_node)?;
                    pairs.push(format!("[{key_js}, {val_expr}]"));
                }
                let tail = self.emit_quoted(expr_ty, result)?;
                Ok(js_variant(
                    "Block",
                    &format!("[[{}], {tail}]", pairs.join(", ")),
                ))
            }
            HirKind::Dict => {
                let mut fields = Vec::new();
                for f in children_with_role(self.mir, node, Role::Field) {
                    if matches!(self.mir.hir[f.index()].kind, HirKind::SpliceSpread) {
                        let val_node = child(self.mir, f, Role::Value)?;
                        let spread = self.emit_expr(val_node)?;
                        fields.push(format!("...{spread}"));
                    } else {
                        let name_node = child(self.mir, f, Role::Name)?;
                        let key_js = self.quote_key_js(name_node)?;
                        let val_node = child(self.mir, f, Role::Value)?;
                        let val_expr = self.emit_quoted(expr_ty, val_node)?;
                        fields.push(format!("[{key_js}, {val_expr}]"));
                    }
                }
                Ok(js_variant("DictLit", &format!("[{}]", fields.join(", "))))
            }
            HirKind::Propagate => {
                let operand = child(self.mir, node, Role::Operand)?;
                let op_val = self.emit_quoted(expr_ty, operand)?;
                Ok(js_variant("Try", &op_val))
            }
            HirKind::TypeAscription => {
                let val_node = child(self.mir, node, Role::Value)?;
                let target_node = child(self.mir, node, Role::Target)?;
                let val_expr = self.emit_quoted(expr_ty, val_node)?;
                let ty_js = self.emit_quoted_type_ref(target_node)?;
                Ok(js_variant("TypeAscription", &format!("[{val_expr}, {ty_js}]")))
            }
            HirKind::Raise(BlameAction::Fail) => {
                let msg_node = child(self.mir, node, Role::Value)?;
                let msg_val = match &self.mir.hir[msg_node.index()].kind {
                    HirKind::String(s) => js_str(s),
                    HirKind::Splice => {
                        let vnode = child(self.mir, msg_node, Role::Value)?;
                        self.emit_expr(vnode)?
                    }
                    other => {
                        return Err(format!(
                            "telora-js: fail! message inside `quote!` must be a string literal or $(expr): {other:?}"
                        ));
                    }
                };
                let subjects = children_with_role(self.mir, node, Role::Subject);
                let subj_arr = self.quote_expr_array(expr_ty, &subjects)?;
                Ok(js_variant("Fail", &format!("[{msg_val}, {subj_arr}]")))
            }
            HirKind::Match => {
                let scrut = child(self.mir, node, Role::Value)?;
                let scrut_val = self.emit_quoted(expr_ty, scrut)?;
                let arms = children_with_role(self.mir, node, Role::Arm);
                let mut arm_exprs = Vec::with_capacity(arms.len());
                for arm in arms {
                    let pat = child(self.mir, arm, Role::Pattern)?;
                    let (ctor, bindings) = self.quote_match_pattern(pat)?;
                    let body = child(self.mir, arm, Role::Value)?;
                    let body_val = self.emit_quoted(expr_ty, body)?;
                    let b_js: Vec<String> = bindings.iter().map(|b| js_str(b)).collect();
                    arm_exprs.push(format!(
                        "[{}, [{}], {body_val}]",
                        js_str(&ctor),
                        b_js.join(", ")
                    ));
                }
                Ok(js_variant(
                    "Match",
                    &format!("[{scrut_val}, [{}]]", arm_exprs.join(", ")),
                ))
            }
            other => Err(format!(
                "telora-js: unsupported syntax inside `quote!`: {other:?}"
            )),
        }
    }
}

fn binary_op_text(op: BinaryOperator) -> &'static str {
    match op {
        BinaryOperator::Add => "+",
        BinaryOperator::Subtract => "-",
        BinaryOperator::Multiply => "*",
        BinaryOperator::Divide => "/",
        BinaryOperator::Remainder => "%",
        BinaryOperator::LessThan => "<",
        BinaryOperator::LessThanOrEqual => "<=",
        BinaryOperator::GreaterThan => ">",
        BinaryOperator::GreaterThanOrEqual => ">=",
        BinaryOperator::Equal => "==",
        BinaryOperator::NotEqual => "!=",
        BinaryOperator::StructUpdate => "<~",
        BinaryOperator::BitAnd => "&",
        BinaryOperator::BitOr => "|",
        BinaryOperator::BitXor => "^",
        BinaryOperator::And => "&&",
        BinaryOperator::Or => "||",
    }
}

fn unary_op_text(op: UnaryOperator) -> &'static str {
    match op {
        UnaryOperator::Negate => "-",
        UnaryOperator::Not | UnaryOperator::LogicalNot => "!",
        UnaryOperator::BitNot => "~",
    }
}
