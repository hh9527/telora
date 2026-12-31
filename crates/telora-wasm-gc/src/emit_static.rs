//! Compact type-driven binary encoding/decoding for compile-time `static` data in `PassiveData`,
//! plus `ArrayNewData` hoisting for large pure constant primitive array literals.
use crate::{
    emit::Emitter,
    types::{
        TY_BOOL, TY_BYTES, TY_BYTES_VAL, TY_FLOAT, TY_I32_ARR, TY_INT, TY_STR, TY_UNIT, TypeKind,
        TypeRegistry, ref_concrete,
    },
};
use std::collections::BTreeSet;
use telora_core::mir::{Mir, StaticValue, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

pub(crate) fn canonical_static_ty(mir: &Mir, mut ty: TypeId) -> TypeId {
    for _ in 0..mir.types.len() {
        if mir.types[ty.index()].constructor == T::Unchecked
            && let Some(&inner) = mir.types[ty.index()].arguments.first()
        {
            ty = inner;
        } else {
            break;
        }
    }
    ty
}

pub(crate) fn collect_static_decode_types(
    mir: &Mir,
    types: &TypeRegistry,
    ty: TypeId,
    out: &mut BTreeSet<TypeId>,
) {
    let ty = canonical_static_ty(mir, ty);
    let Some(info) = types.infos.get(ty.index()) else {
        return;
    };
    if matches!(
        info.kind,
        TypeKind::CompileTime | TypeKind::Function | TypeKind::Meta | TypeKind::Handle | TypeKind::Never | TypeKind::Test
    ) {
        return;
    }
    if !out.insert(ty) {
        return;
    }
    let lay = &types.layouts[ty.index()];
    match info.kind {
        TypeKind::Tuple | TypeKind::Newtype | TypeKind::Record => {
            for &ft in &lay.field_types {
                collect_static_decode_types(mir, types, ft, out);
            }
        }
        TypeKind::Enum | TypeKind::Option => {
            for pt in lay.variant_payloads.iter().flatten().copied() {
                collect_static_decode_types(mir, types, pt, out);
            }
        }
        TypeKind::Array => {
            if let Some(&elem) = mir.types[ty.index()].arguments.first() {
                collect_static_decode_types(mir, types, elem, out);
            }
        }
        TypeKind::Dict => {
            let args = &mir.types[ty.index()].arguments;
            if let Some(&k) = args.get(1) {
                collect_static_decode_types(mir, types, k, out);
            }
            if let Some(&v) = args.first() {
                collect_static_decode_types(mir, types, v, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn encode_static_value(
    mir: &Mir,
    types: &TypeRegistry,
    ty: TypeId,
    val: &StaticValue,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let ty = canonical_static_ty(mir, ty);
    let info = &types.infos[ty.index()];
    let lay = &types.layouts[ty.index()];
    match (info.kind, val) {
        (TypeKind::Int, StaticValue::Int(v)) => {
            out.extend_from_slice(&v.to_le_bytes());
            Ok(())
        }
        (TypeKind::Float, StaticValue::FloatBits(bits)) => {
            out.extend_from_slice(&bits.to_le_bytes());
            Ok(())
        }
        (TypeKind::Bool, StaticValue::Bool(b)) => {
            out.push(u8::from(*b));
            Ok(())
        }
        (TypeKind::Unit, StaticValue::Unit) => Ok(()),
        (TypeKind::String, StaticValue::String(s)) => {
            let len = u32::try_from(s.len()).map_err(|_| "static string exceeds u32 length")?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(s.as_bytes());
            Ok(())
        }
        (TypeKind::Bytes, StaticValue::Bytes(b)) => {
            let len = u32::try_from(b.len()).map_err(|_| "static bytes exceed u32 length")?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(b);
            Ok(())
        }
        (TypeKind::Tuple, StaticValue::Tuple(items))
        | (TypeKind::Record, StaticValue::Record(items)) => {
            if items.len() != lay.field_types.len() {
                return Err("static encode: field arity mismatch".into());
            }
            for (&ft, item) in lay.field_types.iter().zip(items) {
                encode_static_value(mir, types, ft, item, out)?;
            }
            Ok(())
        }
        (TypeKind::Newtype, StaticValue::Newtype(inner)) => {
            let ft = *lay
                .field_types
                .first()
                .ok_or("static encode: newtype missing inner type")?;
            encode_static_value(mir, types, ft, inner, out)
        }
        (TypeKind::Enum | TypeKind::Option, StaticValue::Enum { variant, payload }) => {
            let vidx = *variant as usize;
            let p_opt = *lay
                .variant_payloads
                .get(vidx)
                .ok_or("static encode: enum variant out of bounds")?;
            out.extend_from_slice(&variant.to_le_bytes());
            match (p_opt, payload) {
                (Some(pt), Some(pv)) => encode_static_value(mir, types, pt, pv, out),
                (None, None) => Ok(()),
                _ => Err("static encode: enum variant payload mismatch".into()),
            }
        }
        (TypeKind::Array, StaticValue::Array(items)) => {
            let elem = *mir.types[ty.index()]
                .arguments
                .first()
                .ok_or("static encode: array missing element type")?;
            let len = u32::try_from(items.len()).map_err(|_| "static array exceeds u32 length")?;
            out.extend_from_slice(&len.to_le_bytes());
            for item in items {
                encode_static_value(mir, types, elem, item, out)?;
            }
            Ok(())
        }
        (TypeKind::Dict, StaticValue::Dict(pairs)) => {
            let args = &mir.types[ty.index()].arguments;
            let val_ty = *args
                .first()
                .ok_or("static encode: dict missing value type")?;
            let key_ty = *args
                .get(1)
                .ok_or("static encode: dict missing key type")?;
            let len = u32::try_from(pairs.len()).map_err(|_| "static dict exceeds u32 length")?;
            out.extend_from_slice(&len.to_le_bytes());
            for (k, _) in pairs {
                encode_static_value(mir, types, key_ty, k, out)?;
            }
            for (_, v) in pairs {
                encode_static_value(mir, types, val_ty, v, out)?;
            }
            Ok(())
        }
        (kind, other) => Err(format!(
            "static encode: incompatible value {other:?} for type kind {kind:?}"
        )),
    }
}

impl Emitter<'_> {
    fn static_read_u8(&mut self, bytes_p: u32, cursor_p: u32) -> u32 {
        let pos = self.local(ValType::I32);
        let out = self.local(ValType::I32);
        self.extend([
            I::LocalGet(cursor_p),
            I::I32Const(0),
            I::ArrayGet(TY_I32_ARR),
            I::LocalTee(pos),
            I::I32Const(1),
            I::I32Add,
        ]);
        let next = self.local(ValType::I32);
        self.extend([
            I::LocalSet(next),
            I::LocalGet(cursor_p),
            I::I32Const(0),
            I::LocalGet(next),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(bytes_p),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(out),
        ]);
        out
    }

    fn static_read_u32(&mut self, bytes_p: u32, cursor_p: u32) -> u32 {
        let pos = self.local(ValType::I32);
        let out = self.local(ValType::I32);
        self.extend([
            I::LocalGet(cursor_p),
            I::I32Const(0),
            I::ArrayGet(TY_I32_ARR),
            I::LocalSet(pos),
            I::LocalGet(cursor_p),
            I::I32Const(0),
            I::LocalGet(pos),
            I::I32Const(4),
            I::I32Add,
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(bytes_p),
            I::LocalGet(pos),
            I::ArrayGetU(TY_BYTES),
            I::LocalGet(bytes_p),
            I::LocalGet(pos),
            I::I32Const(1),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(8),
            I::I32Shl,
            I::I32Or,
            I::LocalGet(bytes_p),
            I::LocalGet(pos),
            I::I32Const(2),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(16),
            I::I32Shl,
            I::I32Or,
            I::LocalGet(bytes_p),
            I::LocalGet(pos),
            I::I32Const(3),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(24),
            I::I32Shl,
            I::I32Or,
            I::LocalSet(out),
        ]);
        out
    }

    fn static_read_i64(&mut self, bytes_p: u32, cursor_p: u32) -> u32 {
        let lo = self.static_read_u32(bytes_p, cursor_p);
        let hi = self.static_read_u32(bytes_p, cursor_p);
        let out = self.local(ValType::I64);
        self.extend([
            I::LocalGet(lo),
            I::I64ExtendI32U,
            I::LocalGet(hi),
            I::I64ExtendI32U,
            I::I64Const(32),
            I::I64Shl,
            I::I64Or,
            I::LocalSet(out),
        ]);
        out
    }

    fn emit_static_decode_value(
        &mut self,
        ty: TypeId,
        bytes_p: u32,
        cursor_p: u32,
        loc_p: u32,
    ) -> Result<u32, String> {
        let ty = canonical_static_ty(self.mir, ty);
        match self.types.infos[ty.index()].kind {
            TypeKind::Int => {
                let v = self.static_read_i64(bytes_p, cursor_p);
                let out = self.local(ref_concrete(true, TY_INT));
                self.extend([
                    I::LocalGet(loc_p),
                    I::LocalGet(v),
                    I::StructNew(TY_INT),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            TypeKind::Float => {
                let bits = self.static_read_i64(bytes_p, cursor_p);
                let out = self.local(ref_concrete(true, TY_FLOAT));
                self.extend([
                    I::LocalGet(loc_p),
                    I::LocalGet(bits),
                    I::F64ReinterpretI64,
                    I::StructNew(TY_FLOAT),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            TypeKind::Bool => {
                let v = self.static_read_u8(bytes_p, cursor_p);
                let out = self.local(ref_concrete(true, TY_BOOL));
                self.extend([
                    I::LocalGet(loc_p),
                    I::LocalGet(v),
                    I::StructNew(TY_BOOL),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            _ => {
                let fn_idx = *self
                    .plan
                    .static_decoders
                    .get(&ty)
                    .ok_or_else(|| format!("WasmGC: missing StaticDecode function for {ty:?}"))?;
                let out = self.local_val(ty);
                self.push_local(bytes_p);
                self.push_local(cursor_p);
                self.extend([
                    I::LocalGet(loc_p),
                    I::Call(fn_idx),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
        }
    }

    pub(crate) fn emit_static_decode(&mut self, ty: TypeId) -> Result<u32, String> {
        let ty = canonical_static_ty(self.mir, ty);
        let bytes_p = 0u32;
        let cursor_p = 1u32;
        let loc_p = 2u32;
        let info = self.types.infos[ty.index()].clone();
        let lay = self.types.layouts[ty.index()].clone();
        match info.kind {
            TypeKind::Int | TypeKind::Float | TypeKind::Bool => {
                self.emit_static_decode_value(ty, bytes_p, cursor_p, loc_p)
            }
            TypeKind::Unit => {
                let out = self.local(ref_concrete(true, TY_UNIT));
                self.extend([
                    I::LocalGet(loc_p),
                    I::StructNew(TY_UNIT),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            TypeKind::String | TypeKind::Bytes => {
                let struct_ty = if info.kind == TypeKind::String {
                    TY_STR
                } else {
                    TY_BYTES_VAL
                };
                let len = self.static_read_u32(bytes_p, cursor_p);
                let pos = self.local(ValType::I32);
                let dst = self.local(ref_concrete(false, TY_BYTES));
                let out = self.local(ref_concrete(true, struct_ty));
                self.extend([
                    I::LocalGet(cursor_p),
                    I::I32Const(0),
                    I::ArrayGet(TY_I32_ARR),
                    I::LocalSet(pos),
                    I::LocalGet(cursor_p),
                    I::I32Const(0),
                    I::LocalGet(pos),
                    I::LocalGet(len),
                    I::I32Add,
                    I::ArraySet(TY_I32_ARR),
                    I::LocalGet(len),
                    I::ArrayNewDefault(TY_BYTES),
                    I::LocalSet(dst),
                ]);
                self.push_local(dst);
                self.emit(I::I32Const(0));
                self.push_local(bytes_p);
                self.extend([
                    I::LocalGet(pos),
                    I::LocalGet(len),
                    I::ArrayCopy {
                        array_type_index_dst: TY_BYTES,
                        array_type_index_src: TY_BYTES,
                    },
                    I::LocalGet(loc_p),
                ]);
                self.push_local(dst);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::StructNew(struct_ty),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            TypeKind::Tuple | TypeKind::Newtype | TypeKind::Record => {
                let w_idx = lay
                    .wasm_type
                    .ok_or("WasmGC: StaticDecode record missing wasm_type")?;
                let mut field_locals = Vec::with_capacity(lay.field_types.len());
                for &ft in &lay.field_types {
                    let ft_c = canonical_static_ty(self.mir, ft);
                    let fv = self.emit_static_decode_value(ft_c, bytes_p, cursor_p, loc_p)?;
                    field_locals.push((ft_c, fv));
                }
                let out = self.local(ref_concrete(true, w_idx));
                self.emit(I::LocalGet(loc_p));
                for (ft_c, fv) in field_locals {
                    let ft_w = self
                        .types
                        .wasm_type(ft_c)
                        .ok_or("WasmGC: StaticDecode field missing wasm_type")?;
                    self.extend([I::LocalGet(fv), I::RefCastNonNull(HeapType::Concrete(ft_w))]);
                }
                self.extend([I::StructNew(w_idx), I::LocalSet(out)]);
                Ok(out)
            }
            TypeKind::Enum | TypeKind::Option => {
                let base_w = lay
                    .wasm_type
                    .ok_or("WasmGC: StaticDecode enum missing wasm_type")?;
                let tag = self.static_read_u32(bytes_p, cursor_p);
                let out = self.local(ref_concrete(true, base_w));
                let variant_count = lay.variant_types.len();
                self.emit(I::Block(BlockType::Empty));
                for vidx in 0..variant_count {
                    let v_w = lay.variant_types[vidx];
                    self.extend([
                        I::LocalGet(tag),
                        I::I32Const(vidx as i32),
                        I::I32Eq,
                        I::If(BlockType::Empty),
                    ]);
                    if let Some(pt) = lay.variant_payloads[vidx] {
                        let pt_c = canonical_static_ty(self.mir, pt);
                        let pv = self.emit_static_decode_value(pt_c, bytes_p, cursor_p, loc_p)?;
                        let pt_w = self
                            .types
                            .wasm_type(pt_c)
                            .ok_or("WasmGC: StaticDecode payload missing wasm_type")?;
                        self.extend([
                            I::LocalGet(loc_p),
                            I::I32Const(vidx as i32),
                            I::LocalGet(pv),
                            I::RefCastNonNull(HeapType::Concrete(pt_w)),
                            I::StructNew(v_w),
                            I::LocalSet(out),
                        ]);
                    } else {
                        self.extend([
                            I::LocalGet(loc_p),
                            I::I32Const(vidx as i32),
                            I::StructNew(v_w),
                            I::LocalSet(out),
                        ]);
                    }
                    self.extend([I::Br(1), I::End]);
                }
                self.emit(I::Unreachable);
                self.emit(I::End);
                Ok(out)
            }
            TypeKind::Array => {
                let elem = canonical_static_ty(
                    self.mir,
                    *self.mir.types[ty.index()]
                        .arguments
                        .first()
                        .ok_or("WasmGC: StaticDecode array missing elem")?,
                );
                let arr_w = lay
                    .backing_arr
                    .ok_or("WasmGC: StaticDecode array missing backing_arr")?;
                let view_w = lay
                    .wasm_type
                    .ok_or("WasmGC: StaticDecode array missing wasm_type")?;
                let len = self.static_read_u32(bytes_p, cursor_p);
                let arr = self.local(ref_concrete(false, arr_w));
                let i = self.local(ValType::I32);
                let out = self.local(ref_concrete(true, view_w));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(arr_w),
                    I::LocalSet(arr),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                let ev = self.emit_static_decode_value(elem, bytes_p, cursor_p, loc_p)?;
                self.extend([
                    I::LocalGet(arr),
                    I::LocalGet(i),
                    I::LocalGet(ev),
                    I::ArraySet(arr_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::LocalGet(loc_p),
                ]);
                self.push_local(arr);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(len),
                    I::LocalGet(len),
                    I::StructNew(view_w),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            TypeKind::Dict => {
                let args = &self.mir.types[ty.index()].arguments;
                let val_ty = canonical_static_ty(
                    self.mir,
                    *args
                        .first()
                        .ok_or("WasmGC: StaticDecode dict missing value")?,
                );
                let key_ty = canonical_static_ty(
                    self.mir,
                    *args
                        .get(1)
                        .ok_or("WasmGC: StaticDecode dict missing key")?,
                );
                let k_w = lay
                    .backing_arr
                    .ok_or("WasmGC: StaticDecode dict missing backing_arr")?;
                let v_w = lay
                    .backing_val_arr
                    .ok_or("WasmGC: StaticDecode dict missing backing_val_arr")?;
                let dict_w = lay
                    .wasm_type
                    .ok_or("WasmGC: StaticDecode dict missing wasm_type")?;
                let len = self.static_read_u32(bytes_p, cursor_p);
                let k_arr = self.local(ref_concrete(false, k_w));
                let v_arr = self.local(ref_concrete(false, v_w));
                let i = self.local(ValType::I32);
                let out = self.local(ref_concrete(true, dict_w));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(k_w),
                    I::LocalSet(k_arr),
                    I::LocalGet(len),
                    I::ArrayNewDefault(v_w),
                    I::LocalSet(v_arr),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                let kv = self.emit_static_decode_value(key_ty, bytes_p, cursor_p, loc_p)?;
                self.extend([
                    I::LocalGet(k_arr),
                    I::LocalGet(i),
                    I::LocalGet(kv),
                    I::ArraySet(k_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                let vv = self.emit_static_decode_value(val_ty, bytes_p, cursor_p, loc_p)?;
                self.extend([
                    I::LocalGet(v_arr),
                    I::LocalGet(i),
                    I::LocalGet(vv),
                    I::ArraySet(v_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::LocalGet(loc_p),
                ]);
                self.push_local(k_arr);
                self.push_local(v_arr);
                self.extend([
                    I::LocalGet(len),
                    I::StructNew(dict_w),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            kind => Err(format!("WasmGC: StaticDecode unsupported type kind {kind:?}")),
        }
    }

    pub(crate) fn emit_static_binding_value(
        &mut self,
        node: telora_core::mir::HirId,
        ty: TypeId,
        val: &StaticValue,
    ) -> Result<u32, String> {
        let ty = canonical_static_ty(self.mir, ty);
        let mut encoded = Vec::new();
        encode_static_value(self.mir, self.types, ty, val, &mut encoded)?;
        let bytes_l = self.local(ref_concrete(false, TY_BYTES));
        let cursor_l = self.local(ref_concrete(false, TY_I32_ARR));
        let loc_l = self.local(ValType::I64);
        self.emit_bytes_array(&encoded);
        self.extend([
            I::LocalSet(bytes_l),
            I::I32Const(1),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(cursor_l),
        ]);
        self.push_node_loc(node)?;
        self.emit(I::LocalSet(loc_l));
        self.emit_static_decode_value(ty, bytes_l, cursor_l, loc_l)
    }

    /// Auto-hoists large pure constant primitive array literals (`Int`/`Float`/`Bool`, len > 64)
    /// into Wasm `PassiveData` + O(1) inline decode loop so V8 never compiles giant `ArrayNewFixed`.
    pub(crate) fn try_emit_const_primitive_array(
        &mut self,
        node: telora_core::mir::HirId,
        ty: TypeId,
        elem_ty: TypeId,
        view_w: u32,
        arr_w: u32,
        items: &[telora_core::mir::HirId],
    ) -> Result<Option<u32>, String> {
        use telora_core::mir::{HirKind, MemberSelection, Role};
        use telora_core::syntax::kinds::UnaryOperator as U;
        if items.len() <= 64 {
            return Ok(None);
        }
        let elem_kind = self.mir.types[elem_ty.index()].constructor.clone();
        let mut raw = Vec::new();
        match elem_kind {
            T::Int => {
                raw.reserve(items.len() * 8);
                for &it in items {
                    if self.mir.value_adjustments[it.index()].is_some() {
                        return Ok(None);
                    }
                    let v = match self.mir.hir[it.index()].kind {
                        HirKind::Int(v) => v,
                        HirKind::Unary(U::Negate) => {
                            let op = crate::plan::child(self.mir, it, Role::Operand)?;
                            if self.mir.value_adjustments[op.index()].is_some() {
                                return Ok(None);
                            }
                            match self.mir.hir[op.index()].kind {
                                HirKind::Int(v) => v.checked_neg().ok_or_else(|| {
                                    "WasmGC: negated int literal overflows i64".to_owned()
                                })?,
                                _ => return Ok(None),
                            }
                        }
                        _ => return Ok(None),
                    };
                    raw.extend_from_slice(&v.to_le_bytes());
                }
            }
            T::Float => {
                raw.reserve(items.len() * 8);
                for &it in items {
                    if self.mir.value_adjustments[it.index()].is_some() {
                        return Ok(None);
                    }
                    let v = match self.mir.hir[it.index()].kind {
                        HirKind::Float(v) => v,
                        HirKind::Unary(U::Negate) => {
                            let op = crate::plan::child(self.mir, it, Role::Operand)?;
                            if self.mir.value_adjustments[op.index()].is_some() {
                                return Ok(None);
                            }
                            match self.mir.hir[op.index()].kind {
                                HirKind::Float(v) => -v,
                                _ => return Ok(None),
                            }
                        }
                        _ => return Ok(None),
                    };
                    raw.extend_from_slice(&v.to_bits().to_le_bytes());
                }
            }
            T::Bool => {
                raw.reserve(items.len());
                for &it in items {
                    if self.mir.value_adjustments[it.index()].is_some() {
                        return Ok(None);
                    }
                    match crate::plan::enum_selection(self.mir, it) {
                        Some(MemberSelection::Boolean(b)) => raw.push(u8::from(b)),
                        _ => return Ok(None),
                    }
                }
            }
            _ => return Ok(None),
        }

        let len = items.len() as i32;
        let bytes_l = self.local(ref_concrete(false, TY_BYTES));
        let cursor_l = self.local(ref_concrete(false, TY_I32_ARR));
        let loc_l = self.local(ValType::I64);
        let arr_l = self.local(ref_concrete(false, arr_w));
        let i_l = self.local(ValType::I32);
        let out = self.local_val(ty);

        self.emit_bytes_array(&raw);
        self.extend([
            I::LocalSet(bytes_l),
            I::I32Const(1),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(cursor_l),
        ]);
        self.push_node_loc(node)?;
        self.extend([
            I::LocalSet(loc_l),
            I::I32Const(len),
            I::ArrayNewDefault(arr_w),
            I::LocalSet(arr_l),
            I::I32Const(0),
            I::LocalSet(i_l),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i_l),
            I::I32Const(len),
            I::I32GeU,
            I::BrIf(1),
        ]);
        let ev = self.emit_static_decode_value(elem_ty, bytes_l, cursor_l, loc_l)?;
        self.extend([
            I::LocalGet(arr_l),
            I::LocalGet(i_l),
            I::LocalGet(ev),
            I::ArraySet(arr_w),
            I::LocalGet(i_l),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i_l),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(loc_l),
        ]);
        self.push_local(arr_l);
        self.extend([
            I::I32Const(0),
            I::I32Const(len),
            I::I32Const(len),
            I::StructNew(view_w),
            I::LocalSet(out),
        ]);
        Ok(Some(out))
    }
}
