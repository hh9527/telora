//! Codecs (JSON/Value encode, attributes, and shared path/error helpers).
use crate::{
    emit::Emitter,
    host_abi::*,
    plan::{Key, Special},
    types::{TY_BOOL, TY_BYTES, TY_HANDLE, TY_STR, ref_concrete},
};
use std::collections::BTreeSet;
use telora_core::mir::{CodecAttrs, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

pub(crate) fn external_names(
    names: impl IntoIterator<Item = String>,
    rename: bool,
) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    names
        .into_iter()
        .map(|name| {
            let name = if rename { lower_camel_case(&name) } else { name };
            if !seen.insert(name.clone()) {
                return Err(format!("duplicate external codec name {name:?}"));
            }
            Ok(name)
        })
        .collect()
}

fn lower_camel_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for (i, ch) in name.chars().enumerate() {
        if ch == '_' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else if i == 0 {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

impl Emitter<'_> {
    pub(crate) fn codec_attrs_flag(&mut self, target: TypeId, select: fn(&CodecAttrs) -> bool) -> bool {
        match self.mir.types[target.index()].constructor {
            T::Nominal(sym) => self.mir.codec_attrs.get(&sym).is_some_and(select),
            _ => false,
        }
    }

    pub(crate) fn codec_error(&mut self, input: u32, input_ty: TypeId, message: &str) -> Result<u32, String> {
        let bid = self.local(ValType::I32);
        let bytes = message.as_bytes();
        self.push_node_loc(self.key.node)?;
        self.emit_bytes_array(bytes);
        self.extend([
            I::I32Const(0),
            I::I32Const(bytes.len() as i32),
            I::Call(IMP_BLAME_NEW),
            I::LocalSet(bid),
            I::LocalGet(bid),
        ]);
        self.push_struct_loc(self.key.node, input, input_ty)?;
        self.emit(I::Call(IMP_BLAME_ADD_SUBJECT));
        self.push_node_loc(self.key.node)?;
        self.extend([
            I::LocalGet(bid),
            I::Call(IMP_BLAME_RAISE),
        ]);
        self.return_failure()?;
        Ok(self.local(self.current_return_valtype()?))
    }

    pub(crate) fn codec_variant(
        &mut self,
        target: TypeId,
        name: &str,
        payload: Option<u32>,
    ) -> Result<u32, String> {
        let idx = self.types.layouts[target.index()]
            .variant_names
            .iter()
            .position(|v| v == name)
            .ok_or_else(|| format!("WasmGC: codec Value lacks {name}"))?;
        self.enum_value(self.key.node, target, idx as u32, payload)
    }

    fn str_concat_host(&mut self, a: u32, b: u32) -> Result<u32, String> {
        let arr = self.local(ref_concrete(true, TY_BYTES));
        let str_out = self.local(ref_concrete(true, TY_STR));
        self.push_str_slice(a);
        self.push_str_slice(b);
        self.extend([
            I::Call(IMP_BYTES_CONCAT),
            I::RefCastNonNull(HeapType::Concrete(TY_BYTES)),
            I::LocalSet(arr),
        ]);
        self.push_node_loc(self.key.node)?;
        self.push_local(arr);
        self.push_local(arr);
        self.extend([
            I::I32Const(0),
            I::ArrayLen,
            I::StructNew(TY_STR),
            I::LocalSet(str_out),
        ]);
        // Re-order Stack: loc, arr, 0, len — wait above pushed arr twice before ArrayLen! Fix below:
        let _ = str_out;
        let out = self.local(ref_concrete(true, TY_STR));
        self.push_node_loc(self.key.node)?;
        self.push_local(arr);
        self.emit(I::I32Const(0));
        self.push_local(arr);
        self.extend([I::ArrayLen, I::StructNew(TY_STR), I::LocalSet(out)]);
        Ok(out)
    }

    pub(crate) fn format_path_member(&mut self, path: u32, member_str: u32) -> Result<u32, String> {
        let dot = self.emit_string_lit(self.key.node, b".")?;
        let p1 = self.str_concat_clean(path, dot)?;
        self.str_concat_clean(p1, member_str)
    }

    pub(crate) fn format_path_index(&mut self, path: u32, idx_i32: u32) -> Result<u32, String> {
        let lb = self.emit_string_lit(self.key.node, b"[")?;
        let rb = self.emit_string_lit(self.key.node, b"]")?;
        self.extend([I::LocalGet(idx_i32), I::I64ExtendI32U]);
        self.push_node_loc(self.key.node)?;
        self.emit(I::Call(IMP_INT_TO_STR));
        let idx_s = self.make_str_from_cast();
        let p1 = self.str_concat_clean(path, lb)?;
        let p2 = self.str_concat_clean(p1, idx_s)?;
        self.str_concat_clean(p2, rb)
    }

    pub(crate) fn str_concat_clean(&mut self, a: u32, b: u32) -> Result<u32, String> {
        let arr = self.local(ref_concrete(true, TY_BYTES));
        let out = self.local(ref_concrete(true, TY_STR));
        self.push_str_slice(a);
        self.push_str_slice(b);
        self.extend([
            I::Call(IMP_BYTES_CONCAT),
            I::RefCastNonNull(HeapType::Concrete(TY_BYTES)),
            I::LocalSet(arr),
        ]);
        self.push_node_loc(self.key.node)?;
        self.push_local(arr);
        self.emit(I::I32Const(0));
        self.push_local(arr);
        self.extend([I::ArrayLen, I::StructNew(TY_STR), I::LocalSet(out)]);
        let _ = Self::str_concat_host;
        Ok(out)
    }

    pub fn format_reject_at_path(&mut self, path: u32, message: u32) -> Result<u32, String> {
        let sep = self.emit_string_lit(self.key.node, b": ")?;
        let p1 = self.str_concat_clean(path, sep)?;
        self.str_concat_clean(p1, message)
    }

    fn codec_encode_call(&mut self, src: TypeId, dst: TypeId, input: u32) -> Result<u32, String> {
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
        self.push_local(input);
        self.push_call_loc();
        self.emit(I::Call(fn_idx));
        Ok(self.unwrap_or_return_null(
            self.types.valtype(dst, true),
            self.current_return_valtype()?,
        ))
    }

    pub fn emit_codec_encode_type(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        if source == target {
            return Ok(input);
        }
        let kind = self.mir.types[source.index()].constructor.clone();
        if matches!(kind, T::Nominal(_) | T::Record(_)) {
            return self.codec_encode_nominal(source, target, input);
        }
        match kind {
            T::Never => {
                self.emit(I::Unreachable);
                Ok(self.local_val(target))
            }
            T::Dict
                if self.mir.types[self.mir.types[source.index()].arguments[1].index()]
                    .constructor
                    != T::String =>
            {
                Err("Map with non-String keys requires explicit pairs codec".into())
            }
            T::Array => self.codec_encode_array(source, target, input),
            T::Dict => self.codec_encode_dict(source, target, input),
            T::Tuple => self.codec_encode_tuple(source, target, input),
            T::Int | T::Float | T::String | T::Bytes => {
                let tag = match kind {
                    T::Int => "Int",
                    T::Float => "Float",
                    T::String => "String",
                    T::Bytes => "Bytes",
                    _ => unreachable!(),
                };
                self.codec_variant(target, tag, Some(input))
            }
            T::Bool => {
                let out = self.local_val(target);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                    I::If(BlockType::Empty),
                ]);
                let yes = self.codec_variant(target, "True", None)?;
                self.push_local_raw(yes);
                self.extend([I::LocalSet(out), I::Else]);
                let no = self.codec_variant(target, "False", None)?;
                self.push_local_raw(no);
                self.extend([I::LocalSet(out), I::End]);
                Ok(out)
            }
            T::Option => {
                let inner = self.mir.types[source.index()].arguments[0];
                let base_w = self.types.wasm_type(source).unwrap();
                let out = self.local_val(target);
                self.push_local(input);
                self.extend([
                    I::StructGet { struct_type_index: base_w, field_index: 1 },
                    I::If(BlockType::Empty),
                ]);
                let p = self.enum_payload(source, 1, input)?;
                let enc = self.codec_encode_call(inner, target, p)?;
                self.push_local_raw(enc);
                self.extend([I::LocalSet(out), I::Else]);
                let none = self.codec_variant(target, "None", None)?;
                self.push_local_raw(none);
                self.extend([I::LocalSet(out), I::End]);
                Ok(out)
            }
            T::Result | T::FoldControl => self.codec_encode_enum(source, target, input, false),
            T::Function => {
                self.codec_error(input, source, "Function has no JSON codec")?;
                Ok(self.local_val(target))
            }
            T::Type | T::TypeOf => {
                self.codec_error(input, source, "cannot encode Type")?;
                Ok(self.local_val(target))
            }
            other => Err(format!("WasmGC: codec encode unsupported for {other:?}")),
        }
    }

    fn codec_encode_array(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        let elem_ty = self.mir.types[source.index()].arguments[0];
        let v_arr_ty = self.types.layouts[target.index()]
            .variant_payloads
            [self.types.layouts[target.index()]
                .variant_names
                .iter()
                .position(|v| v == "Array")
                .ok_or("WasmGC: Value lacks Array")?]
        .ok_or("WasmGC: Value.Array lacks payload")?;

        let s_view = self.types.wasm_type(source).unwrap();
        let s_back = self.types.layouts[source.index()].backing_arr.unwrap();
        let d_view = self.types.wasm_type(v_arr_ty).unwrap();
        let d_back = self.types.layouts[v_arr_ty.index()].backing_arr.unwrap();

        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        self.push_local(input);
        self.emit(I::StructGet { struct_type_index: s_view, field_index: 2 });
        self.emit(I::LocalSet(start));
        self.push_local(input);
        self.emit(I::StructGet { struct_type_index: s_view, field_index: 3 });
        self.extend([I::LocalGet(start), I::I32Sub, I::LocalSet(len)]);

        let out_back = self.local(ref_concrete(true, d_back));
        self.extend([I::LocalGet(len), I::ArrayNewDefault(d_back), I::LocalSet(out_back)]);
        let i = self.local(ValType::I32);
        let item = self.local_val(elem_ty);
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
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: s_view, field_index: 1 },
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGet(s_back),
            I::RefAsNonNull,
            I::LocalSet(item),
        ]);
        let enc = self.codec_encode_call(elem_ty, target, item)?;
        self.push_local(out_back);
        self.emit(I::LocalGet(i));
        self.push_local(enc);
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
        let arr_val = self.local_val(v_arr_ty);
        self.push_node_loc(self.key.node)?;
        self.push_local(out_back);
        self.extend([
            I::I32Const(0),
            I::LocalGet(len),
            I::LocalGet(len),
            I::StructNew(d_view),
            I::LocalSet(arr_val),
        ]);
        self.codec_variant(target, "Array", Some(arr_val))
    }

    fn codec_encode_dict(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        let val_ty = self.mir.types[source.index()].arguments[0];
        let v_obj_ty = self.types.layouts[target.index()]
            .variant_payloads
            [self.types.layouts[target.index()]
                .variant_names
                .iter()
                .position(|v| v == "Object")
                .ok_or("WasmGC: Value lacks Object")?]
        .ok_or("WasmGC: Value.Object lacks payload")?;

        let s_dict = self.types.wasm_type(source).unwrap();
        let s_karr = self.types.layouts[source.index()].backing_arr.unwrap();
        let s_varr = self.types.layouts[source.index()].backing_val_arr.unwrap();
        let d_dict = self.types.wasm_type(v_obj_ty).unwrap();
        let d_karr = self.types.layouts[v_obj_ty.index()].backing_arr.unwrap();
        let d_varr = self.types.layouts[v_obj_ty.index()].backing_val_arr.unwrap();

        let len = self.local(ValType::I32);
        self.push_local(input);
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
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 1 },
            I::I32Const(0),
            I::LocalGet(len),
            I::ArrayCopy { array_type_index_dst: d_karr, array_type_index_src: s_karr },
        ]);

        let i = self.local(ValType::I32);
        let item = self.local_val(val_ty);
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
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: s_dict, field_index: 2 },
            I::LocalGet(i),
            I::ArrayGet(s_varr),
            I::RefAsNonNull,
            I::LocalSet(item),
        ]);
        let enc = self.codec_encode_call(val_ty, target, item)?;
        self.push_local(dv);
        self.emit(I::LocalGet(i));
        self.push_local(enc);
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
        let obj = self.local_val(v_obj_ty);
        self.push_node_loc(self.key.node)?;
        self.push_local(dk);
        self.push_local(dv);
        self.extend([I::LocalGet(len), I::StructNew(d_dict), I::LocalSet(obj)]);
        self.codec_variant(target, "Object", Some(obj))
    }

    fn codec_encode_tuple(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        let ftypes = self.types.layouts[source.index()].field_types.clone();
        let w_src = self.types.wasm_type(source).unwrap();
        let v_arr_ty = self.types.layouts[target.index()]
            .variant_payloads
            [self.types.layouts[target.index()]
                .variant_names
                .iter()
                .position(|v| v == "Array")
                .ok_or("WasmGC: Value lacks Array")?]
        .ok_or("WasmGC: Value.Array lacks payload")?;
        let d_view = self.types.wasm_type(v_arr_ty).unwrap();
        let d_back = self.types.layouts[v_arr_ty.index()].backing_arr.unwrap();

        let mut encoded = Vec::with_capacity(ftypes.len());
        for (i, fty) in ftypes.into_iter().enumerate() {
            let fl = self.local_val(fty);
            self.push_local(input);
            self.extend([
                I::StructGet { struct_type_index: w_src, field_index: i as u32 + 1 },
                I::LocalSet(fl),
            ]);
            encoded.push(self.codec_encode_call(fty, target, fl)?);
        }
        let len = encoded.len() as i32;
        let back = self.local(ref_concrete(true, d_back));
        for e in encoded {
            self.push_local(e);
        }
        self.extend([
            I::ArrayNewFixed { array_type_index: d_back, array_size: len as u32 },
            I::LocalSet(back),
        ]);
        let arr_val = self.local_val(v_arr_ty);
        self.push_node_loc(self.key.node)?;
        self.push_local(back);
        self.extend([
            I::I32Const(0),
            I::I32Const(len),
            I::I32Const(len),
            I::StructNew(d_view),
            I::LocalSet(arr_val),
        ]);
        self.codec_variant(target, "Array", Some(arr_val))
    }

    fn codec_encode_nominal(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        if self.plan.display_codecs.contains(&source) {
            return self.codec_display(source, target, input);
        }
        let rename = self.codec_attrs_flag(source, |a| a.rename_all);
        let untagged = self.codec_attrs_flag(source, |a| a.untagged);
        let lay = &self.types.layouts[source.index()].clone();
        if !lay.variant_types.is_empty() {
            if untagged {
                if rename {
                    return self.codec_error(input, source, "rename_all is not meaningful on untagged Enum");
                }
                return self.codec_encode_untagged(source, target, input);
            }
            return self.codec_encode_enum(source, target, input, rename);
        }
        if matches!(&self.mir.type_layouts[source.index()], Some(nlay) if matches!(self.mir.types[source.index()].constructor, T::Nominal(sym) if self.mir.type_definitions.iter().any(|d| d.symbol == sym && d.operation == telora_core::mir::TypeOperation::Newtype)) || { let _ = nlay; false })
        {
            let inner = lay.field_types[0];
            let w_src = self.types.wasm_type(source).unwrap();
            let p = self.local_val(inner);
            self.push_local(input);
            self.extend([
                I::StructGet { struct_type_index: w_src, field_index: 1 },
                I::LocalSet(p),
            ]);
            return self.codec_encode_call(inner, target, p);
        }
        self.codec_encode_record(source, target, input, rename)
    }

    fn codec_encode_record(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
        rename: bool,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[source.index()];
        let w_src = lay.wasm_type.unwrap();
        let raw_names = lay.field_names.clone();
        let ftypes = lay.field_types.clone();
        let ext_names = match external_names(raw_names, rename) {
            Ok(names) => names,
            Err(_) => {
                return self.codec_error(input, source, "duplicate external field name");
            }
        };
        let v_obj_ty = self.types.layouts[target.index()]
            .variant_payloads
            [self.types.layouts[target.index()]
                .variant_names
                .iter()
                .position(|v| v == "Object")
                .ok_or("WasmGC: Value lacks Object")?]
        .ok_or("WasmGC: Value.Object lacks payload")?;
        let d_dict = self.types.wasm_type(v_obj_ty).unwrap();
        let d_karr = self.types.layouts[v_obj_ty.index()].backing_arr.unwrap();
        let d_varr = self.types.layouts[v_obj_ty.index()].backing_val_arr.unwrap();

        let mut entries: Vec<(String, usize, TypeId)> = ext_names
            .into_iter()
            .enumerate()
            .map(|(i, n)| (n, i, ftypes[i]))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut k_locals = Vec::with_capacity(entries.len());
        let mut v_locals = Vec::with_capacity(entries.len());
        for (ext_name, field_i, fty) in entries {
            k_locals.push(self.emit_string_lit(self.key.node, ext_name.as_bytes())?);
            let fl = self.local_val(fty);
            self.push_local(input);
            self.extend([
                I::StructGet { struct_type_index: w_src, field_index: field_i as u32 + 1 },
                I::LocalSet(fl),
            ]);
            v_locals.push(self.codec_encode_call(fty, target, fl)?);
        }
        let len = k_locals.len() as u32;
        let dk = self.local(ref_concrete(true, d_karr));
        let dv = self.local(ref_concrete(true, d_varr));
        for kl in k_locals {
            self.push_local(kl);
        }
        self.extend([
            I::ArrayNewFixed { array_type_index: d_karr, array_size: len },
            I::LocalSet(dk),
        ]);
        for vl in v_locals {
            self.push_local(vl);
        }
        self.extend([
            I::ArrayNewFixed { array_type_index: d_varr, array_size: len },
            I::LocalSet(dv),
        ]);
        let obj = self.local_val(v_obj_ty);
        self.push_node_loc(self.key.node)?;
        self.push_local(dk);
        self.push_local(dv);
        self.extend([
            I::I32Const(len as i32),
            I::StructNew(d_dict),
            I::LocalSet(obj),
        ]);
        self.codec_variant(target, "Object", Some(obj))
    }

    fn codec_encode_untagged(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[source.index()].clone();
        if lay.variant_payloads.iter().filter(|p| p.is_none()).count() > 1 {
            return self.codec_error(input, source, "untagged Enum may contain at most one unit variant");
        }
        let base_w = lay.wasm_type.unwrap();
        let tag = self.local(ValType::I32);
        let out = self.local_val(target);
        self.push_local(input);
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
            let val = if let Some(pty) = p_opt {
                let p = self.enum_payload(source, idx as u32, input)?;
                self.codec_encode_call(*pty, target, p)?
            } else {
                self.codec_variant(target, "None", None)?
            };
            self.push_local_raw(val);
            self.extend([I::LocalSet(out), I::End]);
        }
        Ok(out)
    }

    fn codec_encode_enum(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
        rename: bool,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[source.index()].clone();
        let names = match external_names(lay.variant_names.clone(), rename) {
            Ok(n) => n,
            Err(_) => return self.codec_error(input, source, "duplicate external variant name"),
        };
        let v_obj_ty = self.types.layouts[target.index()]
            .variant_payloads
            [self.types.layouts[target.index()]
                .variant_names
                .iter()
                .position(|v| v == "Object")
                .ok_or("WasmGC: Value lacks Object")?]
        .ok_or("WasmGC: Value.Object lacks payload")?;
        let d_dict = self.types.wasm_type(v_obj_ty).unwrap();
        let d_karr = self.types.layouts[v_obj_ty.index()].backing_arr.unwrap();
        let d_varr = self.types.layouts[v_obj_ty.index()].backing_val_arr.unwrap();
        let base_w = lay.wasm_type.unwrap();
        let tag = self.local(ValType::I32);
        let out = self.local_val(target);
        self.push_local(input);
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
            let name_s = self.emit_string_lit(self.key.node, names[idx].as_bytes())?;
            let val = if let Some(pty) = p_opt {
                let p = self.enum_payload(source, idx as u32, input)?;
                let enc = self.codec_encode_call(*pty, target, p)?;
                let dk = self.local(ref_concrete(true, d_karr));
                let dv = self.local(ref_concrete(true, d_varr));
                let obj = self.local_val(v_obj_ty);
                self.push_local(name_s);
                self.extend([I::ArrayNewFixed { array_type_index: d_karr, array_size: 1 }, I::LocalSet(dk)]);
                self.push_local(enc);
                self.extend([I::ArrayNewFixed { array_type_index: d_varr, array_size: 1 }, I::LocalSet(dv)]);
                self.push_node_loc(self.key.node)?;
                self.push_local(dk);
                self.push_local(dv);
                self.extend([I::I32Const(1), I::StructNew(d_dict), I::LocalSet(obj)]);
                self.codec_variant(target, "Object", Some(obj))?
            } else {
                self.codec_variant(target, "String", Some(name_s))?
            };
            self.push_local_raw(val);
            self.extend([I::LocalSet(out), I::End]);
        }
        Ok(out)
    }

    fn codec_display(
        &mut self,
        source: TypeId,
        target: TypeId,
        input: u32,
    ) -> Result<u32, String> {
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
        let fmt_ty = self.mir.types[fmt_fn_ty.index()].arguments[1];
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
        self.push_node_loc(self.key.node)?;
        self.emit(I::Call(IMP_FMT_RENDER));
        let txt = self.make_str_from_cast();
        let _ = fmt_ty;
        self.codec_variant(target, "String", Some(txt))
    }

}
