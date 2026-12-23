//! Thin exported WasmGC trampolines + scratch linear memory for JS hosts (no host ABI changes).
use crate::types::{
    Manifest, TY_ANY_ARR, TY_BYTES, TY_BYTES_VAL, TY_FLOAT, TY_HANDLE, TY_INT, TY_STR,
    TypeRegistry, ref_abstract, ref_concrete,
};
use telora_core::mir::TypeId;
use wasm_encoder::{
    AbstractHeapType, BlockType, Function, HeapType, Instruction as I, MemArg, ValType,
};

pub struct TrampolineFunc {
    pub name: &'static str,
    pub ty_idx: u32,
    pub func: Function,
}

fn mem0() -> MemArg {
    MemArg {
        offset: 0,
        align: 0,
        memory_index: 0,
    }
}

pub fn build_js_trampolines(
    types: &mut TypeRegistry,
    manifest: &Manifest,
    service_diag_array_ty: Option<TypeId>,
) -> Vec<TrampolineFunc> {
    let mut out = Vec::new();
    let arr_r = ref_abstract(false, AbstractHeapType::Array);
    let str_r = ref_abstract(false, AbstractHeapType::Struct);
    let any_opt = ref_abstract(true, AbstractHeapType::Any);
    let any_arr_r = ref_concrete(false, TY_ANY_ARR);

    // 1. __telora_gc_mem_ensure(needed: i32) -> i32
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![ValType::I32]);
        let mut f = Function::new([(1, ValType::I32), (1, ValType::I32)]);
        // local 1: cur_pages, local 2: needed_pages
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32LeS);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::I32Const(65535));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Const(16));
        f.instruction(&I::I32ShrU);
        f.instruction(&I::LocalSet(2));
        f.instruction(&I::MemorySize(0));
        f.instruction(&I::LocalTee(1));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Sub);
        f.instruction(&I::MemoryGrow(0));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32GeS);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_mem_ensure",
            ty_idx,
            func: f,
        });
    }

    // 2. __telora_gc_bytes_from_mem(ptr: i32, len: i32) -> (ref $TY_BYTES)
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I32, ValType::I32], vec![arr_r]);
        let mut f = Function::new([(1, ref_concrete(true, TY_BYTES)), (1, ValType::I32)]);
        // local 2: arr, local 3: i
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::ArrayNewDefault(TY_BYTES));
        f.instruction(&I::LocalSet(2));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::Block(BlockType::Empty));
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(1));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load8U(mem0()));
        f.instruction(&I::ArraySet(TY_BYTES));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::Br(0));
        f.instruction(&I::End);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_bytes_from_mem",
            ty_idx,
            func: f,
        });
    }

    // 3. __telora_gc_bytes_to_mem(arr: (ref array), start: i32, end: i32, ptr: i32) -> i32
    {
        let ty_idx = types.alloc_fn_type(
            vec![arr_r, ValType::I32, ValType::I32, ValType::I32],
            vec![ValType::I32],
        );
        let mut f = Function::new([(1, ref_concrete(true, TY_BYTES)), (1, ValType::I32), (1, ValType::I32)]);
        // local 4: bytes, local 5: len, local 6: i
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::I32Sub);
        f.instruction(&I::LocalTee(5));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32LeS);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::Block(BlockType::Empty));
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(1));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Add);
        f.instruction(&I::ArrayGetU(TY_BYTES));
        f.instruction(&I::I32Store8(mem0()));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::Br(0));
        f.instruction(&I::End);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_bytes_to_mem",
            ty_idx,
            func: f,
        });
    }

    // 4 & 5. __telora_gc_str_new / __telora_gc_bytes_val_new (loc: i64, ptr: i32, len: i32) -> (ref struct)
    for (name, struct_idx) in [
        ("__telora_gc_str_new", TY_STR),
        ("__telora_gc_bytes_val_new", TY_BYTES_VAL),
    ] {
        let ty_idx = types.alloc_fn_type(
            vec![ValType::I64, ValType::I32, ValType::I32],
            vec![str_r],
        );
        let mut f = Function::new([(1, ref_concrete(true, TY_BYTES)), (1, ValType::I32)]);
        // local 3: arr, local 4: i
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::ArrayNewDefault(TY_BYTES));
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::Block(BlockType::Empty));
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(1));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Add);
        f.instruction(&I::I32Load8U(mem0()));
        f.instruction(&I::ArraySet(TY_BYTES));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(4));
        f.instruction(&I::Br(0));
        f.instruction(&I::End);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::StructNew(struct_idx));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name,
            ty_idx,
            func: f,
        });
    }

    // 6. __telora_gc_str_len / __telora_gc_bytes_val_len (s: (ref struct)) -> i32
    for (name, struct_idx) in [
        ("__telora_gc_str_len", TY_STR),
        ("__telora_gc_bytes_val_len", TY_BYTES_VAL),
    ] {
        let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
        let mut f = Function::new([(1, ref_concrete(true, struct_idx))]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(struct_idx)));
        f.instruction(&I::LocalTee(1));
        f.instruction(&I::StructGet {
            struct_type_index: struct_idx,
            field_index: 3,
        });
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::StructGet {
            struct_type_index: struct_idx,
            field_index: 2,
        });
        f.instruction(&I::I32Sub);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name,
            ty_idx,
            func: f,
        });
    }

    // 7. __telora_gc_str_to_mem / __telora_gc_bytes_val_to_mem (s: (ref struct), ptr: i32) -> i32
    for (name, struct_idx) in [
        ("__telora_gc_str_to_mem", TY_STR),
        ("__telora_gc_bytes_val_to_mem", TY_BYTES_VAL),
    ] {
        let ty_idx = types.alloc_fn_type(vec![str_r, ValType::I32], vec![ValType::I32]);
        let mut f = Function::new([
            (1, ref_concrete(true, struct_idx)),
            (1, ref_concrete(true, TY_BYTES)),
            (1, ValType::I32),
            (1, ValType::I32),
            (1, ValType::I32),
        ]);
        // 2: sr, 3: bytes, 4: start, 5: len, 6: i
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(struct_idx)));
        f.instruction(&I::LocalTee(2));
        f.instruction(&I::StructGet {
            struct_type_index: struct_idx,
            field_index: 1,
        });
        f.instruction(&I::LocalSet(3));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::StructGet {
            struct_type_index: struct_idx,
            field_index: 2,
        });
        f.instruction(&I::LocalTee(4));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::StructGet {
            struct_type_index: struct_idx,
            field_index: 3,
        });
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::I32Sub);
        f.instruction(&I::LocalSet(5));
        f.instruction(&I::Drop);
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::I32LeS);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::Return);
        f.instruction(&I::End);
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::Block(BlockType::Empty));
        f.instruction(&I::Loop(BlockType::Empty));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::I32GeU);
        f.instruction(&I::BrIf(1));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Add);
        f.instruction(&I::ArrayGetU(TY_BYTES));
        f.instruction(&I::I32Store8(mem0()));
        f.instruction(&I::LocalGet(6));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(6));
        f.instruction(&I::Br(0));
        f.instruction(&I::End);
        f.instruction(&I::End);
        f.instruction(&I::LocalGet(5));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name,
            ty_idx,
            func: f,
        });
    }

    // 8. __telora_gc_str_loc(s: (ref struct)) -> i64
    {
        let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I64]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_STR)));
        f.instruction(&I::StructGet {
            struct_type_index: TY_STR,
            field_index: 0,
        });
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_str_loc",
            ty_idx,
            func: f,
        });
    }

    // 9 & 10. __telora_gc_int_new / __telora_gc_float_new
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I64, ValType::I64], vec![str_r]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::StructNew(TY_INT));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_int_new",
            ty_idx,
            func: f,
        });
    }
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I64, ValType::F64], vec![str_r]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::StructNew(TY_FLOAT));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_float_new",
            ty_idx,
            func: f,
        });
    }

    // 11. __telora_gc_handle_val(s: (ref struct)) -> i32
    {
        let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_HANDLE)));
        f.instruction(&I::StructGet {
            struct_type_index: TY_HANDLE,
            field_index: 1,
        });
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_handle_val",
            ty_idx,
            func: f,
        });
    }

    // 12-15. __telora_gc_any_arr_*
    {
        let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![arr_r]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::ArrayNewDefault(TY_ANY_ARR));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_any_arr_new",
            ty_idx,
            func: f,
        });
    }
    {
        let ty_idx = types.alloc_fn_type(vec![arr_r], vec![ValType::I32]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_ANY_ARR)));
        f.instruction(&I::ArrayLen);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_any_arr_len",
            ty_idx,
            func: f,
        });
    }
    {
        let ty_idx = types.alloc_fn_type(vec![arr_r, ValType::I32], vec![any_opt]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_ANY_ARR)));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::ArrayGet(TY_ANY_ARR));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_any_arr_get",
            ty_idx,
            func: f,
        });
    }
    {
        let ty_idx = types.alloc_fn_type(vec![arr_r, ValType::I32, any_opt], vec![]);
        let mut f = Function::new([]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_ANY_ARR)));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::ArraySet(TY_ANY_ARR));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_any_arr_set",
            ty_idx,
            func: f,
        });
    }
    let _ = any_arr_r;

    // 16. Semantic Value helpers (when manifest.value_type is present)
    if let Some(vty) = manifest.value_type
        && let Some(vinfo) = manifest.types.get(vty as usize)
        && let Some(value_base_w) = vinfo.wasm_type
    {
        let variant = |name: &str| -> Option<(i32, u32, Option<u32>)> {
            vinfo
                .variants
                .iter()
                .enumerate()
                .find(|(_, v)| v.name == name)
                .map(|(i, v)| (i as i32, v.wasm_type, v.payload))
        };
        if let (
            Some((tag_none, w_none, _)),
            Some((tag_true, w_true, _)),
            Some((tag_false, w_false, _)),
            Some((tag_int, w_int, _)),
            Some((tag_float, w_float, _)),
            Some((tag_str, w_str, _)),
            Some((tag_arr, w_arr, Some(arr_ty_id))),
            Some((tag_obj, w_obj, Some(obj_ty_id))),
        ) = (
            variant("None"),
            variant("True"),
            variant("False"),
            variant("Int"),
            variant("Float"),
            variant("String"),
            variant("Array"),
            variant("Object"),
        ) && let Some(arr_info) = manifest.types.get(arr_ty_id as usize)
            && let Some(arr_view_w) = arr_info.wasm_type
            && let Some(arr_back_w) = arr_info.backing_type
            && let Some(obj_info) = manifest.types.get(obj_ty_id as usize)
            && let Some(dict_w) = obj_info.wasm_type
            && let Some(dict_keys_w) = obj_info.backing_type
            && let Some(dict_vals_w) = obj_info.backing_val_type
        {
            // __telora_gc_val_none(loc: i64) -> (ref struct)
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_none));
                f.instruction(&I::StructNew(w_none));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_none", ty_idx, func: f });
            }
            // __telora_gc_val_bool(loc: i64, b: i32) -> (ref struct)
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, ValType::I32], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::If(BlockType::Result(str_r)));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_true));
                f.instruction(&I::StructNew(w_true));
                f.instruction(&I::Else);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_false));
                f.instruction(&I::StructNew(w_false));
                f.instruction(&I::End);
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_bool", ty_idx, func: f });
            }
            // __telora_gc_val_int(loc: i64, v: i64) -> (ref struct)
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, ValType::I64], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_int));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::StructNew(TY_INT));
                f.instruction(&I::StructNew(w_int));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_int", ty_idx, func: f });
            }
            // __telora_gc_val_float(loc: i64, v: f64) -> (ref struct)
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, ValType::F64], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_float));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::StructNew(TY_FLOAT));
                f.instruction(&I::StructNew(w_float));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_float", ty_idx, func: f });
            }
            // __telora_gc_val_str(loc: i64, s: (ref struct)) -> (ref struct)
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, str_r], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_str));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_STR)));
                f.instruction(&I::StructNew(w_str));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_str", ty_idx, func: f });
            }
            if let Some((tag_bytes, w_bytes, _)) = variant("Bytes") {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, str_r], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_bytes));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES_VAL)));
                f.instruction(&I::StructNew(w_bytes));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_bytes", ty_idx, func: f });
            }
            for (vname, fname) in [
                ("LocalDate", "__telora_gc_val_local_date"),
                ("LocalTime", "__telora_gc_val_local_time"),
                ("LocalDateTime", "__telora_gc_val_local_date_time"),
                ("OffsetDateTime", "__telora_gc_val_offset_date_time"),
            ] {
                if let Some((tag_v, w_v, _)) = variant(vname) {
                    let ty_idx = types.alloc_fn_type(vec![ValType::I64, str_r], vec![str_r]);
                    let mut f = Function::new([]);
                    f.instruction(&I::LocalGet(0));
                    f.instruction(&I::I32Const(tag_v));
                    f.instruction(&I::LocalGet(1));
                    f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_STR)));
                    f.instruction(&I::StructNew(w_v));
                    f.instruction(&I::End);
                    out.push(TrampolineFunc { name: fname, ty_idx, func: f });
                }
            }
            // Array backing construction
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![arr_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::ArrayNewDefault(arr_back_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_arr_backing_new", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![arr_r, ValType::I32, str_r], vec![]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(arr_back_w)));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_base_w)));
                f.instruction(&I::ArraySet(arr_back_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_arr_backing_set", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, arr_r, ValType::I32], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_arr));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(arr_back_w)));
                f.instruction(&I::I32Const(0));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::StructNew(arr_view_w));
                f.instruction(&I::StructNew(w_arr));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_arr_new", ty_idx, func: f });
            }
            // Dict / Object backing construction
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![arr_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::ArrayNewDefault(dict_keys_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_dict_keys_new", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![arr_r, ValType::I32, str_r], vec![]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(dict_keys_w)));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_STR)));
                f.instruction(&I::ArraySet(dict_keys_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_dict_keys_set", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I32], vec![arr_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::ArrayNewDefault(dict_vals_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_dict_vals_new", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![arr_r, ValType::I32, str_r], vec![]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(dict_vals_w)));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_base_w)));
                f.instruction(&I::ArraySet(dict_vals_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_dict_vals_set", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(
                    vec![ValType::I64, arr_r, arr_r, ValType::I32],
                    vec![str_r],
                );
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(dict_keys_w)));
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(dict_vals_w)));
                f.instruction(&I::LocalGet(3));
                f.instruction(&I::StructNew(dict_w));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_dict_new", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![ValType::I64, str_r], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(tag_obj));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(dict_w)));
                f.instruction(&I::StructNew(w_obj));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_object_new", ty_idx, func: f });
            }

            // Inspection for json_stringify & Value loc
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I64]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_base_w)));
                f.instruction(&I::StructGet { struct_type_index: value_base_w, field_index: 0 });
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_loc", ty_idx, func: f });
            }
            // __telora_gc_val_tag(v: (ref struct)) -> canonical i32 (0..12 or -1)
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
                let mut f = Function::new([(1, ValType::I32)]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(value_base_w)));
                f.instruction(&I::StructGet { struct_type_index: value_base_w, field_index: 1 });
                f.instruction(&I::LocalSet(1));
                let mut mapping = vec![
                    (tag_none, 0i32),
                    (tag_true, 1),
                    (tag_false, 2),
                    (tag_int, 3),
                    (tag_float, 4),
                    (tag_str, 5),
                    (tag_arr, 6),
                    (tag_obj, 7),
                ];
                for (vname, canon) in [
                    ("Bytes", 8i32),
                    ("LocalDate", 9),
                    ("LocalTime", 10),
                    ("LocalDateTime", 11),
                    ("OffsetDateTime", 12),
                ] {
                    if let Some((raw, _, _)) = variant(vname) {
                        mapping.push((raw, canon));
                    }
                }
                for (raw, canon) in mapping {
                    f.instruction(&I::LocalGet(1));
                    f.instruction(&I::I32Const(raw));
                    f.instruction(&I::I32Eq);
                    f.instruction(&I::If(BlockType::Empty));
                    f.instruction(&I::I32Const(canon));
                    f.instruction(&I::Return);
                    f.instruction(&I::End);
                }
                f.instruction(&I::I32Const(-1));
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_tag", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I64]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_int)));
                f.instruction(&I::StructGet { struct_type_index: w_int, field_index: 2 });
                f.instruction(&I::StructGet { struct_type_index: TY_INT, field_index: 1 });
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_as_int", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::F64]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_float)));
                f.instruction(&I::StructGet { struct_type_index: w_float, field_index: 2 });
                f.instruction(&I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 });
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_as_float", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_str)));
                f.instruction(&I::StructGet { struct_type_index: w_str, field_index: 2 });
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_as_str", ty_idx, func: f });
            }
            for (vname, fname) in [
                ("Bytes", "__telora_gc_val_as_bytes"),
                ("LocalDate", "__telora_gc_val_as_local_date"),
                ("LocalTime", "__telora_gc_val_as_local_time"),
                ("LocalDateTime", "__telora_gc_val_as_local_date_time"),
                ("OffsetDateTime", "__telora_gc_val_as_offset_date_time"),
            ] {
                if let Some((_, w_v, _)) = variant(vname) {
                    let ty_idx = types.alloc_fn_type(vec![str_r], vec![str_r]);
                    let mut f = Function::new([]);
                    f.instruction(&I::LocalGet(0));
                    f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_v)));
                    f.instruction(&I::StructGet { struct_type_index: w_v, field_index: 2 });
                    f.instruction(&I::End);
                    out.push(TrampolineFunc { name: fname, ty_idx, func: f });
                }
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
                let mut f = Function::new([(1, ref_concrete(true, arr_view_w))]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_arr)));
                f.instruction(&I::StructGet { struct_type_index: w_arr, field_index: 2 });
                f.instruction(&I::LocalTee(1));
                f.instruction(&I::StructGet { struct_type_index: arr_view_w, field_index: 3 });
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::StructGet { struct_type_index: arr_view_w, field_index: 2 });
                f.instruction(&I::I32Sub);
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_arr_len", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r, ValType::I32], vec![str_r]);
                let mut f = Function::new([(1, ref_concrete(true, arr_view_w))]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_arr)));
                f.instruction(&I::StructGet { struct_type_index: w_arr, field_index: 2 });
                f.instruction(&I::LocalTee(2));
                f.instruction(&I::StructGet { struct_type_index: arr_view_w, field_index: 1 });
                f.instruction(&I::LocalGet(2));
                f.instruction(&I::StructGet { struct_type_index: arr_view_w, field_index: 2 });
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::I32Add);
                f.instruction(&I::ArrayGet(arr_back_w));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_arr_get", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_obj)));
                f.instruction(&I::StructGet { struct_type_index: w_obj, field_index: 2 });
                f.instruction(&I::StructGet { struct_type_index: dict_w, field_index: 3 });
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_obj_len", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r, ValType::I32], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_obj)));
                f.instruction(&I::StructGet { struct_type_index: w_obj, field_index: 2 });
                f.instruction(&I::StructGet { struct_type_index: dict_w, field_index: 1 });
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::ArrayGet(dict_keys_w));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_obj_key", ty_idx, func: f });
            }
            {
                let ty_idx = types.alloc_fn_type(vec![str_r, ValType::I32], vec![str_r]);
                let mut f = Function::new([]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(w_obj)));
                f.instruction(&I::StructGet { struct_type_index: w_obj, field_index: 2 });
                f.instruction(&I::StructGet { struct_type_index: dict_w, field_index: 2 });
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::ArrayGet(dict_vals_w));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::End);
                out.push(TrampolineFunc { name: "__telora_gc_val_obj_val", ty_idx, func: f });
            }
        }
    }

    // 17. Diagnostic array readers (for service_reply in MainService artifacts)
    if let Some(diag_arr_ty) = service_diag_array_ty
        && let Some(da_info) = manifest.types.get(diag_arr_ty.index())
        && let (Some(da_view_w), Some(da_back_w), Some(diag_ty_id)) =
            (da_info.wasm_type, da_info.backing_type, da_info.elem)
        && let Some(d_info) = manifest.types.get(diag_ty_id as usize)
        && let Some(d_w) = d_info.wasm_type
    {
        let d_pos = |name: &str| d_info.fields.iter().position(|f| f.name == name);
        if let (Some(sev_pos), Some(msg_pos), Some(locs_pos)) =
            (d_pos("severity"), d_pos("message"), d_pos("locs"))
        {
            let sev_ty_id = d_info.fields[sev_pos].ty;
            let sr_arr_ty_id = d_info.fields[locs_pos].ty;
            if let (Some(sev_info), Some(sra_info)) = (
                manifest.types.get(sev_ty_id as usize),
                manifest.types.get(sr_arr_ty_id as usize),
            ) && let (
                Some(sev_w),
                Some(sra_view_w),
                Some(sra_back_w),
                Some(sr_ty_id),
            ) = (
                sev_info.wasm_type,
                sra_info.wasm_type,
                sra_info.backing_type,
                sra_info.elem,
            ) && let Some(sr_info) = manifest.types.get(sr_ty_id as usize)
                && let Some(sr_w) = sr_info.wasm_type
            {
                let sr_pos = |name: &str| sr_info.fields.iter().position(|f| f.name == name);
                if let (Some(src_pos), Some(start_pos), Some(end_pos)) =
                    (sr_pos("source"), sr_pos("start"), sr_pos("end"))
                {
                    let sp_ty_id = sr_info.fields[start_pos].ty;
                    if let Some(sp_info) = manifest.types.get(sp_ty_id as usize)
                        && let Some(sp_w) = sp_info.wasm_type
                        && let (Some(line_pos), Some(off_pos)) = (
                            sp_info.fields.iter().position(|f| f.name == "line"),
                            sp_info.fields.iter().position(|f| f.name == "offset"),
                        )
                    {
                        let sev_err = sev_info.variants.iter().position(|v| v.name == "Error").unwrap_or(0) as i32;
                        let sev_warn = sev_info.variants.iter().position(|v| v.name == "Warning").unwrap_or(1) as i32;
                        let sev_info_tag = sev_info.variants.iter().position(|v| v.name == "Info").unwrap_or(2) as i32;

                        // __telora_gc_diag_arr_len(a: (ref null any)) -> i32
                        {
                            let ty_idx = types.alloc_fn_type(vec![any_opt], vec![ValType::I32]);
                            let mut f = Function::new([(1, ref_concrete(true, da_view_w))]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefIsNull);
                            f.instruction(&I::If(BlockType::Empty));
                            f.instruction(&I::I32Const(0));
                            f.instruction(&I::Return);
                            f.instruction(&I::End);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(da_view_w)));
                            f.instruction(&I::LocalTee(1));
                            f.instruction(&I::StructGet { struct_type_index: da_view_w, field_index: 3 });
                            f.instruction(&I::LocalGet(1));
                            f.instruction(&I::StructGet { struct_type_index: da_view_w, field_index: 2 });
                            f.instruction(&I::I32Sub);
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_arr_len", ty_idx, func: f });
                        }
                        // __telora_gc_diag_arr_get(a: (ref null any), idx: i32) -> (ref struct)
                        {
                            let ty_idx = types.alloc_fn_type(vec![any_opt, ValType::I32], vec![str_r]);
                            let mut f = Function::new([(1, ref_concrete(true, da_view_w))]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(da_view_w)));
                            f.instruction(&I::LocalTee(2));
                            f.instruction(&I::StructGet { struct_type_index: da_view_w, field_index: 1 });
                            f.instruction(&I::LocalGet(2));
                            f.instruction(&I::StructGet { struct_type_index: da_view_w, field_index: 2 });
                            f.instruction(&I::LocalGet(1));
                            f.instruction(&I::I32Add);
                            f.instruction(&I::ArrayGet(da_back_w));
                            f.instruction(&I::RefAsNonNull);
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_arr_get", ty_idx, func: f });
                        }
                        // __telora_gc_diag_severity(d: (ref struct)) -> i32 (0=Error, 1=Warning, 2=Info)
                        {
                            let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
                            let mut f = Function::new([(1, ValType::I32)]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(d_w)));
                            f.instruction(&I::StructGet {
                                struct_type_index: d_w,
                                field_index: 1 + sev_pos as u32,
                            });
                            f.instruction(&I::StructGet {
                                struct_type_index: sev_w,
                                field_index: 1,
                            });
                            f.instruction(&I::LocalSet(1));
                            for (raw, canon) in [(sev_err, 0i32), (sev_warn, 1), (sev_info_tag, 2)] {
                                f.instruction(&I::LocalGet(1));
                                f.instruction(&I::I32Const(raw));
                                f.instruction(&I::I32Eq);
                                f.instruction(&I::If(BlockType::Empty));
                                f.instruction(&I::I32Const(canon));
                                f.instruction(&I::Return);
                                f.instruction(&I::End);
                            }
                            f.instruction(&I::I32Const(2));
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_severity", ty_idx, func: f });
                        }
                        // __telora_gc_diag_message(d: (ref struct)) -> (ref struct)
                        {
                            let ty_idx = types.alloc_fn_type(vec![str_r], vec![str_r]);
                            let mut f = Function::new([]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(d_w)));
                            f.instruction(&I::StructGet {
                                struct_type_index: d_w,
                                field_index: 1 + msg_pos as u32,
                            });
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_message", ty_idx, func: f });
                        }
                        // __telora_gc_diag_locs_len(d: (ref struct)) -> i32
                        {
                            let ty_idx = types.alloc_fn_type(vec![str_r], vec![ValType::I32]);
                            let mut f = Function::new([(1, ref_concrete(true, sra_view_w))]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(d_w)));
                            f.instruction(&I::StructGet {
                                struct_type_index: d_w,
                                field_index: 1 + locs_pos as u32,
                            });
                            f.instruction(&I::LocalTee(1));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 3 });
                            f.instruction(&I::LocalGet(1));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 2 });
                            f.instruction(&I::I32Sub);
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_locs_len", ty_idx, func: f });
                        }
                        // __telora_gc_diag_loc_source(d: (ref struct), idx: i32) -> (ref struct)
                        {
                            let ty_idx = types.alloc_fn_type(vec![str_r, ValType::I32], vec![str_r]);
                            let mut f = Function::new([(1, ref_concrete(true, sra_view_w))]);
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(d_w)));
                            f.instruction(&I::StructGet {
                                struct_type_index: d_w,
                                field_index: 1 + locs_pos as u32,
                            });
                            f.instruction(&I::LocalTee(2));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 1 });
                            f.instruction(&I::LocalGet(2));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 2 });
                            f.instruction(&I::LocalGet(1));
                            f.instruction(&I::I32Add);
                            f.instruction(&I::ArrayGet(sra_back_w));
                            f.instruction(&I::RefAsNonNull);
                            f.instruction(&I::StructGet {
                                struct_type_index: sr_w,
                                field_index: 1 + src_pos as u32,
                            });
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_loc_source", ty_idx, func: f });
                        }
                        // __telora_gc_diag_loc_point(d: (ref struct), idx: i32, which: i32) -> i64
                        // which: 0=start.line, 1=start.offset, 2=end.line, 3=end.offset
                        {
                            let ty_idx = types.alloc_fn_type(
                                vec![str_r, ValType::I32, ValType::I32],
                                vec![ValType::I64],
                            );
                            let mut f = Function::new([
                                (1, ref_concrete(true, sra_view_w)),
                                (1, ref_concrete(true, sr_w)),
                                (1, ref_concrete(true, sp_w)),
                            ]);
                            // 3: sra, 4: sr, 5: sp
                            f.instruction(&I::LocalGet(0));
                            f.instruction(&I::RefCastNonNull(HeapType::Concrete(d_w)));
                            f.instruction(&I::StructGet {
                                struct_type_index: d_w,
                                field_index: 1 + locs_pos as u32,
                            });
                            f.instruction(&I::LocalTee(3));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 1 });
                            f.instruction(&I::LocalGet(3));
                            f.instruction(&I::StructGet { struct_type_index: sra_view_w, field_index: 2 });
                            f.instruction(&I::LocalGet(1));
                            f.instruction(&I::I32Add);
                            f.instruction(&I::ArrayGet(sra_back_w));
                            f.instruction(&I::RefAsNonNull);
                            f.instruction(&I::LocalSet(4));
                            f.instruction(&I::LocalGet(2));
                            f.instruction(&I::I32Const(2));
                            f.instruction(&I::I32LtS);
                            f.instruction(&I::If(BlockType::Result(ref_concrete(false, sp_w))));
                            f.instruction(&I::LocalGet(4));
                            f.instruction(&I::StructGet {
                                struct_type_index: sr_w,
                                field_index: 1 + start_pos as u32,
                            });
                            f.instruction(&I::Else);
                            f.instruction(&I::LocalGet(4));
                            f.instruction(&I::StructGet {
                                struct_type_index: sr_w,
                                field_index: 1 + end_pos as u32,
                            });
                            f.instruction(&I::End);
                            f.instruction(&I::LocalSet(5));
                            f.instruction(&I::LocalGet(2));
                            f.instruction(&I::I32Const(1));
                            f.instruction(&I::I32And);
                            f.instruction(&I::I32Eqz);
                            f.instruction(&I::If(BlockType::Result(ValType::I64)));
                            f.instruction(&I::LocalGet(5));
                            f.instruction(&I::StructGet {
                                struct_type_index: sp_w,
                                field_index: 1 + line_pos as u32,
                            });
                            f.instruction(&I::StructGet { struct_type_index: TY_INT, field_index: 1 });
                            f.instruction(&I::Else);
                            f.instruction(&I::LocalGet(5));
                            f.instruction(&I::StructGet {
                                struct_type_index: sp_w,
                                field_index: 1 + off_pos as u32,
                            });
                            f.instruction(&I::StructGet { struct_type_index: TY_INT, field_index: 1 });
                            f.instruction(&I::End);
                            f.instruction(&I::End);
                            out.push(TrampolineFunc { name: "__telora_gc_diag_loc_point", ty_idx, func: f });
                        }
                    }
                }
            }
        }
    }

    out
}
