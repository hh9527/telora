//! Pure-WasmGC growable JSON byte-buffer writer, compact `json::stringify(Value)` (L1),
//! and direct typed JSON encoder `Special::JsonEncodeDirect(TypeId)` (L2, skipping `Value`).
use crate::{
    codegen::GLOBAL_CALL_DEPTH,
    emit::Emitter,
    emit_codec::external_names,
    host_abi::*,
    plan::{Key, Plan, native_identity, symbol},
    runtime_helpers::InternalHelper,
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
use wasm_encoder::{BlockType, Function, HeapType, Instruction as I, ValType};

const INITIAL_JSON_BUF_CAP: i32 = 128;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueJsonEncodeTypes {
    pub val_w: u32,
    pub tag_none: i32,
    pub tag_true: i32,
    pub tag_false: i32,
    pub tag_int: i32,
    pub v_int: u32,
    pub tag_float: i32,
    pub v_float: u32,
    pub tag_string: i32,
    pub v_string: u32,
    pub tag_array: i32,
    pub v_array: u32,
    pub arr_view: u32,
    pub arr_back: u32,
    pub tag_object: i32,
    pub v_object: u32,
    pub dict_w: u32,
    pub dict_k_back: u32,
    pub dict_v_back: u32,
    pub tag_bytes: i32,
    pub tag_local_date: i32,
    pub tag_local_time: i32,
    pub tag_local_date_time: i32,
    pub tag_offset_date_time: i32,
}

pub(crate) fn extract_value_json_encode_types(types: &TypeRegistry) -> Option<ValueJsonEncodeTypes> {
    let vty = types.value_type?;
    let lay = types.layouts.get(vty as usize)?;
    let val_w = lay.wasm_type?;
    let find_var = |name: &str| -> Option<(i32, u32)> {
        let idx = lay.variant_names.iter().position(|n| n == name)?;
        Some((idx as i32, *lay.variant_types.get(idx)?))
    };
    let (tag_none, _) = find_var("None")?;
    let (tag_true, _) = find_var("True")?;
    let (tag_false, _) = find_var("False")?;
    let (tag_int, v_int) = find_var("Int")?;
    let (tag_float, v_float) = find_var("Float")?;
    let (tag_string, v_string) = find_var("String")?;
    let (tag_array, v_array) = find_var("Array")?;
    let (tag_object, v_object) = find_var("Object")?;
    let (tag_bytes, _) = find_var("Bytes")?;
    let (tag_local_date, _) = find_var("LocalDate")?;
    let (tag_local_time, _) = find_var("LocalTime")?;
    let (tag_local_date_time, _) = find_var("LocalDateTime")?;
    let (tag_offset_date_time, _) = find_var("OffsetDateTime")?;

    let arr_ty = lay.variant_payloads.get(tag_array as usize).copied().flatten()?;
    let arr_lay = types.layouts.get(arr_ty.index())?;
    let arr_view = arr_lay.wasm_type?;
    let arr_back = arr_lay.backing_arr?;

    let obj_ty = lay.variant_payloads.get(tag_object as usize).copied().flatten()?;
    let obj_lay = types.layouts.get(obj_ty.index())?;
    let dict_w = obj_lay.wasm_type?;
    let dict_k_back = obj_lay.backing_arr?;
    let dict_v_back = obj_lay.backing_val_arr?;

    Some(ValueJsonEncodeTypes {
        val_w,
        tag_none,
        tag_true,
        tag_false,
        tag_int,
        v_int,
        tag_float,
        v_float,
        tag_string,
        v_string,
        tag_array,
        v_array,
        arr_view,
        arr_back,
        tag_object,
        v_object,
        dict_w,
        dict_k_back,
        dict_v_back,
        tag_bytes,
        tag_local_date,
        tag_local_time,
        tag_local_date_time,
        tag_offset_date_time,
    })
}

/// Returns `[buf_ensure, buf_write_raw, buf_write_int, buf_write_str]` matching `Plan`.
pub(crate) fn build_json_buf_helpers(
    types: &mut TypeRegistry,
    fn_int_dec_len: u32,
    fn_write_int_bytes: u32,
    fn_buf_ensure: u32,
    fn_buf_write_raw: u32,
) -> [InternalHelper; 4] {
    [
        build_buf_ensure(types),
        build_buf_write_raw(types, fn_buf_ensure),
        build_buf_write_int(types, fn_int_dec_len, fn_write_int_bytes, fn_buf_ensure),
        build_buf_write_str(types, fn_buf_ensure, fn_buf_write_raw),
    ]
}

fn emit_write_fixed_bytes_fn(f: &mut Function, buf_l: u32, fn_buf_ensure: u32, bytes: &[u8]) {
    let arr_field = 0;
    let len_field = 1;
    let n = bytes.len() as i32;
    f.instruction(&I::LocalGet(buf_l));
    f.instruction(&I::I32Const(n));
    f.instruction(&I::Call(fn_buf_ensure));
    for (k, &b) in bytes.iter().enumerate() {
        f.instruction(&I::LocalGet(buf_l));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: arr_field });
        f.instruction(&I::LocalGet(buf_l));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: len_field });
        if k > 0 {
            f.instruction(&I::I32Const(k as i32));
            f.instruction(&I::I32Add);
        }
        f.instruction(&I::I32Const(i32::from(b)));
        f.instruction(&I::ArraySet(TY_BYTES));
    }
    f.instruction(&I::LocalGet(buf_l));
    f.instruction(&I::LocalGet(buf_l));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: len_field });
    f.instruction(&I::I32Const(n));
    f.instruction(&I::I32Add);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: len_field });
}

fn emit_write_single_byte_fn(f: &mut Function, buf_l: u32, fn_buf_ensure: u32, byte: u8) {
    emit_write_fixed_bytes_fn(f, buf_l, fn_buf_ensure, &[byte]);
}

// (buf: (ref $TY_JSON_BUF), extra: i32) -> ()
fn build_buf_ensure(types: &mut TypeRegistry) -> InternalHelper {
    let buf_ref = ref_concrete(false, TY_JSON_BUF);
    let ty_idx = types.alloc_fn_type(vec![buf_ref, ValType::I32], vec![]);
    // Locals: 2: arr, 3: new_arr, 4: len, 5: need, 6: cap
    let mut f = Function::new([
        (2, ref_concrete(true, TY_BYTES)),
        (3, ValType::I32),
    ]);
    let (buf, extra, arr, new_arr, len, need, cap) = (0, 1, 2, 3, 4, 5, 6);

    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::LocalTee(len));
    f.instruction(&I::LocalGet(extra));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(need));
    // Guard against i32 addition wrap-around.
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::Unreachable);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::LocalTee(arr));
    f.instruction(&I::ArrayLen);
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::LocalGet(need));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // cap = max(cap * 2, need, 64)
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Shl);
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::LocalGet(need));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(need));
    f.instruction(&I::LocalSet(cap));
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Const(64));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(64));
    f.instruction(&I::LocalSet(cap));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::LocalTee(new_arr));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(arr));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: TY_BYTES,
        array_type_index_src: TY_BYTES,
    });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(new_arr));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (buf: (ref $TY_JSON_BUF), src: (ref $TY_BYTES), start: i32, len: i32) -> ()
fn build_buf_write_raw(types: &mut TypeRegistry, fn_buf_ensure: u32) -> InternalHelper {
    let buf_ref = ref_concrete(false, TY_JSON_BUF);
    let b_ref = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![buf_ref, b_ref, ValType::I32, ValType::I32], vec![]);
    let mut f = Function::new([(1, ValType::I32)]);
    let (buf, src, start, len, cur) = (0, 1, 2, 3, 4);

    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::Call(fn_buf_ensure));

    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::LocalTee(cur));
    f.instruction(&I::LocalGet(src));
    f.instruction(&I::LocalGet(start));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: TY_BYTES,
        array_type_index_src: TY_BYTES,
    });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(cur));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Add);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (buf: (ref $TY_JSON_BUF), val: i64) -> ()
fn build_buf_write_int(
    types: &mut TypeRegistry,
    fn_int_dec_len: u32,
    fn_write_int_bytes: u32,
    fn_buf_ensure: u32,
) -> InternalHelper {
    let buf_ref = ref_concrete(false, TY_JSON_BUF);
    let ty_idx = types.alloc_fn_type(vec![buf_ref, ValType::I64], vec![]);
    let mut f = Function::new([(2, ValType::I32)]);
    let (buf, val, n, cur) = (0, 1, 2, 3);

    f.instruction(&I::LocalGet(val));
    f.instruction(&I::Call(fn_int_dec_len));
    f.instruction(&I::LocalSet(n));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(n));
    f.instruction(&I::Call(fn_buf_ensure));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::LocalTee(cur));
    f.instruction(&I::LocalGet(n));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::Call(fn_write_int_bytes));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(cur));
    f.instruction(&I::LocalGet(n));
    f.instruction(&I::I32Add);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (buf: (ref $TY_JSON_BUF), src: (ref $TY_BYTES), start: i32, end: i32) -> ()
// Exact byte-for-byte parity with `telora_host_core::json_text::quoted`.
fn build_buf_write_str(
    types: &mut TypeRegistry,
    fn_buf_ensure: u32,
    fn_buf_write_raw: u32,
) -> InternalHelper {
    let buf_ref = ref_concrete(false, TY_JSON_BUF);
    let b_ref = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![buf_ref, b_ref, ValType::I32, ValType::I32], vec![]);
    // Locals: 4: i, 5: run, 6: b, 7: esc, 8: hi, 9: lo
    let mut f = Function::new([(6, ValType::I32)]);
    let (buf, src, start, end, i, run, b, esc, hi, lo) = (0, 1, 2, 3, 4, 5, 6, 7, 8, 9);

    // Pre-reserve exact unescaped size + 2 quotes.
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(start));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::Call(fn_buf_ensure));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b'"');

    f.instruction(&I::LocalGet(start));
    f.instruction(&I::LocalTee(i));
    f.instruction(&I::LocalSet(run));

    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(src));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));

    // Fast path: b >= 0x20 && b != '"' && b != '\\' (non-ASCII UTF-8 bytes pass straight through).
    f.instruction(&I::I32Const(0x20));
    f.instruction(&I::I32GeU);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'"' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::I32And);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'\\' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::I32And);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);

    // Flush unescaped prefix [run..i).
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(src));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::I32Sub);
    f.instruction(&I::Call(fn_buf_write_raw));
    f.instruction(&I::End);

    // Determine 2-byte escape char (0 means \u00xx).
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(esc));
    let mut set_esc = |byte: u8, ch: u8| {
        f.instruction(&I::LocalGet(b));
        f.instruction(&I::I32Const(i32::from(byte)));
        f.instruction(&I::I32Eq);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(i32::from(ch)));
        f.instruction(&I::LocalSet(esc));
        f.instruction(&I::End);
    };
    set_esc(b'"', b'"');
    set_esc(b'\\', b'\\');
    set_esc(b'\n', b'n');
    set_esc(b'\r', b'r');
    set_esc(b'\t', b't');
    set_esc(8, b'b');
    set_esc(12, b'f');

    f.instruction(&I::LocalGet(esc));
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::I32Const(2));
    f.instruction(&I::Call(fn_buf_ensure));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::I32Const(b'\\' as i32));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(esc));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::I32Const(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::Else);
    // \u00xx lowercase hex
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(4));
    f.instruction(&I::I32ShrU);
    f.instruction(&I::LocalTee(hi));
    f.instruction(&I::I32Const(10));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Result(ValType::I32)));
    f.instruction(&I::LocalGet(hi));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Add);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(hi));
    f.instruction(&I::I32Const(b'a' as i32 - 10));
    f.instruction(&I::I32Add);
    f.instruction(&I::End);
    f.instruction(&I::LocalSet(hi));

    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(0x0f));
    f.instruction(&I::I32And);
    f.instruction(&I::LocalTee(lo));
    f.instruction(&I::I32Const(10));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Result(ValType::I32)));
    f.instruction(&I::LocalGet(lo));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Add);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(lo));
    f.instruction(&I::I32Const(b'a' as i32 - 10));
    f.instruction(&I::I32Add);
    f.instruction(&I::End);
    f.instruction(&I::LocalSet(lo));

    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::I32Const(6));
    f.instruction(&I::Call(fn_buf_ensure));
    for (k, ch) in [b'\\', b'u', b'0', b'0'].into_iter().enumerate() {
        f.instruction(&I::LocalGet(buf));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
        f.instruction(&I::LocalGet(buf));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
        if k > 0 {
            f.instruction(&I::I32Const(k as i32));
            f.instruction(&I::I32Add);
        }
        f.instruction(&I::I32Const(i32::from(ch)));
        f.instruction(&I::ArraySet(TY_BYTES));
    }
    for (k, l) in [(4i32, hi), (5i32, lo)] {
        f.instruction(&I::LocalGet(buf));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 });
        f.instruction(&I::LocalGet(buf));
        f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
        f.instruction(&I::I32Const(k));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(l));
        f.instruction(&I::ArraySet(TY_BYTES));
    }
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::I32Const(6));
    f.instruction(&I::I32Add);
    f.instruction(&I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 });
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(i));
    f.instruction(&I::LocalSet(run));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    // Flush trailing [run..end).
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(src));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(run));
    f.instruction(&I::I32Sub);
    f.instruction(&I::Call(fn_buf_write_raw));
    f.instruction(&I::End);

    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b'"');
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

fn emit_fail_msg_fn(f: &mut Function, loc_l: u32, msg: &[u8]) {
    f.instruction(&I::LocalGet(loc_l));
    for &b in msg {
        f.instruction(&I::I32Const(i32::from(b)));
    }
    f.instruction(&I::ArrayNewFixed {
        array_type_index: TY_BYTES,
        array_size: msg.len() as u32,
    });
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(msg.len() as i32));
    f.instruction(&I::Call(IMP_FAIL));
}

fn emit_dec_depth_fn(f: &mut Function) {
    f.instruction(&I::GlobalGet(GLOBAL_CALL_DEPTH));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
}

// (buf: (ref $TY_JSON_BUF), val: (ref $ValueBase), call_loc: i64) -> i32 (1=ok, 0=fail)
pub(crate) fn build_json_stringify_value_helper(
    types: &mut TypeRegistry,
    fn_buf_ensure: u32,
    fn_buf_write_raw: u32,
    fn_buf_write_int: u32,
    fn_buf_write_str: u32,
    fn_self: u32,
) -> Result<InternalHelper, String> {
    let vt = extract_value_json_encode_types(types)
        .ok_or_else(|| "WasmGC: missing Value layout for pure-WasmGC json::stringify".to_owned())?;
    let buf_ref = ref_concrete(false, TY_JSON_BUF);
    let val_ref = ref_concrete(false, vt.val_w);
    let ty_idx = types.alloc_fn_type(vec![buf_ref, val_ref, ValType::I64], vec![ValType::I32]);

    // Locals:
    //  3: tag (i32), 4: i (i32), 5: end (i32)
    //  6: vloc (i64)
    //  7: str (ref null $TY_STR)
    //  8: view (ref null $arr_view)
    //  9: aback (ref null $arr_back)
    // 10: dict (ref null $dict_w)
    // 11: kback (ref null $dict_k_back)
    // 12: vback (ref null $dict_v_back)
    let mut f = Function::new([
        (3, ValType::I32),
        (1, ValType::I64),
        (1, ref_concrete(true, TY_STR)),
        (1, ref_concrete(true, vt.arr_view)),
        (1, ref_concrete(true, vt.arr_back)),
        (1, ref_concrete(true, vt.dict_w)),
        (1, ref_concrete(true, vt.dict_k_back)),
        (1, ref_concrete(true, vt.dict_v_back)),
    ]);
    let (buf, val, call_loc) = (0, 1, 2);
    let (tag, i, end, vloc, str_l, view, aback, dict, kback, vback) =
        (3, 4, 5, 6, 7, 8, 9, 10, 11, 12);

    f.instruction(&I::GlobalGet(GLOBAL_CALL_DEPTH));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::GlobalSet(GLOBAL_CALL_DEPTH));
    f.instruction(&I::GlobalGet(GLOBAL_CALL_DEPTH));
    f.instruction(&I::I32Const(512));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(call_loc));
    f.instruction(&I::I32Const(ERROR_CALL_DEPTH));
    f.instruction(&I::Call(IMP_FAIL_CODE));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(val));
    f.instruction(&I::StructGet { struct_type_index: vt.val_w, field_index: 1 });
    f.instruction(&I::LocalSet(tag));

    // None
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_none));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_write_fixed_bytes_fn(&mut f, buf, fn_buf_ensure, b"null");
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // True
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_true));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_write_fixed_bytes_fn(&mut f, buf, fn_buf_ensure, b"true");
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // False
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_false));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_write_fixed_bytes_fn(&mut f, buf, fn_buf_ensure, b"false");
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Int
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_int));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(vt.v_int)));
    f.instruction(&I::StructGet { struct_type_index: vt.v_int, field_index: 2 });
    f.instruction(&I::StructGet { struct_type_index: TY_INT, field_index: 1 });
    f.instruction(&I::Call(fn_buf_write_int));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Float (Telora Float is guaranteed finite; IMP_FLOAT_TO_STR matches Writer::float).
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_float));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(vt.v_float)));
    f.instruction(&I::StructGet { struct_type_index: vt.v_float, field_index: 2 });
    f.instruction(&I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 });
    f.instruction(&I::LocalGet(call_loc));
    f.instruction(&I::Call(IMP_FLOAT_TO_STR));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_STR)));
    f.instruction(&I::LocalTee(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 2 });
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 1 });
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 3 });
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Sub);
    f.instruction(&I::Call(fn_buf_write_raw));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // String
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_string));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(vt.v_string)));
    f.instruction(&I::StructGet { struct_type_index: vt.v_string, field_index: 2 });
    f.instruction(&I::LocalSet(str_l));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 1 });
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 2 });
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 3 });
    f.instruction(&I::Call(fn_buf_write_str));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Array
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_array));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(vt.v_array)));
    f.instruction(&I::StructGet { struct_type_index: vt.v_array, field_index: 2 });
    f.instruction(&I::LocalTee(view));
    f.instruction(&I::StructGet { struct_type_index: vt.arr_view, field_index: 1 });
    f.instruction(&I::LocalSet(aback));
    f.instruction(&I::LocalGet(view));
    f.instruction(&I::StructGet { struct_type_index: vt.arr_view, field_index: 2 });
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::LocalGet(view));
    f.instruction(&I::StructGet { struct_type_index: vt.arr_view, field_index: 3 });
    f.instruction(&I::LocalSet(end));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b'[');
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    // First item (no leading comma)
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(aback));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::ArrayGet(vt.arr_back));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalGet(call_loc));
    f.instruction(&I::Call(fn_self));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b',');
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(aback));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::ArrayGet(vt.arr_back));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalGet(call_loc));
    f.instruction(&I::Call(fn_self));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::End);
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b']');
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Object (Dict keys are already sorted canonically)
    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_object));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::RefCastNonNull(HeapType::Concrete(vt.v_object)));
    f.instruction(&I::StructGet { struct_type_index: vt.v_object, field_index: 2 });
    f.instruction(&I::LocalTee(dict));
    f.instruction(&I::StructGet { struct_type_index: vt.dict_w, field_index: 1 });
    f.instruction(&I::LocalSet(kback));
    f.instruction(&I::LocalGet(dict));
    f.instruction(&I::StructGet { struct_type_index: vt.dict_w, field_index: 2 });
    f.instruction(&I::LocalSet(vback));
    f.instruction(&I::LocalGet(dict));
    f.instruction(&I::StructGet { struct_type_index: vt.dict_w, field_index: 3 });
    f.instruction(&I::LocalSet(end));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b'{');
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::If(BlockType::Empty));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b',');
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(kback));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::ArrayGet(vt.dict_k_back));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalSet(str_l));
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 1 });
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 2 });
    f.instruction(&I::LocalGet(str_l));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 3 });
    f.instruction(&I::Call(fn_buf_write_str));
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b':');
    f.instruction(&I::LocalGet(buf));
    f.instruction(&I::LocalGet(vback));
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::ArrayGet(vt.dict_v_back));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalGet(call_loc));
    f.instruction(&I::Call(fn_self));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(i));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(i));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
    emit_write_single_byte_fn(&mut f, buf, fn_buf_ensure, b'}');
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Rejections preserve the exact value origin (`val.0`) and message from `host_json.rs`.
    f.instruction(&I::LocalGet(val));
    f.instruction(&I::StructGet { struct_type_index: vt.val_w, field_index: 0 });
    f.instruction(&I::LocalSet(vloc));

    f.instruction(&I::LocalGet(tag));
    f.instruction(&I::I32Const(vt.tag_bytes));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_fail_msg_fn(&mut f, vloc, b"Value.Bytes cannot be emitted as semantic JSON");
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    for (k, &t) in [
        vt.tag_local_date,
        vt.tag_local_time,
        vt.tag_local_date_time,
        vt.tag_offset_date_time,
    ]
    .iter()
    .enumerate()
    {
        f.instruction(&I::LocalGet(tag));
        f.instruction(&I::I32Const(t));
        f.instruction(&I::I32Eq);
        if k > 0 {
            f.instruction(&I::I32Or);
        }
    }
    f.instruction(&I::If(BlockType::Empty));
    emit_fail_msg_fn(
        &mut f,
        vloc,
        b"JSON cannot encode temporal values; use a codec first",
    );
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    emit_fail_msg_fn(&mut f, vloc, b"invalid Value variant tag");
    emit_dec_depth_fn(&mut f);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::End);
    Ok(InternalHelper { ty_idx, func: f })
}

// ---------- L2: Eligibility, Call-Site Fusion Matcher & Direct Codegen ----------

fn unwrap_type_apply(mir: &Mir, mut node: HirId) -> Option<HirId> {
    while matches!(mir.hir[node.index()].kind, HirKind::TypeApply) {
        node = mir.hir[node.index()]
            .children
            .iter()
            .find(|e| e.role == Role::Callee)
            .map(|e| e.node)?;
    }
    Some(node)
}

fn canonical_symbol(mir: &Mir, mut sym: SymbolId) -> SymbolId {
    for _ in 0..mir.symbols.len() {
        match mir.symbols[sym.index()].resolution {
            ResolveState::Bound(next) if next != sym => sym = next,
            _ => break,
        }
    }
    sym
}

fn resolve_module_def(mir: &Mir, key: Key, callee: HirId) -> Option<(SymbolId, HirId)> {
    let target = unwrap_type_apply(mir, callee)?;
    let raw_sym = if let Some(inst) = key.reference(mir, target) {
        mir.generic_instances[inst.index()].symbol
    } else if matches!(
        mir.hir[target.index()].kind,
        HirKind::Variable(_) | HirKind::Field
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

fn pre_quoted_bytes(name: &str, prefix: u8, suffix: u8) -> Vec<u8> {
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
    fn emit_json_write_static_bytes(&mut self, buf_l: u32, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ensure = self.plan.fn_json_buf_ensure.expect("fn_json_buf_ensure planned");
        if bytes.len() <= 8 {
            self.extend([I::LocalGet(buf_l), I::I32Const(bytes.len() as i32), I::Call(ensure)]);
            for (k, &b) in bytes.iter().enumerate() {
                self.extend([
                    I::LocalGet(buf_l),
                    I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
                    I::LocalGet(buf_l),
                    I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
                ]);
                if k > 0 {
                    self.extend([I::I32Const(k as i32), I::I32Add]);
                }
                self.extend([I::I32Const(i32::from(b)), I::ArraySet(TY_BYTES)]);
            }
            self.extend([
                I::LocalGet(buf_l),
                I::LocalGet(buf_l),
                I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
                I::I32Const(bytes.len() as i32),
                I::I32Add,
                I::StructSet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            ]);
        } else {
            let write_raw = self.plan.fn_json_buf_write_raw.expect("fn_json_buf_write_raw planned");
            self.emit(I::LocalGet(buf_l));
            self.emit_bytes_array(bytes);
            self.extend([I::I32Const(0), I::I32Const(bytes.len() as i32), I::Call(write_raw)]);
        }
    }

    fn emit_json_encode_child(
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
            self.emit(I::LocalGet(buf_l));
            self.push_local(val_l);
            self.push_call_loc();
            self.extend([I::Call(fn_val), I::I32Eqz, I::If(BlockType::Empty)]);
            self.return_failure()?;
            self.emit(I::End);
            return Ok(());
        }
        match self.mir.types[ty.index()].constructor {
            T::Int => {
                self.emit(I::LocalGet(buf_l));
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
                    I::LocalGet(buf_l),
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
                self.emit(I::LocalGet(buf_l));
                self.push_str_slice(val_l);
                self.emit(I::Call(write_str));
            }
            _ => {
                let fn_idx = *self
                    .plan
                    .json_direct_encoders
                    .get(&ty)
                    .ok_or_else(|| format!("WasmGC: missing direct JSON encoder for {ty:?}"))?;
                self.emit(I::LocalGet(buf_l));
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
