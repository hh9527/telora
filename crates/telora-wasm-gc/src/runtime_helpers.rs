//! Pure-WasmGC internal runtime helpers (zero Host ABI crossings).
//! Emitted before exported helpers and never exported.
use crate::{
    emit::Emitter,
    types::{TY_BOOL, TY_BYTES, TY_FMT, TY_STR, TypeRegistry, ref_abstract, ref_concrete},
};
use telora_core::mir::{HirId, HirKind, Role, TypeConstructor as T};
use wasm_encoder::{AbstractHeapType, BlockType, Function, Instruction as I, ValType};

pub(crate) struct InternalHelper {
    pub ty_idx: u32,
    pub func: Function,
}

/// Returns `[bytes_eq, bytes_cmp, int_to_bytes, bytes_concat, int_dec_len, write_int_bytes,
/// fmt_fill, fmt_render, fmt_json_escape, fmt_eq]` in fixed order matching `Plan`.
pub(crate) fn build_internal_helpers(
    types: &mut TypeRegistry,
    fn_bytes_eq_idx: u32,
    fn_fmt_fill_idx: u32,
    fn_fmt_eq_idx: u32,
) -> [InternalHelper; 10] {
    [
        build_bytes_eq(types),
        build_bytes_cmp(types),
        build_int_to_bytes(types),
        build_bytes_concat(types),
        build_int_dec_len(types),
        build_write_int_bytes(types),
        build_fmt_fill(types, fn_fmt_fill_idx),
        build_fmt_render(types, fn_fmt_fill_idx),
        build_fmt_json_escape(types),
        build_fmt_eq(types, fn_bytes_eq_idx, fn_fmt_eq_idx),
    ]
}

// (a: (ref null $TY_FMT), b: (ref null $TY_FMT)) -> i32
// Structural equality on persistent TY_FMT ropes. Walks `prev` iteratively;
// recurses only on non-null `other` (`write_fmt` / `concat` items).
fn build_fmt_eq(
    types: &mut TypeRegistry,
    fn_bytes_eq_idx: u32,
    self_fn_idx: u32,
) -> InternalHelper {
    let f_ref = ref_concrete(true, TY_FMT);
    let ty_idx = types.alloc_fn_type(vec![f_ref, f_ref], vec![ValType::I32]);
    // locals: 0=a, 1=b, 2=len, 3=start_a, 4=start_b, 5=oa, 6=ob
    let mut f = Function::new([(3, ValType::I32), (2, f_ref)]);
    f.instruction(&I::Loop(BlockType::Empty));

    // if ref.eq(a, b) { return 1; }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefEq);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // if a.is_null || b.is_null { return 0; }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // if a.total_len != b.total_len { return 0; }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 1 });
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 1 });
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // if a.kind != b.kind { return 0; }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 7 });
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 7 });
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // let len = a.len; if len != b.len { return 0; }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 5 });
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 5 });
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    // if len > 0 && !bytes_eq(a.bytes, a.start, a.start + len, b.bytes, b.start, b.start + len) { return 0; }
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 3 });
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 4 });
    f.instruction(&I::LocalTee(3));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 3 });
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 4 });
    f.instruction(&I::LocalTee(4));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::Call(fn_bytes_eq_idx));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::End);

    // let oa = a.other, ob = b.other; if !oa.is_null || !ob.is_null { if !fmt_eq(oa, ob) { return 0; } }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 6 });
    f.instruction(&I::LocalTee(5));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::I32Eqz);
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 6 });
    f.instruction(&I::LocalTee(6));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::I32Eqz);
    f.instruction(&I::I32Or);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::Call(self_fn_idx));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::End);

    // a = a.prev; b = b.prev; continue;
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 2 });
    f.instruction(&I::LocalSet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 2 });
    f.instruction(&I::LocalSet(1));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (node: (ref null $TY_FMT), out: (ref null $TY_BYTES), end_pos: i32) -> i32
// Walks `prev` iteratively (O(1) stack for arbitrarily long write chains);
// recurses only on non-null `other` (`write_fmt`).
fn build_fmt_fill(types: &mut TypeRegistry, self_fn_idx: u32) -> InternalHelper {
    let f_ref = ref_concrete(true, TY_FMT);
    let b_ref = ref_concrete(true, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![f_ref, b_ref, ValType::I32], vec![ValType::I32]);
    // locals: 0=node, 1=out, 2=end_pos, 3=cur_len, 4=other
    let mut f = Function::new([(1, ValType::I32), (1, f_ref)]);
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::BrIf(1));

    // If node.other != null: end_pos = fill(node.other, out, end_pos)
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 6 });
    f.instruction(&I::LocalTee(4));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::Call(self_fn_idx));
    f.instruction(&I::LocalSet(2));
    f.instruction(&I::End);

    // If node.len > 0: end_pos -= node.len; array.copy(out, end_pos, node.bytes, node.start, node.len)
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 5 });
    f.instruction(&I::LocalTee(3));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 3 });
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 4 });
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: TY_BYTES,
        array_type_index_src: TY_BYTES,
    });
    f.instruction(&I::End);

    // node = node.prev
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 2 });
    f.instruction(&I::LocalSet(0));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (node: (ref null $TY_FMT), loc: i64) -> (ref $TY_STR)
fn build_fmt_render(types: &mut TypeRegistry, fn_fmt_fill_idx: u32) -> InternalHelper {
    let f_ref = ref_concrete(true, TY_FMT);
    let out_ty = ref_concrete(false, TY_STR);
    let ty_idx = types.alloc_fn_type(vec![f_ref, ValType::I64], vec![out_ty]);
    // locals: 0=node, 1=loc, 2=total_len, 3=out_bytes
    let mut f = Function::new([(1, ValType::I32), (1, ref_concrete(true, TY_BYTES))]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::StructGet { struct_type_index: TY_FMT, field_index: 1 });
    f.instruction(&I::LocalSet(2));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(2));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::LocalSet(3));

    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32GtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::Call(fn_fmt_fill_idx));
    f.instruction(&I::Drop);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::StructNew(TY_STR));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (bytes: (ref null $TY_BYTES), start: i32, end: i32) -> (ref $TY_BYTES)
// 2-pass exact-size JSON string escaping with surrounding quotes.
fn build_fmt_json_escape(types: &mut TypeRegistry) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let out_ty = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![b_ref, ValType::I32, ValType::I32], vec![out_ty]);
    // locals: 0=bytes, 1=start, 2=end, 3=i, 4=b, 5=out_len, 6=pos, 7=nib, 8=out
    let mut f = Function::new([(5, ValType::I32), (1, b_ref)]);

    // Pass 1: compute exact output byte length (starts at 2 for opening/closing quotes)
    f.instruction(&I::I32Const(2));
    f.instruction(&I::LocalSet(5));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalSet(4));
    // b == '"' || b == '\\' || b == '\b' || b == '\f' || b == '\n' || b == '\r' || b == '\t'
    for (k, &ch) in [0x22i32, 0x5C, 0x08, 0x0C, 0x0A, 0x0D, 0x09].iter().enumerate() {
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(ch));
        f.instruction(&I::I32Eq);
        if k > 0 {
            f.instruction(&I::I32Or);
        }
    }
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::I32Const(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(5));
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Const(0x20));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::I32Const(6));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(5));
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(5));
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    // Allocate output & write surrounding quotes
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::LocalSet(8));
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0x22));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Const(0x22));
    f.instruction(&I::ArraySet(TY_BYTES));

    let write_byte = |f: &mut Function, byte_val: i32| {
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(byte_val));
        f.instruction(&I::ArraySet(TY_BYTES));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(6));
    };
    let write_hex_nib = |f: &mut Function, shift: i32| {
        f.instruction(&I::LocalGet(4));
        if shift > 0 {
            f.instruction(&I::I32Const(shift));
            f.instruction(&I::I32ShrU);
        }
        f.instruction(&I::I32Const(15));
        f.instruction(&I::I32And);
        f.instruction(&I::LocalTee(7));
        f.instruction(&I::I32Const(10));
        f.instruction(&I::I32LtU);
        f.instruction(&I::If(BlockType::Result(ValType::I32)));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::I32Const(b'0' as i32));
        f.instruction(&I::I32Add);
        f.instruction(&I::Else);
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::I32Const(b'a' as i32 - 10));
        f.instruction(&I::I32Add);
        f.instruction(&I::End);
        f.instruction(&I::LocalSet(7));
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::ArraySet(TY_BYTES));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(6));
    };

    // Pass 2: write escaped bytes
    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalSet(4));

    let escapes: [(i32, i32); 7] = [
        (0x22, 0x22),
        (0x5C, 0x5C),
        (0x08, b'b' as i32),
        (0x0C, b'f' as i32),
        (0x0A, b'n' as i32),
        (0x0D, b'r' as i32),
        (0x09, b't' as i32),
    ];
    for (raw, esc) in escapes {
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(raw));
        f.instruction(&I::I32Eq);
        f.instruction(&I::If(BlockType::Empty));
        write_byte(&mut f, 0x5C);
        write_byte(&mut f, esc);
        f.instruction(&I::Else);
    }
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Const(0x20));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Empty));
    write_byte(&mut f, 0x5C);
    write_byte(&mut f, b'u' as i32);
    write_byte(&mut f, b'0' as i32);
    write_byte(&mut f, b'0' as i32);
    write_hex_nib(&mut f, 4);
    write_hex_nib(&mut f, 0);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::End);
    for _ in escapes {
        f.instruction(&I::End);
    }
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(8));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (a: (ref null $TY_BYTES), as: i32, ae: i32, b: (ref null $TY_BYTES), bs: i32, be: i32) -> i32
fn build_bytes_eq(types: &mut TypeRegistry) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let ty_idx = types.alloc_fn_type(
        vec![
            b_ref,
            ValType::I32,
            ValType::I32,
            b_ref,
            ValType::I32,
            ValType::I32,
        ],
        vec![ValType::I32],
    );
    // locals: 6 = len, 7 = i
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalTee(6));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Sub);
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(7));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(7));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::I32Const(1));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (a: (ref null $TY_BYTES), as: i32, ae: i32, b: (ref null $TY_BYTES), bs: i32, be: i32) -> i32
fn build_bytes_cmp(types: &mut TypeRegistry) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let ty_idx = types.alloc_fn_type(
        vec![
            b_ref,
            ValType::I32,
            ValType::I32,
            b_ref,
            ValType::I32,
            ValType::I32,
        ],
        vec![ValType::I32],
    );
    // locals: 6 = len_a, 7 = len_b, 8 = min_len, 9 = i, 10 = ba, 11 = bb
    let mut f = Function::new([(6, ValType::I32)]);
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(7));

    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32LtU);
    f.instruction(&I::Select);
    f.instruction(&I::LocalSet(8));

    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalSet(9));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(9));
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::I32GeU);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(9));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalSet(10));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(9));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArrayGetU(TY_BYTES));
    f.instruction(&I::LocalSet(11));

    f.instruction(&I::LocalGet(10));
    f.instruction(&I::LocalGet(11));
    f.instruction(&I::I32Ne);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(-1));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalGet(10));
    f.instruction(&I::LocalGet(11));
    f.instruction(&I::I32LtU);
    f.instruction(&I::Select);
    f.instruction(&I::Return);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(9));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(9));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32LtU);
    f.instruction(&I::If(BlockType::Result(ValType::I32)));
    f.instruction(&I::I32Const(-1));
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32GtU);
    f.instruction(&I::End);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (v: i64) -> (ref $TY_BYTES)
fn build_int_to_bytes(types: &mut TypeRegistry) -> InternalHelper {
    let out_ty = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![ValType::I64], vec![out_ty]);
    // locals:
    // 0: v (i64 param)
    // 1: u (i64)
    // 2: tmp (i64)
    // 3: is_neg (i32)
    // 4: digits (i32)
    // 5: total (i32)
    // 6: pos (i32)
    // 7: out ((ref null $TY_BYTES))
    let mut f = Function::new([
        (2, ValType::I64),
        (4, ValType::I32),
        (1, ref_concrete(true, TY_BYTES)),
    ]);

    // is_neg = v < 0; u = is_neg ? (0 - v) : v (wrapping handles i64::MIN cleanly as u64)
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::I64LtS);
    f.instruction(&I::LocalTee(3));
    f.instruction(&I::If(BlockType::Result(ValType::I64)));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I64Sub);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::End);
    f.instruction(&I::LocalTee(1));
    f.instruction(&I::LocalSet(2));

    // digits = 1; while tmp >= 10u { tmp /= 10u; digits += 1; }
    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalSet(4));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64LtU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64DivU);
    f.instruction(&I::LocalSet(2));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(4));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    // total = digits + is_neg; out = array.new_default $TY_BYTES (total)
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalTee(5));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::LocalSet(7));

    // if is_neg { out[0] = b'-'; }
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(b'-' as i32));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::End);

    // Write digits from right to left starting at pos = total - 1
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64RemU);
    f.instruction(&I::I32WrapI64);
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArraySet(TY_BYTES));

    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64DivU);
    f.instruction(&I::LocalTee(1));
    f.instruction(&I::I64Eqz);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(6));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(7));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (a: (ref null $TY_BYTES), as: i32, ae: i32, b: (ref null $TY_BYTES), bs: i32, be: i32) -> (ref $TY_BYTES)
fn build_bytes_concat(types: &mut TypeRegistry) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let out_ty = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(
        vec![
            b_ref,
            ValType::I32,
            ValType::I32,
            b_ref,
            ValType::I32,
            ValType::I32,
        ],
        vec![out_ty],
    );
    // locals: 6 = len_a, 7 = len_b, 8 = out
    let mut f = Function::new([(2, ValType::I32), (1, b_ref)]);
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::LocalGet(5));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(7));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::LocalSet(8));
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: TY_BYTES,
        array_type_index_src: TY_BYTES,
    });
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::LocalGet(7));
    f.instruction(&I::ArrayCopy {
        array_type_index_dst: TY_BYTES,
        array_type_index_src: TY_BYTES,
    });
    f.instruction(&I::LocalGet(8));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (v: i64) -> i32
fn build_int_dec_len(types: &mut TypeRegistry) -> InternalHelper {
    let ty_idx = types.alloc_fn_type(vec![ValType::I64], vec![ValType::I32]);
    // 0: v (i64), 1: u (i64), 2: is_neg (i32), 3: digits (i32)
    let mut f = Function::new([(1, ValType::I64), (2, ValType::I32)]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::I64LtS);
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::If(BlockType::Result(ValType::I64)));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I64Sub);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::End);
    f.instruction(&I::LocalSet(1));

    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64LtU);
    f.instruction(&I::BrIf(1));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64DivU);
    f.instruction(&I::LocalSet(1));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(3));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

// (dst: (ref null $TY_BYTES), offset: i32, len: i32, v: i64) -> ()
fn build_write_int_bytes(types: &mut TypeRegistry) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let ty_idx = types.alloc_fn_type(
        vec![b_ref, ValType::I32, ValType::I32, ValType::I64],
        vec![],
    );
    // Params: 0: dst, 1: offset, 2: len, 3: v
    // Locals: 4: u (i64), 5: is_neg (i32), 6: pos (i32)
    let mut f = Function::new([(1, ValType::I64), (2, ValType::I32)]);
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::I64LtS);
    f.instruction(&I::LocalTee(5));
    f.instruction(&I::If(BlockType::Result(ValType::I64)));
    f.instruction(&I::I64Const(0));
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I64Sub);
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::End);
    f.instruction(&I::LocalSet(4));

    f.instruction(&I::LocalGet(5));
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Const(b'-' as i32));
    f.instruction(&I::ArraySet(TY_BYTES));
    f.instruction(&I::End);

    f.instruction(&I::LocalGet(1));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Add);
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));

    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::Loop(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(6));
    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64RemU);
    f.instruction(&I::I32WrapI64);
    f.instruction(&I::I32Const(b'0' as i32));
    f.instruction(&I::I32Add);
    f.instruction(&I::ArraySet(TY_BYTES));

    f.instruction(&I::LocalGet(4));
    f.instruction(&I::I64Const(10));
    f.instruction(&I::I64DivU);
    f.instruction(&I::LocalTee(4));
    f.instruction(&I::I64Eqz);
    f.instruction(&I::BrIf(1));

    f.instruction(&I::LocalGet(6));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::I32Sub);
    f.instruction(&I::LocalSet(6));
    f.instruction(&I::Br(0));
    f.instruction(&I::End);
    f.instruction(&I::End);
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

enum InterpPart<'a> {
    Literal(&'a str),
    DisplayString(HirId),
    DisplayInt(HirId),
    DisplayBool(HirId),
}

impl Emitter<'_> {
    /// Pure-WasmGC fast path for string interpolation when all parts are literals,
    /// `String`, `Int`, or `Bool`. Eliminates all `IMP_FMT_*` Host ABI crossings.
    pub(crate) fn try_interpolate_fast(&mut self, node: HirId) -> Result<Option<u32>, String> {
        let children: Vec<HirId> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Part)
            .map(|e| e.node)
            .collect();

        let mut parts: Vec<InterpPart<'_>> = Vec::with_capacity(children.len());
        for part in children {
            let syntax = &self.mir.hir[part.index()];
            if let HirKind::String(s) = &syntax.kind {
                if !s.is_empty() {
                    parts.push(InterpPart::Literal(s.as_str()));
                }
                continue;
            }
            if let HirKind::Call = syntax.kind {
                let Some(callee) = syntax
                    .children
                    .iter()
                    .find(|e| e.role == Role::Callee)
                    .map(|e| e.node)
                else {
                    return Ok(None);
                };
                let cs = &self.mir.hir[callee.index()];
                let is_interp_fmt = matches!(cs.kind, HirKind::Field | HirKind::MethodTarget)
                    && cs.children.iter().any(|e| {
                        e.role == Role::Receiver
                            && matches!(&self.mir.hir[e.node.index()].kind, HirKind::Variable(n) if n == "\0interpolation_display")
                    })
                    && cs.children.iter().any(|e| {
                        e.role == Role::Name
                            && matches!(&self.mir.hir[e.node.index()].kind, HirKind::Name(n) if n == "fmt")
                    });
                if !is_interp_fmt {
                    return Ok(None);
                }
                let args: Vec<HirId> = syntax
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                    .collect();
                if args.len() != 2 {
                    return Ok(None);
                }
                let inner = args[0];
                let inner_ty = self.effective_ty(inner)?;
                match &self.mir.types[inner_ty.index()].constructor {
                    T::String => parts.push(InterpPart::DisplayString(inner)),
                    T::Int => parts.push(InterpPart::DisplayInt(inner)),
                    T::Bool => parts.push(InterpPart::DisplayBool(inner)),
                    _ => return Ok(None),
                }
                continue;
            }
            let p_ty = self.effective_ty(part)?;
            if self.mir.types[p_ty.index()].constructor == T::String {
                parts.push(InterpPart::DisplayString(part));
            } else {
                return Ok(None);
            }
        }

        // Two-pass zero-intermediate-allocation interpolation:
        // Pass 1 evaluates all parts in source order and accumulates exact total byte length.
        enum ReadyPart<'b> {
            Lit(&'b str),
            Str { arr: u32, start: u32, len: u32 },
            Int { val: u32, len: u32 },
            Bool { val: u32, len: u32 },
        }
        let bytes_ref = ref_concrete(true, TY_BYTES);
        let static_len: i32 = parts
            .iter()
            .filter_map(|p| match p {
                InterpPart::Literal(s) => Some(s.len() as i32),
                _ => None,
            })
            .sum();
        let total_len = self.local(ValType::I32);
        self.extend([I::I32Const(static_len), I::LocalSet(total_len)]);
        let mut ready: Vec<ReadyPart<'_>> = Vec::with_capacity(parts.len());

        for part in parts {
            match part {
                InterpPart::Literal(s) => ready.push(ReadyPart::Lit(s)),
                InterpPart::DisplayString(expr) => {
                    let arr_l = self.local(bytes_ref);
                    let start_l = self.local(ValType::I32);
                    let len_l = self.local(ValType::I32);
                    let v = self.expression(expr)?;
                    self.push_local(v);
                    self.extend([
                        I::StructGet { struct_type_index: TY_STR, field_index: 1 },
                        I::LocalSet(arr_l),
                    ]);
                    self.push_local(v);
                    self.extend([
                        I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                        I::LocalSet(start_l),
                    ]);
                    self.push_local(v);
                    self.extend([
                        I::StructGet { struct_type_index: TY_STR, field_index: 3 },
                        I::LocalGet(start_l),
                        I::I32Sub,
                        I::LocalTee(len_l),
                        I::LocalGet(total_len),
                        I::I32Add,
                        I::LocalSet(total_len),
                    ]);
                    ready.push(ReadyPart::Str {
                        arr: arr_l,
                        start: start_l,
                        len: len_l,
                    });
                }
                InterpPart::DisplayInt(expr) => {
                    let len_l = self.local(ValType::I32);
                    let val_l = self.eval_i64(expr)?;
                    self.extend([
                        I::LocalGet(val_l),
                        I::Call(self.plan.fn_int_dec_len),
                        I::LocalTee(len_l),
                        I::LocalGet(total_len),
                        I::I32Add,
                        I::LocalSet(total_len),
                    ]);
                    ready.push(ReadyPart::Int {
                        val: val_l,
                        len: len_l,
                    });
                }
                InterpPart::DisplayBool(expr) => {
                    let val_l = self.local(ValType::I32);
                    let len_l = self.local(ValType::I32);
                    let v = self.expression(expr)?;
                    self.push_local(v);
                    self.extend([
                        I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                        I::LocalTee(val_l),
                        I::I32Const(4),
                        I::I32Const(5),
                        I::LocalGet(val_l),
                        I::Select,
                        I::LocalTee(len_l),
                        I::LocalGet(total_len),
                        I::I32Add,
                        I::LocalSet(total_len),
                    ]);
                    ready.push(ReadyPart::Bool {
                        val: val_l,
                        len: len_l,
                    });
                }
            }
        }

        // Pass 2 allocates exactly one byte buffer and writes every part in place.
        let out_arr = self.local(bytes_ref);
        let offset = self.local(ValType::I32);
        self.extend([
            I::LocalGet(total_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(out_arr),
            I::I32Const(0),
            I::LocalSet(offset),
        ]);
        for part in ready {
            match part {
                ReadyPart::Lit(s) => {
                    if s.len() <= 8 {
                        for (k, &b) in s.as_bytes().iter().enumerate() {
                            self.extend([I::LocalGet(out_arr), I::LocalGet(offset)]);
                            if k > 0 {
                                self.extend([I::I32Const(k as i32), I::I32Add]);
                            }
                            self.extend([I::I32Const(i32::from(b)), I::ArraySet(TY_BYTES)]);
                        }
                    } else {
                        let seg = self.data.intern(s.as_bytes());
                        self.extend([
                            I::LocalGet(out_arr),
                            I::LocalGet(offset),
                            I::I32Const(0),
                            I::I32Const(s.len() as i32),
                            I::ArrayInitData {
                                array_type_index: TY_BYTES,
                                array_data_index: seg,
                            },
                        ]);
                    }
                    self.extend([
                        I::LocalGet(offset),
                        I::I32Const(s.len() as i32),
                        I::I32Add,
                        I::LocalSet(offset),
                    ]);
                }
                ReadyPart::Str { arr, start, len } => {
                    self.extend([
                        I::LocalGet(out_arr),
                        I::LocalGet(offset),
                        I::LocalGet(arr),
                        I::LocalGet(start),
                        I::LocalGet(len),
                        I::ArrayCopy {
                            array_type_index_dst: TY_BYTES,
                            array_type_index_src: TY_BYTES,
                        },
                        I::LocalGet(offset),
                        I::LocalGet(len),
                        I::I32Add,
                        I::LocalSet(offset),
                    ]);
                }
                ReadyPart::Int { val, len } => {
                    self.extend([
                        I::LocalGet(out_arr),
                        I::LocalGet(offset),
                        I::LocalGet(len),
                        I::LocalGet(val),
                        I::Call(self.plan.fn_write_int_bytes),
                        I::LocalGet(offset),
                        I::LocalGet(len),
                        I::I32Add,
                        I::LocalSet(offset),
                    ]);
                }
                ReadyPart::Bool { val, len } => {
                    self.extend([I::LocalGet(val), I::If(BlockType::Empty)]);
                    for (k, &b) in b"True".iter().enumerate() {
                        self.extend([I::LocalGet(out_arr), I::LocalGet(offset)]);
                        if k > 0 {
                            self.extend([I::I32Const(k as i32), I::I32Add]);
                        }
                        self.extend([I::I32Const(i32::from(b)), I::ArraySet(TY_BYTES)]);
                    }
                    self.emit(I::Else);
                    for (k, &b) in b"False".iter().enumerate() {
                        self.extend([I::LocalGet(out_arr), I::LocalGet(offset)]);
                        if k > 0 {
                            self.extend([I::I32Const(k as i32), I::I32Add]);
                        }
                        self.extend([I::I32Const(i32::from(b)), I::ArraySet(TY_BYTES)]);
                    }
                    self.extend([
                        I::End,
                        I::LocalGet(offset),
                        I::LocalGet(len),
                        I::I32Add,
                        I::LocalSet(offset),
                    ]);
                }
            }
        }

        let out = self.local(ref_concrete(true, TY_STR));
        let _ = ref_abstract(true, AbstractHeapType::Any);
        self.push_node_loc(node)?;
        self.extend([
            I::LocalGet(out_arr),
            I::RefAsNonNull,
            I::I32Const(0),
            I::LocalGet(total_len),
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(Some(out))
    }
}
