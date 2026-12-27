//! Stdlib collection natives: std/array (5), std/dict (6), and std/map (41).
use crate::{
    emit::Emitter,
    host_abi::*,
    types::{TY_ANY_ARR, TY_BOOL, TY_INT, TY_STR, ref_concrete},
};
use telora_core::mir::{HirId, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {
    pub(crate) fn array_len_parts(&mut self, arr: u32, arr_ty: TypeId) -> (u32, u32, u32, u32) {
        let view_w = self.types.wasm_type(arr_ty).unwrap();
        let arr_w = self.types.layouts[arr_ty.index()].backing_arr.unwrap();
        let start = self.local(ValType::I32);
        let end = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        self.push_local(arr);
        self.emit(I::StructGet { struct_type_index: view_w, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(arr);
        self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
        self.extend([
            I::LocalTee(end),
            I::LocalGet(start),
            I::I32Sub,
            I::LocalSet(len),
        ]);
        (view_w, arr_w, start, len)
    }

    pub(crate) fn finish_array_view(
        &mut self,
        node: HirId,
        arr_ty: TypeId,
        back: u32,
        start: u32,
        len: u32,
    ) -> Result<u32, String> {
        let view_w = self.types.wasm_type(arr_ty).unwrap();
        let out = self.local_val(arr_ty);
        self.push_node_loc(node)?;
        self.push_local(back);
        self.extend([
            I::LocalGet(start),
            I::LocalGet(start),
            I::LocalGet(len),
            I::I32Add,
            I::LocalGet(start),
            I::LocalGet(len),
            I::I32Add,
            I::StructNew(view_w),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn native_array(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();

        if name == "init" {
            let out_elem = self.mir.types[output.index()].arguments[0];
            let d_arr = self.types.layouts[output.index()].backing_arr.unwrap();
            let n_v = self.param(0);
            let cb = self.param(1);
            let cb_ty = args[1];
            let n64 = self.local(ValType::I64);
            let len = self.local(ValType::I32);
            self.push_local(n_v);
            self.extend([
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::LocalTee(n64),
                I::I64Const(0),
                I::I64LeS,
                I::If(BlockType::Result(ValType::I32)),
                I::I32Const(0),
                I::Else,
                I::LocalGet(n64),
                I::I32WrapI64,
                I::End,
                I::LocalSet(len),
            ]);
            let dback = self.local(ref_concrete(true, d_arr));
            self.extend([I::LocalGet(len), I::ArrayNewDefault(d_arr), I::LocalSet(dback)]);
            let i = self.local(ValType::I32);
            self.extend([I::I32Const(0), I::LocalSet(i)]);
            self.emit(I::LocalGet(len));
            self.emit(I::If(BlockType::Empty));
            let prep_cb = self.prepare_closure(node, cb, cb_ty)?;
            self.extend([
                I::Block(BlockType::Empty),
                I::Loop(BlockType::Empty),
                I::LocalGet(i),
                I::LocalGet(len),
                I::I32GeU,
                I::BrIf(1),
            ]);
            let i64_l = self.local(ValType::I64);
            self.extend([I::LocalGet(i), I::I64ExtendI32U, I::LocalSet(i64_l)]);
            let idx_s = self.scalar_int_from(node, i64_l)?;
            let res = self.invoke_prepared_closure(node, &prep_cb, &[idx_s])?;
            let adapted = self.adapt(node, self.mir.types[cb_ty.index()].arguments[1], out_elem, res)?;
            self.push_local(dback);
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
                I::End,
            ]);
            let z = self.local(ValType::I32);
            self.extend([I::I32Const(0), I::LocalSet(z)]);
            return self.finish_array_view(node, output, dback, z, len);
        }

        let arr_ty = args[0];
        let elem = self.mir.types[arr_ty.index()].arguments[0];
        let input = self.param(0);
        let (view_w, arr_w, start, len) = self.array_len_parts(input, arr_ty);

        match name {
            "length" => {
                let len64 = self.local(ValType::I64);
                self.extend([I::LocalGet(len), I::I64ExtendI32U, I::LocalSet(len64)]);
                self.scalar_int_from(node, len64)
            }
            "slice" => {
                // O(1) zero-copy view slice. tail_used = -1 disables in-place push aliasing!
                let s_raw = self.local(ValType::I64);
                let e_raw = self.local(ValType::I64);
                let len64 = self.local(ValType::I64);
                let s_clamped = self.local(ValType::I32);
                let e_clamped = self.local(ValType::I32);
                self.extend([I::LocalGet(len), I::I64ExtendI32U, I::LocalSet(len64)]);
                self.push_local(self.param(1));
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(s_raw),
                    I::I64Const(0),
                    I::I64LtS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(0),
                    I::Else,
                    I::LocalGet(s_raw),
                    I::LocalGet(len64),
                    I::I64GtS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::LocalGet(len),
                    I::Else,
                    I::LocalGet(s_raw),
                    I::I32WrapI64,
                    I::End,
                    I::End,
                    I::LocalSet(s_clamped),
                ]);
                self.push_local(self.param(2));
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(e_raw),
                    I::LocalGet(s_clamped),
                    I::I64ExtendI32U,
                    I::I64LtS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::LocalGet(s_clamped),
                    I::Else,
                    I::LocalGet(e_raw),
                    I::LocalGet(len64),
                    I::I64GtS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::LocalGet(len),
                    I::Else,
                    I::LocalGet(e_raw),
                    I::I32WrapI64,
                    I::End,
                    I::End,
                    I::LocalSet(e_clamped),
                ]);
                let back = self.local(ref_concrete(true, arr_w));
                let out = self.local_val(output);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalSet(back),
                ]);
                self.push_node_loc(node)?;
                self.push_local(back);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(s_clamped),
                    I::I32Add,
                    I::LocalGet(start),
                    I::LocalGet(e_clamped),
                    I::I32Add,
                    I::I32Const(-1),
                    I::StructNew(view_w),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            "set" => {
                // Bounds-checked persistent element replacement returning Option(Array(A)).
                let idx64 = self.local(ValType::I64);
                self.push_local(self.param(1));
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(idx64),
                    I::LocalGet(len),
                    I::I64ExtendI32U,
                    I::I64GeU,
                    I::If(BlockType::Empty),
                ]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::Return, I::End]);
                let nback = self.local(ref_concrete(true, arr_w));
                let sback = self.local(ref_concrete(true, arr_w));
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalSet(sback),
                    I::LocalGet(len),
                    I::ArrayNewDefault(arr_w),
                    I::LocalTee(nback),
                    I::I32Const(0),
                    I::LocalGet(sback),
                    I::LocalGet(start),
                    I::LocalGet(len),
                    I::ArrayCopy { array_type_index_dst: arr_w, array_type_index_src: arr_w },
                ]);
                self.push_local(nback);
                self.extend([I::LocalGet(idx64), I::I32WrapI64]);
                self.push_local(self.param(2));
                self.emit(I::ArraySet(arr_w));
                let z = self.local(ValType::I32);
                self.extend([I::I32Const(0), I::LocalSet(z)]);
                let res_arr = self.finish_array_view(node, arr_ty, nback, z, len)?;
                self.enum_value(node, output, 1, Some(res_arr))
            }
            "get" => {
                let idx_v = self.param(1);
                let idx64 = self.local(ValType::I64);
                self.push_local(idx_v);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(idx64),
                    I::LocalGet(len),
                    I::I64ExtendI32U,
                    I::I64GeU,
                    I::If(BlockType::Empty),
                ]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::Return, I::End]);
                let item = self.local_val(elem);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalGet(start),
                    I::LocalGet(idx64),
                    I::I32WrapI64,
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(item),
                ]);
                self.enum_value(node, output, 1, Some(item))
            }
            "push" => {
                // Amortized O(1) persistent push via mutable tail_used (field 4) on view.
                let new_elem = self.param(1);
                let end = self.local(ValType::I32);
                let cap = self.local(ValType::I32);
                let back = self.local(ref_concrete(true, arr_w));
                let out = self.local_val(output);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalTee(back),
                    I::ArrayLen,
                    I::LocalSet(cap),
                    I::LocalGet(start),
                    I::LocalGet(len),
                    I::I32Add,
                    I::LocalTee(end),
                    I::LocalGet(cap),
                    I::I32LtU,
                ]);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 4 },
                    I::LocalGet(end),
                    I::I32Eq,
                    I::I32And,
                    I::If(BlockType::Empty),
                ]);
                // Fast path: bump tail_used to end + 1 and store element in place at `end`
                self.push_local(input);
                self.extend([
                    I::LocalGet(end),
                    I::I32Const(1),
                    I::I32Add,
                    I::StructSet { struct_type_index: view_w, field_index: 4 },
                ]);
                self.push_local(back);
                self.emit(I::LocalGet(end));
                self.push_local(new_elem);
                self.emit(I::ArraySet(arr_w));
                self.push_node_loc(node)?;
                self.push_local(back);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(end),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalGet(end),
                    I::I32Const(1),
                    I::I32Add,
                    I::StructNew(view_w),
                    I::LocalSet(out),
                    I::Else,
                ]);
                // Slow path: grow backing array (2x capacity, min 4)
                let new_cap = self.local(ValType::I32);
                let dbl = self.local(ValType::I32);
                let nback = self.local(ref_concrete(true, arr_w));
                self.extend([
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Shl,
                    I::LocalTee(dbl),
                    I::I32Const(4),
                    I::I32GtU,
                    I::If(BlockType::Result(ValType::I32)),
                    I::LocalGet(dbl),
                    I::Else,
                    I::I32Const(4),
                    I::End,
                    I::LocalSet(new_cap),
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalGet(new_cap),
                    I::I32GtU,
                    I::If(BlockType::Empty),
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(new_cap),
                    I::End,
                    I::LocalGet(new_cap),
                    I::ArrayNewDefault(arr_w),
                    I::LocalSet(nback),
                ]);
                self.push_local(nback);
                self.emit(I::I32Const(0));
                self.push_local(back);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(len),
                    I::ArrayCopy { array_type_index_dst: arr_w, array_type_index_src: arr_w },
                ]);
                self.push_local(nback);
                self.emit(I::LocalGet(len));
                self.push_local(new_elem);
                self.emit(I::ArraySet(arr_w));
                self.push_node_loc(node)?;
                self.push_local(nback);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::StructNew(view_w),
                    I::LocalSet(out),
                    I::End,
                ]);
                Ok(out)
            }
            "enumerate" => {
                let pair_ty = self.mir.types[output.index()].arguments[0];
                let d_arr = self.types.layouts[output.index()].backing_arr.unwrap();
                let dback = self.local(ref_concrete(true, d_arr));
                let sback = self.local(ref_concrete(true, arr_w));
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                self.extend([I::LocalGet(len), I::ArrayNewDefault(d_arr), I::LocalSet(dback)]);
                let i = self.local(ValType::I32);
                let item = self.local_val(elem);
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
                let i64_l = self.local(ValType::I64);
                self.extend([I::LocalGet(i), I::I64ExtendI32U, I::LocalSet(i64_l)]);
                let idx_s = self.scalar_int_from(node, i64_l)?;
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(item),
                ]);
                let pair = self.build_struct_from_locals(node, pair_ty, &[idx_s, item])?;
                self.push_local(dback);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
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
                let z = self.local(ValType::I32);
                self.emit(I::I32Const(0));
                self.emit(I::LocalSet(z));
                self.finish_array_view(node, output, dback, z, len)
            }
            "zip" => {
                // zip(Array(A), Array(B)) -> Option(Array((A, B)))
                let b_arr = self.param(1);
                let b_ty = args[1];
                let b_elem = self.mir.types[b_ty.index()].arguments[0];
                let (b_view, b_arr_w, b_start, b_len) = self.array_len_parts(b_arr, b_ty);
                self.extend([I::LocalGet(len), I::LocalGet(b_len), I::I32Ne, I::If(BlockType::Empty)]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::Return, I::End]);

                let res_arr_ty = self.types.layouts[output.index()].variant_payloads[1].unwrap();
                let pair_ty = self.mir.types[res_arr_ty.index()].arguments[0];
                let d_arr = self.types.layouts[res_arr_ty.index()].backing_arr.unwrap();
                let dback = self.local(ref_concrete(true, d_arr));
                let a_back = self.local(ref_concrete(true, arr_w));
                let b_back = self.local(ref_concrete(true, b_arr_w));
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(a_back));
                self.push_local(b_arr);
                self.emit(I::StructGet { struct_type_index: b_view, field_index: 1 });
                self.emit(I::LocalSet(b_back));
                self.extend([I::LocalGet(len), I::ArrayNewDefault(d_arr), I::LocalSet(dback)]);
                let i = self.local(ValType::I32);
                let va = self.local_val(elem);
                let vb = self.local_val(b_elem);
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
                self.push_local(a_back);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(va),
                ]);
                self.push_local(b_back);
                self.extend([
                    I::LocalGet(b_start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(b_arr_w),
                    I::LocalSet(vb),
                ]);
                let pair = self.build_struct_from_locals(node, pair_ty, &[va, vb])?;
                self.push_local(dback);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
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
                let z = self.local(ValType::I32);
                self.emit(I::I32Const(0));
                self.emit(I::LocalSet(z));
                let inner_arr = self.finish_array_view(node, res_arr_ty, dback, z, len)?;
                self.enum_value(node, output, 1, Some(inner_arr))
            }
            "concat" | "flat_map" => {
                // concat: Array(Array(A)) -> Array(A)
                // flat_map: Array(A), Fn(A) -> Array(B) -> Array(B)
                let inner_arr_ty = output;
                let i_view = self.types.wasm_type(inner_arr_ty).unwrap();
                let i_back = self.types.layouts[inner_arr_ty.index()].backing_arr.unwrap();
                let tmp_views = self.local(ref_concrete(true, TY_ANY_ARR));
                let sback = self.local(ref_concrete(true, arr_w));
                let total = self.local(ValType::I32);
                let i = self.local(ValType::I32);
                let pos = self.local(ValType::I32);
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(TY_ANY_ARR),
                    I::LocalSet(tmp_views),
                    I::I32Const(0),
                    I::LocalSet(total),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                let elem_v = self.local_val(elem);
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(elem_v),
                ]);
                let chunk = if name == "flat_map" {
                    self.invoke_closure(node, self.param(1), &[elem_v], args[1])?
                } else {
                    elem_v
                };
                self.push_local(tmp_views);
                self.emit(I::LocalGet(i));
                self.push_local(chunk);
                self.emit(I::ArraySet(TY_ANY_ARR));
                self.push_local(chunk);
                self.emit(I::StructGet { struct_type_index: i_view, field_index: 3 });
                self.push_local(chunk);
                self.extend([
                    I::StructGet { struct_type_index: i_view, field_index: 2 },
                    I::I32Sub,
                    I::LocalGet(total),
                    I::I32Add,
                    I::LocalSet(total),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let dback = self.local(ref_concrete(true, i_back));
                let ch = self.local_val(inner_arr_ty);
                let cs = self.local(ValType::I32);
                let cl = self.local(ValType::I32);
                self.extend([
                    I::LocalGet(total),
                    I::ArrayNewDefault(i_back),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(pos),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(tmp_views);
                self.extend([
                    I::LocalGet(i),
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(i_view)),
                    I::LocalSet(ch),
                ]);
                self.push_local(ch);
                self.emit(I::StructGet { struct_type_index: i_view, field_index: 2 });
                self.emit(I::LocalSet(cs));
                self.push_local(ch);
                self.emit(I::StructGet { struct_type_index: i_view, field_index: 3 });
                self.extend([I::LocalGet(cs), I::I32Sub, I::LocalSet(cl)]);
                self.push_local(dback);
                self.emit(I::LocalGet(pos));
                self.push_local(ch);
                self.extend([
                    I::StructGet { struct_type_index: i_view, field_index: 1 },
                    I::LocalGet(cs),
                    I::LocalGet(cl),
                    I::ArrayCopy { array_type_index_dst: i_back, array_type_index_src: i_back },
                    I::LocalGet(pos),
                    I::LocalGet(cl),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let z = self.local(ValType::I32);
                self.emit(I::I32Const(0));
                self.emit(I::LocalSet(z));
                self.finish_array_view(node, output, dback, z, total)
            }
            "map" | "filter" | "fold" | "fold_control" | "any" | "all" | "find" => {
                let folding = matches!(name, "fold" | "fold_control");
                let cb_idx = if folding { 2 } else { 1 };
                let cb_ty = args[cb_idx];
                let cb = self.param(cb_idx as u32);
                let out_elem = if name == "map" {
                    self.mir.types[output.index()].arguments[0]
                } else {
                    elem
                };
                let d_arr = if matches!(name, "map" | "filter") {
                    self.types.layouts[output.index()].backing_arr.unwrap()
                } else {
                    arr_w
                };
                let dback = self.local(ref_concrete(true, d_arr));
                if matches!(name, "map" | "filter") {
                    self.extend([I::LocalGet(len), I::ArrayNewDefault(d_arr), I::LocalSet(dback)]);
                }
                let used = self.local(ValType::I32);
                let acc = if folding {
                    let a = self.local_val(args[1]);
                    self.push_local(self.param(1));
                    self.emit(I::LocalSet(a));
                    Some(a)
                } else {
                    None
                };
                let i = self.local(ValType::I32);
                let item = self.local_val(elem);
                let sback = self.local(ref_concrete(true, arr_w));
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::LocalGet(len),
                    I::If(BlockType::Empty),
                ]);
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                let prep_cb = self.prepare_closure(node, cb, cb_ty)?;
                self.extend([
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(item),
                ]);
                let cb_args = if let Some(a) = acc {
                    vec![a, item]
                } else {
                    vec![item]
                };
                let res = self.invoke_prepared_closure(node, &prep_cb, &cb_args)?;
                match name {
                    "map" => {
                        let _ = out_elem;
                        self.push_local(dback);
                        self.emit(I::LocalGet(i));
                        self.push_local(res);
                        self.emit(I::ArraySet(d_arr));
                    }
                    "filter" => {
                        self.push_local(res);
                        self.extend([
                            I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                            I::If(BlockType::Empty),
                        ]);
                        self.push_local(dback);
                        self.emit(I::LocalGet(used));
                        self.push_local(item);
                        self.extend([
                            I::ArraySet(d_arr),
                            I::LocalGet(used),
                            I::I32Const(1),
                            I::I32Add,
                            I::LocalSet(used),
                            I::End,
                        ]);
                    }
                    "fold" => {
                        self.push_local(res);
                        self.emit(I::LocalSet(acc.unwrap()));
                    }
                    "fold_control" => {
                        let fc_w = self.types.wasm_type(output).unwrap();
                        self.push_local(res);
                        self.extend([
                            I::StructGet { struct_type_index: fc_w, field_index: 1 },
                            I::I32Eqz,
                            I::If(BlockType::Empty),
                        ]);
                        self.push_local(res);
                        self.extend([I::Return, I::End]);
                        let st = self.enum_payload(output, 1, res)?;
                        self.push_local(st);
                        self.emit(I::LocalSet(acc.unwrap()));
                    }
                    "any" | "all" | "find" => {
                        self.push_local(res);
                        self.emit(I::StructGet { struct_type_index: TY_BOOL, field_index: 1 });
                        if name == "all" {
                            self.emit(I::I32Eqz);
                        }
                        self.emit(I::If(BlockType::Empty));
                        let ret_v = match name {
                            "any" => self.scalar_bool(node, true)?,
                            "all" => self.scalar_bool(node, false)?,
                            _ => self.enum_value(node, output, 1, Some(item))?,
                        };
                        self.push_local(ret_v);
                        self.extend([I::Return, I::End]);
                    }
                    _ => unreachable!(),
                }
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::End,
                ]);

                match name {
                    "map" => {
                        let z = self.local(ValType::I32);
                        self.emit(I::I32Const(0));
                        self.emit(I::LocalSet(z));
                        self.finish_array_view(node, output, dback, z, len)
                    }
                    "filter" => {
                        let z = self.local(ValType::I32);
                        self.emit(I::I32Const(0));
                        self.emit(I::LocalSet(z));
                        self.finish_array_view(node, output, dback, z, used)
                    }
                    "fold" => Ok(acc.unwrap()),
                    "fold_control" => self.enum_value(node, output, 1, Some(acc.unwrap())),
                    "any" => self.scalar_bool(node, false),
                    "all" => self.scalar_bool(node, true),
                    "find" => self.enum_value(node, output, 0, None),
                    _ => unreachable!(),
                }
            }
            _ => Err(format!("WasmGC: unknown array native {name}")),
        }
    }

    pub fn native_dict(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let dict_ty = args[0];
        let input = self.param(0);

        match name {
            "get" => {
                let key_s = self.param(1);
                let found = self.dict_binary_search_string(dict_ty, input, key_s)?;
                let out = self.local_val(output);
                self.push_local_raw(found);
                self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::LocalSet(out), I::Else]);
                let some_v = self.enum_value(node, output, 1, Some(found))?;
                self.push_local(some_v);
                self.extend([I::LocalSet(out), I::End]);
                Ok(out)
            }
            "keys" | "values" => {
                let d_w = self.types.wasm_type(dict_ty).unwrap();
                let d_arr = if name == "keys" {
                    self.types.layouts[dict_ty.index()].backing_arr.unwrap()
                } else {
                    self.types.layouts[dict_ty.index()].backing_val_arr.unwrap()
                };
                let o_view = self.types.wasm_type(output).unwrap();
                let o_arr = self.types.layouts[output.index()].backing_arr.unwrap();
                let len = self.local(ValType::I32);
                let back = self.local(ref_concrete(true, o_arr));
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: d_w, field_index: 3 },
                    I::LocalTee(len),
                    I::ArrayNewDefault(o_arr),
                    I::LocalSet(back),
                ]);
                self.push_local(back);
                self.emit(I::I32Const(0));
                self.push_local(input);
                self.extend([
                    I::StructGet {
                        struct_type_index: d_w,
                        field_index: if name == "keys" { 1 } else { 2 },
                    },
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::ArrayCopy { array_type_index_dst: o_arr, array_type_index_src: d_arr },
                ]);
                let out = self.local_val(output);
                self.push_node_loc(node)?;
                self.push_local(back);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::LocalGet(len),
                    I::StructNew(o_view),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            "pairs" => self.dict_or_map_pairs(node, dict_ty, output, input),
            "from_pairs" => {
                let pair_ty = self.mir.types[args[0].index()].arguments[0];
                let p_w = self.types.wasm_type(pair_ty).unwrap();
                let (view_w, arr_w, start, len) = self.array_len_parts(input, args[0]);
                let d_lay = self.types.layouts[output.index()].clone();
                let k_w = d_lay.backing_arr.unwrap();
                let v_w = d_lay.backing_val_arr.unwrap();
                let val_ty = self.mir.types[output.index()].arguments[0];

                let ka = self.local(ref_concrete(true, k_w));
                let va = self.local(ref_concrete(true, v_w));
                let ka_any = self.local(ref_concrete(true, TY_ANY_ARR));
                let va_any = self.local(ref_concrete(true, TY_ANY_ARR));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(ka),
                    I::LocalGet(len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(va),
                    I::LocalGet(len),
                    I::ArrayNewDefault(TY_ANY_ARR),
                    I::LocalSet(ka_any),
                    I::LocalGet(len),
                    I::ArrayNewDefault(TY_ANY_ARR),
                    I::LocalSet(va_any),
                ]);
                let i = self.local(ValType::I32);
                let pair = self.local_val(pair_ty);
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
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(pair),
                ]);
                self.push_local(ka_any);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
                self.extend([
                    I::StructGet { struct_type_index: p_w, field_index: 1 },
                    I::ArraySet(TY_ANY_ARR),
                ]);
                self.push_local(va_any);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
                self.extend([
                    I::StructGet { struct_type_index: p_w, field_index: 2 },
                    I::ArraySet(TY_ANY_ARR),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let dup = self.local(ValType::I32);
                self.push_local(ka_any);
                self.push_local(va_any);
                self.extend([
                    I::LocalGet(len),
                    I::Call(IMP_SORT_STRING_PAIRS),
                    I::LocalTee(dup),
                    I::I32Const(0),
                    I::I32GeS,
                    I::If(BlockType::Empty),
                ]);
                let dk = self.local(ref_concrete(true, TY_STR));
                self.push_local(ka_any);
                self.extend([
                    I::LocalGet(dup),
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::LocalSet(dk),
                ]);
                let str_ty = self.string_type()?;
                self.report_blame_str("duplicate dictionary key", dk, str_ty)?;
                self.emit(I::End);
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
                self.push_local(ka);
                self.emit(I::LocalGet(i));
                self.push_local(ka_any);
                self.extend([
                    I::LocalGet(i),
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::ArraySet(k_w),
                ]);
                self.push_local(va);
                self.emit(I::LocalGet(i));
                self.push_local(va_any);
                self.extend([I::LocalGet(i), I::ArrayGet(TY_ANY_ARR)]);
                if let ValType::Ref(rt) = self.types.valtype(val_ty, true)
                    && !matches!(
                        rt.heap_type,
                        HeapType::Abstract {
                            ty: wasm_encoder::AbstractHeapType::Any,
                            ..
                        }
                    )
                {
                    self.emit(I::RefCastNullable(rt.heap_type));
                }
                self.extend([
                    I::ArraySet(v_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let out = self.local_val(output);
                self.push_node_loc(node)?;
                self.push_local(ka);
                self.push_local(va);
                self.extend([
                    I::LocalGet(len),
                    I::StructNew(d_lay.wasm_type.unwrap()),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            "merge" => self.dict_merge_sorted(node, output, input, self.param(1)),
            "map_values" | "filter" | "fold" => {
                let d_w = self.types.wasm_type(dict_ty).unwrap();
                let sk_w = self.types.layouts[dict_ty.index()].backing_arr.unwrap();
                let sv_w = self.types.layouts[dict_ty.index()].backing_val_arr.unwrap();
                let val_ty = self.mir.types[dict_ty.index()].arguments[0];
                let cb_idx = if name == "fold" { 2 } else { 1 };
                let cb = self.param(cb_idx as u32);
                let cb_ty = args[cb_idx];

                let len = self.local(ValType::I32);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: d_w, field_index: 3 }, I::LocalSet(len)]);
                let acc = if name == "fold" {
                    let a = self.local_val(args[1]);
                    self.push_local(self.param(1));
                    self.emit(I::LocalSet(a));
                    Some(a)
                } else {
                    None
                };

                let (dk_w, dv_w, d_out_w) = if name == "fold" {
                    (sk_w, sv_w, d_w)
                } else {
                    let ol = &self.types.layouts[output.index()];
                    (ol.backing_arr.unwrap(), ol.backing_val_arr.unwrap(), ol.wasm_type.unwrap())
                };
                let dk = self.local(ref_concrete(true, dk_w));
                let dv = self.local(ref_concrete(true, dv_w));
                if name != "fold" {
                    self.extend([
                        I::LocalGet(len),
                        I::ArrayNewDefault(dk_w),
                        I::LocalSet(dk),
                        I::LocalGet(len),
                        I::ArrayNewDefault(dv_w),
                        I::LocalSet(dv),
                    ]);
                }
                let used = self.local(ValType::I32);
                let i = self.local(ValType::I32);
                let ks = self.local(ref_concrete(true, TY_STR));
                let vs = self.local_val(val_ty);
                let sk_arr = self.local(ref_concrete(true, sk_w));
                let sv_arr = self.local(ref_concrete(true, sv_w));
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::LocalGet(len),
                    I::If(BlockType::Empty),
                ]);
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: d_w, field_index: 1 });
                self.emit(I::LocalSet(sk_arr));
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: d_w, field_index: 2 });
                self.emit(I::LocalSet(sv_arr));
                let prep_cb = self.prepare_closure(node, cb, cb_ty)?;
                self.extend([
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sk_arr);
                self.extend([I::LocalGet(i), I::ArrayGet(sk_w), I::RefAsNonNull, I::LocalSet(ks)]);
                self.push_local(sv_arr);
                self.extend([I::LocalGet(i), I::ArrayGet(sv_w), I::RefAsNonNull, I::LocalSet(vs)]);
                let cb_args = if let Some(a) = acc {
                    vec![a, ks, vs]
                } else {
                    vec![vs]
                };
                let res = self.invoke_prepared_closure(node, &prep_cb, &cb_args)?;
                match name {
                    "fold" => {
                        self.push_local(res);
                        self.emit(I::LocalSet(acc.unwrap()));
                    }
                    "map_values" => {
                        self.push_local(dk);
                        self.emit(I::LocalGet(i));
                        self.push_local(ks);
                        self.emit(I::ArraySet(dk_w));
                        self.push_local(dv);
                        self.emit(I::LocalGet(i));
                        self.push_local(res);
                        self.emit(I::ArraySet(dv_w));
                    }
                    "filter" => {
                        self.push_local(res);
                        self.extend([
                            I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                            I::If(BlockType::Empty),
                        ]);
                        self.push_local(dk);
                        self.emit(I::LocalGet(used));
                        self.push_local(ks);
                        self.emit(I::ArraySet(dk_w));
                        self.push_local(dv);
                        self.emit(I::LocalGet(used));
                        self.push_local(vs);
                        self.extend([
                            I::ArraySet(dv_w),
                            I::LocalGet(used),
                            I::I32Const(1),
                            I::I32Add,
                            I::LocalSet(used),
                            I::End,
                        ]);
                    }
                    _ => unreachable!(),
                }
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::End,
                ]);
                if let Some(a) = acc {
                    return Ok(a);
                }
                let final_len = if name == "filter" { used } else { len };
                let out = self.local_val(output);
                self.push_node_loc(node)?;
                self.push_local(dk);
                self.push_local(dv);
                self.extend([I::LocalGet(final_len), I::StructNew(d_out_w), I::LocalSet(out)]);
                Ok(out)
            }
            _ => Err(format!("WasmGC: unknown dict native {name}")),
        }
    }

    fn dict_or_map_pairs(
        &mut self,
        node: HirId,
        dict_ty: TypeId,
        output: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        let d_lay = self.types.layouts[dict_ty.index()].clone();
        let d_w = d_lay.wasm_type.unwrap();
        let sk_w = d_lay.backing_arr.unwrap();
        let sv_w = d_lay.backing_val_arr.unwrap();
        let key_ty = self.mir.types[dict_ty.index()].arguments[1];
        let val_ty = self.mir.types[dict_ty.index()].arguments[0];
        let pair_ty = self.mir.types[output.index()].arguments[0];
        let o_arr = self.types.layouts[output.index()].backing_arr.unwrap();
        let len = self.local(ValType::I32);
        let back = self.local(ref_concrete(true, o_arr));
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: d_w, field_index: 3 },
            I::LocalTee(len),
            I::ArrayNewDefault(o_arr),
            I::LocalSet(back),
        ]);
        let i = self.local(ValType::I32);
        let kl = self.local_val(key_ty);
        let vl = self.local_val(val_ty);
        let sk_arr = self.local(ref_concrete(true, sk_w));
        let sv_arr = self.local(ref_concrete(true, sv_w));
        self.push_local(input);
        self.emit(I::StructGet { struct_type_index: d_w, field_index: 1 });
        self.emit(I::LocalSet(sk_arr));
        self.push_local(input);
        self.emit(I::StructGet { struct_type_index: d_w, field_index: 2 });
        self.emit(I::LocalSet(sv_arr));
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
        self.push_local(sk_arr);
        self.extend([I::LocalGet(i), I::ArrayGet(sk_w), I::RefAsNonNull, I::LocalSet(kl)]);
        self.push_local(sv_arr);
        self.extend([I::LocalGet(i), I::ArrayGet(sv_w), I::RefAsNonNull, I::LocalSet(vl)]);
        let pair = self.build_struct_from_locals(node, pair_ty, &[kl, vl])?;
        self.push_local(back);
        self.emit(I::LocalGet(i));
        self.push_local(pair);
        self.extend([
            I::ArraySet(o_arr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
        let z = self.local(ValType::I32);
        self.emit(I::I32Const(0));
        self.emit(I::LocalSet(z));
        self.finish_array_view(node, output, back, z, len)
    }

    pub fn native_map(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let input = self.param(0);
        match name {
            "order_kind" => self.scalar_int(node, 1),
            "compare" => {
                let c = self.local(ValType::I32);
                self.emit_compare_key_order(args[0], self.param(0), self.param(1))?;
                self.emit(I::LocalSet(c));
                let c64 = self.local(ValType::I64);
                self.extend([I::LocalGet(c), I::I64ExtendI32S, I::LocalSet(c64)]);
                self.scalar_int_from(node, c64)
            }
            "length" => {
                let d_w = self.types.wasm_type(args[0]).unwrap();
                let l = self.local(ValType::I64);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: d_w, field_index: 3 },
                    I::I64ExtendI32U,
                    I::LocalSet(l),
                ]);
                self.scalar_int_from(node, l)
            }
            "keys" | "values" => {
                let dict_ty = args[0];
                let d_w = self.types.wasm_type(dict_ty).unwrap();
                let d_arr = if name == "keys" {
                    self.types.layouts[dict_ty.index()].backing_arr.unwrap()
                } else {
                    self.types.layouts[dict_ty.index()].backing_val_arr.unwrap()
                };
                let o_arr = self.types.layouts[output.index()].backing_arr.unwrap();
                let len = self.local(ValType::I32);
                let back = self.local(ref_concrete(true, o_arr));
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: d_w, field_index: 3 },
                    I::LocalTee(len),
                    I::ArrayNewDefault(o_arr),
                    I::LocalSet(back),
                ]);
                self.push_local(back);
                self.emit(I::I32Const(0));
                self.push_local(input);
                self.extend([
                    I::StructGet {
                        struct_type_index: d_w,
                        field_index: if name == "keys" { 1 } else { 2 },
                    },
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::ArrayCopy { array_type_index_dst: o_arr, array_type_index_src: d_arr },
                ]);
                let z = self.local(ValType::I32);
                self.emit(I::I32Const(0));
                self.emit(I::LocalSet(z));
                self.finish_array_view(node, output, back, z, len)
            }
            "pairs" => self.dict_or_map_pairs(node, args[0], output, input),
            "rt_get" => {
                let map_ty = args[0];
                let key_ty = self.mir.types[map_ty.index()].arguments[1];
                let found = self.dict_binary_search_key(map_ty, key_ty, input, self.param(1))?;
                let out = self.local_val(output);
                self.push_local_raw(found);
                self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::LocalSet(out), I::Else]);
                let some_v = self.enum_value(node, output, 1, Some(found))?;
                self.push_local(some_v);
                self.extend([I::LocalSet(out), I::End]);
                Ok(out)
            }
            "rt_merge" => self.dict_merge_sorted(node, output, input, self.param(1)),
            "rt_insert" => {
                // O(log N) binary search + ArrayCopy insert / value replace (reuses immutable keys on update).
                let map_ty = output;
                let lay = self.types.layouts[map_ty.index()].clone();
                let map_w = lay.wasm_type.unwrap();
                let k_w = lay.backing_arr.unwrap();
                let v_w = lay.backing_val_arr.unwrap();
                let key_ty = self.mir.types[map_ty.index()].arguments[1];
                let new_key = self.param(1);
                let new_val = self.param(2);
                let (pos, found) = self.dict_lower_bound_key(map_ty, key_ty, input, new_key)?;
                let len = self.local(ValType::I32);
                let old_k = self.local(ref_concrete(true, k_w));
                let old_v = self.local(ref_concrete(true, v_w));
                let out = self.local_val(map_ty);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: map_w, field_index: 3 }, I::LocalSet(len)]);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: map_w, field_index: 1 }, I::LocalSet(old_k)]);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: map_w, field_index: 2 }, I::LocalSet(old_v)]);
                self.extend([I::LocalGet(found), I::If(BlockType::Empty)]);
                // Existing key: copy values only, reuse immutable keys array.
                let nv_upd = self.local(ref_concrete(true, v_w));
                self.extend([I::LocalGet(len), I::ArrayNewDefault(v_w), I::LocalTee(nv_upd), I::I32Const(0)]);
                self.push_local(old_v);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                ]);
                self.push_local(nv_upd);
                self.emit(I::LocalGet(pos));
                self.push_local(new_val);
                self.emit(I::ArraySet(v_w));
                self.push_node_loc(node)?;
                self.push_local(old_k);
                self.push_local(nv_upd);
                self.extend([I::LocalGet(len), I::StructNew(map_w), I::LocalSet(out), I::Else]);
                // Missing key: insert at `pos` with two bulk ArrayCopy slices.
                let new_len = self.local(ValType::I32);
                let tail_len = self.local(ValType::I32);
                let nk = self.local(ref_concrete(true, k_w));
                let nv = self.local(ref_concrete(true, v_w));
                self.extend([
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalTee(new_len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(nk),
                    I::LocalGet(new_len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(nv),
                    I::LocalGet(len),
                    I::LocalGet(pos),
                    I::I32Sub,
                    I::LocalSet(tail_len),
                ]);
                self.push_local(nk);
                self.emit(I::I32Const(0));
                self.push_local(old_k);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(pos),
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(nv);
                self.emit(I::I32Const(0));
                self.push_local(old_v);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(pos),
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                ]);
                self.push_local(nk);
                self.emit(I::LocalGet(pos));
                self.push_local(new_key);
                self.emit(I::ArraySet(k_w));
                self.push_local(nv);
                self.emit(I::LocalGet(pos));
                self.push_local(new_val);
                self.emit(I::ArraySet(v_w));
                self.push_local(nk);
                self.extend([I::LocalGet(pos), I::I32Const(1), I::I32Add]);
                self.push_local(old_k);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(tail_len),
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(nv);
                self.extend([I::LocalGet(pos), I::I32Const(1), I::I32Add]);
                self.push_local(old_v);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(tail_len),
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                ]);
                self.push_node_loc(node)?;
                self.push_local(nk);
                self.push_local(nv);
                self.extend([I::LocalGet(new_len), I::StructNew(map_w), I::LocalSet(out), I::End]);
                Ok(out)
            }
            "rt_from_pairs" => {
                // O(N log N) bottom-up stable merge sort + single-pass dedup (first key, last value).
                let map_ty = output;
                let lay = self.types.layouts[map_ty.index()].clone();
                let map_w = lay.wasm_type.unwrap();
                let k_w = lay.backing_arr.unwrap();
                let v_w = lay.backing_val_arr.unwrap();
                let pair_ty = self.mir.types[args[0].index()].arguments[0];
                let p_w = self.types.wasm_type(pair_ty).unwrap();
                let key_ty = self.mir.types[map_ty.index()].arguments[1];
                let val_ty = self.mir.types[map_ty.index()].arguments[0];
                let (view_w, arr_w, start, len) = self.array_len_parts(input, args[0]);

                let src_k = self.local(ref_concrete(true, k_w));
                let src_v = self.local(ref_concrete(true, v_w));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(src_k),
                    I::LocalGet(len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(src_v),
                ]);

                let out = self.local_val(map_ty);
                self.extend([I::LocalGet(len), I::I32Eqz, I::If(BlockType::Empty)]);
                self.push_node_loc(node)?;
                self.push_local(src_k);
                self.push_local(src_v);
                self.extend([I::I32Const(0), I::StructNew(map_w), I::Return, I::End]);

                let in_arr = self.local(ref_concrete(true, arr_w));
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: view_w, field_index: 1 }, I::LocalSet(in_arr)]);

                let i = self.local(ValType::I32);
                let pair = self.local_val(pair_ty);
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
                self.push_local(in_arr);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(pair),
                ]);
                self.push_local(src_k);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
                self.extend([I::StructGet { struct_type_index: p_w, field_index: 1 }, I::ArraySet(k_w)]);
                self.push_local(src_v);
                self.emit(I::LocalGet(i));
                self.push_local(pair);
                self.extend([
                    I::StructGet { struct_type_index: p_w, field_index: 2 },
                    I::ArraySet(v_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);

                // Iterative bottom-up stable merge sort (only when len > 1).
                let dst_k = self.local(ref_concrete(true, k_w));
                let dst_v = self.local(ref_concrete(true, v_w));
                let width = self.local(ValType::I32);
                let lo = self.local(ValType::I32);
                let mid = self.local(ValType::I32);
                let hi = self.local(ValType::I32);
                let ia = self.local(ValType::I32);
                let ib = self.local(ValType::I32);
                let ic = self.local(ValType::I32);
                let tmp_k = self.local(ref_concrete(true, k_w));
                let tmp_v = self.local(ref_concrete(true, v_w));
                let ka = self.local_val(key_ty);
                let kb = self.local_val(key_ty);

                self.extend([I::LocalGet(len), I::I32Const(1), I::I32GtU, I::If(BlockType::Empty)]);
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(dst_k),
                    I::LocalGet(len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(dst_v),
                    I::I32Const(1),
                    I::LocalSet(width),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(width),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::I32Const(0),
                    I::LocalSet(lo),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(lo),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    // mid = min(lo + width, len)
                    I::LocalGet(lo),
                    I::LocalGet(width),
                    I::I32Add,
                    I::LocalTee(mid),
                    I::LocalGet(len),
                    I::I32GtU,
                    I::If(BlockType::Empty),
                    I::LocalGet(len),
                    I::LocalSet(mid),
                    I::End,
                    // hi = min(mid + width, len)
                    I::LocalGet(mid),
                    I::LocalGet(width),
                    I::I32Add,
                    I::LocalTee(hi),
                    I::LocalGet(len),
                    I::I32GtU,
                    I::If(BlockType::Empty),
                    I::LocalGet(len),
                    I::LocalSet(hi),
                    I::End,
                    // If mid == hi, copy single tail run directly.
                    I::LocalGet(mid),
                    I::LocalGet(hi),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                self.push_local(dst_k);
                self.emit(I::LocalGet(lo));
                self.push_local(src_k);
                self.extend([
                    I::LocalGet(lo),
                    I::LocalGet(hi),
                    I::LocalGet(lo),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(dst_v);
                self.emit(I::LocalGet(lo));
                self.push_local(src_v);
                self.extend([
                    I::LocalGet(lo),
                    I::LocalGet(hi),
                    I::LocalGet(lo),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                    I::Else,
                    // Merge [lo..mid) and [mid..hi) stably (left wins ties).
                    I::LocalGet(lo),
                    I::LocalSet(ia),
                    I::LocalGet(mid),
                    I::LocalSet(ib),
                    I::LocalGet(lo),
                    I::LocalSet(ic),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(ia),
                    I::LocalGet(mid),
                    I::I32GeU,
                    I::LocalGet(ib),
                    I::LocalGet(hi),
                    I::I32GeU,
                    I::I32Or,
                    I::BrIf(1),
                ]);
                self.push_local(src_k);
                self.extend([I::LocalGet(ia), I::ArrayGet(k_w), I::RefAsNonNull, I::LocalSet(ka)]);
                self.push_local(src_k);
                self.extend([I::LocalGet(ib), I::ArrayGet(k_w), I::RefAsNonNull, I::LocalSet(kb)]);
                self.emit_compare_key_order(key_ty, ka, kb)?;
                self.extend([I::I32Const(0), I::I32LeS, I::If(BlockType::Empty)]);
                self.push_local(dst_k);
                self.emit(I::LocalGet(ic));
                self.push_local(ka);
                self.emit(I::ArraySet(k_w));
                self.push_local(dst_v);
                self.emit(I::LocalGet(ic));
                self.push_local(src_v);
                self.extend([
                    I::LocalGet(ia),
                    I::ArrayGet(v_w),
                    I::ArraySet(v_w),
                    I::LocalGet(ia),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(ia),
                    I::Else,
                ]);
                self.push_local(dst_k);
                self.emit(I::LocalGet(ic));
                self.push_local(kb);
                self.emit(I::ArraySet(k_w));
                self.push_local(dst_v);
                self.emit(I::LocalGet(ic));
                self.push_local(src_v);
                self.extend([
                    I::LocalGet(ib),
                    I::ArrayGet(v_w),
                    I::ArraySet(v_w),
                    I::LocalGet(ib),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(ib),
                    I::End,
                    I::LocalGet(ic),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(ic),
                    I::Br(0),
                    I::End,
                    I::End,
                    // Copy remainder of left or right run.
                    I::LocalGet(ia),
                    I::LocalGet(mid),
                    I::I32LtU,
                    I::If(BlockType::Empty),
                ]);
                self.push_local(dst_k);
                self.emit(I::LocalGet(ic));
                self.push_local(src_k);
                self.extend([
                    I::LocalGet(ia),
                    I::LocalGet(mid),
                    I::LocalGet(ia),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(dst_v);
                self.emit(I::LocalGet(ic));
                self.push_local(src_v);
                self.extend([
                    I::LocalGet(ia),
                    I::LocalGet(mid),
                    I::LocalGet(ia),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                    I::Else,
                    I::LocalGet(ib),
                    I::LocalGet(hi),
                    I::I32LtU,
                    I::If(BlockType::Empty),
                ]);
                self.push_local(dst_k);
                self.emit(I::LocalGet(ic));
                self.push_local(src_k);
                self.extend([
                    I::LocalGet(ib),
                    I::LocalGet(hi),
                    I::LocalGet(ib),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(dst_v);
                self.emit(I::LocalGet(ic));
                self.push_local(src_v);
                self.extend([
                    I::LocalGet(ib),
                    I::LocalGet(hi),
                    I::LocalGet(ib),
                    I::I32Sub,
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                    I::End,
                    I::End,
                    I::End,
                    I::LocalGet(hi),
                    I::LocalSet(lo),
                    I::Br(0),
                    I::End,
                    I::End,
                    // Swap src <-> dst
                    I::LocalGet(src_k),
                    I::LocalSet(tmp_k),
                    I::LocalGet(dst_k),
                    I::LocalSet(src_k),
                    I::LocalGet(tmp_k),
                    I::LocalSet(dst_k),
                    I::LocalGet(src_v),
                    I::LocalSet(tmp_v),
                    I::LocalGet(dst_v),
                    I::LocalSet(src_v),
                    I::LocalGet(tmp_v),
                    I::LocalSet(dst_v),
                    I::LocalGet(width),
                    I::I32Const(1),
                    I::I32Shl,
                    I::LocalSet(width),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::End,
                ]);

                // Single-pass in-place dedup keeping first key representative and last value.
                let used = self.local(ValType::I32);
                let prev_k = self.local_val(key_ty);
                let cur_k = self.local_val(key_ty);
                let cur_v = self.local_val(val_ty);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(src_k);
                self.extend([I::LocalGet(i), I::ArrayGet(k_w), I::RefAsNonNull, I::LocalSet(cur_k)]);
                self.push_local(src_v);
                self.extend([I::LocalGet(i), I::ArrayGet(v_w), I::LocalSet(cur_v)]);
                self.extend([I::LocalGet(used), I::I32Const(0), I::I32GtU, I::If(BlockType::Empty)]);
                self.push_local(src_k);
                self.extend([
                    I::LocalGet(used),
                    I::I32Const(1),
                    I::I32Sub,
                    I::ArrayGet(k_w),
                    I::RefAsNonNull,
                    I::LocalSet(prev_k),
                ]);
                self.emit_compare_key_order(key_ty, prev_k, cur_k)?;
                self.extend([I::I32Eqz, I::If(BlockType::Empty)]);
                self.push_local(src_v);
                self.extend([I::LocalGet(used), I::I32Const(1), I::I32Sub]);
                self.push_local(cur_v);
                self.extend([I::ArraySet(v_w), I::Else]);
                self.push_local(src_k);
                self.emit(I::LocalGet(used));
                self.push_local(cur_k);
                self.emit(I::ArraySet(k_w));
                self.push_local(src_v);
                self.emit(I::LocalGet(used));
                self.push_local(cur_v);
                self.extend([
                    I::ArraySet(v_w),
                    I::LocalGet(used),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(used),
                    I::End,
                    I::Else,
                ]);
                self.push_local(src_k);
                self.emit(I::LocalGet(used));
                self.push_local(cur_k);
                self.emit(I::ArraySet(k_w));
                self.push_local(src_v);
                self.emit(I::LocalGet(used));
                self.push_local(cur_v);
                self.extend([
                    I::ArraySet(v_w),
                    I::LocalGet(used),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(used),
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);

                self.push_node_loc(node)?;
                self.push_local(src_k);
                self.push_local(src_v);
                self.extend([I::LocalGet(used), I::StructNew(map_w), I::LocalSet(out)]);
                Ok(out)
            }
            "rt_map_values" | "rt_filter" | "rt_fold" => {
                let map_ty = args[0];
                let m_lay = self.types.layouts[map_ty.index()].clone();
                let m_w = m_lay.wasm_type.unwrap();
                let sk_w = m_lay.backing_arr.unwrap();
                let sv_w = m_lay.backing_val_arr.unwrap();
                let key_ty = self.mir.types[map_ty.index()].arguments[1];
                let val_ty = self.mir.types[map_ty.index()].arguments[0];
                let cb_idx = if name == "rt_fold" { 2 } else { 1 };
                let cb = self.param(cb_idx as u32);
                let cb_ty = args[cb_idx];

                let len = self.local(ValType::I32);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: m_w, field_index: 3 }, I::LocalSet(len)]);
                let acc = if name == "rt_fold" {
                    let a = self.local_val(args[1]);
                    self.push_local(self.param(1));
                    self.emit(I::LocalSet(a));
                    Some(a)
                } else {
                    None
                };

                let (dk_w, dv_w, d_out_w) = if name == "rt_fold" {
                    (sk_w, sv_w, m_w)
                } else {
                    let ol = &self.types.layouts[output.index()];
                    (ol.backing_arr.unwrap(), ol.backing_val_arr.unwrap(), ol.wasm_type.unwrap())
                };
                let dk = self.local(ref_concrete(true, dk_w));
                let dv = self.local(ref_concrete(true, dv_w));
                if name != "rt_fold" {
                    self.extend([
                        I::LocalGet(len),
                        I::ArrayNewDefault(dk_w),
                        I::LocalSet(dk),
                        I::LocalGet(len),
                        I::ArrayNewDefault(dv_w),
                        I::LocalSet(dv),
                    ]);
                }
                let used = self.local(ValType::I32);
                let i = self.local(ValType::I32);
                let ks = self.local_val(key_ty);
                let vs = self.local_val(val_ty);
                let sk_arr = self.local(ref_concrete(true, sk_w));
                let sv_arr = self.local(ref_concrete(true, sv_w));
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::LocalGet(len),
                    I::If(BlockType::Empty),
                ]);
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: m_w, field_index: 1 });
                self.emit(I::LocalSet(sk_arr));
                self.push_local(input);
                self.emit(I::StructGet { struct_type_index: m_w, field_index: 2 });
                self.emit(I::LocalSet(sv_arr));
                let prep_cb = self.prepare_closure(node, cb, cb_ty)?;
                self.extend([
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sk_arr);
                self.extend([I::LocalGet(i), I::ArrayGet(sk_w), I::RefAsNonNull, I::LocalSet(ks)]);
                self.push_local(sv_arr);
                self.extend([I::LocalGet(i), I::ArrayGet(sv_w), I::RefAsNonNull, I::LocalSet(vs)]);
                let cb_args = if let Some(a) = acc {
                    vec![a, ks, vs]
                } else {
                    vec![vs]
                };
                let res = self.invoke_prepared_closure(node, &prep_cb, &cb_args)?;
                match name {
                    "rt_fold" => {
                        self.push_local(res);
                        self.emit(I::LocalSet(acc.unwrap()));
                    }
                    "rt_map_values" => {
                        self.push_local(dk);
                        self.emit(I::LocalGet(i));
                        self.push_local(ks);
                        self.emit(I::ArraySet(dk_w));
                        self.push_local(dv);
                        self.emit(I::LocalGet(i));
                        self.push_local(res);
                        self.emit(I::ArraySet(dv_w));
                    }
                    "rt_filter" => {
                        self.push_local(res);
                        self.extend([
                            I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                            I::If(BlockType::Empty),
                        ]);
                        self.push_local(dk);
                        self.emit(I::LocalGet(used));
                        self.push_local(ks);
                        self.emit(I::ArraySet(dk_w));
                        self.push_local(dv);
                        self.emit(I::LocalGet(used));
                        self.push_local(vs);
                        self.extend([
                            I::ArraySet(dv_w),
                            I::LocalGet(used),
                            I::I32Const(1),
                            I::I32Add,
                            I::LocalSet(used),
                            I::End,
                        ]);
                    }
                    _ => unreachable!(),
                }
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::End,
                ]);
                if let Some(a) = acc {
                    return Ok(a);
                }
                let final_len = if name == "rt_filter" { used } else { len };
                let out = self.local_val(output);
                self.push_node_loc(node)?;
                self.push_local(dk);
                self.push_local(dv);
                self.extend([I::LocalGet(final_len), I::StructNew(d_out_w), I::LocalSet(out)]);
                Ok(out)
            }
            "rt_remove" => {
                // O(log N) binary search; zero allocation when missing, two ArrayCopy slices when found.
                let map_ty = args[0];
                let lay = self.types.layouts[map_ty.index()].clone();
                let d_w = lay.wasm_type.unwrap();
                let k_w = lay.backing_arr.unwrap();
                let v_w = lay.backing_val_arr.unwrap();
                let key_ty = self.mir.types[map_ty.index()].arguments[1];
                let rem_k = self.param(1);
                let (pos, found) = self.dict_lower_bound_key(map_ty, key_ty, input, rem_k)?;
                self.extend([I::LocalGet(found), I::I32Eqz, I::If(BlockType::Empty)]);
                self.push_local(input);
                self.extend([I::Return, I::End]);
                let len = self.local(ValType::I32);
                let new_len = self.local(ValType::I32);
                let tail_len = self.local(ValType::I32);
                let old_k = self.local(ref_concrete(true, k_w));
                let old_v = self.local(ref_concrete(true, v_w));
                let dk = self.local(ref_concrete(true, k_w));
                let dv = self.local(ref_concrete(true, v_w));
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: d_w, field_index: 3 }, I::LocalSet(len)]);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: d_w, field_index: 1 }, I::LocalSet(old_k)]);
                self.push_local(input);
                self.extend([I::StructGet { struct_type_index: d_w, field_index: 2 }, I::LocalSet(old_v)]);
                self.extend([
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Sub,
                    I::LocalTee(new_len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(dk),
                    I::LocalGet(new_len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(dv),
                    I::LocalGet(new_len),
                    I::LocalGet(pos),
                    I::I32Sub,
                    I::LocalSet(tail_len),
                ]);
                self.push_local(dk);
                self.emit(I::I32Const(0));
                self.push_local(old_k);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(pos),
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(dv);
                self.emit(I::I32Const(0));
                self.push_local(old_v);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(pos),
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                ]);
                self.push_local(dk);
                self.emit(I::LocalGet(pos));
                self.push_local(old_k);
                self.extend([
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalGet(tail_len),
                    I::ArrayCopy { array_type_index_dst: k_w, array_type_index_src: k_w },
                ]);
                self.push_local(dv);
                self.emit(I::LocalGet(pos));
                self.push_local(old_v);
                self.extend([
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalGet(tail_len),
                    I::ArrayCopy { array_type_index_dst: v_w, array_type_index_src: v_w },
                ]);
                let out = self.local_val(output);
                self.push_node_loc(node)?;
                self.push_local(dk);
                self.push_local(dv);
                self.extend([I::LocalGet(new_len), I::StructNew(d_w), I::LocalSet(out)]);
                Ok(out)
            }
            _ => Err(format!("WasmGC: unknown Map native {name}")),
        }
    }
}
