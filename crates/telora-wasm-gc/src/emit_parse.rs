//! std/string.parse, FromStr bridges, and @regex::parse_by record parsers.
use crate::{
    codegen::GLOBAL_PARSE_DEPTH,
    emit::Emitter,
    host_abi::*,
    plan::regex_fallback,
    types::{TY_ANY_ARR, TY_BYTES, TY_FLOAT, TY_HANDLE, TY_INT, TY_STR, ref_concrete},
};
use telora_core::mir::{PropertySite, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {

    pub fn regex_parser_init(&mut self, index: usize) -> Result<u32, String> {
        let expr = self.mir.regex_parsers[index].regex_expr;
        let rx = self.expression(expr)?;
        let binding = &self.mir.regex_parsers[index];
        let owner = binding.owner;
        if self.types.infos[owner.index()].kind != crate::types::TypeKind::Record {
            return self.codec_error(rx, self.ty(expr)?, "std/regex.parse_by requires a struct type");
        }
        let fnames = self.types.layouts[owner.index()].field_names.clone();
        let ftypes = self.types.layouts[owner.index()].field_types.clone();
        for (i, &fty) in ftypes.iter().enumerate() {
            let mut inner = fty;
            if self.mir.types[inner.index()].constructor == T::Option {
                inner = self.mir.types[inner.index()].arguments[0];
            }
            if !self.plan.parser_evidence.contains_key(&inner)
                && !matches!(self.mir.types[inner.index()].constructor, T::String | T::Int | T::Float)
            {
                return Err(format!(
                    "WasmGC: regex field '{}' lacks FromStr evidence",
                    fnames[i]
                ));
            }
        }
        let arr = self.local(ref_concrete(true, TY_ANY_ARR));
        for fname in &fnames {
            let fs = self.emit_string_lit(expr, fname.as_bytes())?;
            self.push_local(fs);
        }
        self.extend([
            I::ArrayNewFixed {
                array_type_index: TY_ANY_ARR,
                array_size: fnames.len() as u32,
            },
            I::LocalSet(arr),
        ]);
        self.push_node_loc(expr)?;
        self.push_local(rx);
        self.emit(I::StructGet {
            struct_type_index: TY_HANDLE,
            field_index: 1,
        });
        self.push_local(arr);
        self.extend([I::Call(IMP_REGEX_CHECK_FIELDS), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);
        Ok(rx)
    }

    fn parse_call(&mut self, target: TypeId, path: u32, input: u32) -> Result<u32, String> {
        let key = self
            .plan
            .parsers
            .get(&target)
            .ok_or("WasmGC: target parser not planned")?;
        let out = self.local_val(target);
        self.push_local(path);
        self.push_local(input);
        self.push_call_loc();
        self.extend([I::Call(self.plan.functions[key]), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn emit_parse_type(&mut self, target: TypeId) -> Result<u32, String> {
        let path = 0u32;
        let input = 1u32;
        let str_ty = self.string_type()?;

        self.extend([
            I::GlobalGet(GLOBAL_PARSE_DEPTH),
            I::I32Const(1),
            I::I32Add,
            I::GlobalSet(GLOBAL_PARSE_DEPTH),
            I::GlobalGet(GLOBAL_PARSE_DEPTH),
            I::I32Const(512),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.extend([
            I::GlobalGet(GLOBAL_PARSE_DEPTH),
            I::I32Const(1),
            I::I32Sub,
            I::GlobalSet(GLOBAL_PARSE_DEPTH),
        ]);
        self.codec_decode_reject(path, input, str_ty, "string parse nesting limit")?;
        self.emit(I::End);

        let kind = self.mir.types[target.index()].constructor.clone();
        if kind == T::Option {
            // Option captures can be passed as empty string? No, handled in parse_record directly!
            let inner = self.mir.types[target.index()].arguments[0];
            let v = self.parse_call(inner, path, input)?;
            self.extend([
                I::GlobalGet(GLOBAL_PARSE_DEPTH),
                I::I32Const(1),
                I::I32Sub,
                I::GlobalSet(GLOBAL_PARSE_DEPTH),
            ]);
            self.propagate_decode_null(v)?;
            return self.enum_value(self.key.node, target, 1, Some(v));
        }

        let res = if !matches!(kind, T::String | T::Int | T::Float | T::Option)
            && let Some(&ev) = self.plan.parser_evidence.get(&target)
            && !regex_fallback(self.mir, ev)
        {
            self.parse_from_str(target, ev, path, input)?
        } else {
            match kind {
                T::String => input,
                T::Int => {
                    self.push_str_slice(input);
                    self.push_local(input);
                    self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 0 });
                    self.emit(I::Call(IMP_PARSE_INT));
                    let raw = self.local(crate::types::ref_abstract(
                        true,
                        wasm_encoder::AbstractHeapType::Struct,
                    ));
                    let tmp = self.local(ref_concrete(true, TY_INT));
                    self.extend([I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
                    self.extend([
                        I::GlobalGet(GLOBAL_PARSE_DEPTH),
                        I::I32Const(1),
                        I::I32Sub,
                        I::GlobalSet(GLOBAL_PARSE_DEPTH),
                    ]);
                    self.codec_decode_reject(path, input, str_ty, "input is not a valid Int")?;
                    self.emit(I::End);
                    self.push_local_raw(raw);
                    self.extend([
                        I::RefCastNonNull(HeapType::Concrete(TY_INT)),
                        I::LocalSet(tmp),
                    ]);
                    tmp
                }
                T::Float => {
                    self.push_str_slice(input);
                    self.push_local(input);
                    self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 0 });
                    self.emit(I::Call(IMP_PARSE_FLOAT));
                    let raw = self.local(crate::types::ref_abstract(
                        true,
                        wasm_encoder::AbstractHeapType::Struct,
                    ));
                    let tmp = self.local(ref_concrete(true, TY_FLOAT));
                    self.extend([I::LocalTee(raw), I::RefIsNull, I::If(BlockType::Empty)]);
                    self.extend([
                        I::GlobalGet(GLOBAL_PARSE_DEPTH),
                        I::I32Const(1),
                        I::I32Sub,
                        I::GlobalSet(GLOBAL_PARSE_DEPTH),
                    ]);
                    self.codec_decode_reject(
                        path,
                        input,
                        str_ty,
                        "input is not a finite Float",
                    )?;
                    self.emit(I::End);
                    self.push_local_raw(raw);
                    self.extend([
                        I::RefCastNonNull(HeapType::Concrete(TY_FLOAT)),
                        I::LocalSet(tmp),
                    ]);
                    tmp
                }
                _ => self.parse_record(target, path, input)?,
            }
        };

        self.extend([
            I::GlobalGet(GLOBAL_PARSE_DEPTH),
            I::I32Const(1),
            I::I32Sub,
            I::GlobalSet(GLOBAL_PARSE_DEPTH),
        ]);
        Ok(res)
    }

    fn parse_from_str(
        &mut self,
        target: TypeId,
        ev_idx: usize,
        path: u32,
        input: u32,
    ) -> Result<u32, String> {
        let ev = &self.mir.evidence[ev_idx];
        let implementation = ev.implementation.ok_or("WasmGC: FromStr impl missing")?;
        let key = if let Some(inst) = ev.instance {
            self.plan.instances.get(&inst)
        } else {
            self.plan.globals.get(&implementation)
        }
        .copied()
        .ok_or("WasmGC: FromStr impl missing from plan")?;
        let owner = key.ty(self.mir, key.node)?;
        let owner_lay = &self.types.layouts[owner.index()];
        let f_idx = owner_lay
            .field_names
            .iter()
            .position(|n| n == "from_str")
            .ok_or("WasmGC: FromStr lacks from_str")?;
        let fn_ty = owner_lay.field_types[f_idx];
        let res_ty = self.mir.types[fn_ty.index()].arguments[1];
        let err_ty = self.mir.types[res_ty.index()].arguments[1];
        let owner_w = owner_lay.wasm_type.unwrap();

        let rec = self.call_demand(key)?;
        let cb = self.local_val(fn_ty);
        self.push_local(rec);
        self.extend([
            I::StructGet { struct_type_index: owner_w, field_index: f_idx as u32 + 1 },
            I::LocalSet(cb),
        ]);
        let res = self.invoke_closure(self.key.node, cb, &[input], fn_ty)?;
        let res_base = self.types.wasm_type(res_ty).unwrap();
        self.push_local(res);
        self.extend([
            I::StructGet { struct_type_index: res_base, field_index: 1 },
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        let err_val = self.enum_payload(res_ty, 0, res)?;
        let err_lay = &self.types.layouts[err_ty.index()];
        let msg_idx = err_lay
            .field_names
            .iter()
            .position(|n| n == "message")
            .ok_or("WasmGC: FromStr error lacks message")?;
        let err_w = err_lay.wasm_type.unwrap();
        let msg_val = self.local(ref_concrete(true, TY_STR));
        self.push_local(err_val);
        self.extend([
            I::StructGet { struct_type_index: err_w, field_index: msg_idx as u32 + 1 },
            I::LocalSet(msg_val),
        ]);
        self.extend([
            I::GlobalGet(GLOBAL_PARSE_DEPTH),
            I::I32Const(1),
            I::I32Sub,
            I::GlobalSet(GLOBAL_PARSE_DEPTH),
        ]);
        self.codec_decode_reject_str(path, input, self.string_type()?, msg_val)?;
        self.emit(I::End);
        let _ = target;
        self.enum_payload(res_ty, 1, res)
    }

    fn parse_record(&mut self, target: TypeId, path: u32, input: u32) -> Result<u32, String> {
        let str_ty = self.string_type()?;
        let Some((&_idx, &rx_key)) = self
            .plan
            .regex_parsers
            .iter()
            .find(|(idx, _)| self.mir.regex_parsers[**idx].owner == target)
        else {
            self.extend([
                I::GlobalGet(GLOBAL_PARSE_DEPTH),
                I::I32Const(1),
                I::I32Sub,
                I::GlobalSet(GLOBAL_PARSE_DEPTH),
            ]);
            return self.codec_decode_reject(path, input, str_ty, "type has no std/string.parse capability");
        };

        let rx = self.call_demand(rx_key)?;
        let rx_id = self.local(ValType::I32);
        self.push_local(rx);
        self.extend([
            I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
            I::LocalSet(rx_id),
        ]);

        // Match check first
        self.emit(I::LocalGet(rx_id));
        self.push_str_slice(input);
        self.extend([I::Call(IMP_REGEX_IS_MATCH), I::I32Eqz, I::If(BlockType::Empty)]);
        self.extend([I::GlobalGet(GLOBAL_PARSE_DEPTH), I::I32Const(1), I::I32Sub, I::GlobalSet(GLOBAL_PARSE_DEPTH)]);
        self.codec_decode_reject(path, input, str_ty, "input does not match regular expression")?;
        self.emit(I::End);

        let lay = self.types.layouts[target.index()].clone();
        let mut fields = Vec::with_capacity(lay.field_names.len());
        let arr_l = self.local(ref_concrete(true, TY_BYTES));
        self.push_local(input);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 1 },
            I::LocalSet(arr_l),
        ]);

        for (name, fty) in lay.field_names.iter().zip(lay.field_types.iter().copied()) {
            let gname = self.emit_string_lit(self.key.node, name.as_bytes())?;
            let span = self.local(ValType::I64);
            self.emit(I::LocalGet(rx_id));
            self.push_str_slice(input);
            self.push_str_slice(gname);
            self.extend([I::Call(IMP_REGEX_GROUP_SPAN), I::LocalSet(span)]);

            let is_opt = self.mir.types[fty.index()].constructor == T::Option;
            let val = self.local_val(fty);
            self.extend([I::LocalGet(span), I::I64Const(0), I::I64LtS, I::If(BlockType::Empty)]);
            if is_opt {
                let none_v = self.enum_value(self.key.node, fty, 0, None)?;
                self.push_local(none_v);
                self.extend([I::LocalSet(val), I::Else]);
            } else {
                self.extend([I::GlobalGet(GLOBAL_PARSE_DEPTH), I::I32Const(1), I::I32Sub, I::GlobalSet(GLOBAL_PARSE_DEPTH)]);
                self.codec_decode_reject(path, input, str_ty, "required capture is absent")?;
                self.emit(I::Else);
            }

            let start = self.local(ValType::I32);
            let end = self.local(ValType::I32);
            let sub_s = self.local(ref_concrete(true, TY_STR));
            self.extend([
                I::LocalGet(span),
                I::I64Const(32),
                I::I64ShrU,
                I::I32WrapI64,
                I::LocalSet(start),
                I::LocalGet(span),
                I::I32WrapI64,
                I::LocalSet(end),
            ]);
            self.push_local(input);
            self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 0 });
            self.push_local(arr_l);
            self.extend([
                I::LocalGet(start),
                I::LocalGet(end),
                I::StructNew(TY_STR),
                I::LocalSet(sub_s),
            ]);
            let cpath = self.format_path_member(path, gname)?;
            if is_opt {
                let inner = self.mir.types[fty.index()].arguments[0];
                let iv = self.parse_call(inner, cpath, sub_s)?;
                self.propagate_decode_null(iv)?;
                let some_v = self.enum_value(self.key.node, fty, 1, Some(iv))?;
                self.push_local(some_v);
                self.emit(I::LocalSet(val));
            } else {
                let dv = self.parse_call(fty, cpath, sub_s)?;
                self.propagate_decode_null(dv)?;
                self.push_local(dv);
                self.emit(I::LocalSet(val));
            }
            self.emit(I::End);
            fields.push(val);
        }

        let rec = self.build_struct_from_locals(self.key.node, target, &fields)?;
        self.construction_check(self.key.node, target, PropertySite::Type, rec, true)?;
        Ok(rec)
    }
}
