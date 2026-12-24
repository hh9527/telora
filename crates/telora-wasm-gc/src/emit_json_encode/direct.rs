//! Direct typed JSON encoder `Special::JsonEncodeDirect(TypeId)` (L2)
//! and call-site fusion matcher for `json::stringify(codec::encode(..))`.
use super::buffer::{INITIAL_JSON_BUF_CAP, extract_value_json_encode_types};
use crate::{
    codegen::GLOBAL_CALL_DEPTH,
    emit::Emitter,
    emit_codec::external_names,
    host_abi::*,
    plan::{Key, Plan, native_identity, symbol},
    types::{
        TY_BOOL, TY_BYTES, TY_FLOAT, TY_HANDLE, TY_INT, TY_JSON_BUF, TY_STR, TypeRegistry,
        ref_concrete,
    },
};
use std::collections::BTreeSet;
use telora_core::mir::{
    CodecAttrs, HirId, HirKind, Mir, ResolveState, Role, SymbolId, TypeConstructor as T, TypeId,
    TypeOperation,
};
use telora_host_core::json_text::quoted as json_quote;
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

pub(super) fn unwrap_type_apply(mir: &Mir, mut node: HirId) -> Option<HirId> {
    while matches!(mir.hir[node.index()].kind, HirKind::TypeApply) {
        node = mir.hir[node.index()]
            .children
            .iter()
            .find(|e| e.role == Role::Callee)
            .map(|e| e.node)?;
    }
    Some(node)
}

pub(super) fn canonical_symbol(mir: &Mir, mut sym: SymbolId) -> SymbolId {
    for _ in 0..mir.symbols.len() {
        match mir.symbols[sym.index()].resolution {
            ResolveState::Bound(next) if next != sym => sym = next,
            _ => break,
        }
    }
    sym
}

pub(super) fn resolve_module_def(mir: &Mir, key: Key, callee: HirId) -> Option<(SymbolId, HirId)> {
    let target = unwrap_type_apply(mir, callee)?;
    let raw_sym = if let Some(inst) = key.reference(mir, target) {
        mir.generic_instances[inst.index()].symbol
    } else if matches!(
        mir.hir[target.index()].kind,
        HirKind::Variable(_) | HirKind::Field | HirKind::MethodTarget
    ) {
        symbol(mir, target).ok()?
    } else {
        return None;
    };
    let sym = canonical_symbol(mir, raw_sym);
    let sdef = &mir.symbols[sym.index()];
    if sdef.module.is_none() {
        return None;
    }
    let decl = *sdef.declarations.last()?;
    Some((sym, decl))
}

/// Matches `std::json::stringify(std::codec::encode(x))` or
/// `std::json::stringify(std::codec::encode_with(Value.type, x))`.
/// Shared by `plan.rs` and `emit_opt.rs` so planning and codegen stay in lockstep.
pub(crate) fn match_fused_stringify_encode_arg(
    mir: &Mir,
    key: Key,
    custom_encode_types: &BTreeSet<TypeId>,
    call_node: HirId,
) -> Option<(HirId, TypeId)> {
    if !matches!(mir.hir[call_node.index()].kind, HirKind::Call) {
        return None;
    }
    let callee = mir.hir[call_node.index()]
        .children
        .iter()
        .find(|e| e.role == Role::Callee)
        .map(|e| e.node)?;
    let (_, outer_decl) = resolve_module_def(mir, key, callee)?;
    if native_identity(mir, outer_decl) != Some((17, "stringify")) {
        return None;
    }
    let args: Vec<HirId> = mir.hir[call_node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect();
    let [arg] = args.as_slice() else {
        return None;
    };
    if !matches!(mir.hir[arg.index()].kind, HirKind::Call) {
        return None;
    }
    let inner_callee = mir.hir[arg.index()]
        .children
        .iter()
        .find(|e| e.role == Role::Callee)
        .map(|e| e.node)?;
    let (inner_sym, inner_decl) = resolve_module_def(mir, key, inner_callee)?;
    let inner_def = &mir.symbols[inner_sym.index()];
    let inner_mod_id = inner_def
        .module
        .and_then(|m| mir.modules[m.index()].native.as_ref().map(|n| n.id))?;
    if inner_mod_id != 13 {
        return None;
    }
    let inner_args: Vec<HirId> = mir.hir[arg.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect();
    if native_identity(mir, inner_decl) == Some((13, "encode_with")) {
        let [_, val_arg] = inner_args.as_slice() else {
            return None;
        };
        let src_ty = key.effective_ty(mir, *val_arg).ok()?;
        Some((*val_arg, src_ty))
    } else if inner_def.name == "encode" {
        let [val_arg] = inner_args.as_slice() else {
            return None;
        };
        let src_ty = key.effective_ty(mir, *val_arg).ok()?;
        if custom_encode_types.contains(&src_ty) {
            return None;
        }
        Some((*val_arg, src_ty))
    } else {
        None
    }
}

fn codec_flag(mir: &Mir, ty: TypeId, select: fn(&CodecAttrs) -> bool) -> bool {
    match mir.types[ty.index()].constructor {
        T::Nominal(sym) => mir.codec_attrs.get(&sym).is_some_and(select),
        _ => false,
    }
}

fn is_newtype(mir: &Mir, ty: TypeId) -> bool {
    match mir.types[ty.index()].constructor {
        T::Nominal(sym) => mir
            .type_definitions
            .iter()
            .any(|d| d.symbol == sym && d.operation == TypeOperation::Newtype),
        _ => false,
    }
}

pub(crate) fn is_direct_json_encode_target(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    ty: TypeId,
    visited: &mut BTreeSet<TypeId>,
) -> bool {
    if !visited.insert(ty) {
        return true;
    }
    if Some(ty.index() as u32) == types.value_type {
        return extract_value_json_encode_types(types).is_some();
    }
    if plan.display_codecs.contains(&ty) {
        return plan.display_evidence.contains_key(&ty);
    }
    match &mir.types[ty.index()].constructor {
        T::Int | T::Float | T::Bool | T::String => true,
        T::Bytes | T::Function | T::Type | T::TypeOf | T::Never => false,
        T::Array | T::Option => mir.types[ty.index()]
            .arguments
            .first()
            .is_some_and(|&c| is_direct_json_encode_target(mir, plan, types, c, visited)),
        T::Dict => {
            let args = &mir.types[ty.index()].arguments;
            args.len() == 2
                && mir.types[args[1].index()].constructor == T::String
                && is_direct_json_encode_target(mir, plan, types, args[0], visited)
        }
        T::Tuple => types.layouts[ty.index()]
            .field_types
            .iter()
            .all(|&ft| is_direct_json_encode_target(mir, plan, types, ft, visited)),
        T::Result | T::FoldControl => {
            let lay = &types.layouts[ty.index()];
            external_names(lay.variant_names.clone(), false).is_ok()
                && lay
                    .variant_payloads
                    .iter()
                    .flatten()
                    .all(|&pt| is_direct_json_encode_target(mir, plan, types, pt, visited))
        }
        T::Nominal(_) | T::Record(_) => {
            let lay = &types.layouts[ty.index()];
            let rename = codec_flag(mir, ty, |a| a.rename_all);
            let untagged = codec_flag(mir, ty, |a| a.untagged);
            if !lay.variant_types.is_empty() {
                if untagged {
                    if rename || lay.variant_payloads.iter().filter(|p| p.is_none()).count() > 1 {
                        return false;
                    }
                } else if external_names(lay.variant_names.clone(), rename).is_err() {
                    return false;
                }
                lay.variant_payloads
                    .iter()
                    .flatten()
                    .all(|&pt| is_direct_json_encode_target(mir, plan, types, pt, visited))
            } else if is_newtype(mir, ty) {
                lay.field_types
                    .first()
                    .is_some_and(|&ft| is_direct_json_encode_target(mir, plan, types, ft, visited))
            } else {
                external_names(lay.field_names.clone(), rename).is_ok()
                    && lay
                        .field_types
                        .iter()
                        .all(|&ft| is_direct_json_encode_target(mir, plan, types, ft, visited))
            }
        }
        _ => false,
    }
}

pub(crate) fn collect_direct_json_encode_types(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    root: TypeId,
    is_root: bool,
    out: &mut BTreeSet<TypeId>,
) {
    if Some(root.index() as u32) == types.value_type || plan.display_codecs.contains(&root) {
        if is_root {
            out.insert(root);
        }
        return;
    }
    let kind = &mir.types[root.index()].constructor;
    if matches!(kind, T::Int | T::Float | T::Bool | T::String) {
        if is_root {
            out.insert(root);
        }
        return;
    }
    if !out.insert(root) {
        return;
    }
    match kind {
        T::Array | T::Option => {
            if let Some(&c) = mir.types[root.index()].arguments.first() {
                collect_direct_json_encode_types(mir, plan, types, c, false, out);
            }
        }
        T::Dict => {
            if let Some(&v) = mir.types[root.index()].arguments.first() {
                collect_direct_json_encode_types(mir, plan, types, v, false, out);
            }
        }
        T::Tuple => {
            for &ft in &types.layouts[root.index()].field_types {
                collect_direct_json_encode_types(mir, plan, types, ft, false, out);
            }
        }
        T::Result | T::FoldControl => {
            for &pt in types.layouts[root.index()].variant_payloads.iter().flatten() {
                collect_direct_json_encode_types(mir, plan, types, pt, false, out);
            }
        }
        T::Nominal(_) | T::Record(_) => {
            let lay = &types.layouts[root.index()];
            if !lay.variant_types.is_empty() {
                for &pt in lay.variant_payloads.iter().flatten() {
                    collect_direct_json_encode_types(mir, plan, types, pt, false, out);
                }
            } else {
                for &ft in &lay.field_types {
                    collect_direct_json_encode_types(mir, plan, types, ft, false, out);
                }
            }
        }
        _ => {}
    }
}

pub(super) fn pre_quoted_bytes(name: &str, prefix: u8, suffix: u8) -> Vec<u8> {
    let mut s = String::with_capacity(name.len() + 4);
    if prefix != 0 {
        s.push(prefix as char);
    }
    json_quote(&mut s, name).expect("infallible String write");
    if suffix != 0 {
        s.push(suffix as char);
    }
    s.into_bytes()
}

impl Emitter<'_> {
    #[inline]
    pub(crate) fn push_buf_nonnull(&mut self, buf_l: u32) {
        self.emit(I::LocalGet(buf_l));
        if self.param_types.get(buf_l as usize) != Some(&ref_concrete(false, TY_JSON_BUF)) {
            self.emit(I::RefAsNonNull);
        }
    }

    pub(crate) fn emit_json_write_static_bytes(&mut self, buf_l: u32, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ensure = self.plan.fn_json_buf_ensure.expect("fn_json_buf_ensure planned");
        if bytes.len() <= 8 {
            self.push_buf_nonnull(buf_l);
            self.extend([I::I32Const(bytes.len() as i32), I::Call(ensure)]);
            for (k, &b) in bytes.iter().enumerate() {
                self.push_buf_nonnull(buf_l);
                self.emit(I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
                self.push_buf_nonnull(buf_l);
                self.emit(I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
                if k > 0 {
                    self.extend([I::I32Const(k as i32), I::I32Add]);
                }
                self.extend([I::I32Const(i32::from(b)), I::ArraySet(TY_BYTES)]);
            }
            self.push_buf_nonnull(buf_l);
            self.push_buf_nonnull(buf_l);
            self.extend([
                I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
                I::I32Const(bytes.len() as i32),
                I::I32Add,
                I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            ]);
        } else {
            let write_raw = self.plan.fn_json_buf_write_raw.expect("fn_json_buf_write_raw planned");
            self.push_buf_nonnull(buf_l);
            self.emit_bytes_array(bytes);
            self.extend([I::I32Const(0), I::I32Const(bytes.len() as i32), I::Call(write_raw)]);
        }
    }

    pub(crate) fn emit_json_encode_child(
        &mut self,
        buf_l: u32,
        ty: TypeId,
        val_l: u32,
    ) -> Result<(), String> {
        let write_raw = self.plan.fn_json_buf_write_raw.expect("fn_json_buf_write_raw");
        let write_int = self.plan.fn_json_buf_write_int.expect("fn_json_buf_write_int");
        let write_str = self.plan.fn_json_buf_write_str.expect("fn_json_buf_write_str");

        if Some(ty.index() as u32) == self.types.value_type {
            let fn_val = self.plan.fn_json_stringify_val.expect("fn_json_stringify_val");
            self.push_buf_nonnull(buf_l);
            self.push_local(val_l);
            self.push_call_loc();
            self.extend([I::Call(fn_val), I::I32Eqz, I::If(BlockType::Empty)]);
            self.return_failure()?;
            self.emit(I::End);
            return Ok(());
        }
        match self.mir.types[ty.index()].constructor {
            T::Int => {
                self.push_buf_nonnull(buf_l);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::Call(write_int),
                ]);
            }
            T::Float => {
                let s = self.local(ref_concrete(true, TY_STR));
                let start_l = self.local(ValType::I32);
                self.push_local(val_l);
                self.emit(I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 });
                self.push_call_loc();
                self.extend([
                    I::Call(IMP_FLOAT_TO_STR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::LocalTee(s),
                    I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                    I::LocalSet(start_l),
                ]);
                self.push_buf_nonnull(buf_l);
                self.extend([
                    I::LocalGet(s),
                    I::StructGet { struct_type_index: TY_STR, field_index: 1 },
                    I::LocalGet(start_l),
                    I::LocalGet(s),
                    I::StructGet { struct_type_index: TY_STR, field_index: 3 },
                    I::LocalGet(start_l),
                    I::I32Sub,
                    I::Call(write_raw),
                ]);
            }
            T::Bool => {
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                    I::If(BlockType::Empty),
                ]);
                self.emit_json_write_static_bytes(buf_l, b"true");
                self.emit(I::Else);
                self.emit_json_write_static_bytes(buf_l, b"false");
                self.emit(I::End);
            }
            T::String => {
                self.push_buf_nonnull(buf_l);
                self.push_str_slice(val_l);
                self.emit(I::Call(write_str));
            }
            _ => {
                let fn_idx = *self
                    .plan
                    .json_direct_encoders
                    .get(&ty)
                    .ok_or_else(|| format!("WasmGC: missing direct JSON encoder for {ty:?}"))?;
                self.push_buf_nonnull(buf_l);
                self.push_local(val_l);
                self.push_call_loc();
                self.extend([I::Call(fn_idx), I::I32Eqz, I::If(BlockType::Empty)]);
                self.return_failure()?;
                self.emit(I::End);
            }
        }
        Ok(())
    }

    pub(crate) fn emit_json_encode_buf_call(
        &mut self,
        loc_node: HirId,
        val_l: u32,
        direct_fn: u32,
    ) -> Result<u32, String> {
        let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
        self.extend([
            I::I32Const(INITIAL_JSON_BUF_CAP),
            I::ArrayNewDefault(TY_BYTES),
            I::I32Const(0),
            I::StructNew(TY_JSON_BUF),
            I::LocalTee(buf_l),
            I::RefAsNonNull,
        ]);
        self.push_local(val_l);
        self.push_call_loc();
        self.extend([I::Call(direct_fn), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);

        let out = self.local(ref_concrete(true, TY_STR));
        self.push_node_loc(loc_node)?;
        self.extend([
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
            I::I32Const(0),
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_json_encode_fast_body(&mut self, direct_fn: u32) -> Result<(), String> {
        let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
        self.extend([
            I::I32Const(INITIAL_JSON_BUF_CAP),
            I::ArrayNewDefault(TY_BYTES),
            I::I32Const(0),
            I::StructNew(TY_JSON_BUF),
            I::LocalTee(buf_l),
            I::RefAsNonNull,
        ]);
        self.push_local(1);
        self.push_call_loc();
        self.extend([I::Call(direct_fn), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);

        let out = self.local(ref_concrete(true, TY_STR));
        self.push_call_loc();
        self.extend([
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
            I::I32Const(0),
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        self.dec_call_depth();
        self.push_local(out);
        Ok(())
    }

    pub(crate) fn emit_json_stringify_value_call(&mut self, val_param: u32) -> Result<u32, String> {
        let fn_val = self
            .plan
            .fn_json_stringify_val
            .expect("fn_json_stringify_val planned");
        let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
        self.extend([
            I::I32Const(INITIAL_JSON_BUF_CAP),
            I::ArrayNewDefault(TY_BYTES),
            I::I32Const(0),
            I::StructNew(TY_JSON_BUF),
            I::LocalTee(buf_l),
            I::RefAsNonNull,
        ]);
        self.push_local(val_param);
        self.push_call_loc();
        self.extend([I::Call(fn_val), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);

        let out = self.local(ref_concrete(true, TY_STR));
        self.push_call_loc();
        self.extend([
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
            I::I32Const(0),
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_json_encode_direct(&mut self, source: TypeId) -> Result<(), String> {
        // Params: 0 = buf (ref $TY_JSON_BUF), 1 = val (ref $source), 2 = call_loc (i64)
        let (buf_l, val_l) = (0u32, 1u32);
        self.extend([
            I::GlobalGet(GLOBAL_CALL_DEPTH),
            I::I32Const(1),
            I::I32Add,
            I::GlobalSet(GLOBAL_CALL_DEPTH),
            I::GlobalGet(GLOBAL_CALL_DEPTH),
            I::I32Const(512),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::I32Const(ERROR_CALL_DEPTH), I::Call(IMP_FAIL_CODE)]);
        self.return_failure()?;
        self.emit(I::End);

        if Some(source.index() as u32) == self.types.value_type {
            self.emit_json_encode_child(buf_l, source, val_l)?;
            self.dec_call_depth();
            self.emit(I::I32Const(1));
            return Ok(());
        }
        if self.plan.display_codecs.contains(&source) {
            let txt = self.emit_display_text(source, val_l)?;
            let write_str = self.plan.fn_json_buf_write_str.expect("fn_json_buf_write_str");
            self.emit(I::LocalGet(buf_l));
            self.push_str_slice(txt);
            self.emit(I::Call(write_str));
            self.dec_call_depth();
            self.emit(I::I32Const(1));
            return Ok(());
        }

        let kind = self.mir.types[source.index()].constructor.clone();
        match kind {
            T::Int | T::Float | T::Bool | T::String => {
                self.emit_json_encode_child(buf_l, source, val_l)?;
            }
            T::Option => {
                let inner = self.mir.types[source.index()].arguments[0];
                let base_w = self.types.wasm_type(source).unwrap();
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: base_w, field_index: 1 },
                    I::If(BlockType::Empty),
                ]);
                let p = self.enum_payload(source, 1, val_l)?;
                self.emit_json_encode_child(buf_l, inner, p)?;
                self.emit(I::Else);
                self.emit_json_write_static_bytes(buf_l, b"null");
                self.emit(I::End);
            }
            T::Array => {
                let elem_ty = self.mir.types[source.index()].arguments[0];
                let s_view = self.types.wasm_type(source).unwrap();
                let s_back = self.types.layouts[source.index()].backing_arr.unwrap();
                let back_l = self.local(ref_concrete(true, s_back));
                let i = self.local(ValType::I32);
                let end = self.local(ValType::I32);
                let item = self.local_val(elem_ty);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_view, field_index: 1 },
                    I::LocalSet(back_l),
                ]);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_view, field_index: 2 },
                    I::LocalSet(i),
                ]);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_view, field_index: 3 },
                    I::LocalSet(end),
                ]);
                self.emit_json_write_static_bytes(buf_l, b"[");
                self.extend([
                    I::LocalGet(i),
                    I::LocalGet(end),
                    I::I32LtU,
                    I::If(BlockType::Empty),
                    I::LocalGet(back_l),
                    I::LocalGet(i),
                    I::ArrayGet(s_back),
                    I::RefAsNonNull,
                    I::LocalSet(item),
                ]);
                self.emit_json_encode_child(buf_l, elem_ty, item)?;
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(end),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.emit_json_write_static_bytes(buf_l, b",");
                self.extend([
                    I::LocalGet(back_l),
                    I::LocalGet(i),
                    I::ArrayGet(s_back),
                    I::RefAsNonNull,
                    I::LocalSet(item),
                ]);
                self.emit_json_encode_child(buf_l, elem_ty, item)?;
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
                self.emit_json_write_static_bytes(buf_l, b"]");
            }
            T::Tuple => {
                let ftypes = self.types.layouts[source.index()].field_types.clone();
                if ftypes.is_empty() {
                    // Unit () encodes as [] in Telora codecs.
                    self.emit_json_write_static_bytes(buf_l, b"[]");
                } else {
                    let w_src = self.types.wasm_type(source).unwrap();
                    self.emit_json_write_static_bytes(buf_l, b"[");
                    for (idx, fty) in ftypes.into_iter().enumerate() {
                        if idx > 0 {
                            self.emit_json_write_static_bytes(buf_l, b",");
                        }
                        let fl = self.local_val(fty);
                        self.push_local(val_l);
                        self.extend([
                            I::StructGet { struct_type_index: w_src, field_index: idx as u32 + 1 },
                            I::LocalSet(fl),
                        ]);
                        self.emit_json_encode_child(buf_l, fty, fl)?;
                    }
                    self.emit_json_write_static_bytes(buf_l, b"]");
                }
            }
            T::Dict => {
                let elem_ty = self.mir.types[source.index()].arguments[0];
                let s_dict = self.types.wasm_type(source).unwrap();
                let s_karr = self.types.layouts[source.index()].backing_arr.unwrap();
                let s_varr = self.types.layouts[source.index()].backing_val_arr.unwrap();
                let kback = self.local(ref_concrete(true, s_karr));
                let vback = self.local(ref_concrete(true, s_varr));
                let len = self.local(ValType::I32);
                let i = self.local(ValType::I32);
                let kl = self.local(ref_concrete(true, TY_STR));
                let vl = self.local_val(elem_ty);
                let write_str = self.plan.fn_json_buf_write_str.expect("fn_json_buf_write_str");

                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_dict, field_index: 1 },
                    I::LocalSet(kback),
                ]);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_dict, field_index: 2 },
                    I::LocalSet(vback),
                ]);
                self.push_local(val_l);
                self.extend([
                    I::StructGet { struct_type_index: s_dict, field_index: 3 },
                    I::LocalSet(len),
                ]);
                self.emit_json_write_static_bytes(buf_l, b"{");
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::LocalGet(i),
                    I::If(BlockType::Empty),
                ]);
                self.emit_json_write_static_bytes(buf_l, b",");
                self.extend([
                    I::End,
                    I::LocalGet(kback),
                    I::LocalGet(i),
                    I::ArrayGet(s_karr),
                    I::RefAsNonNull,
                    I::LocalSet(kl),
                    I::LocalGet(buf_l),
                ]);
                self.push_str_slice(kl);
                self.emit(I::Call(write_str));
                self.emit_json_write_static_bytes(buf_l, b":");
                self.extend([
                    I::LocalGet(vback),
                    I::LocalGet(i),
                    I::ArrayGet(s_varr),
                    I::RefAsNonNull,
                    I::LocalSet(vl),
                ]);
                self.emit_json_encode_child(buf_l, elem_ty, vl)?;
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                self.emit_json_write_static_bytes(buf_l, b"}");
            }
            T::Result | T::FoldControl => {
                self.emit_json_encode_enum(buf_l, source, val_l, false, false)?;
            }
            T::Nominal(_) | T::Record(_) => {
                let rename = codec_flag(self.mir, source, |a| a.rename_all);
                let untagged = codec_flag(self.mir, source, |a| a.untagged);
                let has_variants = !self.types.layouts[source.index()].variant_types.is_empty();
                if has_variants {
                    self.emit_json_encode_enum(buf_l, source, val_l, rename, untagged)?;
                } else if is_newtype(self.mir, source) {
                    let inner = self.types.layouts[source.index()].field_types[0];
                    let w_src = self.types.wasm_type(source).unwrap();
                    let p = self.local_val(inner);
                    self.push_local(val_l);
                    self.extend([
                        I::StructGet { struct_type_index: w_src, field_index: 1 },
                        I::LocalSet(p),
                    ]);
                    self.emit_json_encode_child(buf_l, inner, p)?;
                } else {
                    self.emit_json_encode_record(buf_l, source, val_l, rename)?;
                }
            }
            other => {
                return Err(format!("WasmGC: direct JSON encode unsupported for {other:?}"));
            }
        }
        self.dec_call_depth();
        self.emit(I::I32Const(1));
        Ok(())
    }

    fn emit_json_encode_record(
        &mut self,
        buf_l: u32,
        source: TypeId,
        val_l: u32,
        rename: bool,
    ) -> Result<(), String> {
        let lay = &self.types.layouts[source.index()];
        let w_src = lay.wasm_type.unwrap();
        let raw_names = lay.field_names.clone();
        let ftypes = lay.field_types.clone();
        let ext_names = external_names(raw_names, rename)?;
        if ext_names.is_empty() {
            self.emit_json_write_static_bytes(buf_l, b"{}");
            return Ok(());
        }
        let mut entries: Vec<(String, usize, TypeId)> = ext_names
            .into_iter()
            .enumerate()
            .map(|(i, n)| (n, i, ftypes[i]))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        for (pos, (ext_name, field_i, fty)) in entries.into_iter().enumerate() {
            let prefix = pre_quoted_bytes(&ext_name, if pos == 0 { b'{' } else { b',' }, b':');
            self.emit_json_write_static_bytes(buf_l, &prefix);
            let fl = self.local_val(fty);
            self.push_local(val_l);
            self.extend([
                I::StructGet { struct_type_index: w_src, field_index: field_i as u32 + 1 },
                I::LocalSet(fl),
            ]);
            self.emit_json_encode_child(buf_l, fty, fl)?;
        }
        self.emit_json_write_static_bytes(buf_l, b"}");
        Ok(())
    }

    fn emit_json_encode_enum(
        &mut self,
        buf_l: u32,
        source: TypeId,
        val_l: u32,
        rename: bool,
        untagged: bool,
    ) -> Result<(), String> {
        let lay = self.types.layouts[source.index()].clone();
        let names = external_names(lay.variant_names.clone(), rename)?;
        let base_w = lay.wasm_type.unwrap();
        let tag = self.local(ValType::I32);
        self.push_local(val_l);
        self.extend([
            I::StructGet { struct_type_index: base_w, field_index: 1 },
            I::LocalSet(tag),
        ]);
        for (idx, p_opt) in lay.variant_payloads.iter().enumerate() {
            self.extend([
                I::LocalGet(tag),
                I::I32Const(idx as i32),
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            if untagged {
                if let Some(pty) = p_opt {
                    let p = self.enum_payload(source, idx as u32, val_l)?;
                    self.emit_json_encode_child(buf_l, *pty, p)?;
                } else {
                    self.emit_json_write_static_bytes(buf_l, b"null");
                }
            } else if let Some(pty) = p_opt {
                let prefix = pre_quoted_bytes(&names[idx], b'{', b':');
                self.emit_json_write_static_bytes(buf_l, &prefix);
                let p = self.enum_payload(source, idx as u32, val_l)?;
                self.emit_json_encode_child(buf_l, *pty, p)?;
                self.emit_json_write_static_bytes(buf_l, b"}");
            } else {
                let lit = pre_quoted_bytes(&names[idx], 0, 0);
                self.emit_json_write_static_bytes(buf_l, &lit);
            }
            self.emit(I::End);
        }
        Ok(())
    }

    fn emit_display_text(&mut self, source: TypeId, input: u32) -> Result<u32, String> {
        let ev = &self.mir.evidence[*self
            .plan
            .display_evidence
            .get(&source)
            .ok_or("WasmGC: Display evidence missing")?];
        let implementation = ev.implementation.ok_or("WasmGC: Display impl missing")?;
        let key = if let Some(inst) = ev.instance {
            self.plan.instances.get(&inst)
        } else {
            self.plan.globals.get(&implementation)
        }
        .copied()
        .ok_or("WasmGC: Display impl not in sealed plan")?;
        let owner = key.ty(self.mir, key.node)?;
        let owner_lay = &self.types.layouts[owner.index()];
        let f_idx = owner_lay
            .field_names
            .iter()
            .position(|n| n == "fmt")
            .ok_or("WasmGC: Display lacks fmt method")?;
        let fmt_fn_ty = owner_lay.field_types[f_idx];
        let owner_w = owner_lay.wasm_type.unwrap();

        let rec = self.call_demand(key)?;
        let cb = self.local_val(fmt_fn_ty);
        self.push_local(rec);
        self.extend([
            I::StructGet { struct_type_index: owner_w, field_index: f_idx as u32 + 1 },
            I::LocalSet(cb),
        ]);
        let h0 = self.local(ValType::I32);
        self.extend([I::Call(IMP_FMT_EMPTY), I::LocalSet(h0)]);
        let fmt_arg = self.scalar_handle_from(self.key.node, h0)?;
        let formatted = self.invoke_closure(self.key.node, cb, &[input, fmt_arg], fmt_fn_ty)?;
        let h1 = self.local(ValType::I32);
        self.push_local(formatted);
        self.extend([
            I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
            I::LocalSet(h1),
        ]);
        self.emit(I::LocalGet(h1));
        self.push_call_loc();
        self.emit(I::Call(IMP_FMT_RENDER));
        Ok(self.make_str_from_cast())
    }
}
