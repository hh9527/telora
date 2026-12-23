//! Pure-WasmGC zero-copy RFC 8259 JSON parser helper (`__telora_json_parse`).
//! Eliminates Wasmtime host GC reflection overhead for common JSON payloads.
//! Falls back seamlessly to `IMP_DATA_PARSE` on escapes, floats, `-0`, duplicate keys,
//! syntax errors, large inputs (>16 KiB), deep nesting (>64), or large objects (>=64 keys).
use crate::{
    runtime_helpers::InternalHelper,
    types::{TY_BYTES, TY_INT, TY_STR, TypeRegistry, ref_concrete},
};
use wasm_encoder::{BlockType, Function, HeapType, Instruction as I, ValType};

const MAX_FAST_BYTES: i32 = 16_384;
const MAX_FAST_DEPTH: i32 = 64;
const MAX_FAST_OBJ_LEN: i32 = 64;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueJsonTypes {
    pub val_w: u32,
    pub tag_none: i32,
    pub v_none: u32,
    pub tag_true: i32,
    pub v_true: u32,
    pub tag_false: i32,
    pub v_false: u32,
    pub tag_int: i32,
    pub v_int: u32,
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
}

pub(crate) fn extract_value_json_types(types: &TypeRegistry) -> Option<ValueJsonTypes> {
    let vty = types.value_type?;
    let lay = types.layouts.get(vty as usize)?;
    let val_w = lay.wasm_type?;
    let find_var = |name: &str| -> Option<(i32, u32)> {
        let idx = lay.variant_names.iter().position(|n| n == name)?;
        Some((idx as i32, *lay.variant_types.get(idx)?))
    };
    let (tag_none, v_none) = find_var("None")?;
    let (tag_true, v_true) = find_var("True")?;
    let (tag_false, v_false) = find_var("False")?;
    let (tag_int, v_int) = find_var("Int")?;
    let (tag_string, v_string) = find_var("String")?;
    let (tag_array, v_array) = find_var("Array")?;
    let (tag_object, v_object) = find_var("Object")?;

    let arr_ty = lay.variant_payloads.get(tag_array as usize).copied().flatten()?;
    let arr_lay = types.layouts.get(arr_ty.index())?;
    let arr_view = arr_lay.wasm_type?;
    let arr_back = arr_lay.backing_arr?;

    let obj_ty = lay.variant_payloads.get(tag_object as usize).copied().flatten()?;
    let obj_lay = types.layouts.get(obj_ty.index())?;
    let dict_w = obj_lay.wasm_type?;
    let dict_k_back = obj_lay.backing_arr?;
    let dict_v_back = obj_lay.backing_val_arr?;

    Some(ValueJsonTypes {
        val_w,
        tag_none,
        v_none,
        tag_true,
        v_true,
        tag_false,
        v_false,
        tag_int,
        v_int,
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
    })
}

/// Returns `[__telora_json_parse_val, __telora_json_parse]`.
pub(crate) fn build_json_parse_helpers(
    types: &mut TypeRegistry,
    fn_bytes_cmp: u32,
    fn_json_parse_val: u32,
) -> Result<[InternalHelper; 2], String> {
    let vt = extract_value_json_types(types)
        .ok_or_else(|| "WasmGC: missing Value layout for pure-WasmGC JSON parser".to_owned())?;
    let parse_val = build_parse_val(&vt, types, fn_bytes_cmp, fn_json_parse_val);
    let parse_root = build_parse_root(&vt, types, fn_json_parse_val);
    Ok([parse_val, parse_root])
}

#[inline]
fn emit_fallback(f: &mut Function, val_w: u32) {
    f.instruction(&I::RefNull(HeapType::Concrete(val_w)));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
}

#[inline]
fn emit_skip_ws(f: &mut Function, bytes: u32, pos: u32, end: u32, tmp: u32) {
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(tmp));
    f.instruction(&I::I32Const(b' ' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::LocalGet(tmp));
    f.instruction(&I::I32Const(b'\t' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::LocalGet(tmp));
    f.instruction(&I::I32Const(b'\r' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::LocalGet(tmp));
    f.instruction(&I::I32Const(b'\n' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::I32Eqz);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
}

/// Scans an unescaped JSON string starting at opening `"` at `pos`.
/// Leaves `pos` pointing right after the closing `"`; stores slice in `(str_start, str_end)`.
#[allow(clippy::too_many_arguments)]
fn emit_scan_unescaped_str(
    f: &mut Function,
    val_w: u32,
    bytes: u32,
    pos: u32,
    end: u32,
    b: u32,
    str_start: u32,
    str_end: u32,
) {
    // Advance past opening '"'
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(str_start));
    f.instruction(&I::LocalSet(pos));

    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(f, val_w);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));
    f.instruction(&I::I32Const(b'"' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalSet(str_end));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(2)); // break out of loop + block
    f.instruction(&I::End);

    // Bail on escape '\' or control char < 0x20
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'\\' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(0x20));
    f.instruction(&I::I32LtU);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(f, val_w);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
}

fn emit_check_literal(
    f: &mut Function,
    val_w: u32,
    bytes: u32,
    pos: u32,
    end: u32,
    rest: &[u8],
) {
    let total = (rest.len() + 1) as i32;
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(total));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(f, val_w);
    f.instruction(&I::End);
    for (idx, &ch) in rest.iter().enumerate() {
        f.instruction(&I::LocalGet(bytes));
        f.instruction(&I::LocalGet(pos));
        f.instruction(&I::I32Const((idx + 1) as i32));
        f.instruction(&I::I32Add);
        f.instruction(&I::ArrayGetU(TY_BYTES));
        f.instruction(&I::I32Const(ch as i32));
        f.instruction(&I::I32Ne);
        f.instruction(&I::If(BlockType::Empty));
        emit_fallback(f, val_w);
        f.instruction(&I::End);
    }
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(total));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
}

fn build_parse_val(
    vt: &ValueJsonTypes,
    types: &mut TypeRegistry,
    fn_bytes_cmp: u32,
    fn_json_parse_val: u32,
) -> InternalHelper {
    let bytes_ref = ref_concrete(false, TY_BYTES);
    let val_null = ref_concrete(true, vt.val_w);
    let str_null = ref_concrete(true, TY_STR);
    let arr_back_null = ref_concrete(true, vt.arr_back);
    let k_back_null = ref_concrete(true, vt.dict_k_back);
    let v_back_null = ref_concrete(true, vt.dict_v_back);

    let ty_idx = types.alloc_fn_type(
        vec![bytes_ref, ValType::I32, ValType::I32, ValType::I64, ValType::I32],
        vec![val_null, ValType::I32],
    );

    // Params:
    //  0: bytes (ref $TY_BYTES)
    //  1: pos   i32
    //  2: end   i32
    //  3: loc   i64
    //  4: depth i32
    // Locals:
    //  5: b         i32
    //  6: str_start i32
    //  7: str_end   i32
    //  8: is_neg    i32
    //  9: digits    i32
    // 10: len       i32
    // 11: cap       i32
    // 12: j         i32
    // 13: cmp       i32
    // 14: acc       i64
    // 15: elem      (ref null $val_w)
    // 16: key_str   (ref null $TY_STR)
    // 17: cur_k     (ref null $TY_STR)
    // 18: arr_buf   (ref null $arr_back)
    // 19: arr_tmp   (ref null $arr_back)
    // 20: k_buf     (ref null $dict_k_back)
    // 21: k_tmp     (ref null $dict_k_back)
    // 22: v_buf     (ref null $dict_v_back)
    // 23: v_tmp     (ref null $dict_v_back)
    let mut f = Function::new([
        (9, ValType::I32),
        (1, ValType::I64),
        (1, val_null),
        (2, str_null),
        (2, arr_back_null),
        (2, k_back_null),
        (2, v_back_null),
    ]);
    let (bytes, pos, end, loc, depth) = (0, 1, 2, 3, 4);
    let (b, str_start, str_end, is_neg, digits, len, cap, j, cmp) = (5, 6, 7, 8, 9, 10, 11, 12, 13);
    let acc = 14;
    let elem = 15;
    let (key_str, cur_k) = (16, 17);
    let (arr_buf, arr_tmp) = (18, 19);
    let (k_buf, k_tmp) = (20, 21);
    let (v_buf, v_tmp) = (22, 23);

    // depth > 64 => fallback
    f.instruction(&I::LocalGet(depth));
    f.instruction(&I::I32Const(MAX_FAST_DEPTH));
    f.instruction(&I::I32GtS);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));

    // 'n' => null
    f.instruction(&I::I32Const(b'n' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_check_literal(&mut f, vt.val_w, bytes, pos, end, b"ull");
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_none));
    f.instruction(&I::StructNew(vt.v_none));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // 't' => true
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b't' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_check_literal(&mut f, vt.val_w, bytes, pos, end, b"rue");
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_true));
    f.instruction(&I::StructNew(vt.v_true));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // 'f' => false
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'f' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_check_literal(&mut f, vt.val_w, bytes, pos, end, b"alse");
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_false));
    f.instruction(&I::StructNew(vt.v_false));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // '"' => zero-copy String slice
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'"' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    emit_scan_unescaped_str(&mut f, vt.val_w, bytes, pos, end, b, str_start, str_end);
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_string));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(str_start));
    f.instruction(&I::LocalGet(str_end));
    f.instruction(&I::StructNew(TY_STR));
    f.instruction(&I::StructNew(vt.v_string));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // '-' | '0'..='9' => strict RFC 8259 i64 integer (no floats, no -0, <= 18 digits)
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'-' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(9));
    f.instruction(&I::I32LeU);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'-' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::LocalTee(is_neg));
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalSet(b));
    f.instruction(&I::End);

    // First digit must be '0'..='9'
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(9));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    // Reject -0
    f.instruction(&I::LocalGet(is_neg));
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(9));
    f.instruction(&I::I32LeU);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'.' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'e' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'E' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::I64Const(0));
    f.instruction(&I::LocalSet(acc));
    f.instruction(&I::Else);
    // Leading '1'..='9'
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I64ExtendI32U);
    f.instruction(&I::LocalSet(acc));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalSet(digits));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(9));
    f.instruction(&I::I32LeU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(digits));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(digits));
    f.instruction(&I::I32Const(18));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(acc));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64Mul);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I64ExtendI32U);
    f.instruction(&I::I64Add);
    f.instruction(&I::LocalSet(acc));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    // Reject float markers
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'.' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'e' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'E' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(is_neg));
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::LocalGet(acc));
    f.instruction(&I::I64Sub);
    f.instruction(&I::LocalSet(acc));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_int));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(acc));
    f.instruction(&I::StructNew(TY_INT));
    f.instruction(&I::StructNew(vt.v_int));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // '[' => Array
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'[' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    // Empty array []
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::I32Const(b']' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_array));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::ArrayNewDefault(vt.arr_back));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::StructNew(vt.arr_view));
    f.instruction(&I::StructNew(vt.v_array));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(len));
    f.instruction(&I::I32Const(8));
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::ArrayNewDefault(vt.arr_back));
    f.instruction(&I::LocalSet(arr_buf));

    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    // Parse element recursively
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(depth));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::Call(fn_json_parse_val));
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::LocalTee(elem));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    // Grow backing array if len == cap
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Shl);
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::ArrayNewDefault(vt.arr_back));
    f.instruction(&I::LocalTee(arr_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(arr_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.arr_back,
        array_type_index_src: vt.arr_back,
    });
    f.instruction(&I::LocalGet(arr_tmp));
    f.instruction(&I::LocalSet(arr_buf));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(arr_buf));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(elem));
    f.instruction(&I::ArraySet(vt.arr_back));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(len));

    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));
    f.instruction(&I::I32Const(b',' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b']' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    f.instruction(&I::End);

    // Shrink backing array to exact len
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayNewDefault(vt.arr_back));
    f.instruction(&I::LocalTee(arr_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(arr_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.arr_back,
        array_type_index_src: vt.arr_back,
    });
    f.instruction(&I::LocalGet(arr_tmp));
    f.instruction(&I::LocalSet(arr_buf));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_array));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(arr_buf));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::StructNew(vt.arr_view));
    f.instruction(&I::StructNew(vt.v_array));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // '{' => Object (insertion-sorted, duplicate key falls back)
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'{' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    // Empty object {}
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::I32Const(b'}' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_object));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::ArrayNewDefault(vt.dict_k_back));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::ArrayNewDefault(vt.dict_v_back));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::StructNew(vt.dict_w));
    f.instruction(&I::StructNew(vt.v_object));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(len));
    f.instruction(&I::I32Const(8));
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::ArrayNewDefault(vt.dict_k_back));
    f.instruction(&I::LocalSet(k_buf));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::ArrayNewDefault(vt.dict_v_back));
    f.instruction(&I::LocalSet(v_buf));

    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Const(MAX_FAST_OBJ_LEN));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::I32Const(b'"' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    emit_scan_unescaped_str(&mut f, vt.val_w, bytes, pos, end, b, str_start, str_end);
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(str_start));
    f.instruction(&I::LocalGet(str_end));
    f.instruction(&I::StructNew(TY_STR));
    f.instruction(&I::LocalSet(key_str));

    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::I32Const(b':' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));

    // Parse value recursively
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(depth));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::Call(fn_json_parse_val));
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::LocalTee(elem));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);

    // Grow key/val backing arrays if len == cap
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Shl);
    f.instruction(&I::LocalTee(cap));
    f.instruction(&I::ArrayNewDefault(vt.dict_k_back));
    f.instruction(&I::LocalTee(k_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.dict_k_back,
        array_type_index_src: vt.dict_k_back,
    });
    f.instruction(&I::LocalGet(k_tmp));
    f.instruction(&I::LocalSet(k_buf));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::ArrayNewDefault(vt.dict_v_back));
    f.instruction(&I::LocalTee(v_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.dict_v_back,
        array_type_index_src: vt.dict_v_back,
    });
    f.instruction(&I::LocalGet(v_tmp));
    f.instruction(&I::LocalSet(v_buf));
    f.instruction(&I::End);

    // Insertion sort (key_str, elem) into sorted k_buf[0..len]/v_buf[0..len]
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(j));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32LtS);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::ArrayGet(vt.dict_k_back));
    f.instruction(&I::LocalSet(cur_k));

    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(str_start));
    f.instruction(&I::LocalGet(str_end));
    f.instruction(&I::LocalGet(cur_k));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 1 });
    f.instruction(&I::LocalGet(cur_k));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 2 });
    f.instruction(&I::LocalGet(cur_k));
    f.instruction(&I::StructGet { struct_type_index: TY_STR, field_index: 3 });
    f.instruction(&I::Call(fn_bytes_cmp));
    f.instruction(&I::LocalTee(cmp));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w); // duplicate key
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(cmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32GtS);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(cur_k));
    f.instruction(&I::ArraySet(vt.dict_k_back));
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::ArrayGet(vt.dict_v_back));
    f.instruction(&I::ArraySet(vt.dict_v_back));

    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(j));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(key_str));
    f.instruction(&I::ArraySet(vt.dict_k_back));
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::LocalGet(j));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(elem));
    f.instruction(&I::ArraySet(vt.dict_v_back));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(len));

    emit_skip_ws(&mut f, bytes, pos, end, b);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::LocalGet(end));
    f.instruction(&I::I32GeU);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(bytes));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalTee(b));
    f.instruction(&I::I32Const(b',' as i32));
    f.instruction(&I::I32Eq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(b));
    f.instruction(&I::I32Const(b'}' as i32));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(pos));
    f.instruction(&I::Br(1));
    f.instruction(&I::End);
    f.instruction(&I::End);

    // Shrink key/val backing arrays to exact len
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::LocalGet(cap));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayNewDefault(vt.dict_k_back));
    f.instruction(&I::LocalTee(k_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.dict_k_back,
        array_type_index_src: vt.dict_k_back,
    });
    f.instruction(&I::LocalGet(k_tmp));
    f.instruction(&I::LocalSet(k_buf));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayNewDefault(vt.dict_v_back));
    f.instruction(&I::LocalTee(v_tmp));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: vt.dict_v_back,
        array_type_index_src: vt.dict_v_back,
    });
    f.instruction(&I::LocalGet(v_tmp));
    f.instruction(&I::LocalSet(v_buf));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::I32Const(vt.tag_object));
    f.instruction(&I::LocalGet(loc));
    f.instruction(&I::LocalGet(k_buf));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalGet(v_buf));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::LocalGet(len));
    f.instruction(&I::StructNew(vt.dict_w));
    f.instruction(&I::StructNew(vt.v_object));
    f.instruction(&I::LocalGet(pos));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // Any other token => fallback
    emit_fallback(&mut f, vt.val_w);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

fn build_parse_root(
    vt: &ValueJsonTypes,
    types: &mut TypeRegistry,
    fn_json_parse_val: u32,
) -> InternalHelper {
    let bytes_ref = ref_concrete(false, TY_BYTES);
    let val_null = ref_concrete(true, vt.val_w);
    let ty_idx = types.alloc_fn_type(
        vec![bytes_ref, ValType::I32, ValType::I32, ValType::I64],
        vec![val_null],
    );
    // Params: 0 = bytes, 1 = start, 2 = end, 3 = loc
    // Locals: 4 = pos, 5 = b, 6 = val
    let mut f = Function::new([(2, ValType::I32), (1, val_null)]);

    // Reject payloads > 16 KiB so DataLimits::default() holds mathematically.
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(MAX_FAST_BYTES));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::RefNull(HeapType::Concrete(vt.val_w)));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Call(fn_json_parse_val));
    f.instruction(&I::LocalSet(4));
    f.instruction(&I::LocalTee(6));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::RefNull(HeapType::Concrete(vt.val_w)));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    emit_skip_ws(&mut f, 0, 4, 2, 5);
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::RefNull(HeapType::Concrete(vt.val_w)));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(6));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}
