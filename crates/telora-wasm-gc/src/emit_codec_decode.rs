//! Codec decoding (JSON/Value -> typed Telora structs, records, enums, untagged).
use crate::{
    codegen::{GLOBAL_DECODE_BLAME, GLOBAL_DECODE_MSG, GLOBAL_DECODE_SUBJ},
    emit::Emitter,
    emit_codec::external_names,
    host_abi::*,
    plan::{Key, Special},
    types::{TY_STR, ref_concrete},
};
use telora_core::mir::{PropertySite, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {
    pub(crate) fn codec_decode_reject(&mut self, path: u32, input: u32, input_ty: TypeId, msg: &str) -> Result<u32, String> {
        let m = self.emit_string_lit(self.key.node, msg.as_bytes())?;
        self.codec_decode_reject_str(path, input, input_ty, m)
    }

    pub(crate) fn codec_decode_reject_str(
        &mut self,
        path: u32,
        input: u32,
        input_ty: TypeId,
        msg_str: u32,
    ) -> Result<u32, String> {
        let full = self.format_reject_at_path(path, msg_str)?;
        self.push_local(full);
        self.emit(I::GlobalSet(GLOBAL_DECODE_MSG));
        self.push_struct_loc(self.key.node, input, input_ty)?;
        self.emit(I::GlobalSet(GLOBAL_DECODE_SUBJ));
        self.extend([I::I32Const(0), I::GlobalSet(GLOBAL_DECODE_BLAME)]);
        let ret = self.current_return_valtype()?;
        self.push_null(ret);
        self.emit(I::Return);
        Ok(self.local(ret))
    }

    pub(crate) fn clear_decode_error(&mut self) {
        self.extend([
            I::RefNull(HeapType::Concrete(TY_STR)),
            I::GlobalSet(GLOBAL_DECODE_MSG),
            I::I64Const(0),
            I::GlobalSet(GLOBAL_DECODE_SUBJ),
            I::I32Const(0),
            I::GlobalSet(GLOBAL_DECODE_BLAME),
        ]);
    }

    fn codec_decode_call(
        &mut self,
        src: TypeId,
        dst: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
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
        let tmp = self.local_val(dst);
        self.push_local(path);
        self.push_local(input);
        self.push_call_loc();
        self.extend([I::Call(fn_idx), I::LocalSet(tmp)]);
        Ok(tmp)
    }

    /// Inline tag check + payload unwrap for primitive targets (`Int`/`Float`/`String`/`Bytes`/`Bool`).
    /// Defers error-path string formatting entirely into the cold mismatch branch.
    fn try_inline_decode_primitive<F>(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
        make_err_path: F,
    ) -> Result<Option<u32>, String>
    where
        F: FnOnce(&mut Self) -> Result<u32, String>,
    {
        if target == source {
            return Ok(Some(input));
        }
        let kind = &self.mir.types[target.index()].constructor;
        let expected = match kind {
            T::Int => "Int",
            T::Float => "Float",
            T::String => "String",
            T::Bytes => "Bytes",
            T::Bool => "Bool",
            _ => return Ok(None),
        };
        let src_base = self.types.wasm_type(source).unwrap();
        let variant_names = &self.types.layouts[source.index()].variant_names;
        if expected == "Bool" {
            let Some(true_tag) = variant_names.iter().position(|n| n == "True") else {
                return Ok(None);
            };
            let Some(false_tag) = variant_names.iter().position(|n| n == "False") else {
                return Ok(None);
            };
            let tag = self.local(ValType::I32);
            let out = self.local_val(target);
            self.push_local(input);
            self.extend([
                I::StructGet { struct_type_index: src_base, field_index: 1 },
                I::LocalTee(tag),
                I::I32Const(true_tag as i32),
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            let t_v = self.scalar_bool(self.key.node, true)?;
            self.push_local(t_v);
            self.extend([
                I::LocalSet(out),
                I::Else,
                I::LocalGet(tag),
                I::I32Const(false_tag as i32),
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            let f_v = self.scalar_bool(self.key.node, false)?;
            self.push_local(f_v);
            self.extend([I::LocalSet(out), I::Else]);
            let cpath = make_err_path(self)?;
            self.codec_decode_reject(cpath, input, source, "expected Bool")?;
            self.extend([I::End, I::End]);
            return Ok(Some(out));
        }
        let Some(tag_idx) = variant_names.iter().position(|n| n == expected) else {
            return Ok(None);
        };
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(tag_idx as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        let cpath = make_err_path(self)?;
        self.codec_decode_reject(cpath, input, source, &format!("expected {expected}"))?;
        self.emit(I::End);
        let payload = self.enum_payload(source, tag_idx as u32, input)?;
        Ok(Some(payload))
    }

    pub(crate) fn propagate_decode_null(&mut self, val: u32) -> Result<(), String> {
        let ret = self.current_return_valtype()?;
        self.push_local_raw(val);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        self.push_null(ret);
        self.emit(I::Return);
        self.emit(I::End);
        Ok(())
    }

    pub fn emit_codec_decode_type(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        if target == source {
            return Ok(input);
        }
        let kind = self.mir.types[target.index()].constructor.clone();
        if matches!(kind, T::Nominal(_) | T::Record(_)) {
            return self.codec_decode_nominal(source, target, path, input);
        }
        match kind {
            T::Tuple => self.codec_decode_tuple(source, target, path, input),
            T::Array => self.codec_decode_array(source, target, path, input),
            T::Dict
                if self.mir.types[self.mir.types[target.index()].arguments[1].index()]
                    .constructor
                    != T::String =>
            {
                self.codec_decode_reject(
                    path,
                    input,
                    source,
                    "Map with non-String keys requires explicit pairs codec",
                )
            }
            T::Dict => self.codec_decode_dict(source, target, path, input),
            T::Option => {
                let inner = self.mir.types[target.index()].arguments[0];
                let none_tag = self.types.layouts[source.index()]
                    .variant_names
                    .iter()
                    .position(|n| n == "None")
                    .ok_or("WasmGC: Value lacks None")? as i32;
                let src_base = self.types.wasm_type(source).unwrap();
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: src_base, field_index: 1 },
                    I::I32Const(none_tag),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                let none_v = self.enum_value(self.key.node, target, 0, None)?;
                self.push_local(none_v);
                self.extend([I::Return, I::End]);
                let inner_v = self.codec_decode_call(source, inner, path, input)?;
                self.propagate_decode_null(inner_v)?;
                self.enum_value(self.key.node, target, 1, Some(inner_v))
            }
            T::Result | T::FoldControl => {
                self.codec_decode_enum(source, target, path, input, false)
            }
            T::Int | T::Float | T::String | T::Bytes | T::Bool | T::Never => {
                let expected = match kind {
                    T::Int => "Int",
                    T::Float => "Float",
                    T::String => "String",
                    T::Bytes => "Bytes",
                    T::Bool => "Bool",
                    T::Never => "Never",
                    _ => unreachable!(),
                };
                let src_lay = self.types.layouts[source.index()].clone();
                let src_base = src_lay.wasm_type.unwrap();
                let src_tag = self.local(ValType::I32);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: src_base, field_index: 1 },
                    I::LocalSet(src_tag),
                ]);
                for (i, name) in src_lay.variant_names.iter().enumerate() {
                    if name == expected
                        || (expected == "Bool" && matches!(name.as_str(), "True" | "False"))
                    {
                        self.extend([
                            I::LocalGet(src_tag),
                            I::I32Const(i as i32),
                            I::I32Eq,
                            I::If(BlockType::Empty),
                        ]);
                        let v = if expected == "Bool" {
                            self.scalar_bool(self.key.node, name == "True")?
                        } else {
                            self.enum_payload(source, i as u32, input)?
                        };
                        self.push_local(v);
                        self.extend([I::Return, I::End]);
                    }
                }
                self.codec_decode_reject(path, input, source, &format!("expected {expected}"))
            }
            other => Err(format!("WasmGC: codec decode unsupported for {other:?}")),
        }
    }

    fn codec_decode_tuple(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let arr_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "Array")
            .ok_or("WasmGC: Value lacks Array")?;
        let arr_payload_ty = self.types.layouts[source.index()].variant_payloads[arr_tag]
            .ok_or("WasmGC: Value.Array lacks payload")?;
        let src_base = self.types.wasm_type(source).unwrap();
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(arr_tag as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(path, input, source, "expected Array")?;
        self.emit(I::End);

        let arr_val = self.enum_payload(source, arr_tag as u32, input)?;
        let a_view = self.types.wasm_type(arr_payload_ty).unwrap();
        let a_back = self.types.layouts[arr_payload_ty.index()].backing_arr.unwrap();
        let ftypes = self.types.layouts[target.index()].field_types.clone();

        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 3 });
        self.extend([
            I::LocalGet(start),
            I::I32Sub,
            I::LocalTee(len),
            I::I32Const(ftypes.len() as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(
            path,
            input,
            source,
            &format!("expected tuple of length {}", ftypes.len()),
        )?;
        self.emit(I::End);

        let a_back_arr = self.local(ref_concrete(true, a_back));
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 1 });
        self.emit(I::LocalSet(a_back_arr));
        let mut decoded = Vec::with_capacity(ftypes.len());
        for (i, fty) in ftypes.into_iter().enumerate() {
            let elem = self.local_val(source);
            self.push_local(a_back_arr);
            self.extend([
                I::LocalGet(start),
                I::I32Const(i as i32),
                I::I32Add,
                I::ArrayGet(a_back),
                I::RefAsNonNull,
                I::LocalSet(elem),
            ]);
            let dv = match self.try_inline_decode_primitive(source, fty, elem, |this| {
                let i_loc = this.local(ValType::I32);
                this.extend([I::I32Const(i as i32), I::LocalSet(i_loc)]);
                this.format_path_index(path, i_loc)
            })? {
                Some(v) => v,
                None => {
                    let i_loc = self.local(ValType::I32);
                    self.extend([I::I32Const(i as i32), I::LocalSet(i_loc)]);
                    let cpath = self.format_path_index(path, i_loc)?;
                    let v = self.codec_decode_call(source, fty, cpath, elem)?;
                    self.propagate_decode_null(v)?;
                    v
                }
            };
            decoded.push(dv);
        }
        self.build_struct_from_locals(self.key.node, target, &decoded)
    }

    fn codec_decode_array(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let arr_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "Array")
            .ok_or("WasmGC: Value lacks Array")?;
        let arr_payload_ty = self.types.layouts[source.index()].variant_payloads[arr_tag]
            .ok_or("WasmGC: Value.Array lacks payload")?;
        let src_base = self.types.wasm_type(source).unwrap();
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(arr_tag as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(path, input, source, "expected Array")?;
        self.emit(I::End);

        let arr_val = self.enum_payload(source, arr_tag as u32, input)?;
        let a_view = self.types.wasm_type(arr_payload_ty).unwrap();
        let a_back = self.types.layouts[arr_payload_ty.index()].backing_arr.unwrap();
        let elem_ty = self.mir.types[target.index()].arguments[0];
        let d_view = self.types.wasm_type(target).unwrap();
        let d_back = self.types.layouts[target.index()].backing_arr.unwrap();

        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 3 });
        self.extend([I::LocalGet(start), I::I32Sub, I::LocalSet(len)]);

        let out_back = self.local(ref_concrete(true, d_back));
        let a_back_arr = self.local(ref_concrete(true, a_back));
        self.push_local(arr_val);
        self.emit(I::StructGet { struct_type_index: a_view, field_index: 1 });
        self.emit(I::LocalSet(a_back_arr));
        self.extend([I::LocalGet(len), I::ArrayNewDefault(d_back), I::LocalSet(out_back)]);
        let i = self.local(ValType::I32);
        let item = self.local_val(source);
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
        self.push_local(a_back_arr);
        self.extend([
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGet(a_back),
            I::RefAsNonNull,
            I::LocalSet(item),
        ]);
        let dv = match self.try_inline_decode_primitive(source, elem_ty, item, |this| {
            this.format_path_index(path, i)
        })? {
            Some(v) => v,
            None => {
                let cpath = self.format_path_index(path, i)?;
                let v = self.codec_decode_call(source, elem_ty, cpath, item)?;
                self.propagate_decode_null(v)?;
                v
            }
        };
        self.push_local(out_back);
        self.emit(I::LocalGet(i));
        self.push_local(dv);
        self.extend([
            I::ArraySet(d_back),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
        let out = self.local_val(target);
        self.push_node_loc(self.key.node)?;
        self.push_local(out_back);
        self.extend([
            I::I32Const(0),
            I::LocalGet(len),
            I::LocalGet(len),
            I::StructNew(d_view),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn codec_decode_dict(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let obj_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "Object")
            .ok_or("WasmGC: Value lacks Object")?;
        let obj_payload_ty = self.types.layouts[source.index()].variant_payloads[obj_tag]
            .ok_or("WasmGC: Value.Object lacks payload")?;
        let src_base = self.types.wasm_type(source).unwrap();
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(obj_tag as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(path, input, source, "expected Object")?;
        self.emit(I::End);

        let obj_val = self.enum_payload(source, obj_tag as u32, input)?;
        let s_dict = self.types.wasm_type(obj_payload_ty).unwrap();
        let s_karr = self.types.layouts[obj_payload_ty.index()].backing_arr.unwrap();
        let s_varr = self.types.layouts[obj_payload_ty.index()].backing_val_arr.unwrap();
        let elem_ty = self.mir.types[target.index()].arguments[0];
        let d_dict = self.types.wasm_type(target).unwrap();
        let d_karr = self.types.layouts[target.index()].backing_arr.unwrap();
        let d_varr = self.types.layouts[target.index()].backing_val_arr.unwrap();

        let len = self.local(ValType::I32);
        self.push_local(obj_val);
        self.emit(I::StructGet { struct_type_index: s_dict, field_index: 3 });
        self.emit(I::LocalSet(len));

        let dk = self.local(ref_concrete(true, d_karr));
        let dv = self.local(ref_concrete(true, d_varr));
        self.extend([
            I::LocalGet(len),
            I::ArrayNewDefault(d_karr),
            I::LocalSet(dk),
            I::LocalGet(len),
            I::ArrayNewDefault(d_varr),
            I::LocalSet(dv),
        ]);
        self.push_local(dk);
        self.emit(I::I32Const(0));
        self.push_local(obj_val);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 1 },
            I::I32Const(0),
            I::LocalGet(len),
            I::ArrayCopy { array_type_index_dst: d_karr, array_type_index_src: s_karr },
        ]);

        let i = self.local(ValType::I32);
        let k_s = self.local(ref_concrete(true, TY_STR));
        let v_s = self.local_val(source);
        let s_varr_l = self.local(ref_concrete(true, s_varr));
        self.push_local(obj_val);
        self.emit(I::StructGet { struct_type_index: s_dict, field_index: 2 });
        self.emit(I::LocalSet(s_varr_l));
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
        self.push_local(dk);
        self.extend([I::LocalGet(i), I::ArrayGet(d_karr), I::RefAsNonNull, I::LocalSet(k_s)]);
        self.push_local(s_varr_l);
        self.extend([
            I::LocalGet(i),
            I::ArrayGet(s_varr),
            I::RefAsNonNull,
            I::LocalSet(v_s),
        ]);
        let dec = match self.try_inline_decode_primitive(source, elem_ty, v_s, |this| {
            this.format_path_member(path, k_s)
        })? {
            Some(v) => v,
            None => {
                let cpath = self.format_path_member(path, k_s)?;
                let v = self.codec_decode_call(source, elem_ty, cpath, v_s)?;
                self.propagate_decode_null(v)?;
                v
            }
        };
        self.push_local(dv);
        self.emit(I::LocalGet(i));
        self.push_local(dec);
        self.extend([
            I::ArraySet(d_varr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
        let out = self.local_val(target);
        self.push_node_loc(self.key.node)?;
        self.push_local(dk);
        self.push_local(dv);
        self.extend([I::LocalGet(len), I::StructNew(d_dict), I::LocalSet(out)]);
        Ok(out)
    }

    fn codec_decode_nominal(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        if self.plan.parse_codecs.contains(&target) {
            return self.codec_decode_text(source, target, path, input);
        }
        let rename = self.codec_attrs_flag(target, |a| a.rename_all);
        let untagged = self.codec_attrs_flag(target, |a| a.untagged);
        let lay = self.types.layouts[target.index()].clone();
        if !lay.variant_types.is_empty() {
            if untagged {
                if rename {
                    return self.codec_error(input, source, "rename_all is not meaningful on untagged Enum");
                }
                return self.codec_decode_untagged(source, target, path, input);
            }
            return self.codec_decode_enum(source, target, path, input, rename);
        }
        let is_newtype = matches!(self.mir.types[target.index()].constructor, T::Nominal(sym) if self.mir.type_definitions.iter().any(|d| d.symbol == sym && d.operation == telora_core::mir::TypeOperation::Newtype));
        if is_newtype {
            let inner = lay.field_types[0];
            let dec = self.codec_decode_call(source, inner, path, input)?;
            self.propagate_decode_null(dec)?;
            self.construction_check(self.key.node, target, PropertySite::Type, dec, true)?;
            return self.build_struct_from_locals(self.key.node, target, &[dec]);
        }
        self.codec_decode_record(source, target, path, input, rename)
    }

    fn codec_decode_text(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let str_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "String")
            .ok_or("WasmGC: Value lacks String")?;
        let src_base = self.types.wasm_type(source).unwrap();
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(str_tag as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(path, input, source, "expected String text representation")?;
        self.emit(I::End);
        let text = self.enum_payload(source, str_tag as u32, input)?;
        let parse_key = *self
            .plan
            .parsers
            .get(&target)
            .ok_or("WasmGC: text codec target parser not planned")?;
        let out = self.local_val(target);
        self.push_local(path);
        self.push_local(text);
        self.push_call_loc();
        self.extend([I::Call(self.plan.functions[&parse_key]), I::LocalSet(out)]);
        self.propagate_decode_null(out)?;
        Ok(out)
    }

    fn codec_decode_record(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
        rename: bool,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[target.index()].clone();
        let ext_names = match external_names(lay.field_names.clone(), rename) {
            Ok(n) => n,
            Err(_) => return self.codec_error(input, source, "duplicate external member name"),
        };
        let obj_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "Object")
            .ok_or("WasmGC: Value lacks Object")?;
        let obj_payload_ty = self.types.layouts[source.index()].variant_payloads[obj_tag]
            .ok_or("WasmGC: Value.Object lacks payload")?;
        let src_base = self.types.wasm_type(source).unwrap();
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::I32Const(obj_tag as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_decode_reject(path, input, source, "expected Object")?;
        self.emit(I::End);

        let dict = self.enum_payload(source, obj_tag as u32, input)?;
        let s_dict = self.types.wasm_type(obj_payload_ty).unwrap();
        let s_karr = self.types.layouts[obj_payload_ty.index()].backing_arr.unwrap();
        let s_varr = self.types.layouts[obj_payload_ty.index()].backing_val_arr.unwrap();

        let mut field_keys = Vec::with_capacity(ext_names.len());
        let mut lookups = Vec::with_capacity(ext_names.len());
        for (name, &fty) in ext_names.iter().zip(&lay.field_types) {
            let k = self.emit_string_lit(self.key.node, name.as_bytes())?;
            let found = self.dict_binary_search_string(obj_payload_ty, dict, k)?;
            field_keys.push(k);
            lookups.push((fty, k, found));
        }

        // 1. Reject unknown input fields (skipped when matched == dict len since keys are unique).
        let len = self.local(ValType::I32);
        let matched = self.local(ValType::I32);
        let cursor = self.local(ValType::I32);
        let key = self.local(ref_concrete(true, TY_STR));
        let known = self.local(ValType::I32);
        let dict_karr = self.local(ref_concrete(true, s_karr));
        self.extend([I::I32Const(0), I::LocalSet(matched)]);
        for &(_, _, found) in &lookups {
            self.push_local_raw(found);
            self.extend([
                I::RefIsNull,
                I::I32Eqz,
                I::LocalGet(matched),
                I::I32Add,
                I::LocalSet(matched),
            ]);
        }
        self.push_local(dict);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 3 },
            I::LocalTee(len),
            I::LocalGet(matched),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.push_local(dict);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 1 },
            I::LocalSet(dict_karr),
            I::I32Const(0),
            I::LocalSet(cursor),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(cursor),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
        ]);
        self.push_local(dict_karr);
        self.extend([
            I::LocalGet(cursor),
            I::ArrayGet(s_karr),
            I::RefAsNonNull,
            I::LocalSet(key),
            I::I32Const(0),
            I::LocalSet(known),
        ]);
        for &fk in &field_keys {
            self.push_str_slice(key);
            self.push_str_slice(fk);
            self.extend([
                I::Call(self.plan.fn_bytes_eq),
                I::LocalGet(known),
                I::I32Or,
                I::LocalSet(known),
            ]);
        }
        self.extend([I::LocalGet(known), I::I32Eqz, I::If(BlockType::Empty)]);
        let cpath = self.format_path_member(path, key)?;
        let child_val = self.local_val(source);
        self.push_local(dict);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 2 },
            I::LocalGet(cursor),
            I::ArrayGet(s_varr),
            I::RefAsNonNull,
            I::LocalSet(child_val),
        ]);
        self.codec_decode_reject(cpath, child_val, source, "unknown field")?;
        self.extend([
            I::End,
            I::LocalGet(cursor),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(cursor),
            I::Br(0),
            I::End,
            I::End,
            I::End,
        ]);

        // 2. Reject missing required fields (Option fields default to Value.None)
        for &(fty, key, found) in lookups.iter().rev() {
            if self.mir.types[fty.index()].constructor == T::Option {
                continue;
            }
            self.push_local_raw(found);
            self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
            let cpath = self.format_path_member(path, key)?;
            self.codec_decode_reject(cpath, input, source, "missing required field")?;
            self.emit(I::End);
        }

        // 3. Decode each field and check constructor invariants
        let mut decoded = Vec::with_capacity(lookups.len());
        for (fty, key, found) in lookups {
            if self.mir.types[fty.index()].constructor == T::Option {
                self.push_local_raw(found);
                self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
                let absent = self.codec_variant(source, "None", None)?;
                self.push_local_raw(absent);
                self.extend([I::LocalSet(found), I::End]);
            }
            let dv = match self.try_inline_decode_primitive(source, fty, found, |this| {
                this.format_path_member(path, key)
            })? {
                Some(v) => v,
                None => {
                    let cpath = self.format_path_member(path, key)?;
                    let v = self.codec_decode_call(source, fty, cpath, found)?;
                    self.propagate_decode_null(v)?;
                    v
                }
            };
            decoded.push(dv);
        }
        let rec = self.build_struct_from_locals(self.key.node, target, &decoded)?;
        self.construction_check(self.key.node, target, PropertySite::Type, rec, true)?;
        Ok(rec)
    }

    pub fn emit_codec_decode_variant(
        &mut self,
        source: TypeId,
        target: TypeId,
        index: u32,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let pty = self.types.layouts[target.index()].variant_payloads[index as usize]
            .ok_or("WasmGC: decode variant missing payload")?;
        let dec = self.codec_decode_call(source, pty, path, input)?;
        self.propagate_decode_null(dec)?;
        self.construction_check(
            self.key.node,
            target,
            PropertySite::Variant(index),
            dec,
            true,
        )?;
        self.enum_value(self.key.node, target, index, Some(dec))
    }

    fn codec_decode_enum(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
        rename: bool,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[target.index()].clone();
        let names = match external_names(lay.variant_names.clone(), rename) {
            Ok(n) => n,
            Err(_) => return self.codec_error(input, source, "duplicate external member name"),
        };
        let src_lay = self.types.layouts[source.index()].clone();
        let src_base = src_lay.wasm_type.unwrap();
        let src_tag = self.local(ValType::I32);
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: src_base, field_index: 1 },
            I::LocalSet(src_tag),
        ]);

        for (s_idx, s_name) in src_lay.variant_names.iter().enumerate() {
            if !matches!(
                s_name.as_str(),
                "String" | "Object" | "LocalDate" | "LocalTime" | "LocalDateTime" | "OffsetDateTime"
            ) {
                continue;
            }
            self.extend([
                I::LocalGet(src_tag),
                I::I32Const(s_idx as i32),
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            let payload = self.enum_payload(source, s_idx as u32, input)?;
            if s_name == "Object" {
                let obj_ty = src_lay.variant_payloads[s_idx].unwrap();
                let obj_w = self.types.wasm_type(obj_ty).unwrap();
                self.push_local(payload);
                self.extend([
                    I::StructGet { struct_type_index: obj_w, field_index: 3 },
                    I::I32Const(1),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                self.codec_decode_reject(path, input, source, "expected a declared enum variant")?;
                self.emit(I::End);
            }
            for (v_idx, p_opt) in lay.variant_payloads.iter().enumerate() {
                if (s_name == "String" && p_opt.is_some())
                    || (s_name != "String" && p_opt.is_none())
                {
                    continue;
                }
                let child_val = if s_name == "Object" {
                    let obj_ty = src_lay.variant_payloads[s_idx].unwrap();
                    let k = self.emit_string_lit(self.key.node, names[v_idx].as_bytes())?;
                    let found = self.dict_binary_search_string(obj_ty, payload, k)?;
                    self.push_local_raw(found);
                    self.extend([I::RefIsNull, I::I32Eqz, I::If(BlockType::Empty)]);
                    Some(found)
                } else if s_name == "String" {
                    let k = self.emit_string_lit(self.key.node, names[v_idx].as_bytes())?;
                    self.push_str_slice(payload);
                    self.push_str_slice(k);
                    self.extend([I::Call(self.plan.fn_bytes_eq), I::If(BlockType::Empty)]);
                    None
                } else {
                    if names[v_idx] != *s_name {
                        continue;
                    }
                    self.extend([I::I32Const(1), I::If(BlockType::Empty)]);
                    Some(self.codec_variant(source, "String", Some(payload))?)
                };

                let res = if let Some(cv) = child_val {
                    let dv_key = Key {
                        special: Special::DecodeVariant(source, target, v_idx as u32),
                        callable: true,
                        ..self.plan.root
                    };
                    let fn_idx = self.plan.functions[&dv_key];
                    let out = self.local_val(target);
                    self.push_local(path);
                    self.push_local(cv);
                    self.push_call_loc();
                    self.extend([I::Call(fn_idx), I::LocalSet(out)]);
                    self.propagate_decode_null(out)?;
                    out
                } else {
                    self.enum_value(self.key.node, target, v_idx as u32, None)?
                };
                self.push_local(res);
                self.extend([I::Return, I::End]);
            }
            self.emit(I::End);
        }
        self.codec_decode_reject(path, input, source, "expected a declared enum variant")
    }

    fn codec_decode_untagged(
        &mut self,
        source: TypeId,
        target: TypeId,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let lay = self.types.layouts[target.index()].clone();
        let none_tag = self.types.layouts[source.index()]
            .variant_names
            .iter()
            .position(|v| v == "None")
            .ok_or("WasmGC: Value lacks None")?;
        let src_base = self.types.wasm_type(source).unwrap();

        let count = self.local(ValType::I32);
        let selected = self.local_val(target);
        let first_blame = self.local(ValType::I32);
        let messages = self.emit_string_lit(self.key.node, b"")?;

        for (v_idx, p_opt) in lay.variant_payloads.iter().enumerate() {
            self.clear_decode_error();
            if p_opt.is_none() {
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: src_base, field_index: 1 },
                    I::I32Const(none_tag as i32),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                let unit_v = self.enum_value(self.key.node, target, v_idx as u32, None)?;
                self.push_local(unit_v);
                self.extend([
                    I::LocalSet(selected),
                    I::LocalGet(count),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(count),
                    I::End,
                ]);
                continue;
            }

            let dv_key = Key {
                special: Special::DecodeVariant(source, target, v_idx as u32),
                callable: true,
                ..self.plan.root
            };
            let fn_idx = self.plan.functions[&dv_key];
            let cand = self.local_val(target);
            self.push_local(path);
            self.push_local(input);
            self.push_call_loc();
            self.extend([I::Call(fn_idx), I::LocalSet(cand)]);

            self.push_local_raw(cand);
            self.extend([I::RefIsNull, I::I32Eqz, I::If(BlockType::Empty)]);
            self.push_local(cand);
            self.extend([
                I::LocalSet(selected),
                I::LocalGet(count),
                I::I32Const(1),
                I::I32Add,
                I::LocalSet(count),
                I::Else,
            ]);
            // Check rejection vs hard failure
            let blame = self.local(ValType::I32);
            self.extend([
                I::GlobalGet(GLOBAL_DECODE_BLAME),
                I::LocalTee(blame),
                I::I32Eqz,
                I::If(BlockType::Empty),
            ]);
            let msg_l = self.local(ref_concrete(true, TY_STR));
            self.extend([
                I::GlobalGet(GLOBAL_DECODE_MSG),
                I::LocalTee(msg_l),
                I::RefIsNull,
                I::If(BlockType::Empty),
            ]);
            // Hard failure (already reported to host) -> propagate null
            self.push_null(self.types.valtype(target, true));
            self.extend([I::Return, I::End]);
            self.push_node_loc(self.key.node)?;
            self.push_str_slice(msg_l);
            self.extend([I::Call(IMP_BLAME_NEW), I::LocalTee(blame), I::GlobalGet(GLOBAL_DECODE_SUBJ), I::Call(IMP_BLAME_ADD_SUBJECT), I::End]);

            self.extend([I::LocalGet(first_blame), I::If(BlockType::Empty)]);
            let sep = self.emit_string_lit(self.key.node, b"; ")?;
            let j1 = self.str_concat_clean(messages, sep)?;
            self.push_local(j1);
            self.extend([I::LocalSet(messages), I::Else, I::LocalGet(blame), I::LocalSet(first_blame), I::End]);

            self.emit(I::LocalGet(blame));
            self.push_node_loc(self.key.node)?;
            self.emit(I::Call(IMP_BLAME_MESSAGE));
            let bm = self.make_str_from_cast();
            let j2 = self.str_concat_clean(messages, bm)?;
            self.push_local(j2);
            self.extend([I::LocalSet(messages), I::End]);
        }

        self.clear_decode_error();
        self.extend([
            I::LocalGet(count),
            I::I32Const(1),
            I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.push_local(selected);
        self.extend([I::Return, I::End]);

        self.extend([I::LocalGet(count), I::I32Eqz, I::If(BlockType::Empty)]);
        let pfx = self.emit_string_lit(self.key.node, b"value matches no untagged Enum variant (")?;
        let sfx = self.emit_string_lit(self.key.node, b")")?;
        let m1 = self.str_concat_clean(pfx, messages)?;
        let m2 = self.str_concat_clean(m1, sfx)?;
        let full = self.format_reject_at_path(path, m2)?;
        self.extend([I::LocalGet(first_blame), I::If(BlockType::Empty), I::LocalGet(first_blame)]);
        self.push_str_slice(full);
        self.push_node_loc(self.key.node)?;
        self.extend([
            I::Call(IMP_BLAME_WITH_MESSAGE),
            I::GlobalSet(GLOBAL_DECODE_BLAME),
            I::Else,
        ]);
        let nb = self.local(ValType::I32);
        self.push_node_loc(self.key.node)?;
        self.push_str_slice(full);
        self.extend([I::Call(IMP_BLAME_NEW), I::LocalSet(nb), I::LocalGet(nb)]);
        self.push_struct_loc(self.key.node, input, source)?;
        self.extend([
            I::Call(IMP_BLAME_ADD_SUBJECT),
            I::LocalGet(nb),
            I::GlobalSet(GLOBAL_DECODE_BLAME),
            I::End,
        ]);
        self.push_null(self.types.valtype(target, true));
        self.extend([I::Return, I::End]);

        self.codec_decode_reject(
            path,
            input,
            source,
            "value ambiguously matches multiple untagged Enum variants",
        )
    }

}
