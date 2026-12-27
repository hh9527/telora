//! Stdlib native functions (scalars, strings, path, uri, hash, regex, fmt, json, codec, parse, blame, _rt).
use crate::{
    codegen::{GLOBAL_DECODE_BLAME, GLOBAL_DECODE_MSG, GLOBAL_DECODE_SUBJ},
    emit::Emitter,
    host_abi::*,
    plan::{Key, Special},
    types::{
        FMT_KIND_CONCAT_HEAD, FMT_KIND_CONCAT_ITEM, FMT_KIND_CONCAT_STR, FMT_KIND_EMPTY,
        FMT_KIND_FLOAT, FMT_KIND_FMT, FMT_KIND_INT, FMT_KIND_JSON_FLOAT, FMT_KIND_JSON_STR,
        FMT_KIND_STR, TY_ANY_ARR, TY_BOOL, TY_BYTES, TY_FLOAT, TY_FMT, TY_HANDLE, TY_INT, TY_STR,
        TY_TEST, ref_abstract, ref_concrete,
    },
};
use telora_core::mir::{HirId, TypeConstructor as T, TypeId};
use wasm_encoder::{AbstractHeapType, BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {
    #[inline]
    pub(crate) fn param(&self, i: u32) -> u32 {
        i + 1
    }

    pub(crate) fn report_blame_str(&mut self, msg: &str, subj_val: u32, subj_ty: TypeId) -> Result<(), String> {
        let bid = self.local(ValType::I32);
        let bytes = msg.as_bytes();
        self.push_call_loc();
        self.emit_bytes_array(bytes);
        self.extend([
            I::I32Const(0),
            I::I32Const(bytes.len() as i32),
            I::Call(IMP_BLAME_NEW),
            I::LocalSet(bid),
            I::LocalGet(bid),
        ]);
        self.push_struct_loc(self.key.node, subj_val, subj_ty)?;
        self.emit(I::Call(IMP_BLAME_ADD_SUBJECT));
        self.push_call_loc();
        self.extend([
            I::LocalGet(bid),
            I::Call(IMP_BLAME_RAISE),
        ]);
        self.return_failure()
    }

    pub fn emit_native(&mut self) -> Result<u32, String> {
        let Some((module, name)) = crate::plan::native_identity(self.mir, self.key.node) else {
            return Err("WasmGC: callable is not a native binding".into());
        };
        let name = name.to_owned();
        match (module, name.as_str()) {
            (1, "equal") => self.native_equal(),
            (5, _) => self.native_array(&name),
            (6, _) => self.native_dict(&name),
            (7, _) => self.native_string(&name),
            (8, _) => self.native_path(&name),
            (13, "encode_with") => self.native_codec_encode(),
            (13, "decode_with") => self.native_codec_decode(),
            (16, _) => self.native_hash(&name),
            (17, "stringify" | "stringify_pretty") => self.native_json_stringify(&name),
            (17, "parse_raw") => self.native_data_parse_raw(1),
            (24, "parse_raw") => self.native_data_parse_raw(2),
            (9, "parse_raw") => self.native_data_parse_raw(3),
            (19, _) => self.native_regex(&name),
            (20, _) => self.native_fmt(&name),
            (26, "call_with_diagnostics") => self.native_call_with_diagnostics(),
            (26, "build_time_active") => self.scalar_bool(self.key.node, false),
            (26, "publish_service_metadata") => self.native_publish_info(0),
            (26, "publish_build_information") => self.native_publish_info(1),
            (26, "service_reply") => self.native_service_reply(),
            (27, "parse_with") => self.native_parse_with(),
            (33, _) => self.native_test(&name),
            (34, _) => self.native_blame(&name),
            (35, _) => self.native_uri(&name),
            (36, "compute") => self.native_sequence_compute(),
            (41, _) => self.native_map(&name),
            (43, _) => self.native_lexer(&name),
            (44, _) => self.native_parser(&name),
            other => Err(format!("WasmGC: native {other:?} not implemented")),
        }
    }

    fn native_equal(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()].arguments.clone();
        let a = self.param(0);
        let b = self.param(1);
        let eq = self.local(ValType::I32);
        self.compare_call(args[0], a, b)?;
        self.emit(I::LocalSet(eq));
        self.scalar_bool_from(self.key.node, eq)
    }

    fn native_string(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let a = self.param(0);
        match name {
            "length" => {
                // Pure-WasmGC UTF-8 codepoint count: every valid Telora String counts bytes
                // where `(b & 0xC0) != 0x80` (skips continuation bytes 0x80..=0xBF).
                let arr = self.local(crate::types::ref_concrete(true, crate::types::TY_BYTES));
                let i = self.local(ValType::I32);
                let end = self.local(ValType::I32);
                let count = self.local(ValType::I32);
                let len = self.local(ValType::I64);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 1 },
                    I::LocalSet(arr),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                    I::LocalSet(i),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 3 },
                    I::LocalSet(end),
                    I::I32Const(0),
                    I::LocalSet(count),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(end),
                    I::I32GeU,
                    I::BrIf(1),
                    I::LocalGet(count),
                    I::LocalGet(arr),
                    I::LocalGet(i),
                    I::ArrayGetU(crate::types::TY_BYTES),
                    I::I32Const(0xC0),
                    I::I32And,
                    I::I32Const(0x80),
                    I::I32Ne,
                    I::I32Add,
                    I::LocalSet(count),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::LocalGet(count),
                    I::I64ExtendI32U,
                    I::LocalSet(len),
                ]);
                self.scalar_int_from(node, len)
            }
            "byte_len" => {
                let len_i32 = self.local(ValType::I32);
                let len64 = self.local(ValType::I64);
                self.push_local(a);
                self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 3 });
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                    I::I32Sub,
                    I::LocalTee(len_i32),
                    I::I64ExtendI32U,
                    I::LocalSet(len64),
                ]);
                self.scalar_int_from(node, len64)
            }
            "byte_at" => {
                let idx_v = self.param(1);
                let arr = self.local(crate::types::ref_concrete(true, crate::types::TY_BYTES));
                let start = self.local(ValType::I32);
                let len = self.local(ValType::I32);
                let idx64 = self.local(ValType::I64);
                let out64 = self.local(ValType::I64);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 1 },
                    I::LocalSet(arr),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                    I::LocalSet(start),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 3 },
                    I::LocalGet(start),
                    I::I32Sub,
                    I::LocalSet(len),
                ]);
                self.push_local(idx_v);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(idx64),
                    I::I64Const(0),
                    I::I64LtS,
                    I::LocalGet(idx64),
                    I::LocalGet(len),
                    I::I64ExtendI32U,
                    I::I64GeS,
                    I::I32Or,
                    I::If(BlockType::Empty),
                    I::I64Const(-1),
                    I::LocalSet(out64),
                    I::Else,
                    I::LocalGet(arr),
                    I::RefAsNonNull,
                    I::LocalGet(start),
                    I::LocalGet(idx64),
                    I::I32WrapI64,
                    I::I32Add,
                    I::ArrayGetU(crate::types::TY_BYTES),
                    I::I64ExtendI32U,
                    I::LocalSet(out64),
                    I::End,
                ]);
                self.scalar_int_from(node, out64)
            }
            "slice_bytes" => {
                let s_val = self.param(1);
                let e_val = self.param(2);
                let arr = self.local(crate::types::ref_concrete(true, crate::types::TY_BYTES));
                let off = self.local(ValType::I32);
                let len = self.local(ValType::I32);
                let s64 = self.local(ValType::I64);
                let e64 = self.local(ValType::I64);
                let s32 = self.local(ValType::I32);
                let e32 = self.local(ValType::I32);
                let ok_bnd = self.local(ValType::I32);
                let out = self.local_val(output);

                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 1 },
                    I::LocalSet(arr),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                    I::LocalSet(off),
                ]);
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_STR, field_index: 3 },
                    I::LocalGet(off),
                    I::I32Sub,
                    I::LocalSet(len),
                ]);
                self.push_local(s_val);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalSet(s64),
                ]);
                self.push_local(e_val);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalSet(e64),
                ]);

                // Range check: 0 <= s64 <= e64 <= len
                self.extend([
                    I::LocalGet(s64),
                    I::I64Const(0),
                    I::I64GeS,
                    I::LocalGet(s64),
                    I::LocalGet(e64),
                    I::I64LeS,
                    I::I32And,
                    I::LocalGet(e64),
                    I::LocalGet(len),
                    I::I64ExtendI32U,
                    I::I64LeS,
                    I::I32And,
                    I::If(BlockType::Empty),
                    I::LocalGet(s64),
                    I::I32WrapI64,
                    I::LocalSet(s32),
                    I::LocalGet(e64),
                    I::I32WrapI64,
                    I::LocalSet(e32),
                    // Check start char boundary: s32 == len || (arr[off + s32] & 0xC0) != 0x80
                    I::LocalGet(s32),
                    I::LocalGet(len),
                    I::I32Eq,
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(1),
                    I::Else,
                    I::LocalGet(arr),
                    I::LocalGet(off),
                    I::LocalGet(s32),
                    I::I32Add,
                    I::ArrayGetU(crate::types::TY_BYTES),
                    I::I32Const(0xC0),
                    I::I32And,
                    I::I32Const(0x80),
                    I::I32Ne,
                    I::End,
                    // Check end char boundary: e32 == len || (arr[off + e32] & 0xC0) != 0x80
                    I::LocalGet(e32),
                    I::LocalGet(len),
                    I::I32Eq,
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(1),
                    I::Else,
                    I::LocalGet(arr),
                    I::LocalGet(off),
                    I::LocalGet(e32),
                    I::I32Add,
                    I::ArrayGetU(crate::types::TY_BYTES),
                    I::I32Const(0xC0),
                    I::I32And,
                    I::I32Const(0x80),
                    I::I32Ne,
                    I::End,
                    I::I32And,
                    I::LocalSet(ok_bnd),
                    I::Else,
                    I::I32Const(0),
                    I::LocalSet(ok_bnd),
                    I::End,
                ]);

                self.extend([I::LocalGet(ok_bnd), I::If(BlockType::Empty)]);
                let slice_str = self.local(ref_concrete(true, TY_STR));
                self.push_call_loc();
                self.extend([
                    I::LocalGet(arr),
                    I::RefAsNonNull,
                    I::LocalGet(off),
                    I::LocalGet(s32),
                    I::I32Add,
                    I::LocalGet(off),
                    I::LocalGet(e32),
                    I::I32Add,
                    I::StructNew(TY_STR),
                    I::LocalSet(slice_str),
                ]);
                let some_v = self.enum_value(node, output, 1, Some(slice_str))?;
                self.push_local(some_v);
                self.extend([I::LocalSet(out), I::Else]);
                let none_v = self.enum_value(node, output, 0, None)?;
                self.push_local(none_v);
                self.extend([I::LocalSet(out), I::End]);
                Ok(out)
            }
            "starts_with" | "ends_with" | "contains" => {
                let b = self.param(1);
                let imp = match name {
                    "starts_with" => IMP_STR_STARTS_WITH,
                    "ends_with" => IMP_STR_ENDS_WITH,
                    _ => IMP_STR_CONTAINS,
                };
                let out = self.local(ValType::I32);
                self.push_str_slice(a);
                self.push_str_slice(b);
                self.extend([I::Call(imp), I::LocalSet(out)]);
                self.scalar_bool_from(node, out)
            }
            "replace" => {
                let pat = self.param(1);
                let with = self.param(2);
                self.push_str_slice(a);
                self.push_str_slice(pat);
                self.push_str_slice(with);
                self.push_call_loc();
                self.emit(I::Call(IMP_STR_REPLACE));
                Ok(self.make_str_from_cast())
            }
            "split" | "lines" => {
                let mode = if name == "lines" { 1 } else { 0 };
                let sep = if name == "lines" {
                    self.emit_string_lit(node, b"")?
                } else {
                    self.param(1)
                };
                let any_arr = self.local(ref_concrete(true, TY_ANY_ARR));
                self.push_str_slice(a);
                self.push_str_slice(sep);
                self.emit(I::I32Const(mode));
                self.push_call_loc();
                self.extend([
                    I::Call(IMP_STR_SPLIT),
                    I::RefCastNonNull(HeapType::Concrete(TY_ANY_ARR)),
                    I::LocalSet(any_arr),
                ]);
                let view_w = self.types.wasm_type(output).unwrap();
                let str_back = self.types.layouts[output.index()].backing_arr.unwrap();
                let n = self.local(ValType::I32);
                let typed_back = self.local(ref_concrete(true, str_back));
                self.push_local(any_arr);
                self.extend([
                    I::ArrayLen,
                    I::LocalTee(n),
                    I::ArrayNewDefault(str_back),
                    I::LocalSet(typed_back),
                ]);
                let i = self.local(ValType::I32);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(n),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(typed_back);
                self.emit(I::LocalGet(i));
                self.push_local(any_arr);
                self.extend([
                    I::LocalGet(i),
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::ArraySet(str_back),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let out = self.local_val(output);
                self.push_call_loc();
                self.push_local(typed_back);
                self.extend([
                    I::I32Const(0),
                    I::LocalGet(n),
                    I::LocalGet(n),
                    I::StructNew(view_w),
                    I::LocalSet(out),
                ]);
                Ok(out)
            }
            "join" | "join_lines" => {
                let arr_ty = args[0];
                let view_w = self.types.wasm_type(arr_ty).unwrap();
                let str_back = self.types.layouts[arr_ty.index()].backing_arr.unwrap();
                let sep = if name == "join_lines" {
                    self.emit_string_lit(node, b"\n")?
                } else {
                    self.param(1)
                };
                let start = self.local(ValType::I32);
                let len = self.local(ValType::I32);
                self.push_local(a);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 2 });
                self.emit(I::LocalSet(start));
                self.push_local(a);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
                self.extend([I::LocalGet(start), I::I32Sub, I::LocalSet(len)]);

                let any_arr = self.local(ref_concrete(true, TY_ANY_ARR));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(TY_ANY_ARR),
                    I::LocalSet(any_arr),
                ]);
                let i = self.local(ValType::I32);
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
                self.push_local(any_arr);
                self.emit(I::LocalGet(i));
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(str_back),
                    I::ArraySet(TY_ANY_ARR),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                self.push_local(any_arr);
                self.emit(I::LocalGet(len));
                self.push_str_slice(sep);
                self.push_call_loc();
                self.emit(I::Call(IMP_STR_JOIN));
                Ok(self.make_str_from_cast())
            }
            "indent" | "ensure_trailing_newline" | "trim_margin" => {
                let op = match name {
                    "indent" => 0,
                    "ensure_trailing_newline" => 1,
                    _ => 2,
                };
                let n_val = if name == "indent" {
                    let nv = self.local(ValType::I64);
                    let n = self.param(1);
                    self.push_local(n);
                    self.extend([
                        I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                        I::LocalTee(nv),
                        I::I64Const(0),
                        I::I64LtS,
                        I::If(BlockType::Empty),
                    ]);
                    self.report_blame_str("indentation width must be non-negative", n, args[1])?;
                    self.emit(I::End);
                    Some(nv)
                } else {
                    None
                };
                if name == "trim_margin" {
                    let m = self.param(1);
                    self.push_local(m);
                    self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 3 });
                    self.push_local(m);
                    self.extend([
                        I::StructGet { struct_type_index: TY_STR, field_index: 2 },
                        I::I32Sub,
                        I::I32Eqz,
                        I::If(BlockType::Empty),
                    ]);
                    self.report_blame_str("margin marker must not be empty", m, args[1])?;
                    self.emit(I::End);
                }
                self.push_str_slice(a);
                self.emit(I::I32Const(op));
                if let Some(nv) = n_val {
                    self.emit(I::LocalGet(nv));
                } else {
                    self.emit(I::I64Const(0));
                }
                let p = if name == "trim_margin" {
                    self.param(1)
                } else {
                    self.emit_string_lit(node, b"")?
                };
                self.push_str_slice(p);
                self.push_call_loc();
                self.emit(I::Call(IMP_STR_TRANSFORM));
                Ok(self.make_str_from_cast())
            }
            _ => Err(format!("WasmGC: unknown String native {name}")),
        }
    }

    fn native_path(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let a = self.param(0);
        if name == "join" {
            let arr_ty = args[0];
            let view_w = self.types.wasm_type(arr_ty).unwrap();
            let str_back = self.types.layouts[arr_ty.index()].backing_arr.unwrap();
            let start = self.local(ValType::I32);
            let len = self.local(ValType::I32);
            self.push_local(a);
            self.emit(I::StructGet { struct_type_index: view_w, field_index: 2 });
            self.emit(I::LocalSet(start));
            self.push_local(a);
            self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
            self.extend([I::LocalGet(start), I::I32Sub, I::LocalSet(len)]);
            let any_arr = self.local(ref_concrete(true, TY_ANY_ARR));
            self.extend([
                I::LocalGet(len),
                I::ArrayNewDefault(TY_ANY_ARR),
                I::LocalSet(any_arr),
            ]);
            let i = self.local(ValType::I32);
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
            self.push_local(any_arr);
            self.emit(I::LocalGet(i));
            self.push_local(a);
            self.extend([
                I::StructGet { struct_type_index: view_w, field_index: 1 },
                I::LocalGet(start),
                I::LocalGet(i),
                I::I32Add,
                I::ArrayGet(str_back),
                I::ArraySet(TY_ANY_ARR),
                I::LocalGet(i),
                I::I32Const(1),
                I::I32Add,
                I::LocalSet(i),
                I::Br(0),
                I::End,
                I::End,
            ]);
            self.push_local(any_arr);
            self.emit(I::LocalGet(len));
            self.push_call_loc();
            self.emit(I::Call(IMP_PATH_JOIN));
            return Ok(self.make_str_from_cast());
        }
        let op = match name {
            "normalize" => 0,
            "parent" => 1,
            "file_name" => 2,
            _ => return Err(format!("WasmGC: unknown path native {name}")),
        };
        let raw = self.local(ref_abstract(true, AbstractHeapType::Struct));
        self.emit(I::I32Const(op));
        self.push_str_slice(a);
        self.push_call_loc();
        self.extend([I::Call(IMP_PATH_OP), I::LocalSet(raw)]);
        if op == 0 {
            self.push_local(raw);
            return Ok(self.make_str_from_cast());
        }
        let out = self.local_val(output);
        self.push_local_raw(raw);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        let none_v = self.enum_value(node, output, 0, None)?;
        self.push_local(none_v);
        self.extend([I::LocalSet(out), I::Else]);
        let s = self.local(ref_concrete(true, TY_STR));
        self.push_local(raw);
        self.extend([I::RefCastNonNull(HeapType::Concrete(TY_STR)), I::LocalSet(s)]);
        let some_v = self.enum_value(node, output, 1, Some(s))?;
        self.push_local(some_v);
        self.extend([I::LocalSet(out), I::End]);
        Ok(out)
    }

    fn native_uri(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let a = self.param(0);
        let op = match name {
            "encode_component" => 3,
            "decode_component" => 4,
            _ => return Err(format!("WasmGC: unknown uri native {name}")),
        };
        let raw = self.local(ref_abstract(true, AbstractHeapType::Struct));
        self.emit(I::I32Const(op));
        self.push_str_slice(a);
        self.push_call_loc();
        self.extend([I::Call(IMP_PATH_OP), I::LocalSet(raw)]);
        if op == 3 {
            self.push_local(raw);
            return Ok(self.make_str_from_cast());
        }
        let out = self.local_val(output);
        self.push_local_raw(raw);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        let none_v = self.enum_value(node, output, 0, None)?;
        self.push_local(none_v);
        self.extend([I::LocalSet(out), I::Else]);
        let s = self.local(ref_concrete(true, TY_STR));
        self.push_local(raw);
        self.extend([I::RefCastNonNull(HeapType::Concrete(TY_STR)), I::LocalSet(s)]);
        let some_v = self.enum_value(node, output, 1, Some(s))?;
        self.push_local(some_v);
        self.extend([I::LocalSet(out), I::End]);
        Ok(out)
    }

    fn native_hash(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let a = self.param(0);
        match name {
            "sha256" => {
                self.push_str_slice(a);
                self.push_call_loc();
                self.emit(I::Call(IMP_HASH_SHA256));
                Ok(self.make_str_from_cast())
            }
            "new" => {
                let h = self.local(ValType::I32);
                self.extend([I::Call(IMP_HASH_NEW), I::LocalSet(h)]);
                self.scalar_handle_from(node, h)
            }
            "update_bytes" | "update_string" | "update_int" => {
                let val = self.param(1);
                let kind = match name {
                    "update_bytes" => 0,
                    "update_string" => 1,
                    _ => 2,
                };
                self.push_local(a);
                self.extend([
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::I32Const(kind),
                ]);
                if kind == 0 {
                    self.push_bytes_slice(val);
                    self.emit(I::I64Const(0));
                } else if kind == 1 {
                    self.push_str_slice(val);
                    self.emit(I::I64Const(0));
                } else {
                    self.emit_bytes_array(&[]);
                    self.extend([I::I32Const(0), I::I32Const(0)]);
                    self.push_local(val);
                    self.emit(I::StructGet { struct_type_index: TY_INT, field_index: 1 });
                }
                let next = self.local(ValType::I32);
                self.extend([I::Call(IMP_HASH_UPDATE), I::LocalSet(next)]);
                self.scalar_handle_from(node, next)
            }
            "finish" => {
                self.push_local(a);
                self.emit(I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 });
                self.push_call_loc();
                self.emit(I::Call(IMP_HASH_FINISH));
                Ok(self.make_bytes_val_from_cast())
            }
            _ => Err(format!("WasmGC: unknown hash native {name}")),
        }
    }

    fn native_regex(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let a = self.param(0);
        match name {
            "compile" => {
                let id = self.local(ValType::I32);
                self.push_str_slice(a);
                self.push_call_loc();
                self.extend([I::Call(IMP_REGEX_COMPILE), I::LocalTee(id), I::I32Const(0), I::I32LtS, I::If(BlockType::Empty)]);
                self.return_failure()?;
                self.emit(I::End);
                self.emit_regex_compile_tag(a, id);
                self.scalar_handle_from(node, id)
            }
            "is_match" => {
                let text = self.param(1);
                let out = self.local(ValType::I32);
                self.emit_regex_is_match_fast(a, text, out);
                self.scalar_bool_from(node, out)
            }
            _ => Err(format!("WasmGC: unknown regex native {name}")),
        }
    }

    pub(crate) fn emit_fmt_empty(&mut self, node: HirId) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_FMT));
        self.push_node_loc(node)?;
        self.extend([
            I::I32Const(0),
            I::RefNull(HeapType::Concrete(TY_FMT)),
            I::RefNull(HeapType::Concrete(TY_BYTES)),
            I::I32Const(0),
            I::I32Const(0),
            I::RefNull(HeapType::Concrete(TY_FMT)),
            I::I32Const(FMT_KIND_EMPTY),
            I::StructNew(TY_FMT),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_fmt_append_str(
        &mut self,
        node: HirId,
        prev: u32,
        s_val: u32,
        kind: i32,
    ) -> Result<u32, String> {
        let prev_len = self.local(ValType::I32);
        let b_arr = self.local(ref_concrete(true, TY_BYTES));
        let start = self.local(ValType::I32);
        let slen = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_FMT));
        self.push_local(prev);
        self.extend([I::StructGet { struct_type_index: TY_FMT, field_index: 1 }, I::LocalSet(prev_len)]);
        self.push_local(s_val);
        self.extend([I::StructGet { struct_type_index: TY_STR, field_index: 1 }, I::LocalSet(b_arr)]);
        self.push_local(s_val);
        self.extend([I::StructGet { struct_type_index: TY_STR, field_index: 2 }, I::LocalSet(start)]);
        self.push_local(s_val);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 3 },
            I::LocalGet(start),
            I::I32Sub,
            I::LocalSet(slen),
        ]);
        self.push_node_loc(node)?;
        self.extend([I::LocalGet(prev_len), I::LocalGet(slen), I::I32Add]);
        self.push_local_raw(prev);
        self.push_local_raw(b_arr);
        self.extend([
            I::LocalGet(start),
            I::LocalGet(slen),
            I::RefNull(HeapType::Concrete(TY_FMT)),
            I::I32Const(kind),
            I::StructNew(TY_FMT),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_fmt_append_bytes(
        &mut self,
        node: HirId,
        prev: u32,
        bytes_local: u32,
        kind: i32,
    ) -> Result<u32, String> {
        let prev_len = self.local(ValType::I32);
        let blen = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_FMT));
        self.push_local(prev);
        self.extend([I::StructGet { struct_type_index: TY_FMT, field_index: 1 }, I::LocalSet(prev_len)]);
        self.push_local(bytes_local);
        self.extend([I::ArrayLen, I::LocalSet(blen)]);
        self.push_node_loc(node)?;
        self.extend([I::LocalGet(prev_len), I::LocalGet(blen), I::I32Add]);
        self.push_local_raw(prev);
        self.push_local_raw(bytes_local);
        self.extend([
            I::I32Const(0),
            I::LocalGet(blen),
            I::RefNull(HeapType::Concrete(TY_FMT)),
            I::I32Const(kind),
            I::StructNew(TY_FMT),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_fmt_append_fmt(
        &mut self,
        node: HirId,
        prev: u32,
        other: u32,
        kind: i32,
    ) -> Result<u32, String> {
        let prev_len = self.local(ValType::I32);
        let other_len = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_FMT));
        self.push_local(prev);
        self.extend([I::StructGet { struct_type_index: TY_FMT, field_index: 1 }, I::LocalSet(prev_len)]);
        self.push_local(other);
        self.extend([I::StructGet { struct_type_index: TY_FMT, field_index: 1 }, I::LocalSet(other_len)]);
        self.push_node_loc(node)?;
        self.extend([I::LocalGet(prev_len), I::LocalGet(other_len), I::I32Add]);
        self.push_local_raw(prev);
        self.extend([
            I::RefNull(HeapType::Concrete(TY_BYTES)),
            I::I32Const(0),
            I::I32Const(0),
        ]);
        self.push_local_raw(other);
        self.extend([I::I32Const(kind), I::StructNew(TY_FMT), I::LocalSet(out)]);
        Ok(out)
    }

    fn native_fmt(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        match name {
            "make_empty" => self.emit_fmt_empty(node),
            "write_str" => self.emit_fmt_append_str(node, self.param(0), self.param(1), FMT_KIND_STR),
            "write_int" => {
                let bytes_l = self.local(ref_concrete(true, TY_BYTES));
                self.push_local(self.param(1));
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::Call(self.plan.fn_int_to_bytes),
                    I::LocalSet(bytes_l),
                ]);
                self.emit_fmt_append_bytes(node, self.param(0), bytes_l, FMT_KIND_INT)
            }
            "write_float" | "encode_json_float" => {
                let is_json = name == "encode_json_float";
                let json_mode = i32::from(is_json);
                let kind = if is_json { FMT_KIND_JSON_FLOAT } else { FMT_KIND_FLOAT };
                let h = self.local(ValType::I32);
                self.emit(I::Call(IMP_FMT_EMPTY));
                self.push_local(self.param(1));
                self.extend([
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::I32Const(json_mode),
                    I::Call(IMP_FMT_WRITE_FLOAT),
                    I::LocalTee(h),
                    I::I32Const(0),
                    I::I32LtS,
                    I::If(BlockType::Empty),
                ]);
                self.return_failure()?;
                self.emit(I::End);
                self.emit(I::LocalGet(h));
                self.push_call_loc();
                self.emit(I::Call(IMP_FMT_RENDER));
                let fs = self.make_str_from_cast();
                self.emit_fmt_append_str(node, self.param(0), fs, kind)
            }
            "encode_json_string" => {
                let bytes_l = self.local(ref_concrete(true, TY_BYTES));
                self.push_str_slice(self.param(1));
                self.extend([I::Call(self.plan.fn_fmt_json_escape), I::LocalSet(bytes_l)]);
                self.emit_fmt_append_bytes(node, self.param(0), bytes_l, FMT_KIND_JSON_STR)
            }
            "write_fmt" => self.emit_fmt_append_fmt(node, self.param(0), self.param(1), FMT_KIND_FMT),
            "render" => {
                let out = self.local(ref_concrete(true, TY_STR));
                self.push_local_raw(self.param(0));
                self.push_call_loc();
                self.extend([I::Call(self.plan.fn_fmt_render), I::LocalSet(out)]);
                Ok(out)
            }
            "from_string" => {
                let empty = self.emit_fmt_empty(node)?;
                self.emit_fmt_append_str(node, empty, self.param(0), FMT_KIND_STR)
            }
            "from_int" => {
                let empty = self.emit_fmt_empty(node)?;
                let bytes_l = self.local(ref_concrete(true, TY_BYTES));
                self.push_local(self.param(0));
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::Call(self.plan.fn_int_to_bytes),
                    I::LocalSet(bytes_l),
                ]);
                self.emit_fmt_append_bytes(node, empty, bytes_l, FMT_KIND_INT)
            }
            "from_float" => {
                let empty = self.emit_fmt_empty(node)?;
                let h = self.local(ValType::I32);
                self.emit(I::Call(IMP_FMT_EMPTY));
                self.push_local(self.param(0));
                self.extend([
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::I32Const(0),
                    I::Call(IMP_FMT_WRITE_FLOAT),
                    I::LocalTee(h),
                ]);
                self.push_call_loc();
                self.emit(I::Call(IMP_FMT_RENDER));
                let fs = self.make_str_from_cast();
                self.emit_fmt_append_str(node, empty, fs, FMT_KIND_FLOAT)
            }
            "concat" => {
                // Pure-WasmGC concat(strings: Array(String), items: Array(Fmt)) -> Fmt
                let sa_ty = args[0];
                let fa_ty = args[1];
                let s_view = self.types.wasm_type(sa_ty).unwrap();
                let s_arr_w = self.types.layouts[sa_ty.index()].backing_arr.unwrap();
                let f_view = self.types.wasm_type(fa_ty).unwrap();
                let f_arr_w = self.types.layouts[fa_ty.index()].backing_arr.unwrap();
                let sa = self.param(0);
                let fa = self.param(1);
                let s_back = self.local(ref_concrete(true, s_arr_w));
                let f_back = self.local(ref_concrete(true, f_arr_w));
                let s_start = self.local(ValType::I32);
                let s_len = self.local(ValType::I32);
                let f_start = self.local(ValType::I32);
                let f_len = self.local(ValType::I32);
                self.push_local(sa);
                self.emit(I::StructGet { struct_type_index: s_view, field_index: 1 });
                self.emit(I::LocalSet(s_back));
                self.push_local(sa);
                self.emit(I::StructGet { struct_type_index: s_view, field_index: 2 });
                self.emit(I::LocalSet(s_start));
                self.push_local(sa);
                self.emit(I::StructGet { struct_type_index: s_view, field_index: 3 });
                self.extend([I::LocalGet(s_start), I::I32Sub, I::LocalSet(s_len)]);
                self.push_local(fa);
                self.emit(I::StructGet { struct_type_index: f_view, field_index: 1 });
                self.emit(I::LocalSet(f_back));
                self.push_local(fa);
                self.emit(I::StructGet { struct_type_index: f_view, field_index: 2 });
                self.emit(I::LocalSet(f_start));
                self.push_local(fa);
                self.emit(I::StructGet { struct_type_index: f_view, field_index: 3 });
                self.extend([I::LocalGet(f_start), I::I32Sub, I::LocalSet(f_len)]);

                self.extend([
                    I::LocalGet(s_len),
                    I::LocalGet(f_len),
                    I::I32Const(1),
                    I::I32Add,
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                let arity_msg = b"strings.len == items.len + 1";
                self.push_call_loc();
                self.emit_bytes_array(arity_msg);
                self.extend([
                    I::I32Const(0),
                    I::I32Const(arity_msg.len() as i32),
                    I::Call(IMP_FAIL),
                ]);
                self.return_failure()?;
                self.emit(I::End);

                let s0 = self.local(ref_concrete(true, TY_STR));
                self.push_local(s_back);
                self.extend([
                    I::LocalGet(s_start),
                    I::ArrayGet(s_arr_w),
                    I::LocalSet(s0),
                ]);
                let empty = self.emit_fmt_empty(node)?;
                let acc = self.emit_fmt_append_str(node, empty, s0, FMT_KIND_CONCAT_HEAD)?;

                let ci = self.local(ValType::I32);
                let fi_v = self.local(ref_concrete(true, TY_FMT));
                let si_v = self.local(ref_concrete(true, TY_STR));
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(ci),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(ci),
                    I::LocalGet(f_len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(f_back);
                self.extend([
                    I::LocalGet(f_start),
                    I::LocalGet(ci),
                    I::I32Add,
                    I::ArrayGet(f_arr_w),
                    I::LocalSet(fi_v),
                ]);
                let acc1 = self.emit_fmt_append_fmt(node, acc, fi_v, FMT_KIND_CONCAT_ITEM)?;
                self.push_local(s_back);
                self.extend([
                    I::LocalGet(s_start),
                    I::LocalGet(ci),
                    I::I32Add,
                    I::I32Const(1),
                    I::I32Add,
                    I::ArrayGet(s_arr_w),
                    I::LocalSet(si_v),
                ]);
                let acc2 = self.emit_fmt_append_str(node, acc1, si_v, FMT_KIND_CONCAT_STR)?;
                self.push_local_raw(acc2);
                self.extend([
                    I::LocalSet(acc),
                    I::LocalGet(ci),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(ci),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                Ok(acc)
            }
            "prepare" => {
                // prepare(String) -> (Array(String), Array(String))
                let raw = self.local(ref_abstract(true, AbstractHeapType::Array));
                self.push_str_slice(self.param(0));
                self.push_call_loc();
                self.extend([I::Call(IMP_FMT_PREPARE), I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
                self.return_failure()?;
                self.emit(I::End);

                let flat = self.local(ref_concrete(true, TY_ANY_ARR));
                self.push_local(raw);
                self.extend([I::RefCastNonNull(HeapType::Concrete(TY_ANY_ARR)), I::LocalSet(flat)]);

                let arr_str_ty = self.types.layouts[output.index()].field_types[0];
                let view_w = self.types.wasm_type(arr_str_ty).unwrap();
                let str_back = self.types.layouts[arr_str_ty.index()].backing_arr.unwrap();
                let ph_len = self.local(ValType::I32);
                let lit_len = self.local(ValType::I32);
                self.push_local(flat);
                self.extend([
                    I::ArrayLen,
                    I::I32Const(1),
                    I::I32ShrU,
                    I::LocalTee(ph_len),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(lit_len),
                ]);

                let lits_b = self.local(ref_concrete(true, str_back));
                let phs_b = self.local(ref_concrete(true, str_back));
                self.extend([
                    I::LocalGet(lit_len),
                    I::ArrayNewDefault(str_back),
                    I::LocalSet(lits_b),
                    I::LocalGet(ph_len),
                    I::ArrayNewDefault(str_back),
                    I::LocalSet(phs_b),
                ]);
                let i = self.local(ValType::I32);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(lit_len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(lits_b);
                self.emit(I::LocalGet(i));
                self.push_local(flat);
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Shl,
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::ArraySet(str_back),
                    I::LocalGet(i),
                    I::LocalGet(ph_len),
                    I::I32LtU,
                    I::If(BlockType::Empty),
                ]);
                self.push_local(phs_b);
                self.emit(I::LocalGet(i));
                self.push_local(flat);
                self.extend([
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Shl,
                    I::I32Const(1),
                    I::I32Add,
                    I::ArrayGet(TY_ANY_ARR),
                    I::RefCastNonNull(HeapType::Concrete(TY_STR)),
                    I::ArraySet(str_back),
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let v1 = self.local_val(arr_str_ty);
                let v2 = self.local_val(arr_str_ty);
                for (b, len_l, dst) in [(lits_b, lit_len, v1), (phs_b, ph_len, v2)] {
                    self.push_call_loc();
                    self.push_local(b);
                    self.extend([
                        I::I32Const(0),
                        I::LocalGet(len_l),
                        I::LocalGet(len_l),
                        I::StructNew(view_w),
                        I::LocalSet(dst),
                    ]);
                }
                self.build_struct_from_locals(node, output, &[v1, v2])
            }
            _ => Err(format!("WasmGC: unknown Fmt native {name}")),
        }
    }

    fn native_data_parse_raw(&mut self, format_code: i32) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let res_ty = args[2];
        let val_ty = self.mir.types[res_ty.index()].arguments[0];
        let val_wasm = self.types.wasm_type(val_ty).unwrap();
        let input = self.param(1);
        let raw = self.local(ref_abstract(true, AbstractHeapType::Struct));
        if format_code == 1
            && let Some(fn_json) = self.plan.fn_json_parse
        {
            self.push_str_slice(input);
            self.push_struct_loc(node, input, args[1])?;
            self.extend([I::Call(fn_json), I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
            self.emit(I::I32Const(format_code));
            self.push_str_slice(input);
            self.push_call_loc();
            self.push_struct_loc(node, input, args[1])?;
            self.extend([I::Call(IMP_DATA_PARSE), I::LocalSet(raw), I::End, I::LocalGet(raw), I::RefIsNull, I::If(BlockType::Empty)]);
        } else {
            self.emit(I::I32Const(format_code));
            self.push_str_slice(input);
            self.push_call_loc();
            self.push_struct_loc(node, input, args[1])?;
            self.extend([I::Call(IMP_DATA_PARSE), I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
        }
        let bid = self.local(ValType::I32);
        self.extend([I::Call(IMP_BLAME_FROM_LAST_JSON), I::LocalSet(bid)]);
        let blame = self.scalar_handle_from(node, bid)?;
        let err_v = self.enum_value(node, res_ty, 0, Some(blame))?;
        self.push_local(err_v);
        self.extend([I::Return, I::End]);
        let val = self.local_val(val_ty);
        self.push_local(raw);
        self.extend([I::RefCastNonNull(HeapType::Concrete(val_wasm)), I::LocalSet(val)]);
        self.enum_value(node, res_ty, 1, Some(val))
    }

    fn native_json_stringify(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        if name == "stringify_pretty" && self.key.special != Special::Configured {
            let indent_param = self.param(0);
            let indent_i64 = self.local(ValType::I64);
            self.push_local(indent_param);
            self.extend([
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::LocalTee(indent_i64),
                I::I64Const(16),
                I::I64GtU,
                I::If(BlockType::Empty),
            ]);
            self.report_blame_str(
                "std/json.stringify_pretty indent must be between 0 and 16",
                indent_param,
                args[0],
            )?;
            self.emit(I::End);

            let ret_fn_ty = args[1];
            let clo_idx = self.types.wasm_type(ret_fn_ty).unwrap();
            let cfg_key = Key {
                special: Special::Configured,
                ..self.key
            };
            let cfg_fn = self.plan.functions[&cfg_key];
            let out = self.local_val(ret_fn_ty);
            self.push_call_loc();
            self.emit(I::RefFunc(cfg_fn));
            self.push_local(indent_param);
            self.extend([I::StructNew(clo_idx), I::LocalSet(out)]);
            return Ok(out);
        }

        let val_param = self.param(0);
        if name == "stringify" && self.plan.fn_json_stringify_val.is_some() {
            return self.emit_json_stringify_value_call(val_param);
        }
        let raw = self.local(ref_abstract(true, AbstractHeapType::Struct));
        self.push_local(val_param);
        if name == "stringify_pretty" {
            self.extend([
                I::LocalGet(0),
                I::RefCastNonNull(HeapType::Concrete(TY_INT)),
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::I32WrapI64,
            ]);
        } else {
            self.emit(I::I32Const(-1));
        }
        self.push_call_loc();
        self.extend([I::Call(IMP_JSON_STRINGIFY), I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);
        self.push_local(raw);
        Ok(self.make_str_from_cast())
    }

    fn native_codec_encode(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()].arguments.clone();
        let src = args[1];
        let dst = args[2];
        let key = Key {
            special: Special::Encode(src, dst),
            callable: true,
            ..self.plan.root
        };
        let fn_idx = *self
            .plan
            .functions
            .get(&key)
            .ok_or("WasmGC: closed encoder not planned")?;
        self.push_local(self.param(1));
        self.push_call_loc();
        self.emit(I::Call(fn_idx));
        Ok(self.unwrap_or_return_null(
            self.types.valtype(dst, true),
            self.current_return_valtype()?,
        ))
    }

    fn native_codec_decode(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let src = args[1];
        let res_ty = args[2];
        let dst = self.mir.types[res_ty.index()].arguments[0];
        let key = Key {
            special: Special::Decode(src, dst),
            callable: true,
            ..self.plan.root
        };
        let fn_idx = *self
            .plan
            .functions
            .get(&key)
            .ok_or("WasmGC: closed decoder not planned")?;
        let path = self.emit_string_lit(node, b"$")?;
        let input = self.param(1);
        self.clear_decode_error();

        let dec = self.local_val(dst);
        self.push_local(path);
        self.push_local(input);
        self.push_call_loc();
        self.extend([I::Call(fn_idx), I::LocalSet(dec)]);

        self.push_local_raw(dec);
        self.extend([I::RefIsNull, I::I32Eqz, I::If(BlockType::Empty)]);
        let ok_v = self.enum_value(node, res_ty, 1, Some(dec))?;
        self.push_local(ok_v);
        self.extend([I::Return, I::End]);

        let blame_id = self.local(ValType::I32);
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_BLAME),
            I::LocalTee(blame_id),
            I::If(BlockType::Empty),
        ]);
        let b_val = self.scalar_handle_from(node, blame_id)?;
        let err_v = self.enum_value(node, res_ty, 0, Some(b_val))?;
        self.push_local(err_v);
        self.extend([I::Return, I::End]);

        let blame_id = self.local(ValType::I32);
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_BLAME),
            I::LocalTee(blame_id),
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::LocalGet(blame_id), I::Call(IMP_BLAME_RAISE)]);
        self.return_failure()?;
        self.emit(I::End);

        let msg_l = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_MSG),
            I::LocalTee(msg_l),
            I::RefIsNull,
            I::If(BlockType::Empty),
        ]);
        // Hard failure already reported
        self.return_failure()?;
        self.emit(I::End);

        let nb = self.local(ValType::I32);
        self.push_node_loc(node)?;
        self.push_str_slice(msg_l);
        self.extend([
            I::Call(IMP_BLAME_NEW),
            I::LocalTee(nb),
            I::GlobalGet(GLOBAL_DECODE_SUBJ),
            I::Call(IMP_BLAME_ADD_SUBJECT),
        ]);
        let b2 = self.scalar_handle_from(node, nb)?;
        self.enum_value(node, res_ty, 0, Some(b2))
    }

    fn native_parse_with(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let target = self.mir.types[args[0].index()].arguments[0];
        let res_ty = args[2];
        let err_ty = self.mir.types[res_ty.index()].arguments[1];
        let key = *self
            .plan
            .parsers
            .get(&target)
            .ok_or("WasmGC: parse_with target not planned")?;
        let path = self.emit_string_lit(node, b"$")?;
        let input = self.param(1);
        self.clear_decode_error();

        let parsed = self.local_val(target);
        self.push_local(path);
        self.push_local(input);
        self.push_call_loc();
        self.extend([I::Call(self.plan.functions[&key]), I::LocalSet(parsed)]);

        self.push_local_raw(parsed);
        self.extend([I::RefIsNull, I::I32Eqz, I::If(BlockType::Empty)]);
        let ok_v = self.enum_value(node, res_ty, 1, Some(parsed))?;
        self.push_local(ok_v);
        self.extend([I::Return, I::End]);

        let blame_id = self.local(ValType::I32);
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_BLAME),
            I::LocalTee(blame_id),
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::LocalGet(blame_id), I::Call(IMP_BLAME_RAISE)]);
        self.return_failure()?;
        self.emit(I::End);

        let msg_l = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_MSG),
            I::LocalTee(msg_l),
            I::RefIsNull,
            I::If(BlockType::Empty),
        ]);
        self.return_failure()?;
        self.emit(I::End);

        // Construct ParseError struct (`message` field — resolved by struct layout!)
        let err_val = if self.mir.types[err_ty.index()].constructor == T::String {
            msg_l
        } else {
            self.build_struct_from_locals(node, err_ty, &[msg_l])?
        };
        self.enum_value(node, res_ty, 0, Some(err_val))
    }

    fn native_blame(&mut self, name: &str) -> Result<u32, String> {
        let node = self.key.node;
        let b = self.param(0);
        let id = self.local(ValType::I32);
        self.push_local(b);
        self.extend([
            I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
            I::LocalSet(id),
        ]);
        match name {
            "message" => {
                self.emit(I::LocalGet(id));
                self.push_call_loc();
                self.emit(I::Call(IMP_BLAME_MESSAGE));
                Ok(self.make_str_from_cast())
            }
            "with_message" => {
                let msg = self.param(1);
                let next = self.local(ValType::I32);
                self.emit(I::LocalGet(id));
                self.push_str_slice(msg);
                self.push_call_loc();
                self.extend([I::Call(IMP_BLAME_WITH_MESSAGE), I::LocalSet(next)]);
                self.scalar_handle_from(node, next)
            }
            _ => Err(format!("WasmGC: unknown blame native {name}")),
        }
    }

    fn native_call_with_diagnostics(&mut self) -> Result<u32, String> {
        // call_with_diagnostics(callable, arg, TypeOf(Diagnostic), TypeOf(Severity), TypeOf(SourceRange))
        //   -> Result((R, Array(Diagnostic)), Array(Diagnostic))
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let fn_ty = args[0];
        let res_ty = args[5];
        let diag_ty = self.mir.types[args[2].index()].arguments[0];
        let sev_ty = self.mir.types[args[3].index()].arguments[0];
        let sr_ty = self.mir.types[args[4].index()].arguments[0];

        let ok_tuple_ty = self.mir.types[res_ty.index()].arguments[0];
        let diag_arr_ty = self.mir.types[res_ty.index()].arguments[1];
        let ret_val_ty = self.mir.types[ok_tuple_ty.index()].arguments[0];

        let sig_idx = self.types.layouts[fn_ty.index()].sig_type.unwrap();
        let clo_idx = self.types.layouts[fn_ty.index()].wasm_type.unwrap();
        let callee = self.param(0);
        let arg = self.param(1);

        let fn_local = self.local(ref_concrete(true, sig_idx));
        self.push_local(callee);
        self.extend([
            I::StructGet { struct_type_index: clo_idx, field_index: 1 },
            I::LocalTee(fn_local),
            I::RefIsNull,
        ]);
        self.fail_if_i32(node, ERROR_UNINITIALIZED_CALL)?;

        self.emit(I::Call(IMP_DIAG_ENTER));
        self.push_local(callee);
        self.emit(I::StructGet { struct_type_index: clo_idx, field_index: 2 });
        self.push_local(arg);
        self.push_call_loc();
        self.push_local(fn_local);
        let call_res = self.local(self.types.valtype(ret_val_ty, true));
        self.extend([I::CallRef(sig_idx), I::LocalSet(call_res)]);

        let count = self.local(ValType::I32);
        self.extend([I::Call(IMP_DIAG_LEAVE_COUNT), I::LocalSet(count)]);

        // Resolve Diagnostic / Severity / SourceRange / SourcePoint layouts by member names
        let diag_lay = self.types.layouts[diag_ty.index()].clone();
        let sr_lay = self.types.layouts[sr_ty.index()].clone();
        let sev_lay = self.types.layouts[sev_ty.index()].clone();
        let sp_ty = sr_lay.field_types[sr_lay.field_names.iter().position(|n| n == "start").unwrap()];
        let sp_lay = self.types.layouts[sp_ty.index()].clone();
        let sr_arr_ty = diag_lay.field_types[diag_lay.field_names.iter().position(|n| n == "locs").unwrap()];
        let diag_view = self.types.wasm_type(diag_arr_ty).unwrap();
        let diag_back = self.types.layouts[diag_arr_ty.index()].backing_arr.unwrap();
        let sr_view = self.types.wasm_type(sr_arr_ty).unwrap();
        let sr_back = self.types.layouts[sr_arr_ty.index()].backing_arr.unwrap();

        let d_back = self.local(ref_concrete(true, diag_back));
        self.extend([I::LocalGet(count), I::ArrayNewDefault(diag_back), I::LocalSet(d_back)]);

        let sev_err = sev_lay.variant_names.iter().position(|n| n == "Error").unwrap() as u32;
        let sev_warn = sev_lay.variant_names.iter().position(|n| n == "Warning").unwrap() as u32;
        let sev_info = sev_lay.variant_names.iter().position(|n| n == "Info").unwrap() as u32;

        let i = self.local(ValType::I32);
        self.extend([
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(count),
            I::I32GeU,
            I::BrIf(1),
        ]);

        // Severity
        let scode = self.local(ValType::I32);
        let sev_val = self.local_val(sev_ty);
        self.extend([
            I::LocalGet(i),
            I::Call(IMP_DIAG_CAPTURED_SEVERITY),
            I::LocalTee(scode),
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        let se = self.enum_value(node, sev_ty, sev_err, None)?;
        self.push_local(se);
        self.extend([I::LocalSet(sev_val), I::Else, I::LocalGet(scode), I::I32Const(1), I::I32Eq, I::If(BlockType::Empty)]);
        let sw = self.enum_value(node, sev_ty, sev_warn, None)?;
        self.push_local(sw);
        self.extend([I::LocalSet(sev_val), I::Else]);
        let si = self.enum_value(node, sev_ty, sev_info, None)?;
        self.push_local(si);
        self.extend([I::LocalSet(sev_val), I::End, I::End]);

        // Message
        let msg_s = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::LocalGet(i),
            I::Call(IMP_DIAG_CAPTURED_MSG),
            I::RefCastNonNull(HeapType::Concrete(TY_STR)),
            I::LocalSet(msg_s),
        ]);

        // Locs array
        let lcnt = self.local(ValType::I32);
        let srb = self.local(ref_concrete(true, sr_back));
        self.extend([
            I::LocalGet(i),
            I::Call(IMP_DIAG_CAPTURED_LOC_COUNT),
            I::LocalTee(lcnt),
            I::ArrayNewDefault(sr_back),
            I::LocalSet(srb),
        ]);
        let k = self.local(ValType::I32);
        let loc64 = self.local(ValType::I64);
        self.extend([
            I::I32Const(0),
            I::LocalSet(k),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(k),
            I::LocalGet(lcnt),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(i),
            I::LocalGet(k),
            I::Call(IMP_DIAG_CAPTURED_LOC),
            I::LocalSet(loc64),
        ]);
        let src_s = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::LocalGet(loc64),
            I::Call(IMP_SOURCE_NAME),
            I::RefCastNonNull(HeapType::Concrete(TY_STR)),
            I::LocalSet(src_s),
        ]);
        let mut pts = Vec::new();
        for (lk, ok) in [(0, 1), (2, 3)] {
            let line_v = self.local(ValType::I64);
            let off_v = self.local(ValType::I64);
            self.extend([
                I::LocalGet(loc64),
                I::I32Const(lk),
                I::Call(IMP_SOURCE_COORDS),
                I::LocalSet(line_v),
                I::LocalGet(loc64),
                I::I32Const(ok),
                I::Call(IMP_SOURCE_COORDS),
                I::LocalSet(off_v),
            ]);
            let line_s = self.scalar_int_from(node, line_v)?;
            let off_s = self.scalar_int_from(node, off_v)?;
            let mut sp_fields = Vec::new();
            for fname in &sp_lay.field_names {
                sp_fields.push(if fname == "line" { line_s } else { off_s });
            }
            pts.push(self.build_struct_from_locals(node, sp_ty, &sp_fields)?);
        }
        let mut sr_fields = Vec::new();
        for fname in &sr_lay.field_names {
            sr_fields.push(match fname.as_str() {
                "source" => src_s,
                "start" => pts[0],
                _ => pts[1],
            });
        }
        let sr_item = self.build_struct_from_locals(node, sr_ty, &sr_fields)?;
        self.push_local(srb);
        self.emit(I::LocalGet(k));
        self.push_local(sr_item);
        self.extend([
            I::ArraySet(sr_back),
            I::LocalGet(k),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(k),
            I::Br(0),
            I::End,
            I::End,
        ]);

        let sr_arr_val = self.local_val(sr_arr_ty);
        self.push_call_loc();
        self.push_local(srb);
        self.extend([
            I::I32Const(0),
            I::LocalGet(lcnt),
            I::LocalGet(lcnt),
            I::StructNew(sr_view),
            I::LocalSet(sr_arr_val),
        ]);

        let mut d_fields = Vec::new();
        for fname in &diag_lay.field_names {
            d_fields.push(match fname.as_str() {
                "severity" => sev_val,
                "message" => msg_s,
                _ => sr_arr_val,
            });
        }
        let diag_item = self.build_struct_from_locals(node, diag_ty, &d_fields)?;
        self.push_local(d_back);
        self.emit(I::LocalGet(i));
        self.push_local(diag_item);
        self.extend([
            I::ArraySet(diag_back),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);

        let diag_arr = self.local_val(diag_arr_ty);
        self.push_call_loc();
        self.push_local(d_back);
        self.extend([
            I::I32Const(0),
            I::LocalGet(count),
            I::LocalGet(count),
            I::StructNew(diag_view),
            I::LocalSet(diag_arr),
        ]);

        let out = self.local_val(res_ty);
        self.push_local_raw(call_res);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        let err_v = self.enum_value(node, res_ty, 0, Some(diag_arr))?;
        self.push_local(err_v);
        self.extend([I::LocalSet(out), I::Else]);
        let pair = self.build_struct_from_locals(node, ok_tuple_ty, &[call_res, diag_arr])?;
        let ok_v = self.enum_value(node, res_ty, 1, Some(pair))?;
        self.push_local(ok_v);
        self.extend([I::LocalSet(out), I::End]);
        Ok(out)
    }

    fn native_service_reply(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()]
            .arguments
            .clone();
        if args.len() != 4
            || self.mir.types[args[0].index()].constructor != T::String
            || self.mir.types[args[1].index()].constructor != T::Bool
            || self.mir.types[args[2].index()].constructor != T::Array
            || args[3] != args[0]
        {
            return Err("WasmGC: invalid service_reply signature".into());
        }
        let payload = self.param(0);
        let is_err = self.param(1);
        let diags = self.param(2);
        self.push_local(payload);
        self.push_local(is_err);
        self.emit(I::StructGet {
            struct_type_index: TY_BOOL,
            field_index: 1,
        });
        self.push_local_raw(diags);
        self.emit(I::I32Const(args[2].index() as i32));
        self.push_call_loc();
        self.emit(I::Call(IMP_SERVICE_REPLY));
        Ok(self.make_str_from_cast())
    }

    fn native_publish_info(&mut self, kind: i32) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        if args.len() != 3
            || self.mir.types[args[0].index()].constructor != T::String
            || self.mir.types[args[1].index()].constructor != T::String
            || self.mir.types[args[2].index()].constructor != T::Bool
        {
            return Err("WasmGC: invalid Service metadata signature".into());
        }
        let res_i32 = self.local(ValType::I32);
        self.emit(I::I32Const(kind));
        self.push_local(self.param(0));
        self.push_local(self.param(1));
        self.extend([I::Call(IMP_PUBLISH_INFO), I::LocalSet(res_i32)]);
        self.scalar_bool_from(node, res_i32)
    }

    fn native_test(&mut self, name: &str) -> Result<u32, String> {
        let operation = [
            "should_ok",
            "should_fail",
            "should_fail_with",
            "with_fixtures",
        ]
        .iter()
        .position(|candidate| *candidate == name)
        .ok_or_else(|| format!("WasmGC: unknown test constructor {name:?}"))?;
        let args = self.mir.types[self.ty(self.key.node)?.index()]
            .arguments
            .clone();
        let arity = if operation < 2 { 1 } else { 2 };
        if args.len() != arity + 1 {
            return Err("WasmGC: test constructor arity mismatch".into());
        }
        let output = args[arity];
        if !matches!(
            self.mir.types[output.index()].constructor,
            T::Native(id) if (id.module, id.slot) == (33, 0)
        ) {
            return Err("WasmGC: test constructor requires sealed Test identity".into());
        }
        let callback = &self.mir.types[args[usize::from(operation == 3)].index()];
        if callback.constructor != T::Function
            || callback.arguments.len() != if operation == 3 { 2 } else { 1 }
        {
            return Err("WasmGC: test callback signature mismatch".into());
        }
        if operation == 2 && self.mir.types[args[1].index()].constructor != T::String {
            return Err("WasmGC: test expectation requires String".into());
        }
        if operation == 3 {
            let fixtures = &self.mir.types[args[0].index()];
            if fixtures.constructor != T::Array
                || fixtures.arguments.len() != 1
                || self.mir.types[fixtures.arguments[0].index()].constructor != T::String
                || callback.arguments[1] != output
                || Some(callback.arguments[0].index() as u32) != self.types.value_type
            {
                return Err(
                    "WasmGC: test fixtures require Array(String) and Fn(Value) -> Test".into(),
                );
            }
        }
        if operation == 2 {
            let exp = self.param(1);
            self.push_local(exp);
            self.emit(I::StructGet {
                struct_type_index: TY_STR,
                field_index: 3,
            });
            self.push_local(exp);
            self.extend([
                I::StructGet {
                    struct_type_index: TY_STR,
                    field_index: 2,
                },
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            self.report_blame_str("should_fail_with requires a nonempty expectation", exp, args[1])?;
            self.emit(I::End);
        }
        let out = self.local(ref_concrete(true, TY_TEST));
        self.push_call_loc();
        self.emit(I::I32Const(operation as i32));
        self.push_local(self.param(0));
        self.emit(I::I32Const(args[0].index() as i32));
        if arity == 2 {
            self.push_local(self.param(1));
            self.emit(I::I32Const(args[1].index() as i32));
        } else {
            self.emit(I::RefNull(HeapType::Abstract {
                shared: false,
                ty: AbstractHeapType::Any,
            }));
            self.emit(I::I32Const(0));
        }
        self.extend([I::StructNew(TY_TEST), I::LocalSet(out)]);
        Ok(out)
    }
}
