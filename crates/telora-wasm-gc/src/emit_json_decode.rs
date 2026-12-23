//! Fused single-pass streaming JSON decoder (`Special::JsonDecodeDirect(TypeId)`).
//! Bypasses the intermediate `Value` tree and `Dict` sorting for simple `Record`/`Array`/scalar
//! targets passed to `std::json::decode@[T]`. Falls back seamlessly to the two-pass path on
//! escapes, floats, `-0`, `>18` digits, duplicate/unknown/missing fields, syntax errors, or >16 KiB.
use crate::{
    emit::Emitter,
    emit_codec::external_names,
    plan::Plan,
    types::{TY_BOOL, TY_BYTES, TY_INT, TY_STR, TypeKind, TypeRegistry, ref_concrete},
};
use std::collections::BTreeSet;
use telora_core::mir::{Mir, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

const MAX_FAST_BYTES: i32 = 16_384;

pub(crate) fn is_direct_json_target(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    ty: TypeId,
    depth: usize,
) -> bool {
    if depth > 8 {
        return false;
    }
    match &mir.types[ty.index()].constructor {
        T::Int | T::Bool | T::String => true,
        T::Array => mir.types[ty.index()]
            .arguments
            .first()
            .is_some_and(|&elem| is_direct_json_target(mir, plan, types, elem, depth + 1)),
        T::Record(_) | T::Nominal(_) => {
            if types.infos[ty.index()].kind != TypeKind::Record
                || plan.parse_codecs.contains(&ty)
                || mir.construction_checks.iter().any(|c| c.owner == ty)
            {
                return false;
            }
            let lay = &types.layouts[ty.index()];
            if !lay.variant_types.is_empty() || lay.field_types.len() > 32 {
                return false;
            }
            if lay.field_names.iter().any(|n| !n.is_ascii()) {
                return false;
            }
            let rename = match mir.types[ty.index()].constructor {
                T::Nominal(sym) => mir.codec_attrs.get(&sym).is_some_and(|a| a.rename_all),
                _ => false,
            };
            if external_names(lay.field_names.clone(), rename).is_err() {
                return false;
            }
            lay.field_types
                .iter()
                .all(|&ft| is_direct_json_target(mir, plan, types, ft, depth + 1))
        }
        _ => false,
    }
}

pub(crate) fn collect_direct_json_types(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    root: TypeId,
    out: &mut BTreeSet<TypeId>,
) {
    if !out.insert(root) {
        return;
    }
    match &mir.types[root.index()].constructor {
        T::Array => {
            let elem = mir.types[root.index()].arguments[0];
            if !matches!(
                mir.types[elem.index()].constructor,
                T::Int | T::Bool | T::String
            ) {
                collect_direct_json_types(mir, plan, types, elem, out);
            }
        }
        T::Record(_) | T::Nominal(_) => {
            for &ft in &types.layouts[root.index()].field_types {
                if !matches!(
                    mir.types[ft.index()].constructor,
                    T::Int | T::Bool | T::String
                ) {
                    collect_direct_json_types(mir, plan, types, ft, out);
                }
            }
        }
        _ => {}
    }
}

impl Emitter<'_> {
    fn jdec_fallback(&mut self, target_w: u32) {
        self.extend([
            I::RefNull(HeapType::Concrete(target_w)),
            I::I32Const(0),
            I::Return,
        ]);
    }

    fn jdec_skip_ws(&mut self, bytes: u32, pos: u32, end: u32, b: u32) {
        self.extend([
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b' ' as i32),
            I::I32Eq,
            I::LocalGet(b),
            I::I32Const(b'\t' as i32),
            I::I32Eq,
            I::I32Or,
            I::LocalGet(b),
            I::I32Const(b'\r' as i32),
            I::I32Eq,
            I::I32Or,
            I::LocalGet(b),
            I::I32Const(b'\n' as i32),
            I::I32Eq,
            I::I32Or,
            I::I32Eqz,
            I::BrIf(1),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    #[allow(clippy::too_many_arguments)]
    fn jdec_scan_str(
        &mut self,
        target_w: u32,
        bytes: u32,
        pos: u32,
        end: u32,
        b: u32,
        str_start: u32,
        str_end: u32,
    ) {
        self.extend([
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::I32Const(b'"' as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalTee(str_start),
            I::LocalSet(pos),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b'"' as i32),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalSet(str_end),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
            I::Br(2),
            I::End,
            I::LocalGet(b),
            I::I32Const(b'\\' as i32),
            I::I32Eq,
            I::LocalGet(b),
            I::I32Const(0x20),
            I::I32LtU,
            I::I32Or,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn jdec_expect_byte(&mut self, target_w: u32, bytes: u32, pos: u32, end: u32, want: u8) {
        self.extend([
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::I32Const(i32::from(want)),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
        ]);
    }

    #[allow(clippy::too_many_arguments)]
    fn jdec_parse_int(
        &mut self,
        target_w: u32,
        bytes: u32,
        pos: u32,
        end: u32,
        b: u32,
        is_neg: u32,
        digits: u32,
        acc: u32,
    ) {
        self.extend([
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b'-' as i32),
            I::I32Eq,
            I::LocalTee(is_neg),
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalTee(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(b),
            I::End,
            I::LocalGet(b),
            I::I32Const(b'0' as i32),
            I::I32Sub,
            I::I32Const(9),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(b),
            I::I32Const(b'0' as i32),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(is_neg),
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalTee(pos),
            I::LocalGet(end),
            I::I32LtU,
            I::If(BlockType::Empty),
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b'0' as i32),
            I::I32Sub,
            I::I32Const(9),
            I::I32LeU,
            I::LocalGet(b),
            I::I32Const(b'.' as i32),
            I::I32Eq,
            I::I32Or,
            I::LocalGet(b),
            I::I32Const(b'e' as i32),
            I::I32Eq,
            I::I32Or,
            I::LocalGet(b),
            I::I32Const(b'E' as i32),
            I::I32Eq,
            I::I32Or,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::End,
            I::I64Const(0),
            I::LocalSet(acc),
            I::Else,
            I::LocalGet(b),
            I::I32Const(b'0' as i32),
            I::I32Sub,
            I::I64ExtendI32U,
            I::LocalSet(acc),
            I::I32Const(1),
            I::LocalSet(digits),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b'0' as i32),
            I::I32Sub,
            I::I32Const(9),
            I::I32LeU,
            I::If(BlockType::Empty),
            I::LocalGet(digits),
            I::I32Const(1),
            I::I32Add,
            I::LocalTee(digits),
            I::I32Const(18),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(acc),
            I::I64Const(10),
            I::I64Mul,
            I::LocalGet(b),
            I::I32Const(b'0' as i32),
            I::I32Sub,
            I::I64ExtendI32U,
            I::I64Add,
            I::LocalSet(acc),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b),
            I::I32Const(b'.' as i32),
            I::I32Eq,
            I::LocalGet(b),
            I::I32Const(b'e' as i32),
            I::I32Eq,
            I::I32Or,
            I::LocalGet(b),
            I::I32Const(b'E' as i32),
            I::I32Eq,
            I::I32Or,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::Br(1),
            I::End,
            I::End,
            I::LocalGet(is_neg),
            I::If(BlockType::Empty),
            I::I64Const(0),
            I::LocalGet(acc),
            I::I64Sub,
            I::LocalSet(acc),
            I::End,
            I::End,
        ]);
    }

    fn jdec_parse_bool(&mut self, target_w: u32, bytes: u32, pos: u32, end: u32, b: u32, out_i32: u32) {
        self.extend([
            I::LocalGet(pos),
            I::LocalGet(end),
            I::I32GeU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.extend([
            I::End,
            I::LocalGet(bytes),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Const(b't' as i32),
            I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.jdec_check_lit(target_w, bytes, pos, end, b"rue");
        self.extend([I::I32Const(1), I::LocalSet(out_i32), I::Else]);
        self.extend([I::LocalGet(b), I::I32Const(b'f' as i32), I::I32Eq, I::If(BlockType::Empty)]);
        self.jdec_check_lit(target_w, bytes, pos, end, b"alse");
        self.extend([I::I32Const(0), I::LocalSet(out_i32), I::Else]);
        self.jdec_fallback(target_w);
        self.extend([I::End, I::End]);
    }

    fn jdec_check_lit(&mut self, target_w: u32, bytes: u32, pos: u32, end: u32, rest: &[u8]) {
        let total = (rest.len() + 1) as i32;
        self.extend([
            I::LocalGet(end),
            I::LocalGet(pos),
            I::I32Sub,
            I::I32Const(total),
            I::I32LtU,
            I::If(BlockType::Empty),
        ]);
        self.jdec_fallback(target_w);
        self.emit(I::End);
        for (idx, &ch) in rest.iter().enumerate() {
            self.extend([
                I::LocalGet(bytes),
                I::LocalGet(pos),
                I::I32Const((idx + 1) as i32),
                I::I32Add,
                I::ArrayGetU(TY_BYTES),
                I::I32Const(i32::from(ch)),
                I::I32Ne,
                I::If(BlockType::Empty),
            ]);
            self.jdec_fallback(target_w);
            self.emit(I::End);
        }
        self.extend([I::LocalGet(pos), I::I32Const(total), I::I32Add, I::LocalSet(pos)]);
    }

    #[allow(clippy::too_many_arguments)]
    fn jdec_value_into_local(
        &mut self,
        target_w: u32,
        val_ty: TypeId,
        bytes: u32,
        pos: u32,
        end: u32,
        loc: u32,
        b: u32,
        str_start: u32,
        str_end: u32,
        is_neg: u32,
        digits: u32,
        acc: u32,
    ) -> Result<u32, String> {
        let dst = self.local_val(val_ty);
        match self.mir.types[val_ty.index()].constructor {
            T::Int => {
                self.jdec_parse_int(target_w, bytes, pos, end, b, is_neg, digits, acc);
                self.extend([
                    I::LocalGet(loc),
                    I::LocalGet(acc),
                    I::StructNew(TY_INT),
                    I::LocalSet(dst),
                ]);
            }
            T::Bool => {
                let bool_l = self.local(ValType::I32);
                self.jdec_parse_bool(target_w, bytes, pos, end, b, bool_l);
                self.extend([
                    I::LocalGet(loc),
                    I::LocalGet(bool_l),
                    I::StructNew(TY_BOOL),
                    I::LocalSet(dst),
                ]);
            }
            T::String => {
                self.jdec_scan_str(target_w, bytes, pos, end, b, str_start, str_end);
                self.extend([
                    I::LocalGet(loc),
                    I::LocalGet(bytes),
                    I::LocalGet(str_start),
                    I::LocalGet(str_end),
                    I::StructNew(TY_STR),
                    I::LocalSet(dst),
                ]);
            }
            _ => {
                let fn_idx = *self
                    .plan
                    .json_direct_decoders
                    .get(&val_ty)
                    .ok_or("WasmGC: missing direct JSON decoder for nested type")?;
                self.extend([
                    I::LocalGet(bytes),
                    I::LocalGet(pos),
                    I::LocalGet(end),
                    I::LocalGet(loc),
                    I::Call(fn_idx),
                    I::LocalSet(pos),
                    I::LocalTee(dst),
                    I::RefIsNull,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.emit(I::End);
            }
        }
        Ok(dst)
    }

    pub(crate) fn emit_json_decode_direct(&mut self, target: TypeId) -> Result<(), String> {
        let target_w = self
            .types
            .wasm_type(target)
            .ok_or("WasmGC: direct JSON target lacks wasm_type")?;
        // Params: 0 = bytes (ref $TY_BYTES), 1 = pos i32, 2 = end i32, 3 = loc i64
        let (bytes, pos, end, loc) = (0, 1, 2, 3);
        let b = self.local(ValType::I32);
        let str_start = self.local(ValType::I32);
        let str_end = self.local(ValType::I32);
        let is_neg = self.local(ValType::I32);
        let digits = self.local(ValType::I32);
        let acc = self.local(ValType::I64);

        self.jdec_skip_ws(bytes, pos, end, b);
        match self.mir.types[target.index()].constructor.clone() {
            T::Int | T::Bool | T::String => {
                let v = self.jdec_value_into_local(
                    target_w, target, bytes, pos, end, loc, b, str_start, str_end, is_neg, digits,
                    acc,
                )?;
                self.extend([I::LocalGet(v), I::LocalGet(pos)]);
            }
            T::Array => {
                let elem_ty = self.mir.types[target.index()].arguments[0];
                let arr_back = self.types.layouts[target.index()].backing_arr.unwrap();
                let back_null = ref_concrete(true, arr_back);
                let len = self.local(ValType::I32);
                let cap = self.local(ValType::I32);
                let buf = self.local(back_null);
                let tmp = self.local(back_null);

                self.jdec_expect_byte(target_w, bytes, pos, end, b'[');
                self.jdec_skip_ws(bytes, pos, end, b);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(end),
                    I::I32GeU,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([
                    I::End,
                    I::LocalGet(bytes),
                    I::LocalGet(pos),
                    I::ArrayGetU(TY_BYTES),
                    I::I32Const(b']' as i32),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::LocalGet(loc),
                    I::I32Const(0),
                    I::ArrayNewDefault(arr_back),
                    I::I32Const(0),
                    I::I32Const(0),
                    I::I32Const(0),
                    I::StructNew(target_w),
                    I::LocalGet(pos),
                    I::Return,
                    I::End,
                    I::I32Const(0),
                    I::LocalSet(len),
                    I::I32Const(8),
                    I::LocalTee(cap),
                    I::ArrayNewDefault(arr_back),
                    I::LocalSet(buf),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                ]);
                self.jdec_skip_ws(bytes, pos, end, b);
                let elem = self.jdec_value_into_local(
                    target_w, elem_ty, bytes, pos, end, loc, b, str_start, str_end, is_neg, digits,
                    acc,
                )?;
                self.extend([
                    I::LocalGet(len),
                    I::LocalGet(cap),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                    I::LocalGet(cap),
                    I::I32Const(1),
                    I::I32Shl,
                    I::LocalTee(cap),
                    I::ArrayNewDefault(arr_back),
                    I::LocalTee(tmp),
                    I::I32Const(0),
                    I::LocalGet(buf),
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::ArrayCopy {
                        array_type_index_dst: arr_back,
                        array_type_index_src: arr_back,
                    },
                    I::LocalGet(tmp),
                    I::LocalSet(buf),
                    I::End,
                    I::LocalGet(buf),
                    I::LocalGet(len),
                    I::LocalGet(elem),
                    I::ArraySet(arr_back),
                    I::LocalGet(len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(len),
                ]);
                self.jdec_skip_ws(bytes, pos, end, b);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(end),
                    I::I32GeU,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([
                    I::End,
                    I::LocalGet(bytes),
                    I::LocalGet(pos),
                    I::ArrayGetU(TY_BYTES),
                    I::LocalTee(b),
                    I::I32Const(b',' as i32),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::Br(1),
                    I::End,
                    I::LocalGet(b),
                    I::I32Const(b']' as i32),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([
                    I::End,
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::Br(1),
                    I::End,
                    I::End,
                    // Shrink to exact len
                    I::LocalGet(len),
                    I::LocalGet(cap),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                    I::LocalGet(len),
                    I::ArrayNewDefault(arr_back),
                    I::LocalTee(tmp),
                    I::I32Const(0),
                    I::LocalGet(buf),
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::ArrayCopy {
                        array_type_index_dst: arr_back,
                        array_type_index_src: arr_back,
                    },
                    I::LocalGet(tmp),
                    I::LocalSet(buf),
                    I::End,
                    I::LocalGet(loc),
                    I::LocalGet(buf),
                    I::RefAsNonNull,
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::LocalGet(len),
                    I::StructNew(target_w),
                    I::LocalGet(pos),
                ]);
            }
            T::Record(_) | T::Nominal(_) => {
                let lay = self.types.layouts[target.index()].clone();
                let rename = self.codec_attrs_flag(target, |a| a.rename_all);
                let ext_names = external_names(lay.field_names.clone(), rename)?;
                let n = lay.field_types.len();
                let all_mask: i32 = if n == 32 { -1 } else { (1i32 << n) - 1 };

                self.jdec_expect_byte(target_w, bytes, pos, end, b'{');
                if n == 0 {
                    self.jdec_skip_ws(bytes, pos, end, b);
                    self.jdec_expect_byte(target_w, bytes, pos, end, b'}');
                    self.extend([I::LocalGet(loc), I::StructNew(target_w), I::LocalGet(pos)]);
                    return Ok(());
                }

                let mut field_locals = Vec::with_capacity(n);
                for &ft in &lay.field_types {
                    field_locals.push(self.local_val(ft));
                }
                let seen_mask = self.local(ValType::I32);
                let matched = self.local(ValType::I32);
                let key_len = self.local(ValType::I32);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(seen_mask),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                ]);
                self.jdec_skip_ws(bytes, pos, end, b);
                self.jdec_scan_str(target_w, bytes, pos, end, b, str_start, str_end);
                self.extend([
                    I::LocalGet(str_end),
                    I::LocalGet(str_start),
                    I::I32Sub,
                    I::LocalSet(key_len),
                    I::I32Const(0),
                    I::LocalSet(matched),
                ]);

                for (fi, (ext, &ft)) in ext_names.iter().zip(&lay.field_types).enumerate() {
                    let bit = 1i32 << fi;
                    self.extend([
                        I::LocalGet(matched),
                        I::I32Eqz,
                        I::LocalGet(key_len),
                        I::I32Const(ext.len() as i32),
                        I::I32Eq,
                        I::I32And,
                        I::If(BlockType::Empty),
                        I::LocalGet(bytes),
                        I::LocalGet(str_start),
                        I::LocalGet(str_end),
                    ]);
                    self.emit_bytes_array(ext.as_bytes());
                    self.extend([
                        I::I32Const(0),
                        I::I32Const(ext.len() as i32),
                        I::Call(self.plan.fn_bytes_eq),
                        I::If(BlockType::Empty),
                        // Duplicate field check
                        I::LocalGet(seen_mask),
                        I::I32Const(bit),
                        I::I32And,
                        I::If(BlockType::Empty),
                    ]);
                    self.jdec_fallback(target_w);
                    self.extend([
                        I::End,
                        I::LocalGet(seen_mask),
                        I::I32Const(bit),
                        I::I32Or,
                        I::LocalSet(seen_mask),
                        I::I32Const(1),
                        I::LocalSet(matched),
                    ]);
                    self.jdec_skip_ws(bytes, pos, end, b);
                    self.jdec_expect_byte(target_w, bytes, pos, end, b':');
                    self.jdec_skip_ws(bytes, pos, end, b);
                    let fv = self.jdec_value_into_local(
                        target_w, ft, bytes, pos, end, loc, b, str_start, str_end, is_neg, digits,
                        acc,
                    )?;
                    self.push_local(fv);
                    self.extend([I::LocalSet(field_locals[fi]), I::End, I::End]);
                }

                // Unknown key => fallback
                self.extend([I::LocalGet(matched), I::I32Eqz, I::If(BlockType::Empty)]);
                self.jdec_fallback(target_w);
                self.emit(I::End);

                self.jdec_skip_ws(bytes, pos, end, b);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(end),
                    I::I32GeU,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([
                    I::End,
                    I::LocalGet(bytes),
                    I::LocalGet(pos),
                    I::ArrayGetU(TY_BYTES),
                    I::LocalTee(b),
                    I::I32Const(b',' as i32),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::Br(1),
                    I::End,
                    I::LocalGet(b),
                    I::I32Const(b'}' as i32),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([
                    I::End,
                    I::LocalGet(pos),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(pos),
                    I::Br(1),
                    I::End,
                    I::End,
                    // Missing field check
                    I::LocalGet(seen_mask),
                    I::I32Const(all_mask),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                self.jdec_fallback(target_w);
                self.extend([I::End, I::LocalGet(loc)]);
                for fl in field_locals {
                    self.push_local(fl);
                }
                self.extend([I::StructNew(target_w), I::LocalGet(pos)]);
            }
            _ => self.jdec_fallback(target_w),
        }
        Ok(())
    }

    /// Emits a fast prefix inside `std::json::decode@[T]` that invokes `direct_fn` directly
    /// on the input string bytes, falling through to the two-pass path on any non-simple JSON.
    pub(crate) fn emit_json_decode_fast_prefix(
        &mut self,
        target_ty: TypeId,
        res_ty: TypeId,
        direct_fn: u32,
    ) -> Result<(), String> {
        let text = 1u32; // param 1: (ref $TY_STR)
        let bytes = self.local(ref_concrete(true, TY_BYTES));
        let start = self.local(ValType::I32);
        let end = self.local(ValType::I32);
        let pos = self.local(ValType::I32);
        let b = self.local(ValType::I32);
        let loc = self.local(ValType::I64);
        let val = self.local_val(target_ty);

        self.push_local(text);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 1 });
        self.emit(I::LocalSet(bytes));
        self.push_local(text);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(text);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 3 });
        self.emit(I::LocalSet(end));
        self.push_local(text);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 0 },
            I::LocalTee(loc),
            I::I64Eqz,
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::LocalSet(loc), I::End]);

        self.extend([
            I::LocalGet(end),
            I::LocalGet(start),
            I::I32Sub,
            I::I32Const(MAX_FAST_BYTES),
            I::I32LeU,
            I::If(BlockType::Empty),
            I::LocalGet(bytes),
            I::RefAsNonNull,
            I::LocalGet(start),
            I::LocalGet(end),
            I::LocalGet(loc),
            I::Call(direct_fn),
            I::LocalSet(pos),
            I::LocalTee(val),
            I::RefIsNull,
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.jdec_skip_ws(bytes, pos, end, b);
        self.extend([I::LocalGet(pos), I::LocalGet(end), I::I32Eq, I::If(BlockType::Empty)]);
        let ok_v = self.enum_value(self.key.node, res_ty, 1, Some(val))?;
        self.dec_call_depth();
        self.push_local(ok_v);
        self.extend([I::Return, I::End, I::End, I::End]);
        Ok(())
    }
}
