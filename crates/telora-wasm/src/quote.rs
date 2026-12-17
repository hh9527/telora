use crate::{abi::*, emit::Emitter, plan::child};
use std::collections::BTreeMap;
use telora_core::mir::{HirId, HirKind, ResolveState, Role, SymbolKind, TypeConstructor as T, TypeId};
use telora_core::syntax::kinds::BinaryOperator;
use wasm_encoder::{Instruction as I, ValType};

impl Emitter<'_> {
    pub fn quote_expression(&mut self, node: HirId) -> Result<u32, String> {
        let expr_ty = self.effective_ty(node)?;
        let template = child(self.mir, node, Role::Template)?;
        self.emit_quoted(node, expr_ty, template)
    }

    fn quote_variant_info(
        &self,
        enum_ty: TypeId,
        name: &str,
    ) -> Result<(u32, Option<TypeId>), String> {
        let variants = &self.plan.layouts[enum_ty.index()].variants;
        let idx = variants
            .iter()
            .position(|v| v.name == name)
            .ok_or_else(|| format!("Wasm: missing quote Expr variant {name:?}"))?;
        let payload = variants[idx]
            .type_id
            .map(|id| self.plan.layouts[id].id());
        Ok((idx as u32, payload))
    }

    fn quote_tuple_types(&self, tuple_ty: TypeId) -> Result<Vec<TypeId>, String> {
        let obj = self.plan.layouts[tuple_ty.index()]
            .object
            .as_ref()
            .ok_or("Wasm: quote tuple missing sealed layout")?;
        obj.members
            .iter()
            .map(|m| {
                m.type_id
                    .map(|id| self.plan.layouts[id].id())
                    .ok_or_else(|| "Wasm: quote tuple member missing type".to_owned())
            })
            .collect()
    }

    fn quote_build_record(
        &mut self,
        origin: HirId,
        record_ty: TypeId,
        mut by_name: BTreeMap<&str, u32>,
    ) -> Result<u32, String> {
        let members = self.plan.layouts[record_ty.index()]
            .object
            .as_ref()
            .ok_or("Wasm: quote record missing sealed layout")?
            .members
            .iter()
            .map(|m| m.name.clone())
            .collect::<Vec<_>>();
        let mut values = Vec::with_capacity(members.len());
        for name in &members {
            let val = by_name
                .remove(name.as_str())
                .ok_or_else(|| format!("Wasm: quote record missing field {name:?}"))?;
            values.push(val);
        }
        self.packed_tuple_at(origin, record_ty, &values)
    }

    fn quote_sym_value(&mut self, origin: HirId, sym_ty: TypeId, module: &str, name: &str) -> Result<u32, String> {
        let fields = self.plan.layouts[sym_ty.index()]
            .object
            .as_ref()
            .ok_or("Wasm: quote Sym missing sealed layout")?
            .members
            .iter()
            .map(|m| {
                (
                    m.name.clone(),
                    m.type_id.map(|id| self.plan.layouts[id].id()),
                )
            })
            .collect::<Vec<_>>();
        let mut map = BTreeMap::new();
        for (fname, fty) in &fields {
            let str_ty = fty.ok_or("Wasm: Sym field missing type")?;
            let bytes = match fname.as_str() {
                "module" => module.as_bytes(),
                "name" => name.as_bytes(),
                _ => return Err(format!("Wasm: unexpected Sym field {fname:?}")),
            };
            let v = self.text_as(origin, str_ty, bytes)?;
            map.insert(fname.as_str(), v);
        }
        self.quote_build_record(origin, sym_ty, map)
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
        if !matches!(
            info.kind,
            SymbolKind::Declaration(_) | SymbolKind::Export
        ) {
            return None;
        }
        Some((self.mir.modules[module.index()].name.clone(), info.name.clone()))
    }

    fn quote_string_array(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        strings: &[&str],
    ) -> Result<u32, String> {
        let elem_ty = self.mir.types[arr_ty.index()].arguments[0];
        let width = self.width(elem_ty)?;
        let count = u32::try_from(strings.len()).map_err(|_| "Wasm: quote string array overflow")?;
        let mut vals = Vec::with_capacity(strings.len());
        for s in strings {
            vals.push(self.text_as(origin, elem_ty, s.as_bytes())?);
        }
        let len_local = self.local(ValType::I32);
        self.extend([I::I32Const(count as i32), I::LocalSet(len_local)]);
        let data = self.array_storage(len_local, width);
        for (idx, val) in vals.into_iter().enumerate() {
            self.copy(data, idx as u32 * width, val, width);
        }
        self.root_array_constant(data, elem_ty, count * width);
        self.array_result_at(origin, arr_ty, data, len_local, len_local, width)
    }

    fn quote_expr_array(
        &mut self,
        origin: HirId,
        expr_ty: TypeId,
        arr_ty: TypeId,
        items: &[HirId],
    ) -> Result<u32, String> {
        let width = self.width(expr_ty)?;
        let has_spread = items
            .iter()
            .any(|item| matches!(self.mir.hir[item.index()].kind, HirKind::SpliceSpread));

        if !has_spread {
            let count = u32::try_from(items.len()).map_err(|_| "Wasm: quote array overflow")?;
            let mut vals = Vec::with_capacity(items.len());
            for &item in items {
                vals.push(self.emit_quoted(origin, expr_ty, item)?);
            }
            let len_local = self.local(ValType::I32);
            self.extend([I::I32Const(count as i32), I::LocalSet(len_local)]);
            let data = self.array_storage(len_local, width);
            for (idx, val) in vals.into_iter().enumerate() {
                self.copy(data, idx as u32 * width, val, width);
            }
            self.root_array_constant(data, expr_ty, count * width);
            return self.array_result_at(origin, arr_ty, data, len_local, len_local, width);
        }

        let total = self.local(ValType::I64);
        let mut parts = Vec::with_capacity(items.len());
        for &item in items {
            let (base, count_local) =
                if matches!(self.mir.hir[item.index()].kind, HirKind::SpliceSpread) {
                    let val_node = child(self.mir, item, Role::Value)?;
                    let arr_val = self.expression(val_node)?;
                    self.array_parts(arr_val, width)
                } else {
                    let expr_val = self.emit_quoted(origin, expr_ty, item)?;
                    let one = self.local(ValType::I32);
                    self.extend([I::I32Const(1), I::LocalSet(one)]);
                    (expr_val, one)
                };
            self.extend([
                I::LocalGet(total),
                I::LocalGet(count_local),
                I::I64ExtendI32U,
                I::I64Add,
                I::LocalTee(total),
                I::I64Const(u32::MAX as i64),
                I::I64GtU,
            ]);
            self.fail_if(origin, ERROR_OVERFLOW);
            parts.push((base, count_local));
        }
        let count = self.local(ValType::I32);
        self.extend([I::LocalGet(total), I::I32WrapI64, I::LocalSet(count)]);
        let data = self.array_storage(count, width);
        let cursor = self.local(ValType::I32);
        self.extend([I::LocalGet(data), I::LocalSet(cursor)]);
        for (base, len) in parts {
            self.extend([
                I::LocalGet(cursor),
                I::LocalGet(base),
                I::LocalGet(len),
                I::I32Const(width as i32),
                I::I32Mul,
                I::MemoryCopy {
                    src_mem: 0,
                    dst_mem: 0,
                },
                I::LocalGet(cursor),
                I::LocalGet(len),
                I::I32Const(width as i32),
                I::I32Mul,
                I::I32Add,
                I::LocalSet(cursor),
            ]);
        }
        self.root_array_prefix(data, expr_ty, count)?;
        self.array_result_at(origin, arr_ty, data, count, count, width)
    }

    fn emit_quoted(&mut self, origin: HirId, expr_ty: TypeId, node: HirId) -> Result<u32, String> {
        match &self.mir.hir[node.index()].kind {
            HirKind::Splice => {
                let val_node = child(self.mir, node, Role::Value)?;
                let val_ty = self.effective_ty(val_node)?;
                let val = self.expression(val_node)?;
                if val_ty == expr_ty {
                    return Ok(val);
                }
                let variant = match self.mir.types[val_ty.index()].constructor {
                    T::String => "LitString",
                    T::Int => "LitInt",
                    T::Float => "LitFloat",
                    T::Bool => "LitBool",
                    _ => return Err("Wasm: unsupported quote splice type".into()),
                };
                let (vidx, _) = self.quote_variant_info(expr_ty, variant)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(val))
            }
            HirKind::Int(v) => {
                let (vidx, pty) = self.quote_variant_info(expr_ty, "LitInt")?;
                let p = self.scalar_as(origin, pty.unwrap(), *v)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Float(v) => {
                let (vidx, pty) = self.quote_variant_info(expr_ty, "LitFloat")?;
                let p = self.scalar_as(origin, pty.unwrap(), v.to_bits() as i64)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(p))
            }
            HirKind::String(s) => {
                let (vidx, pty) = self.quote_variant_info(expr_ty, "LitString")?;
                let p = self.text_as(origin, pty.unwrap(), s.as_bytes())?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Variable(name) => {
                if name == "True" || name == "False" {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "LitBool")?;
                    let p = self.scalar_as(origin, pty.unwrap(), i64::from(name == "True"))?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(p));
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.quote_tuple_types(tuple_ty)?;
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_expr_array(origin, expr_ty, parts[1], &[])?;
                    let tup = self.packed_tuple_at(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup));
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Var")?;
                let p = self.text_as(origin, pty.unwrap(), name.as_bytes())?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Field | HirKind::StaticPath(_) => {
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.quote_tuple_types(tuple_ty)?;
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_expr_array(origin, expr_ty, parts[1], &[])?;
                    let tup = self.packed_tuple_at(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup));
                }
                let recv = child(self.mir, node, Role::Receiver)?;
                let name_node = child(self.mir, node, Role::Name)?;
                let HirKind::Name(field) = &self.mir.hir[name_node.index()].kind else {
                    return Err("Wasm: quote field missing name".into());
                };
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SelfField")?;
                    let p = self.text_as(origin, pty.unwrap(), field.as_bytes())?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(p));
                }
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "FieldAccess")?;
                let tuple_ty = pty.unwrap();
                let parts = self.quote_tuple_types(tuple_ty)?;
                let field_str = self.text_as(origin, parts[1], field.as_bytes())?;
                let tup = self.packed_tuple_at(origin, tuple_ty, &[recv_val, field_str])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::SpliceField => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let val_node = child(self.mir, node, Role::Value)?;
                let field_str = self.expression(val_node)?;
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    let (vidx, _) = self.quote_variant_info(expr_ty, "SelfField")?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(field_str));
                }
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "FieldAccess")?;
                let tuple_ty = pty.unwrap();
                let tup = self.packed_tuple_at(origin, tuple_ty, &[recv_val, field_str])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Call => {
                let callee = child(self.mir, node, Role::Callee)?;
                let args: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                    .collect();

                if let HirKind::SplicePath(method) = &self.mir.hir[callee.index()].kind {
                    let method = method.clone();
                    let sym_node = child(self.mir, callee, Role::Receiver)?;
                    let sym_val = self.expression(sym_node)?;
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "TraitMethod")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.quote_tuple_types(tuple_ty)?;
                    let method_str = self.text_as(origin, parts[1], method.as_bytes())?;
                    let empty_ty_args =
                        self.quote_empty_array(origin, parts[2])?;
                    let args_arr = self.quote_expr_array(origin, expr_ty, parts[3], &args)?;
                    let tup = self.packed_tuple_at(
                        origin,
                        tuple_ty,
                        &[sym_val, method_str, empty_ty_args, args_arr],
                    )?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup));
                }

                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(callee) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.quote_tuple_types(tuple_ty)?;
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let args_arr = self.quote_expr_array(origin, expr_ty, parts[1], &args)?;
                    let tup = self.packed_tuple_at(origin, tuple_ty, &[sym_val, args_arr])?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup));
                }

                let callee_val = self.emit_quoted(origin, expr_ty, callee)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Call")?;
                let tuple_ty = pty.unwrap();
                let parts = self.quote_tuple_types(tuple_ty)?;
                let args_arr = self.quote_expr_array(origin, expr_ty, parts[1], &args)?;
                let tup = self.packed_tuple_at(origin, tuple_ty, &[callee_val, args_arr])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Array => {
                let items: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Item)
                    .map(|e| e.node)
                    .collect();
                let (vidx, pty) = self.quote_variant_info(expr_ty, "ArrayLit")?;
                let arr = self.quote_expr_array(origin, expr_ty, pty.unwrap(), &items)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(arr))
            }
            HirKind::Tuple => {
                let items: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Item)
                    .map(|e| e.node)
                    .collect();
                if items.is_empty() {
                    let (vidx, _) = self.quote_variant_info(expr_ty, "LitUnit")?;
                    return self.enum_value_unchecked(origin, expr_ty, vidx, None);
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "TupleLit")?;
                let arr = self.quote_expr_array(origin, expr_ty, pty.unwrap(), &items)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(arr))
            }
            HirKind::Binary(op) => {
                let op_str = binary_op_text(*op);
                let left = child(self.mir, node, Role::Left)?;
                let right = child(self.mir, node, Role::Right)?;
                let lhs_val = self.emit_quoted(origin, expr_ty, left)?;
                let rhs_val = self.emit_quoted(origin, expr_ty, right)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Binary")?;
                let tuple_ty = pty.unwrap();
                let parts = self.quote_tuple_types(tuple_ty)?;
                let op_val = self.text_as(origin, parts[0], op_str.as_bytes())?;
                let tup = self.packed_tuple_at(origin, tuple_ty, &[op_val, lhs_val, rhs_val])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::If => {
                let cond = child(self.mir, node, Role::Condition)?;
                let then_b = child(self.mir, node, Role::Then)?;
                let else_b = child(self.mir, node, Role::Else)?;
                let c_val = self.emit_quoted(origin, expr_ty, cond)?;
                let t_val = self.emit_quoted(origin, expr_ty, then_b)?;
                let e_val = self.emit_quoted(origin, expr_ty, else_b)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "If")?;
                let tuple_ty = pty.unwrap();
                let tup = self.packed_tuple_at(origin, tuple_ty, &[c_val, t_val, e_val])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Closure => {
                let params: Vec<String> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Parameter)
                    .filter_map(|e| {
                        let name_node = child(self.mir, e.node, Role::Name).ok()?;
                        match &self.mir.hir[name_node.index()].kind {
                            HirKind::Name(s) => Some(s.clone()),
                            _ => None,
                        }
                    })
                    .collect();
                let body = child(self.mir, node, Role::Body)?;
                let body_val = self.emit_quoted(origin, expr_ty, body)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Lambda")?;
                let tuple_ty = pty.unwrap();
                let parts = self.quote_tuple_types(tuple_ty)?;
                let param_refs: Vec<&str> = params.iter().map(String::as_str).collect();
                let params_arr = self.quote_string_array(origin, parts[0], &param_refs)?;
                let tup = self.packed_tuple_at(origin, tuple_ty, &[params_arr, body_val])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Block => {
                let bindings: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Binding)
                    .map(|e| e.node)
                    .collect();
                let result = child(self.mir, node, Role::Result)?;
                if bindings.is_empty() {
                    return self.emit_quoted(origin, expr_ty, result);
                }
                let mut pairs = Vec::with_capacity(bindings.len());
                for b in bindings {
                    let name_node = child(self.mir, b, Role::Name)?;
                    let HirKind::Name(bname) = &self.mir.hir[name_node.index()].kind else {
                        return Err("Wasm: quote let missing name".into());
                    };
                    let val_node = child(self.mir, b, Role::Value)?;
                    let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                    pairs.push((bname.clone(), val_expr));
                }
                let tail = self.emit_quoted(origin, expr_ty, result)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Block")?;
                let tuple_ty = pty.unwrap();
                let parts = self.quote_tuple_types(tuple_ty)?;
                let arr_val = self.quote_named_expr_array(origin, parts[0], &pairs)?;
                let tup = self.packed_tuple_at(origin, tuple_ty, &[arr_val, tail])?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Dict => {
                let mut fields = Vec::new();
                for edge in self.mir.hir[node.index()].children.clone() {
                    if edge.role != Role::Field {
                        continue;
                    }
                    let name_node = child(self.mir, edge.node, Role::Name)?;
                    let HirKind::Name(fname) = &self.mir.hir[name_node.index()].kind else {
                        return Err("Wasm: quote dict field missing name".into());
                    };
                    let val_node = child(self.mir, edge.node, Role::Value)?;
                    let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                    fields.push((fname.clone(), val_expr));
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "DictLit")?;
                let arr_val = self.quote_named_expr_array(origin, pty.unwrap(), &fields)?;
                self.enum_value_unchecked(origin, expr_ty, vidx, Some(arr_val))
            }
            other => Err(format!("Wasm: unsupported syntax inside `quote!`: {other:?}")),
        }
    }

    fn quote_named_expr_array(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        entries: &[(String, u32)],
    ) -> Result<u32, String> {
        let pair_ty = self.mir.types[arr_ty.index()].arguments[0];
        let pair_elems = self.quote_tuple_types(pair_ty)?;
        let width = self.width(pair_ty)?;
        let count = u32::try_from(entries.len()).map_err(|_| "Wasm: quote entry array overflow")?;
        let mut pair_vals = Vec::with_capacity(entries.len());
        for (name, val) in entries {
            let str_v = self.text_as(origin, pair_elems[0], name.as_bytes())?;
            pair_vals.push(self.packed_tuple_at(origin, pair_ty, &[str_v, *val])?);
        }
        let len_local = self.local(ValType::I32);
        self.extend([I::I32Const(count as i32), I::LocalSet(len_local)]);
        let data = self.array_storage(len_local, width);
        for (idx, pv) in pair_vals.into_iter().enumerate() {
            self.copy(data, idx as u32 * width, pv, width);
        }
        self.root_array_constant(data, pair_ty, count * width);
        self.array_result_at(origin, arr_ty, data, len_local, len_local, width)
    }

    fn quote_empty_array(&mut self, origin: HirId, arr_ty: TypeId) -> Result<u32, String> {
        let elem_ty = self.mir.types[arr_ty.index()].arguments[0];
        let width = self.width(elem_ty)?;
        let zero = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(zero)]);
        let data = self.array_storage(zero, width);
        self.array_result_at(origin, arr_ty, data, zero, zero, width)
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
