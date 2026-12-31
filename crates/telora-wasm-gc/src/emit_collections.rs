//! Array/Dict literal lowering, sorted merge, binary search, and indexing.
use crate::{
    emit::Emitter,
    host_abi::*,
    plan::child,
    types::{TY_BOOL, TY_INT, TY_STR, ref_concrete},
};
use std::collections::BTreeMap;
use telora_core::mir::{HirId, HirKind, Role, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, Instruction as I, ValType};

impl Emitter<'_> {
    pub fn array_expression(&mut self, node: HirId) -> Result<u32, String> {
        let ty = self.effective_ty(node)?;
        let elem_ty = self.mir.types[ty.index()].arguments[0];
        let view_w = self.types.wasm_type(ty).unwrap();
        let arr_w = self.types.layouts[ty.index()].backing_arr.unwrap();
        let items: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Item)
            .map(|e| e.node)
            .collect();

        let has_spread = items
            .iter()
            .any(|&it| matches!(self.mir.hir[it.index()].kind, HirKind::Spread));

        if !has_spread {
            if let Some(hoisted) =
                self.try_emit_const_primitive_array(node, ty, elem_ty, view_w, arr_w, &items)?
            {
                return Ok(hoisted);
            }
            let mut vals = Vec::with_capacity(items.len());
            for item in items {
                let v = self.expression(item)?;
                vals.push(self.adapt(item, self.effective_ty(item)?, elem_ty, v)?);
            }
            let len = vals.len() as i32;
            let arr = self.local(ref_concrete(true, arr_w));
            let out = self.local_val(ty);
            for v in vals {
                self.push_local(v);
            }
            self.extend([
                I::ArrayNewFixed { array_type_index: arr_w, array_size: len as u32 },
                I::LocalSet(arr),
            ]);
            self.push_node_loc(node)?;
            self.push_local(arr);
            self.extend([
                I::I32Const(0),
                I::I32Const(len),
                I::I32Const(len),
                I::StructNew(view_w),
                I::LocalSet(out),
            ]);
            return Ok(out);
        }

        enum Part {
            Single(u32),
            Spread(u32),
        }
        let mut parts = Vec::with_capacity(items.len());
        let total_len = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(total_len)]);
        for item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::Spread) {
                let op = child(self.mir, item, Role::Operand)?;
                let op_ty = self.effective_ty(op)?;
                let sv = self.expression(op)?;
                let converted = if op_ty == ty {
                    sv
                } else {
                    self.cast_array_view(node, sv, op_ty, ty)?
                };
                self.push_local(converted);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
                self.push_local(converted);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 2 },
                    I::I32Sub,
                    I::LocalGet(total_len),
                    I::I32Add,
                    I::LocalSet(total_len),
                ]);
                parts.push(Part::Spread(converted));
            } else {
                let v = self.expression(item)?;
                let v = self.adapt(item, self.effective_ty(item)?, elem_ty, v)?;
                self.extend([
                    I::LocalGet(total_len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(total_len),
                ]);
                parts.push(Part::Single(v));
            }
        }

        let arr = self.local(ref_concrete(true, arr_w));
        self.extend([
            I::LocalGet(total_len),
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
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 2 });
                    self.emit(I::LocalSet(s_start));
                    self.push_local(sv);
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
                    self.extend([I::LocalGet(s_start), I::I32Sub, I::LocalSet(s_len)]);
                    self.push_local(arr);
                    self.emit(I::LocalGet(pos));
                    self.push_local(sv);
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                    self.extend([
                        I::LocalGet(s_start),
                        I::LocalGet(s_len),
                        I::ArrayCopy { array_type_index_dst: arr_w, array_type_index_src: arr_w },
                        I::LocalGet(pos),
                        I::LocalGet(s_len),
                        I::I32Add,
                        I::LocalSet(pos),
                    ]);
                }
            }
        }
        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        self.push_local(arr);
        self.extend([
            I::I32Const(0),
            I::LocalGet(total_len),
            I::LocalGet(total_len),
            I::StructNew(view_w),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn cast_array_view(
        &mut self,
        node: HirId,
        src_view: u32,
        src_ty: TypeId,
        dst_ty: TypeId,
    ) -> Result<u32, String> {
        if src_ty == dst_ty {
            return Ok(src_view);
        }
        let s_view = self.types.wasm_type(src_ty).unwrap();
        let s_arr = self.types.layouts[src_ty.index()].backing_arr.unwrap();
        let s_elem = self.mir.types[src_ty.index()].arguments[0];
        let d_view = self.types.wasm_type(dst_ty).unwrap();
        let d_arr = self.types.layouts[dst_ty.index()].backing_arr.unwrap();
        let d_elem = self.mir.types[dst_ty.index()].arguments[0];

        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        let s_back = self.local(ref_concrete(true, s_arr));
        let d_back = self.local(ref_concrete(true, d_arr));
        self.push_local(src_view);
        self.emit(I::StructGet { struct_type_index: s_view, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(src_view);
        self.emit(I::StructGet { struct_type_index: s_view, field_index: 3 });
        self.extend([I::LocalGet(start), I::I32Sub, I::LocalSet(len)]);
        self.push_local(src_view);
        self.emit(I::StructGet { struct_type_index: s_view, field_index: 1 });
        self.emit(I::LocalSet(s_back));
        self.extend([
            I::LocalGet(len),
            I::ArrayNewDefault(d_arr),
            I::LocalSet(d_back),
        ]);

        let i = self.local(ValType::I32);
        let item = self.local_val(s_elem);
        self.extend([
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
        ]);
        self.push_local(s_back);
        self.extend([
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGet(s_arr),
            I::RefAsNonNull,
            I::LocalSet(item),
        ]);
        let adapted = self.adapt(node, s_elem, d_elem, item)?;
        self.push_local(d_back);
        self.emit(I::LocalGet(i));
        self.push_local(adapted);
        self.extend([
            I::ArraySet(d_arr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
        let out = self.local_val(dst_ty);
        self.push_node_loc(node)?;
        self.push_local(d_back);
        self.extend([
            I::I32Const(0),
            I::LocalGet(len),
            I::LocalGet(len),
            I::StructNew(d_view),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn dictionary(&mut self, node: HirId) -> Result<u32, String> {
        let ty = self.effective_ty(node)?;
        let elem = self.mir.types[ty.index()].arguments[0];
        let contribs: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Field)
            .map(|e| e.node)
            .collect();
        let mut fields = BTreeMap::new();
        let mut parts = Vec::new();
        for field in contribs {
            let item = child(self.mir, field, Role::Value)?;
            if let Ok(name_node) = child(self.mir, field, Role::Name) {
                let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                    return Err("WasmGC: dictionary key missing".into());
                };
                let v = self.expression(item)?;
                let v = self.adapt(item, self.effective_ty(item)?, elem, v)?;
                fields.insert(name.clone(), (field, v));
            } else {
                if !fields.is_empty() {
                    parts.push(self.literal_dict_part(node, ty, std::mem::take(&mut fields))?);
                }
                let spread_op = child(self.mir, item, Role::Operand)?;
                let s_ty = self.effective_ty(spread_op)?;
                let sv = self.expression(spread_op)?;
                let conv = if s_ty == ty {
                    sv
                } else {
                    self.cast_dict(node, sv, s_ty, ty)?
                };
                parts.push(conv);
            }
        }
        if !fields.is_empty() || parts.is_empty() {
            parts.push(self.literal_dict_part(node, ty, fields)?);
        }
        let mut it = parts.into_iter();
        let mut res = it.next().ok_or("WasmGC: dictionary has no parts")?;
        for part in it {
            res = self.dict_merge_sorted(node, ty, res, part)?;
        }
        Ok(res)
    }

    fn literal_dict_part(
        &mut self,
        node: HirId,
        ty: TypeId,
        fields: BTreeMap<String, (HirId, u32)>,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[ty.index()];
        let dict_w = lay.wasm_type.unwrap();
        let k_w = lay.backing_arr.unwrap();
        let v_w = lay.backing_val_arr.unwrap();
        let len = fields.len() as u32;
        let mut k_locals = Vec::with_capacity(fields.len());
        let mut v_locals = Vec::with_capacity(fields.len());
        for (name, (fnode, val)) in fields {
            k_locals.push(self.emit_string_lit(fnode, name.as_bytes())?);
            v_locals.push(val);
        }
        let ka = self.local(ref_concrete(true, k_w));
        let va = self.local(ref_concrete(true, v_w));
        for kl in k_locals {
            self.push_local(kl);
        }
        self.extend([
            I::ArrayNewFixed { array_type_index: k_w, array_size: len },
            I::LocalSet(ka),
        ]);
        for vl in v_locals {
            self.push_local(vl);
        }
        self.extend([
            I::ArrayNewFixed { array_type_index: v_w, array_size: len },
            I::LocalSet(va),
        ]);
        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        self.push_local(ka);
        self.push_local(va);
        self.extend([
            I::I32Const(len as i32),
            I::StructNew(dict_w),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn cast_dict(
        &mut self,
        node: HirId,
        src: u32,
        src_ty: TypeId,
        dst_ty: TypeId,
    ) -> Result<u32, String> {
        let from_v = self.mir.types[src_ty.index()].arguments[0];
        let to_v = self.mir.types[dst_ty.index()].arguments[0];
        let slay = &self.types.layouts[src_ty.index()];
        let dlay = &self.types.layouts[dst_ty.index()];
        let s_dict = slay.wasm_type.unwrap();
        let s_varr = slay.backing_val_arr.unwrap();
        let s_karr = slay.backing_arr.unwrap();
        let d_dict = dlay.wasm_type.unwrap();
        let d_varr = dlay.backing_val_arr.unwrap();
        let d_karr = dlay.backing_arr.unwrap();

        let len = self.local(ValType::I32);
        let sk = self.local(ref_concrete(true, s_karr));
        let sv = self.local(ref_concrete(true, s_varr));
        let dk = self.local(ref_concrete(true, d_karr));
        let dv = self.local(ref_concrete(true, d_varr));
        self.push_local(src);
        self.emit(I::StructGet { struct_type_index: s_dict, field_index: 3 });
        self.emit(I::LocalSet(len));
        self.push_local(src);
        self.emit(I::StructGet { struct_type_index: s_dict, field_index: 1 });
        self.emit(I::LocalSet(sk));
        self.push_local(src);
        self.emit(I::StructGet { struct_type_index: s_dict, field_index: 2 });
        self.emit(I::LocalSet(sv));
        self.extend([
            I::LocalGet(len),
            I::ArrayNewDefault(d_karr),
            I::LocalSet(dk),
            I::LocalGet(len),
            I::ArrayNewDefault(d_varr),
            I::LocalSet(dv),
        ]);
        self.push_local(dk);
        self.emit(I::I32Const(0));
        self.push_local(sk);
        self.extend([
            I::I32Const(0),
            I::LocalGet(len),
            I::ArrayCopy { array_type_index_dst: d_karr, array_type_index_src: s_karr },
        ]);

        let i = self.local(ValType::I32);
        let item = self.local_val(from_v);
        self.extend([
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
        ]);
        self.push_local(sv);
        self.extend([
            I::LocalGet(i),
            I::ArrayGet(s_varr),
            I::RefAsNonNull,
            I::LocalSet(item),
        ]);
        let adapted = self.adapt(node, from_v, to_v, item)?;
        self.push_local(dv);
        self.emit(I::LocalGet(i));
        self.push_local(adapted);
        self.extend([
            I::ArraySet(d_varr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
        let out = self.local_val(dst_ty);
        self.push_node_loc(node)?;
        self.push_local(dk);
        self.push_local(dv);
        self.extend([
            I::LocalGet(len),
            I::StructNew(d_dict),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn dict_merge_sorted(
        &mut self,
        node: HirId,
        ty: TypeId,
        left: u32,
        right: u32,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[ty.index()].clone();
        let dict_w = lay.wasm_type.unwrap();
        let k_w = lay.backing_arr.unwrap();
        let v_w = lay.backing_val_arr.unwrap();
        let key_ty = self.mir.types[ty.index()].arguments[1];
        let val_ty = self.mir.types[ty.index()].arguments[0];

        let la = self.local(ValType::I32);
        let lb = self.local(ValType::I32);
        self.push_local(left);
        self.extend([I::StructGet { struct_type_index: dict_w, field_index: 3 }, I::LocalSet(la)]);
        self.push_local(right);
        self.extend([I::StructGet { struct_type_index: dict_w, field_index: 3 }, I::LocalSet(lb)]);

        let ka = self.local(ref_concrete(true, k_w));
        let va = self.local(ref_concrete(true, v_w));
        let kb = self.local(ref_concrete(true, k_w));
        let vb = self.local(ref_concrete(true, v_w));
        for (src, _kw, _vw, kd, vd) in [
            (left, k_w, v_w, ka, va),
            (right, k_w, v_w, kb, vb),
        ] {
            self.push_local(src);
            self.extend([I::StructGet { struct_type_index: dict_w, field_index: 1 }, I::LocalSet(kd)]);
            self.push_local(src);
            self.extend([I::StructGet { struct_type_index: dict_w, field_index: 2 }, I::LocalSet(vd)]);
        }

        let kc = self.local(ref_concrete(true, k_w));
        let vc = self.local(ref_concrete(true, v_w));
        self.extend([
            I::LocalGet(la),
            I::LocalGet(lb),
            I::I32Add,
            I::ArrayNewDefault(k_w),
            I::LocalSet(kc),
            I::LocalGet(la),
            I::LocalGet(lb),
            I::I32Add,
            I::ArrayNewDefault(v_w),
            I::LocalSet(vc),
        ]);

        let ia = self.local(ValType::I32);
        let ib = self.local(ValType::I32);
        let ic = self.local(ValType::I32);
        let key_a = self.local_val(key_ty);
        let key_b = self.local_val(key_ty);
        let cmp = self.local(ValType::I32);

        self.extend([
            I::I32Const(0),
            I::LocalSet(ia),
            I::I32Const(0),
            I::LocalSet(ib),
            I::I32Const(0),
            I::LocalSet(ic),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(ia),
            I::LocalGet(la),
            I::I32GeU,
            I::LocalGet(ib),
            I::LocalGet(lb),
            I::I32GeU,
            I::I32Or,
            I::BrIf(1),
        ]);
        self.push_local(ka);
        self.extend([I::LocalGet(ia), I::ArrayGet(k_w), I::RefAsNonNull, I::LocalSet(key_a)]);
        self.push_local(kb);
        self.extend([I::LocalGet(ib), I::ArrayGet(k_w), I::RefAsNonNull, I::LocalSet(key_b)]);

        if self.mir.types[key_ty.index()].constructor == T::String {
            self.push_str_slice(key_a);
            self.push_str_slice(key_b);
            self.emit(I::Call(self.plan.fn_bytes_cmp));
        } else {
            self.emit_compare_key_order(key_ty, key_a, key_b)?;
        }
        self.emit(I::LocalSet(cmp));

        // cmp < 0: take a; cmp == 0: take b and advance both; cmp > 0: take b.
        self.extend([I::LocalGet(cmp), I::I32Const(0), I::I32LtS, I::If(BlockType::Empty)]);
        self.copy_dict_entry(ka, va, ia, kc, vc, ic, k_w, v_w, val_ty)?;
        self.extend([I::LocalGet(ia), I::I32Const(1), I::I32Add, I::LocalSet(ia)]);
        self.emit(I::Else);
        self.copy_dict_entry(kb, vb, ib, kc, vc, ic, k_w, v_w, val_ty)?;
        self.extend([
            I::LocalGet(ib),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(ib),
            I::LocalGet(cmp),
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(ia),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(ia),
            I::End,
        ]);
        self.emit(I::End);
        self.extend([
            I::LocalGet(ic),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(ic),
            I::Br(0),
            I::End,
            I::End,
        ]);

        // Drain tails of A then B
        for (idx, lim, ks, vs) in [(ia, la, ka, va), (ib, lb, kb, vb)] {
            self.extend([
                I::Block(BlockType::Empty),
                I::Loop(BlockType::Empty),
                I::LocalGet(idx),
                I::LocalGet(lim),
                I::I32GeU,
                I::BrIf(1),
            ]);
            self.copy_dict_entry(ks, vs, idx, kc, vc, ic, k_w, v_w, val_ty)?;
            self.extend([
                I::LocalGet(idx),
                I::I32Const(1),
                I::I32Add,
                I::LocalSet(idx),
                I::LocalGet(ic),
                I::I32Const(1),
                I::I32Add,
                I::LocalSet(ic),
                I::Br(0),
                I::End,
                I::End,
            ]);
        }

        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        self.push_local(kc);
        self.push_local(vc);
        self.extend([
            I::LocalGet(ic),
            I::StructNew(dict_w),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_dict_entry(
        &mut self,
        ks: u32,
        vs: u32,
        isrc: u32,
        kd: u32,
        vd: u32,
        idst: u32,
        k_w: u32,
        v_w: u32,
        _val_ty: TypeId,
    ) -> Result<(), String> {
        self.push_local(kd);
        self.emit(I::LocalGet(idst));
        self.push_local(ks);
        self.extend([I::LocalGet(isrc), I::ArrayGet(k_w), I::ArraySet(k_w)]);
        self.push_local(vd);
        self.emit(I::LocalGet(idst));
        self.push_local(vs);
        self.extend([I::LocalGet(isrc), I::ArrayGet(v_w), I::ArraySet(v_w)]);
        Ok(())
    }

    pub fn dictionary_field(
        &mut self,
        node: HirId,
        name: &str,
        receiver: u32,
    ) -> Result<u32, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let dict_ty = self.effective_ty(recv_node)?;
        let key_val = self.emit_string_lit(node, name.as_bytes())?;
        let found = self.dict_binary_search_string(dict_ty, receiver, key_val)?;
        let val_ty = self.mir.types[dict_ty.index()].arguments[0];
        let vtype = self.types.valtype(val_ty, true);
        let out = self.local(vtype);
        self.push_local_raw(found);
        self.extend([I::LocalTee(out), I::RefIsNull]);
        self.fail_if_i32(node, ERROR_KEY)?;
        Ok(out)
    }

    pub fn index_receiver(&mut self, node: HirId, receiver: u32) -> Result<u32, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let ty = self.effective_ty(recv_node)?;
        if self.mir.types[ty.index()].constructor == T::Dict {
            let key_node = child(self.mir, node, Role::Index)?;
            let key_val = self.expression(key_node)?;
            let key_ty = self.mir.types[ty.index()].arguments[1];
            let found = if self.mir.types[key_ty.index()].constructor == T::String {
                self.dict_binary_search_string(ty, receiver, key_val)?
            } else {
                self.dict_binary_search_key(ty, key_ty, receiver, key_val)?
            };
            let val_ty = self.mir.types[ty.index()].arguments[0];
            let out = self.local(self.types.valtype(val_ty, true));
            self.push_local_raw(found);
            self.extend([I::LocalTee(out), I::RefIsNull]);
            self.fail_if_i32(node, ERROR_KEY)?;
            return self.adapt(node, val_ty, self.effective_ty(node)?, out);
        }
        if self.mir.types[ty.index()].constructor != T::Array {
            return Err("WasmGC: index receiver must be Array or Dict".into());
        }
        let elem = self.mir.types[ty.index()].arguments[0];
        let view_w = self.types.wasm_type(ty).unwrap();
        let arr_w = self.types.layouts[ty.index()].backing_arr.unwrap();
        let idx_val = self.expression(child(self.mir, node, Role::Index)?)?;
        let idx64 = self.local(ValType::I64);
        let start = self.local(ValType::I32);
        let end = self.local(ValType::I32);
        self.push_local(idx_val);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalSet(idx64),
        ]);
        self.push_local(receiver);
        self.emit(I::StructGet { struct_type_index: view_w, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(receiver);
        self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
        self.emit(I::LocalSet(end));
        self.extend([
            I::LocalGet(idx64),
            I::LocalGet(end),
            I::LocalGet(start),
            I::I32Sub,
            I::I64ExtendI32U,
            I::I64GeU,
        ]);
        self.fail_if_i32(node, ERROR_INDEX)?;

        let out = self.local_val(elem);
        self.push_local(receiver);
        self.extend([
            I::StructGet { struct_type_index: view_w, field_index: 1 },
            I::LocalGet(start),
            I::LocalGet(idx64),
            I::I32WrapI64,
            I::I32Add,
            I::ArrayGet(arr_w),
            I::LocalSet(out),
        ]);
        self.adapt(node, elem, self.effective_ty(node)?, out)
    }

    pub fn dict_binary_search_string(
        &mut self,
        dict_ty: TypeId,
        dict_val: u32,
        key_str: u32,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[dict_ty.index()].clone();
        let dict_w = lay.wasm_type.unwrap();
        let k_w = lay.backing_arr.unwrap();
        let v_w = lay.backing_val_arr.unwrap();
        let val_ty = self.mir.types[dict_ty.index()].arguments[0];
        let out = self.local(self.types.valtype(val_ty, true));

        let karr = self.local(ref_concrete(true, k_w));
        let lo = self.local(ValType::I32);
        let hi = self.local(ValType::I32);
        let mid = self.local(ValType::I32);
        let cur_k = self.local(ref_concrete(true, TY_STR));
        let cmp = self.local(ValType::I32);

        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 1 });
        self.emit(I::LocalSet(karr));
        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 3 });
        self.emit(I::LocalSet(hi));

        self.extend([
            I::I32Const(0),
            I::LocalSet(lo),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::LocalGet(lo),
            I::I32Sub,
            I::I32Const(1),
            I::I32ShrU,
            I::I32Add,
            I::LocalSet(mid),
        ]);
        self.push_local(karr);
        self.extend([
            I::LocalGet(mid),
            I::ArrayGet(k_w),
            I::RefAsNonNull,
            I::LocalSet(cur_k),
        ]);
        self.push_str_slice(cur_k);
        self.push_str_slice(key_str);
        self.extend([
            I::Call(self.plan.fn_bytes_cmp),
            I::LocalTee(cmp),
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.push_local(dict_val);
        self.extend([
            I::StructGet { struct_type_index: dict_w, field_index: 2 },
            I::LocalGet(mid),
            I::ArrayGet(v_w),
            I::LocalSet(out),
            I::Br(2),
            I::End,
            I::LocalGet(cmp),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(mid),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(lo),
            I::Else,
            I::LocalGet(mid),
            I::LocalSet(hi),
            I::End,
            I::Br(0),
            I::End,
            I::End,
        ]);
        Ok(out)
    }

    pub fn dict_binary_search_key(
        &mut self,
        dict_ty: TypeId,
        key_ty: TypeId,
        dict_val: u32,
        key_val: u32,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[dict_ty.index()].clone();
        let dict_w = lay.wasm_type.unwrap();
        let k_w = lay.backing_arr.unwrap();
        let v_w = lay.backing_val_arr.unwrap();
        let val_ty = self.mir.types[dict_ty.index()].arguments[0];
        let out = self.local(self.types.valtype(val_ty, true));

        let karr = self.local(ref_concrete(true, k_w));
        let lo = self.local(ValType::I32);
        let hi = self.local(ValType::I32);
        let mid = self.local(ValType::I32);
        let cur_k = self.local_val(key_ty);
        let cmp = self.local(ValType::I32);

        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 1 });
        self.emit(I::LocalSet(karr));
        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 3 });
        self.emit(I::LocalSet(hi));

        self.extend([
            I::I32Const(0),
            I::LocalSet(lo),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::LocalGet(lo),
            I::I32Sub,
            I::I32Const(1),
            I::I32ShrU,
            I::I32Add,
            I::LocalSet(mid),
        ]);
        self.push_local(karr);
        self.extend([
            I::LocalGet(mid),
            I::ArrayGet(k_w),
            I::RefAsNonNull,
            I::LocalSet(cur_k),
        ]);
        self.emit_compare_key_order(key_ty, cur_k, key_val)?;
        self.extend([I::LocalTee(cmp), I::I32Eqz, I::If(BlockType::Empty)]);
        self.push_local(dict_val);
        self.extend([
            I::StructGet { struct_type_index: dict_w, field_index: 2 },
            I::LocalGet(mid),
            I::ArrayGet(v_w),
            I::LocalSet(out),
            I::Br(2),
            I::End,
            I::LocalGet(cmp),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(mid),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(lo),
            I::Else,
            I::LocalGet(mid),
            I::LocalSet(hi),
            I::End,
            I::Br(0),
            I::End,
            I::End,
        ]);
        Ok(out)
    }

    /// Binary search returning `(pos, found)` where `pos` is the matching index when `found == 1`
    /// or the sorted insertion index in `0..=len` when `found == 0`.
    pub fn dict_lower_bound_key(
        &mut self,
        dict_ty: TypeId,
        key_ty: TypeId,
        dict_val: u32,
        key_val: u32,
    ) -> Result<(u32, u32), String> {
        let lay = self.types.layouts[dict_ty.index()].clone();
        let dict_w = lay.wasm_type.unwrap();
        let k_w = lay.backing_arr.unwrap();

        let karr = self.local(ref_concrete(true, k_w));
        let lo = self.local(ValType::I32);
        let hi = self.local(ValType::I32);
        let mid = self.local(ValType::I32);
        let found = self.local(ValType::I32);
        let cur_k = self.local_val(key_ty);
        let cmp = self.local(ValType::I32);

        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 1 });
        self.emit(I::LocalSet(karr));
        self.push_local(dict_val);
        self.emit(I::StructGet { struct_type_index: dict_w, field_index: 3 });
        self.emit(I::LocalSet(hi));

        self.extend([
            I::I32Const(0),
            I::LocalSet(lo),
            I::I32Const(0),
            I::LocalSet(found),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(lo),
            I::LocalGet(hi),
            I::LocalGet(lo),
            I::I32Sub,
            I::I32Const(1),
            I::I32ShrU,
            I::I32Add,
            I::LocalSet(mid),
        ]);
        self.push_local(karr);
        self.extend([
            I::LocalGet(mid),
            I::ArrayGet(k_w),
            I::RefAsNonNull,
            I::LocalSet(cur_k),
        ]);
        self.emit_compare_key_order(key_ty, cur_k, key_val)?;
        self.extend([
            I::LocalTee(cmp),
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(mid),
            I::LocalSet(lo),
            I::I32Const(1),
            I::LocalSet(found),
            I::Br(2),
            I::End,
            I::LocalGet(cmp),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(mid),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(lo),
            I::Else,
            I::LocalGet(mid),
            I::LocalSet(hi),
            I::End,
            I::Br(0),
            I::End,
            I::End,
        ]);
        Ok((lo, found))
    }

    pub fn emit_compare_key_order(
        &mut self,
        key_ty: TypeId,
        left: u32,
        right: u32,
    ) -> Result<(), String> {
        match &self.mir.types[key_ty.index()].constructor {
            T::Int => {
                let a = self.local(ValType::I64);
                let b = self.local(ValType::I64);
                self.push_local(left);
                self.extend([I::StructGet { struct_type_index: TY_INT, field_index: 1 }, I::LocalSet(a)]);
                self.push_local(right);
                self.extend([I::StructGet { struct_type_index: TY_INT, field_index: 1 }, I::LocalSet(b)]);
                self.extend([
                    I::LocalGet(a),
                    I::LocalGet(b),
                    I::I64LtS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(-1),
                    I::Else,
                    I::LocalGet(a),
                    I::LocalGet(b),
                    I::I64GtS,
                    I::End,
                ]);
                Ok(())
            }
            T::Bool => {
                self.push_local(left);
                self.emit(I::StructGet { struct_type_index: TY_BOOL, field_index: 1 });
                self.push_local(right);
                self.emit(I::StructGet { struct_type_index: TY_BOOL, field_index: 1 });
                self.emit(I::I32Sub);
                Ok(())
            }
            T::String => {
                self.push_str_slice(left);
                self.push_str_slice(right);
                self.emit(I::Call(self.plan.fn_bytes_cmp));
                Ok(())
            }
            T::Bytes => {
                self.push_bytes_slice(left);
                self.push_bytes_slice(right);
                self.emit(I::Call(self.plan.fn_bytes_cmp));
                Ok(())
            }
            _ => {
                // Fallback ordering by equality check (0 if equal, 1 otherwise); Map natively
                // can invoke Ord evidence in Step 2 or use order_kind for Int/Bool/String/Bytes.
                self.compare_call(key_ty, left, right)?;
                self.extend([
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(0),
                    I::Else,
                    I::I32Const(-1),
                    I::End,
                ]);
                Ok(())
            }
        }
    }
}
