//! Thin JSON-bytes exported trampolines for JS / Node.js WasmGC hosts.
//! Eliminates `TypePres` struct-layout reflection in JS by reusing the module's
//! own pure-WasmGC JSON parser/encoder and `Special::Decode` functions.
use crate::{
    codegen::CompileMode,
    emit_json_encode::INITIAL_JSON_BUF_CAP,
    host_abi::IMP_DATA_PARSE,
    js_trampolines::TrampolineFunc,
    plan::{Key, Plan, Special},
    types::{TY_BYTES, TY_JSON_BUF, TY_STR, TypeRegistry, ref_abstract, ref_concrete},
};
use telora_core::mir::{Mir, SymbolId, TypeConstructor as T, TypeId};
use wasm_encoder::{AbstractHeapType, BlockType, Function, HeapType, Instruction as I, ValType};

pub struct JsHelperRefs {
    pub mem_ensure: u32,
    pub bytes_from_mem: u32,
    pub bytes_to_mem: u32,
    pub root: u32,
    pub apply_root: Option<u32>,
    pub sdk_call: Option<u32>,
    pub sdk_stage0_call: Option<u32>,
}

/// Emit `bytes_local` -> `out_val_local` (tries `plan.fn_json_parse`, falls back to `IMP_DATA_PARSE`).
fn emit_parse_bytes_to_val(
    f: &mut Function,
    plan: &Plan,
    val_w: u32,
    bytes_l: u32,
    len_l: u32,
    loc_expr: Option<u32>,
    out_val_l: u32,
    tmp_struct_l: u32,
) {
    let val_heap = HeapType::Concrete(val_w);
    if let Some(fn_parse) = plan.fn_json_parse {
        f.instruction(&I::LocalGet(bytes_l));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalGet(len_l));
        match loc_expr {
            Some(l) => f.instruction(&I::LocalGet(l)),
            None => f.instruction(&I::I64Const(0)),
        };
        f.instruction(&I::Call(fn_parse));
        f.instruction(&I::LocalSet(out_val_l));
        f.instruction(&I::LocalGet(out_val_l));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(BlockType::Empty));
    }

    // Fallback: host IMP_DATA_PARSE (handles escapes, floats, >16 KiB, duplicate keys, etc.)
    f.instruction(&I::I32Const(1)); // Format::Json
    f.instruction(&I::LocalGet(bytes_l));
    f.instruction(&I::RefAsNonNull);
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len_l));
    match loc_expr {
        Some(l) => {
            f.instruction(&I::LocalGet(l));
            f.instruction(&I::LocalGet(l));
        }
        None => {
            f.instruction(&I::I64Const(0));
            f.instruction(&I::I64Const(0));
        }
    }
    f.instruction(&I::Call(IMP_DATA_PARSE));
    f.instruction(&I::LocalTee(tmp_struct_l));
    f.instruction(&I::RefIsNull);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::RefNull(val_heap));
    f.instruction(&I::LocalSet(out_val_l));
    f.instruction(&I::Else);
    f.instruction(&I::LocalGet(tmp_struct_l));
    f.instruction(&I::RefCastNonNull(val_heap));
    f.instruction(&I::LocalSet(out_val_l));
    f.instruction(&I::End);

    if plan.fn_json_parse.is_some() {
        f.instruction(&I::End);
    }
}

/// Emit copying `buf_l` (`ref null $TY_JSON_BUF`) to linear memory offset 0 and returning its length,
/// or `-1` if `mem_ensure` fails.
fn emit_buf_to_mem0_return(f: &mut Function, refs: &JsHelperRefs, buf_l: u32, len_l: u32) {
    f.instruction(&I::LocalGet(buf_l));
    f.instruction(&I::StructGet {
        struct_type_index: TY_JSON_BUF,
        field_index: 1,
    });
    f.instruction(&I::LocalTee(len_l));
    f.instruction(&I::Call(refs.mem_ensure));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::I32Const(-1));
    f.instruction(&I::Return);
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(buf_l));
    f.instruction(&I::StructGet {
        struct_type_index: TY_JSON_BUF,
        field_index: 0,
    });
    f.instruction(&I::I32Const(0));
    f.instruction(&I::LocalGet(len_l));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Call(refs.bytes_to_mem));
}

fn emit_alloc_json_buf(f: &mut Function, buf_l: u32) {
    f.instruction(&I::I32Const(INITIAL_JSON_BUF_CAP));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::StructNew(TY_JSON_BUF));
    f.instruction(&I::LocalSet(buf_l));
}

fn emit_empty_str(f: &mut Function) {
    f.instruction(&I::I64Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::ArrayNewDefault(TY_BYTES));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::StructNew(TY_STR));
}

pub fn build_js_json_trampolines(
    mir: &Mir,
    types: &mut TypeRegistry,
    plan: &Plan,
    mode: CompileMode,
    root_ty: TypeId,
    sdk_ops_count: usize,
    sdk_stage0: &[SymbolId],
    refs: &JsHelperRefs,
) -> Vec<TrampolineFunc> {
    let mut out = Vec::new();
    let any_opt = ref_abstract(true, AbstractHeapType::Any);
    let bytes_opt = ref_concrete(true, TY_BYTES);
    let struct_opt = ref_abstract(true, AbstractHeapType::Struct);
    let buf_opt = ref_concrete(true, TY_JSON_BUF);

    // 1. __telora_gc_json_to_val(ptr: i32, len: i32, loc: i64) -> (ref null any)
    if let Some(vty_id) = types.value_type_id
        && let Some(val_w) = types.wasm_type(vty_id)
    {
        let ty_idx = types.alloc_fn_type(
            vec![ValType::I32, ValType::I32, ValType::I64],
            vec![any_opt],
        );
        // params: 0=ptr, 1=len, 2=loc
        // locals: 3=bytes, 4=val, 5=tmp_struct
        let mut f = Function::new([
            (1, bytes_opt),
            (1, ref_concrete(true, val_w)),
            (1, struct_opt),
        ]);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::Call(refs.bytes_from_mem));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
        f.instruction(&I::LocalSet(3));
        emit_parse_bytes_to_val(&mut f, plan, val_w, 3, 1, Some(2), 4, 5);
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_gc_json_to_val",
            ty_idx,
            func: f,
        });
    }

    // 2. __telora_js_eval_json() -> i32 (Export mode, direct JSON encoder for root_ty)
    if mode == CompileMode::Export
        && plan.fn_json_buf_ensure.is_some()
        && let Some(&enc_fn) = plan.json_direct_encoders.get(&root_ty)
        && let Some(root_w) = types.wasm_type(root_ty)
    {
        let ty_idx = types.alloc_fn_type(vec![], vec![ValType::I32]);
        // locals: 0=root_val, 1=buf, 2=len
        let mut f = Function::new([
            (1, ref_concrete(true, root_w)),
            (1, buf_opt),
            (1, ValType::I32),
        ]);
        f.instruction(&I::Call(refs.root));
        f.instruction(&I::LocalTee(0));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        emit_alloc_json_buf(&mut f, 1);
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::LocalGet(0));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::I64Const(0));
        f.instruction(&I::Call(enc_fn));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        emit_buf_to_mem0_return(&mut f, refs, 1, 2);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_js_eval_json",
            ty_idx,
            func: f,
        });
    }

    // 3. __telora_js_invoke1_json(in_ptr: i32, in_len: i32) -> i32
    if mode == CompileMode::Export
        && let Some(apply_root_fn) = refs.apply_root
        && plan.fn_json_buf_ensure.is_some()
        && let Some(vty_id) = types.value_type_id
        && let Some(val_w) = types.wasm_type(vty_id)
        && mir.types[root_ty.index()].constructor == T::Function
        && mir.types[root_ty.index()].arguments.len() == 2
    {
        let arg_ty = mir.types[root_ty.index()].arguments[0];
        let ret_ty = mir.types[root_ty.index()].arguments[1];
        let decode_key = Key {
            special: Special::Decode(vty_id, arg_ty),
            callable: true,
            ..plan.root
        };
        if let (Some(&dec_fn), Some(&enc_fn), Some(arg_w), Some(ret_w)) = (
            plan.functions.get(&decode_key),
            plan.json_direct_encoders.get(&ret_ty),
            types.wasm_type(arg_ty),
            types.wasm_type(ret_ty),
        ) {
            let ty_idx = types.alloc_fn_type(vec![ValType::I32, ValType::I32], vec![ValType::I32]);
            // params: 0=in_ptr, 1=in_len
            // locals: 2=bytes, 3=val, 4=tmp_struct, 5=arg, 6=ret_any, 7=ret_typed, 8=buf, 9=len
            let mut f = Function::new([
                (1, bytes_opt),
                (1, ref_concrete(true, val_w)),
                (1, struct_opt),
                (1, ref_concrete(true, arg_w)),
                (1, any_opt),
                (1, ref_concrete(true, ret_w)),
                (1, buf_opt),
                (1, ValType::I32),
            ]);
            // Read input bytes from mem0 BEFORE any output write.
            f.instruction(&I::LocalGet(0));
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::Call(refs.bytes_from_mem));
            f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
            f.instruction(&I::LocalSet(2));

            emit_parse_bytes_to_val(&mut f, plan, val_w, 2, 1, None, 3, 4);
            f.instruction(&I::LocalGet(3));
            f.instruction(&I::RefIsNull);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::Return);
            f.instruction(&I::End);

            // Decode Value -> arg_ty
            emit_empty_str(&mut f);
            f.instruction(&I::LocalGet(3));
            f.instruction(&I::RefAsNonNull);
            f.instruction(&I::I64Const(0));
            f.instruction(&I::Call(dec_fn));
            f.instruction(&I::LocalTee(5));
            f.instruction(&I::RefIsNull);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::Return);
            f.instruction(&I::End);

            // Invoke exported 1-arg root closure directly via __telora_apply_root
            f.instruction(&I::LocalGet(5));
            f.instruction(&I::Call(apply_root_fn));
            f.instruction(&I::LocalTee(6));
            f.instruction(&I::RefIsNull);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::Return);
            f.instruction(&I::End);

            f.instruction(&I::LocalGet(6));
            f.instruction(&I::RefCastNonNull(HeapType::Concrete(ret_w)));
            f.instruction(&I::LocalSet(7));

            emit_alloc_json_buf(&mut f, 8);
            f.instruction(&I::LocalGet(8));
            f.instruction(&I::RefAsNonNull);
            f.instruction(&I::LocalGet(7));
            f.instruction(&I::RefAsNonNull);
            f.instruction(&I::I64Const(0));
            f.instruction(&I::Call(enc_fn));
            f.instruction(&I::I32Eqz);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::Return);
            f.instruction(&I::End);

            emit_buf_to_mem0_return(&mut f, refs, 8, 9);
            f.instruction(&I::End);
            out.push(TrampolineFunc {
                name: "__telora_js_invoke1_json",
                ty_idx,
                func: f,
            });
        }
    }

    // 4. __telora_js_sdk_call(op_idx, plan_ptr, plan_len, args_ptr, args_len) -> i32
    if mode == CompileMode::Sdk
        && sdk_ops_count > 0
        && let (Some(sdk_call_fn), Some(fn_stringify_val), Some(vty_id)) = (
            refs.sdk_call,
            plan.fn_json_stringify_val,
            types.value_type_id,
        )
        && let Some(val_w) = types.wasm_type(vty_id)
    {
        let ty_idx = types.alloc_fn_type(
            vec![
                ValType::I32,
                ValType::I32,
                ValType::I32,
                ValType::I32,
                ValType::I32,
            ],
            vec![ValType::I32],
        );
        // params: 0=op_idx, 1=plan_ptr, 2=plan_len, 3=args_ptr, 4=args_len
        // locals: 5=plan_bytes, 6=args_bytes, 7=plan_val, 8=args_val, 9=tmp_struct, 10=ret_any, 11=buf, 12=len
        let mut f = Function::new([
            (2, bytes_opt),
            (2, ref_concrete(true, val_w)),
            (1, struct_opt),
            (1, any_opt),
            (1, buf_opt),
            (1, ValType::I32),
        ]);
        // Copy both plan and args from mem0 BEFORE any output write.
        f.instruction(&I::LocalGet(1));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::Call(refs.bytes_from_mem));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
        f.instruction(&I::LocalSet(5));
        f.instruction(&I::LocalGet(3));
        f.instruction(&I::LocalGet(4));
        f.instruction(&I::Call(refs.bytes_from_mem));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
        f.instruction(&I::LocalSet(6));

        emit_parse_bytes_to_val(&mut f, plan, val_w, 5, 2, None, 7, 9);
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        emit_parse_bytes_to_val(&mut f, plan, val_w, 6, 4, None, 8, 9);
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        f.instruction(&I::LocalGet(0));
        f.instruction(&I::LocalGet(7));
        f.instruction(&I::LocalGet(8));
        f.instruction(&I::I64Const(0));
        f.instruction(&I::Call(sdk_call_fn));
        f.instruction(&I::LocalTee(10));
        f.instruction(&I::RefIsNull);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        emit_alloc_json_buf(&mut f, 11);
        f.instruction(&I::LocalGet(11));
        f.instruction(&I::RefAsNonNull);
        f.instruction(&I::LocalGet(10));
        f.instruction(&I::RefCastNonNull(HeapType::Concrete(val_w)));
        f.instruction(&I::I64Const(0));
        f.instruction(&I::Call(fn_stringify_val));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        emit_buf_to_mem0_return(&mut f, refs, 11, 12);
        f.instruction(&I::End);
        out.push(TrampolineFunc {
            name: "__telora_js_sdk_call",
            ty_idx,
            func: f,
        });
    }

    // 5. __telora_js_sdk_stage0_call(idx: i32, in_ptr: i32, in_len: i32) -> i32
    if mode == CompileMode::Sdk
        && !sdk_stage0.is_empty()
        && let Some(s0_fn) = refs.sdk_stage0_call
        && plan.fn_json_buf_ensure.is_some()
        && let Some(vty_id) = types.value_type_id
        && let Some(val_w) = types.wasm_type(vty_id)
    {
        struct S0Dispatch {
            idx: i32,
            dec_fn: u32,
            enc_fn: u32,
            arg_w: u32,
            ret_w: u32,
        }
        let mut dispatches = Vec::new();
        for (idx, &s0_sym) in sdk_stage0.iter().enumerate() {
            let Some(&s0_key) = plan.globals.get(&s0_sym) else {
                continue;
            };
            let Ok(s0_fn_ty) = s0_key.ty(mir, s0_key.node) else {
                continue;
            };
            if mir.types[s0_fn_ty.index()].constructor != T::Function
                || mir.types[s0_fn_ty.index()].arguments.len() != 2
            {
                continue;
            }
            let arg_ty = mir.types[s0_fn_ty.index()].arguments[0];
            let ret_ty = mir.types[s0_fn_ty.index()].arguments[1];
            let decode_key = Key {
                special: Special::Decode(vty_id, arg_ty),
                callable: true,
                ..plan.root
            };
            if let (Some(&dec_fn), Some(&enc_fn), Some(arg_w), Some(ret_w)) = (
                plan.functions.get(&decode_key),
                plan.json_direct_encoders.get(&ret_ty),
                types.wasm_type(arg_ty),
                types.wasm_type(ret_ty),
            ) {
                dispatches.push(S0Dispatch {
                    idx: idx as i32,
                    dec_fn,
                    enc_fn,
                    arg_w,
                    ret_w,
                });
            }
        }
        if !dispatches.is_empty() {
            let ty_idx = types.alloc_fn_type(
                vec![ValType::I32, ValType::I32, ValType::I32],
                vec![ValType::I32],
            );
            // params: 0=idx, 1=in_ptr, 2=in_len
            // locals: 3=bytes, 4=in_val, 5=tmp_struct, 6=ret_any, 7=buf, 8=len, 9.. = per-dispatch (arg, ret)
            let mut locals = vec![
                (1, bytes_opt),
                (1, ref_concrete(true, val_w)),
                (1, struct_opt),
                (1, any_opt),
                (1, buf_opt),
                (1, ValType::I32),
            ];
            let mut arg_local_map = std::collections::BTreeMap::new();
            let mut ret_local_map = std::collections::BTreeMap::new();
            let mut next_l = 9u32;
            for d in &dispatches {
                if let std::collections::btree_map::Entry::Vacant(e) =
                    arg_local_map.entry(d.arg_w)
                {
                    e.insert(next_l);
                    locals.push((1, ref_concrete(true, d.arg_w)));
                    next_l += 1;
                }
                if let std::collections::btree_map::Entry::Vacant(e) =
                    ret_local_map.entry(d.ret_w)
                {
                    e.insert(next_l);
                    locals.push((1, ref_concrete(true, d.ret_w)));
                    next_l += 1;
                }
            }
            let mut f = Function::new(locals);
            f.instruction(&I::LocalGet(1));
            f.instruction(&I::LocalGet(2));
            f.instruction(&I::Call(refs.bytes_from_mem));
            f.instruction(&I::RefCastNonNull(HeapType::Concrete(TY_BYTES)));
            f.instruction(&I::LocalSet(3));

            emit_parse_bytes_to_val(&mut f, plan, val_w, 3, 2, None, 4, 5);
            f.instruction(&I::LocalGet(4));
            f.instruction(&I::RefIsNull);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::Return);
            f.instruction(&I::End);

            for d in &dispatches {
                let arg_l = arg_local_map[&d.arg_w];
                let ret_l = ret_local_map[&d.ret_w];
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(d.idx));
                f.instruction(&I::I32Eq);
                f.instruction(&I::If(BlockType::Empty));

                emit_empty_str(&mut f);
                f.instruction(&I::LocalGet(4));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::I64Const(0));
                f.instruction(&I::Call(d.dec_fn));
                f.instruction(&I::LocalTee(arg_l));
                f.instruction(&I::RefIsNull);
                f.instruction(&I::If(BlockType::Empty));
                f.instruction(&I::I32Const(-1));
                f.instruction(&I::Return);
                f.instruction(&I::End);

                f.instruction(&I::LocalGet(0));
                f.instruction(&I::LocalGet(arg_l));
                f.instruction(&I::Call(s0_fn));
                f.instruction(&I::LocalTee(6));
                f.instruction(&I::RefIsNull);
                f.instruction(&I::If(BlockType::Empty));
                f.instruction(&I::I32Const(-1));
                f.instruction(&I::Return);
                f.instruction(&I::End);

                f.instruction(&I::LocalGet(6));
                f.instruction(&I::RefCastNonNull(HeapType::Concrete(d.ret_w)));
                f.instruction(&I::LocalSet(ret_l));

                emit_alloc_json_buf(&mut f, 7);
                f.instruction(&I::LocalGet(7));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::LocalGet(ret_l));
                f.instruction(&I::RefAsNonNull);
                f.instruction(&I::I64Const(0));
                f.instruction(&I::Call(d.enc_fn));
                f.instruction(&I::I32Eqz);
                f.instruction(&I::If(BlockType::Empty));
                f.instruction(&I::I32Const(-1));
                f.instruction(&I::Return);
                f.instruction(&I::End);

                emit_buf_to_mem0_return(&mut f, refs, 7, 8);
                f.instruction(&I::Return);
                f.instruction(&I::End);
            }
            f.instruction(&I::I32Const(-1));
            f.instruction(&I::End);
            out.push(TrampolineFunc {
                name: "__telora_js_sdk_stage0_call",
                ty_idx,
                func: f,
            });
        }
    }

    out
}
