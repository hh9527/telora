//! Staging AST quotation (`quote!`) lowering to WasmGC `std::meta::Expr`.
use crate::{emit::Emitter, plan::child, types::ref_concrete};
use telora_core::mir::{HirId, HirKind, ResolveState, Role, SymbolKind, TypeConstructor as T, TypeId};
use telora_core::syntax::kinds::{BinaryOperator, BlameAction, UnaryOperator};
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

    fn quote_array_from_parts(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        parts: &[(bool, u32)], // (is_spread, local_id)
    ) -> Result<u32, String> {
        let view_w = self.types.wasm_type(arr_ty).ok_or("WasmGC: quote array missing view")?;
        let arr_w = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: quote array missing backing")?;
        let has_spread = parts.iter().any(|(is_spread, _)| *is_spread);
        if !has_spread {
            let arr = self.local(ref_concrete(true, arr_w));
            for &(_, v) in parts {
                self.push_local(v);
            }
            self.extend([
                I::ArrayNewFixed {
                    array_type_index: arr_w,
                    array_size: parts.len() as u32,
                },
                I::LocalSet(arr),
            ]);
            return self.quote_wrap_array(origin, arr_ty, arr, None, parts.len() as i32);
        }
        let total = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(total)]);
        for &(is_spread, v) in parts {
            if is_spread {
                self.push_local(v);
                self.emit(I::StructGet {
                    struct_type_index: view_w,
                    field_index: 3,
                });
                self.push_local(v);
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
            } else {
                self.extend([
                    I::LocalGet(total),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(total),
                ]);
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
        for &(is_spread, v) in parts {
            if is_spread {
                let s_start = self.local(ValType::I32);
                let s_len = self.local(ValType::I32);
                self.push_local(v);
                self.emit(I::StructGet {
                    struct_type_index: view_w,
                    field_index: 2,
                });
                self.emit(I::LocalSet(s_start));
                self.push_local(v);
                self.emit(I::StructGet {
                    struct_type_index: view_w,
                    field_index: 3,
                });
                self.extend([I::LocalGet(s_start), I::I32Sub, I::LocalSet(s_len)]);
                self.push_local(arr);
                self.emit(I::LocalGet(pos));
                self.push_local(v);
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
            } else {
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
        }
        self.quote_wrap_array(origin, arr_ty, arr, Some(total), 0)
    }

    fn quote_named_expr_array_locals(
        &mut self,
        origin: HirId,
        arr_ty: TypeId,
        parts: &[(bool, u32, u32)], // (is_spread, key_or_arr_local, val_local_if_single)
    ) -> Result<u32, String> {
        let pair_ty = self.mir.types[arr_ty.index()].arguments[0];
        let mut flat_parts = Vec::with_capacity(parts.len());
        for &(is_spread, a, b) in parts {
            if is_spread {
                flat_parts.push((true, a));
            } else {
                let pv = self.build_struct_from_locals(origin, pair_ty, &[a, b])?;
                flat_parts.push((false, pv));
            }
        }
        self.quote_array_from_parts(origin, arr_ty, &flat_parts)
    }

    fn quote_key_local(&mut self, origin: HirId, name_node: HirId) -> Result<u32, String> {
        match &self.mir.hir[name_node.index()].kind {
            HirKind::Name(s) => self.emit_string_lit(origin, s.as_bytes()),
            HirKind::Splice => {
                let val_node = child(self.mir, name_node, Role::Value)?;
                self.expression(val_node)
            }
            other => Err(format!("WasmGC: quote missing name/splice: {other:?}")),
        }
    }

    fn quote_type_ref_array(
        &mut self,
        origin: HirId,
        type_ref_ty: TypeId,
        arr_ty: TypeId,
        items: &[HirId],
    ) -> Result<u32, String> {
        let mut parts = Vec::with_capacity(items.len());
        for &item in items {
            let v = self.emit_quoted_type_ref(origin, type_ref_ty, item)?;
            parts.push((false, v));
        }
        self.quote_array_from_parts(origin, arr_ty, &parts)
    }

    fn emit_quoted_type_ref(
        &mut self,
        origin: HirId,
        type_ref_ty: TypeId,
        node: HirId,
    ) -> Result<u32, String> {
        match &self.mir.hir[node.index()].kind {
            HirKind::TypeSyntax => {
                let op = child(self.mir, node, Role::Operand)?;
                self.emit_quoted_type_ref(origin, type_ref_ty, op)
            }
            HirKind::Splice => {
                let val_node = child(self.mir, node, Role::Value)?;
                self.expression(val_node)
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Unit) => {
                let (vidx, _) = self.quote_variant_info(type_ref_ty, "Unit")?;
                self.enum_value(origin, type_ref_ty, vidx, None)
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Tuple) => {
                let items: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                    .collect();
                let (vidx, pty) = self.quote_variant_info(type_ref_ty, "Tuple")?;
                let arr = self.quote_type_ref_array(origin, type_ref_ty, pty.unwrap(), &items)?;
                self.enum_value(origin, type_ref_ty, vidx, Some(arr))
            }
            HirKind::TypeOperation(telora_core::mir::TypeOperation::Function) => {
                let args: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                    .collect();
                let (ret_node, param_nodes) = args
                    .split_last()
                    .ok_or("WasmGC: quote Fn type missing return type")?;
                let (vidx, pty) = self.quote_variant_info(type_ref_ty, "Fn")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let params_arr =
                    self.quote_type_ref_array(origin, type_ref_ty, parts[0], param_nodes)?;
                let ret_val = self.emit_quoted_type_ref(origin, type_ref_ty, *ret_node)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[params_arr, ret_val])?;
                self.enum_value(origin, type_ref_ty, vidx, Some(tup))
            }
            HirKind::Variable(name) => {
                if let Some(prim) = match name.as_str() {
                    "Int" | "Float" | "String" | "Bool" | "Bytes" | "Unit" | "Never" | "Value" => {
                        Some(name.as_str())
                    }
                    _ => None,
                } {
                    let (vidx, _) = self.quote_variant_info(type_ref_ty, prim)?;
                    return self.enum_value(origin, type_ref_ty, vidx, None);
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(type_ref_ty, "Named")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_empty_array(origin, parts[1])?;
                    let tup =
                        self.build_struct_from_locals(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value(origin, type_ref_ty, vidx, Some(tup));
                }
                let (vidx, _) = self.quote_variant_info(type_ref_ty, "Param")?;
                let p = self.emit_string_lit(origin, name.as_bytes())?;
                self.enum_value(origin, type_ref_ty, vidx, Some(p))
            }
            HirKind::Field | HirKind::StaticPath(_) => {
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(node) {
                    let (vidx, pty) = self.quote_variant_info(type_ref_ty, "Named")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let empty_args = self.quote_empty_array(origin, parts[1])?;
                    let tup =
                        self.build_struct_from_locals(origin, tuple_ty, &[sym_val, empty_args])?;
                    return self.enum_value(origin, type_ref_ty, vidx, Some(tup));
                }
                Err(format!(
                    "WasmGC: unresolved type path inside `quote!`: {:?}",
                    self.mir.hir[node.index()].kind
                ))
            }
            HirKind::Call => {
                let callee = child(self.mir, node, Role::Callee)?;
                let args: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                    .collect();
                if let HirKind::Variable(name) = &self.mir.hir[callee.index()].kind {
                    match (name.as_str(), args.as_slice()) {
                        ("Array" | "Option" | "Dict", [inner]) => {
                            let (vidx, _) = self.quote_variant_info(type_ref_ty, name)?;
                            let inner_v = self.emit_quoted_type_ref(origin, type_ref_ty, *inner)?;
                            return self.enum_value(origin, type_ref_ty, vidx, Some(inner_v));
                        }
                        ("Result" | "Map", [a, b]) => {
                            let (vidx, pty) = self.quote_variant_info(type_ref_ty, name)?;
                            let tuple_ty = pty.unwrap();
                            let a_v = self.emit_quoted_type_ref(origin, type_ref_ty, *a)?;
                            let b_v = self.emit_quoted_type_ref(origin, type_ref_ty, *b)?;
                            let tup = self.build_struct_from_locals(origin, tuple_ty, &[a_v, b_v])?;
                            return self.enum_value(origin, type_ref_ty, vidx, Some(tup));
                        }
                        _ => {}
                    }
                }
                if let Some((module, sym_name)) = self.quote_canonical_module_symbol(callee) {
                    let (vidx, pty) = self.quote_variant_info(type_ref_ty, "Named")?;
                    let tuple_ty = pty.unwrap();
                    let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                    let sym_val = self.quote_sym_value(origin, parts[0], &module, &sym_name)?;
                    let args_arr =
                        self.quote_type_ref_array(origin, type_ref_ty, parts[1], &args)?;
                    let tup =
                        self.build_struct_from_locals(origin, tuple_ty, &[sym_val, args_arr])?;
                    return self.enum_value(origin, type_ref_ty, vidx, Some(tup));
                }
                Err(format!(
                    "WasmGC: unsupported type call inside `quote!`: {:?}",
                    self.mir.hir[callee.index()].kind
                ))
            }
            other => Err(format!(
                "WasmGC: unsupported type syntax inside `quote!`: {other:?}"
            )),
        }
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
                    return Err("WasmGC: quote match constructor field missing name".into());
                };
                Ok(format!("{}::{field}", self.quote_pattern_ctor_name(recv)?))
            }
            HirKind::StaticPath(parts) => Ok(parts.join("::")),
            other => Err(format!("WasmGC: unsupported constructor pattern in `quote!`: {other:?}")),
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
                            for edge in &self.mir.hir[payload.index()].children {
                                if edge.role != Role::Item {
                                    continue;
                                }
                                match &self.mir.hir[edge.node.index()].kind {
                                    HirKind::PatternName(s) => bindings.push(s.clone()),
                                    HirKind::Wildcard => bindings.push("_".into()),
                                    other => {
                                        return Err(format!(
                                            "WasmGC: unsupported tuple pattern item in `quote!`: {other:?}"
                                        ));
                                    }
                                }
                            }
                        }
                        other => {
                            return Err(format!(
                                "WasmGC: unsupported constructor pattern payload in `quote!`: {other:?}"
                            ));
                        }
                    }
                }
                Ok((ctor, bindings))
            }
            other => Err(format!("WasmGC: unsupported pattern in `quote!`: {other:?}")),
        }
    }

    fn emit_quoted(&mut self, origin: HirId, expr_ty: TypeId, node: HirId) -> Result<u32, String> {
        match &self.mir.hir[node.index()].kind {
            HirKind::Splice => {
                let val_node = child(self.mir, node, Role::Value)?;
                let val_ty = self.effective_ty(val_node)?;
                let val = self.expression(val_node)?;
                if val_ty == expr_ty || self.mir.types[val_ty.index()].constructor == T::Never {
                    return Ok(val);
                }
                let variant = match self.mir.types[val_ty.index()].constructor {
                    T::String => "LitString",
                    T::Bytes => "LitBytes",
                    T::Int => "LitInt",
                    T::Float => "LitFloat",
                    T::Bool => "LitBool",
                    _ => return Err("WasmGC: unsupported quote splice type".into()),
                };
                let payload = if self.mir.types[val_ty.index()].constructor == T::Bytes {
                    self.emit_bytes_to_hex_val(val)?
                } else {
                    val
                };
                let (vidx, _) = self.quote_variant_info(expr_ty, variant)?;
                self.enum_value(origin, expr_ty, vidx, Some(payload))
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
            HirKind::Bytes(b) => {
                let (vidx, _) = self.quote_variant_info(expr_ty, "LitBytes")?;
                let mut hex = String::with_capacity(b.len() * 2);
                for &byte in b {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{byte:02x}");
                }
                let p = self.emit_string_lit(origin, hex.as_bytes())?;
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
                    if args.is_empty() {
                        let empty_sym_args = self.quote_expr_array(origin, expr_ty, parts[1], &[])?;
                        let sym_tup = self.build_struct_from_locals(origin, tuple_ty, &[sym_val, empty_sym_args])?;
                        let sym_ref = self.enum_value(origin, expr_ty, vidx, Some(sym_tup))?;
                        let (cvidx, cpty) = self.quote_variant_info(expr_ty, "Call")?;
                        let ctuple_ty = cpty.unwrap();
                        let cparts = self.types.layouts[ctuple_ty.index()].field_types.clone();
                        let empty_call_args = self.quote_expr_array(origin, expr_ty, cparts[1], &[])?;
                        let ctup = self.build_struct_from_locals(origin, ctuple_ty, &[sym_ref, empty_call_args])?;
                        return self.enum_value(origin, expr_ty, cvidx, Some(ctup));
                    }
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
                let param_edges: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Parameter)
                    .map(|e| e.node)
                    .collect();
                let mut param_parts = Vec::with_capacity(param_edges.len());
                for p in param_edges {
                    if matches!(self.mir.hir[p.index()].kind, HirKind::SpliceSpread) {
                        let val_node = child(self.mir, p, Role::Value)?;
                        let arr_v = self.expression(val_node)?;
                        param_parts.push((true, arr_v));
                    } else if let Ok(name_node) = child(self.mir, p, Role::Name) {
                        let s_v = self.quote_key_local(origin, name_node)?;
                        param_parts.push((false, s_v));
                    }
                }
                let body = child(self.mir, node, Role::Body)?;
                let body_val = self.emit_quoted(origin, expr_ty, body)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Lambda")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let params_arr = self.quote_array_from_parts(origin, parts[0], &param_parts)?;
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
                    let key_local = self.quote_key_local(origin, name_node)?;
                    let val_node = child(self.mir, b, Role::Value)?;
                    let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                    pairs.push((false, key_local, val_expr));
                }
                let tail = self.emit_quoted(origin, expr_ty, result)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Block")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let arr_val = self.quote_named_expr_array_locals(origin, parts[0], &pairs)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[arr_val, tail])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Dict => {
                let mut fields = Vec::new();
                for edge in self.mir.hir[node.index()].children.clone() {
                    if edge.role != Role::Field {
                        continue;
                    }
                    if matches!(self.mir.hir[edge.node.index()].kind, HirKind::SpliceSpread) {
                        let val_node = child(self.mir, edge.node, Role::Value)?;
                        let spread_v = self.expression(val_node)?;
                        fields.push((true, spread_v, 0));
                    } else {
                        let name_node = child(self.mir, edge.node, Role::Name)?;
                        let key_local = self.quote_key_local(origin, name_node)?;
                        let val_node = child(self.mir, edge.node, Role::Value)?;
                        let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                        fields.push((false, key_local, val_expr));
                    }
                }
                let (vidx, pty) = self.quote_variant_info(expr_ty, "DictLit")?;
                let arr_val = self.quote_named_expr_array_locals(origin, pty.unwrap(), &fields)?;
                self.enum_value(origin, expr_ty, vidx, Some(arr_val))
            }
            HirKind::Propagate => {
                let operand_node = child(self.mir, node, Role::Operand)?;
                let operand_val = self.emit_quoted(origin, expr_ty, operand_node)?;
                let (vidx, _) = self.quote_variant_info(expr_ty, "Try")?;
                self.enum_value(origin, expr_ty, vidx, Some(operand_val))
            }
            HirKind::TypeAscription => {
                let val_node = child(self.mir, node, Role::Value)?;
                let target_node = child(self.mir, node, Role::Target)?;
                let val_expr = self.emit_quoted(origin, expr_ty, val_node)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "TypeAscription")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let ty_val = self.emit_quoted_type_ref(origin, parts[1], target_node)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[val_expr, ty_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Unary(op) => {
                let op_str = unary_op_text(*op);
                let operand_node = child(self.mir, node, Role::Operand)?;
                let operand_val = self.emit_quoted(origin, expr_ty, operand_node)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Unary")?;
                let tuple_ty = pty.unwrap();
                let op_val = self.emit_string_lit(origin, op_str.as_bytes())?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[op_val, operand_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Index => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let idx = child(self.mir, node, Role::Index)?;
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let idx_val = self.emit_quoted(origin, expr_ty, idx)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Index")?;
                let tuple_ty = pty.unwrap();
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[recv_val, idx_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::TupleProjection(idx) => {
                let recv = child(self.mir, node, Role::Receiver)?;
                let recv_val = self.emit_quoted(origin, expr_ty, recv)?;
                let (vidx, pty) = self.quote_variant_info(expr_ty, "TupleProj")?;
                let tuple_ty = pty.unwrap();
                let idx_val = self.scalar_int(origin, *idx as i64)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[recv_val, idx_val])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Raise(BlameAction::Fail) => {
                let msg_node = child(self.mir, node, Role::Value)?;
                let msg_val = match &self.mir.hir[msg_node.index()].kind {
                    HirKind::String(s) => self.emit_string_lit(origin, s.as_bytes())?,
                    HirKind::Splice => {
                        let vnode = child(self.mir, msg_node, Role::Value)?;
                        self.expression(vnode)?
                    }
                    other => {
                        return Err(format!(
                            "WasmGC: fail! message inside `quote!` must be a string literal or $(expr): {other:?}"
                        ));
                    }
                };
                let subjects: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Subject)
                    .map(|e| e.node)
                    .collect();
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Fail")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let subj_arr = self.quote_expr_array(origin, expr_ty, parts[1], &subjects)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[msg_val, subj_arr])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            HirKind::Match => {
                let scrut = child(self.mir, node, Role::Value)?;
                let scrut_val = self.emit_quoted(origin, expr_ty, scrut)?;
                let arms: Vec<_> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Arm)
                    .map(|e| e.node)
                    .collect();
                let (vidx, pty) = self.quote_variant_info(expr_ty, "Match")?;
                let tuple_ty = pty.unwrap();
                let parts = self.types.layouts[tuple_ty.index()].field_types.clone();
                let arms_arr_ty = parts[1];
                let arm_ty = self.mir.types[arms_arr_ty.index()].arguments[0];
                let arm_parts = self.types.layouts[arm_ty.index()].field_types.clone();
                let arr_w = self.types.layouts[arms_arr_ty.index()]
                    .backing_arr
                    .ok_or("WasmGC: quote match arms array missing backing")?;
                let mut arm_vals = Vec::with_capacity(arms.len());
                for &arm in &arms {
                    let pat = child(self.mir, arm, Role::Pattern)?;
                    let (ctor, bindings) = self.quote_match_pattern(pat)?;
                    let body = child(self.mir, arm, Role::Value)?;
                    let ctor_val = self.emit_string_lit(origin, ctor.as_bytes())?;
                    let b_refs: Vec<&str> = bindings.iter().map(String::as_str).collect();
                    let b_arr = self.quote_string_array(origin, arm_parts[1], &b_refs)?;
                    let body_val = self.emit_quoted(origin, expr_ty, body)?;
                    arm_vals.push(self.build_struct_from_locals(
                        origin,
                        arm_ty,
                        &[ctor_val, b_arr, body_val],
                    )?);
                }
                let arr = self.local(ref_concrete(true, arr_w));
                for av in arm_vals {
                    self.push_local(av);
                }
                self.extend([
                    I::ArrayNewFixed {
                        array_type_index: arr_w,
                        array_size: arms.len() as u32,
                    },
                    I::LocalSet(arr),
                ]);
                let arms_arr = self.quote_wrap_array(origin, arms_arr_ty, arr, None, arms.len() as i32)?;
                let tup = self.build_struct_from_locals(origin, tuple_ty, &[scrut_val, arms_arr])?;
                self.enum_value(origin, expr_ty, vidx, Some(tup))
            }
            other => Err(format!("WasmGC: unsupported syntax inside `quote!`: {other:?}")),
        }
    }
}

fn unary_op_text(op: UnaryOperator) -> &'static str {
    match op {
        UnaryOperator::Negate => "-",
        UnaryOperator::Not | UnaryOperator::LogicalNot => "!",
        UnaryOperator::BitNot => "~",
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
