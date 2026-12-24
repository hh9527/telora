//! Pure-WasmGC growable JSON byte-buffer writer and compact `json::stringify(Value)` (L1).
use crate::{
    codegen::GLOBAL_CALL_DEPTH,
    host_abi::*,
    runtime_helpers::InternalHelper,
    types::{TY_BYTES, TY_FLOAT, TY_INT, TY_JSON_BUF, TY_STR, TypeRegistry, ref_concrete},
};
use wasm_encoder::{BlockType, Function, HeapType, Instruction as I, ValType};

pub(crate) const INITIAL_JSON_BUF_CAP: i32 = 128;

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

