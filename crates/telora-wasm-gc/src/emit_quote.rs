//! Staging AST quotation (`quote!`) lowering to WasmGC `std::meta::Expr`.
use crate::{emit::Emitter, plan::child, types::ref_concrete};
use telora_core::mir::{HirId, HirKind, ResolveState, Role, SymbolKind, TypeConstructor as T, TypeId};
use telora_core::syntax::kinds::BinaryOperator;
use wasm_encoder::{Instruction as I, ValType};

impl Emitter<'_> {
    pub fn emit_quote_expression(&mut self, node: HirId) -> Result<u32, String> {
        let expr_ty = self.effective_ty(node)?;
        let template = child(self.mir, node, Role::Template)?;
        self.emit_quoted(node, expr_ty, template)
    }

    fn quote_variant_info(&self, enum_ty: TypeId, name: &str) -> Result<(u32, Option<TypeId>), String> {
        let lay = &self.types.layouts[enum_ty.index()];
        let idx = lay
            .variant_names
            .iter()
            .position(|v| v == name)
            .ok_or_else(|| format!("WasmGC: missing quote Expr variant {name:?}"))?;
        Ok((idx as u32, lay.variant_payloads[idx]))
    }

    fn quote_sym_value(
        &mut self,
        origin: HirId,
        sym_ty: TypeId,
        module: &str,
        name: &str,
    ) -> Result<u32, String> {
        let field_names = self.types.layouts[sym_ty.index()].field_names.clone();
        let mut vals = Vec::with_capacity(field_names.len());
        for fname in &field_names {
            let bytes = match fname.as_str() {
                "module" => module.as_bytes(),
                "name" => name.as_bytes(),
                _ => return Err(format!("WasmGC: unexpected Sym field {fname:?}")),
            };
            vals.push(self.emit_string_lit(origin, bytes)?);
        }
        self.build_struct_from_locals(origin, sym_ty, &vals)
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
        Some((self.mir.modules[module.index()].name.clone(), info.name.clone()))
    }

    fn quote_wrap_array(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        arr_local: u32,
        len_val: Option<u32>,
        fixed_len: i32,
    ) -> Result<u32, String> {
        let view_w = self.types.wasm_type(arr_ty).ok_or("WasmGC: quote array missing view")?;
        let out = self.local_val(arr_ty);
        self.push_node_loc(origin)?;
        self.push_local(arr_local);
        self.emit(I::I32Const(0));
        match len_val {
            Some(l) => self.extend([I::LocalGet(l), I::LocalGet(l)]),
            None => self.extend([I::I32Const(fixed_len), I::I32Const(fixed_len)]),
        }
        self.extend([I::StructNew(view_w), I::LocalSet(out)]);
        Ok(out)
    }

    fn quote_string_array(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        strings: &[&str],
    ) -> Result<u32, String> {
        let arr_w = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: quote string array missing backing")?;
        let mut vals = Vec::with_capacity(strings.len());
        for s in strings {
            vals.push(self.emit_string_lit(origin, s.as_bytes())?);
        }
        let arr = self.local(ref_concrete(true, arr_w));
        for v in vals {
            self.push_local(v);
        }
        self.extend([
            I::ArrayNewFixed {
                array_type_index: arr_w,
                array_size: strings.len() as u32,
            },
            I::LocalSet(arr),
        ]);
        self.quote_wrap_array(origin, arr_ty, arr, None, strings.len() as i32)
    }

    fn quote_empty_array(&mut self, origin: HirId, arr_ty: TypeId) -> Result<u32, String> {
        let arr_w = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: quote empty array missing backing")?;
        let arr = self.local(ref_concrete(true, arr_w));
        self.extend([
            I::I32Const(0),
            I::ArrayNewDefault(arr_w),
            I::LocalSet(arr),
        ]);
        self.quote_wrap_array(origin, arr_ty, arr, None, 0)
    }

    fn quote_expr_array(
        &mut self,
        origin: HirId,
        expr_ty: TypeId,
        arr_ty: TypeId,
        items: &[HirId],
    ) -> Result<u32, String> {
        let view_w = self.types.wasm_type(arr_ty).ok_or("WasmGC: quote array missing view")?;
        let arr_w = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: quote array missing backing")?;
        let has_spread = items
            .iter()
            .any(|item| matches!(self.mir.hir[item.index()].kind, HirKind::SpliceSpread));

        if !has_spread {
            let mut vals = Vec::with_capacity(items.len());
            for &item in items {
                vals.push(self.emit_quoted(origin, expr_ty, item)?);
            }
            let arr = self.local(ref_concrete(true, arr_w));
            for v in vals {
                self.push_local(v);
            }
            self.extend([
                I::ArrayNewFixed {
                    array_type_index: arr_w,
                    array_size: items.len() as u32,
                },
                I::LocalSet(arr),
            ]);
            return self.quote_wrap_array(origin, arr_ty, arr, None, items.len() as i32);
        }

        enum Part {
            Single(u32),
            Spread(u32),
        }
        let total = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(total)]);
        let mut parts = Vec::with_capacity(items.len());
        for &item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::SpliceSpread) {
                let val_node = child(self.mir, item, Role::Value)?;
                let sv = self.expression(val_node)?;
                self.push_local(sv);
                self.emit(I::StructGet {
                    struct_type_index: view_w,
                    field_index: 3,
                });
                self.push_local(sv);
                self.extend([
                    I::StructGet {
                        struct_type_index: view_w,
                        field_index: 2,
                    },
                    I::I32Sub,
                    I::LocalGet(total),
                    I::I32Add,
                    I::LocalSet(total),
                ]);
                parts.push(Part::Spread(sv));
            } else {
                let ev = self.emit_quoted(origin, expr_ty, item)?;
                self.extend([
                    I::LocalGet(total),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(total),
                ]);
                parts.push(Part::Single(ev));
            }
        }
        let arr = self.local(ref_concrete(true, arr_w));
        self.extend([
            I::LocalGet(total),
            I::ArrayNewDefault(arr_w),
            I::LocalSet(arr),
        ]);
        let pos = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(pos)]);
        for part in parts {
            match part {
                Part::Single(v) => {
                    self.push_local(arr);
                    self.emit(I::LocalGet(pos));
                    self.push_local(v);
                    self.extend([
                        I::ArraySet(arr_w),
                        I::LocalGet(pos),
                        I::I32Const(1),
                        I::I32Add,
                        I::LocalSet(pos),
                    ]);
                }
                Part::Spread(sv) => {
                    let s_start = self.local(ValType::I32);
                    let s_len = self.local(ValType::I32);
                    self.push_local(sv);
                    self.emit(I::StructGet {
                        struct_type_index: view_w,
                        field_index: 2,
                    });
                    self.emit(I::LocalSet(s_start));
                    self.push_local(sv);
                    self.emit(I::StructGet {
                        struct_type_index: view_w,
                        field_index: 3,
                    });
                    self.extend([I::LocalGet(s_start), I::I32Sub, I::LocalSet(s_len)]);
                    self.push_local(arr);
                    self.emit(I::LocalGet(pos));
                    self.push_local(sv);
                    self.emit(I::StructGet {
                        struct_type_index: view_w,
                        field_index: 1,
                    });
                    self.extend([
                        I::LocalGet(s_start),
                        I::LocalGet(s_len),
                        I::ArrayCopy {
                            array_type_index_dst: arr_w,
                            array_type_index_src: arr_w,
                        },
                        I::LocalGet(pos),
                        I::LocalGet(s_len),
                        I::I32Add,
                        I::LocalSet(pos),
                    ]);
                }
            }
        }
        self.quote_wrap_array(origin, arr_ty, arr, Some(total), 0)
    }

    fn quote_named_expr_array(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        entries: &[(String, u32)],
    ) -> Result<u32, String> {
        let pair_ty = self.mir.types[arr_ty.index()].arguments[0];
        let arr_w = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: quote entry array missing backing")?;
        let mut pair_vals = Vec::with_capacity(entries.len());
        for (name, val) in entries {
            let str_v = self.emit_string_lit(origin, name.as_bytes())?;
            pair_vals.push(self.build_struct_from_locals(origin, pair_ty, &[str_v, *val])?);
        }
        let arr = self.local(ref_concrete(true, arr_w));
        for pv in pair_vals {
            self.push_local(pv);
        }
        self.extend([
            I::ArrayNewFixed {
                array_type_index: arr_w,
                array_size: entries.len() as u32,
            },
            I::LocalSet(arr),
        ]);
        self.quote_wrap_array(origin, arr_ty, arr, None, entries.len() as i32)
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
                    _ => return Err("WasmGC: unsupported quote splice type".into()),
                };
                let (vidx, _) = self.quote_variant_info(expr_ty, variant)?;
                self.enum_value(origin, expr_ty, vidx, Some(val))
            }
            HirKind::Int(v) => {
                let (vidx, _) = self.quote_variant_info(expr_ty, "LitInt")?;
                let p = self.scalar_int(origin, *v)?;
                self.enum_value(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Float(v) => {
                let (vidx, _) = self.quote_variant_info(expr_ty, "LitFloat")?;
                let p = self.scalar_float(origin, *v)?;
                self.enum_value(origin, expr_ty, vidx, Some(p))
            }
            HirKind::String(s) => {
                let (vidx, _) = self.quote_variant_info(expr_ty, "LitString")?;
                let p = self.emit_string_lit(origin, s.as_bytes())?;
                self.enum_value(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Variable(name) => {
                if name == "True" || name == "False" {
                    let (vidx, _) = self.quote_variant_info(expr_ty, "LitBool")?;
                    let p = self.scalar_bool(origin, name == "True")?;
                    return self.enum_value(origin, expr_ty, vidx, Some(p));
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_expr_array(origin, expr_ty, parts[1], &[])?;
                    let tup = self.build_struct_from_locals(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value(origin, expr_ty, vidx, Some(tup));
                }
                let (vidx, _) = self.quote_variant_info(expr_ty, "Var")?;
                let p = self.emit_string_lit(origin, name.as_bytes())?;
                self.enum_value(origin, expr_ty, vidx, Some(p))
            }
            HirKind::Field | HirKind::MethodTarget | HirKind::StaticPath(_) => {
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_expr_array(origin, expr_ty, parts[1], &[])?;
                    let tup = self.build_struct_from_locals(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value(origin, expr_ty, vidx, Some(tup));
                }
                let recv = child(self.mir, node, Role::Receiver)?;
                let name_node = child(self.mir, node, Role::Name)?;
                let HirKind::Name(field) = &self.mir.hir[name_node.index()].kind else {
                    return Err("WasmGC: quote field missing name".into());
                };
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    let (vidx, _) = self.quote_variant_info(expr_ty, "SelfField")?;
                    let p = self.emit_string_lit(origin, field.as_bytes())?;
                    return self.enum_value(origin, expr_ty, vidx, Some(p));
                }
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "FieldAccess")?;
                let tuple_ty = pty.unwrap();
                let field_str = self.emit_string_lit(origin, field.as_bytes())?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[recv_val, field_str])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::SpliceField => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let val_node = child(self.mir, node, Role::Value)?;
                let field_str = self.expression(val_node)?;
                if let HirKind::Variable(v) = &self.mir.hir[recv.index()].kind
                    && v == "self"
                {
                    let (vidx, _) = self.quote_variant_info(expr_ty, "SelfField")?;
                    return self.enum_value(origin, expr_ty, vidx, Some(field_str));
                }
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "FieldAccess")?;
                let tuple_ty = pty.unwrap();
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[recv_val, field_str])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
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
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let method_str = self.emit_string_lit(origin, method.as_bytes())?;
                    let empty_ty_args = self.quote_empty_array(origin, parts[2])?;
                    let args_arr = self.quote_expr_array(origin, expr_ty, parts[3], &args)?;
                    let tup = self.build_struct_from_locals(
                        origin,
                        tuple_ty,
                        &[sym_val, method_str, empty_ty_args, args_arr],
                    )?;
                    return self.enum_value(origin, expr_ty, vidx, Some(tup));
                }

                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(callee) {
                    let (vidx, pty) = self.quote_variant_info(expr_ty, "SymRef")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let args_arr = self.quote_expr_array(origin, expr_ty, parts[1], &args)?;
                    let tup = self.build_struct_from_locals(origin, tuple_ty, &[sym_val, args_arr])?;
                    return self.enum_value(origin, expr_ty, vidx, Some(tup));
                }

                let callee_val = self.emit_quoted(origin, expr_ty, callee)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Call")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let args_arr = self.quote_expr_array(origin, expr_ty, parts[1], &args)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[callee_val, args_arr])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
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
                self.enum_value(origin, expr_ty, vidx, Some(arr))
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
                    return self.enum_value(origin, expr_ty, vidx, None);
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "TupleLit")?;
                let arr = self.quote_expr_array(origin, expr_ty, pty.unwrap(), &items)?;
                self.enum_value(origin, expr_ty, vidx, Some(arr))
            }
            HirKind::Binary(op) => {
                let op_str = binary_op_text(*op);
                let left = child(self.mir, node, Role::Left)?;
                let right = child(self.mir, node, Role::Right)?;
                let lhs_val = self.emit_quoted(origin, expr_ty, left)?;
                let rhs_val = self.emit_quoted(origin, expr_ty, right)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Binary")?;
                let tuple_ty = pty.unwrap();
                let op_val = self.emit_string_lit(origin, op_str.as_bytes())?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[op_val, lhs_val, rhs_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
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
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[c_val, t_val, e_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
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
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let param_refs: Vec<&str> = params.iter().map(String::as_str).collect();
                let params_arr = self.quote_string_array(origin, parts[0], &param_refs)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[params_arr, body_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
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
                        return Err("WasmGC: quote let missing name".into());
                    };
                    let val_node = child(self.mir, b, Role::Value)?;
                    let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                    pairs.push((bname.clone(), val_expr));
                }
                let tail = self.emit_quoted(origin, expr_ty, result)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Block")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let arr_val = self.quote_named_expr_array(origin, parts[0], &pairs)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[arr_val, tail])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Dict => {
                let mut fields = Vec::new();
                for edge in self.mir.hir[node.index()].children.clone() {
                    if edge.role != Role::Field {
                        continue;
                    }
                    let name_node = child(self.mir, edge.node, Role::Name)?;
                    let HirKind::Name(fname) = &self.mir.hir[name_node.index()].kind else {
                        return Err("WasmGC: quote dict field missing name".into());
                    };
                    let val_node = child(self.mir, edge.node, Role::Value)?;
                    let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                    fields.push((fname.clone(), val_expr));
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "DictLit")?;
                let arr_val = self.quote_named_expr_array(origin, pty.unwrap(), &fields)?;
                self.enum_value(origin, expr_ty, vidx, Some(arr_val))
            }
            other => Err(format!("WasmGC: unsupported syntax inside `quote!`: {other:?}")),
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
