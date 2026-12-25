//! WasmGC code generation for `@meta::staged_fn` cross-stage dependent calls.
use crate::{
    codegen::{GLOBAL_DECODE_BLAME, GLOBAL_DECODE_MSG, GLOBAL_DECODE_SUBJ},
    emit::Emitter,
    emit_json_encode::INITIAL_JSON_BUF_CAP,
    host_abi::*,
    plan::{Key, Special},
    types::{TY_BYTES, TY_JSON_BUF, TY_STR, ref_abstract, ref_concrete},
};
use serde_json::Value as JsonValue;
use telora_core::mir::{HirId, Role, StagedRuntimeTarget, SymbolId, TypeId};
use wasm_encoder::{AbstractHeapType, BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {
    pub fn emit_staged_call(&mut self, node: HirId) -> Result<u32, String> {
        let record = self
            .mir
            .staged_calls
            .get(&node)
            .ok_or("WasmGC: missing staged call record")?
            .clone();
        let value_ty = record.value_type;
        let arr_idx = self.types.layouts[value_ty.index()]
            .variant_names
            .iter()
            .position(|v| v == "Array")
            .ok_or("WasmGC: Value lacks Array variant")?;
        let args_arr_ty = self.types.layouts[value_ty.index()].variant_payloads[arr_idx]
            .ok_or("WasmGC: Value.Array lacks payload")?;

        let arg_nodes: Vec<HirId> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Argument)
            .map(|e| e.node)
            .collect();
        if arg_nodes.len() != record.arg_types.len() {
            return Err("WasmGC: staged call argument count mismatch".into());
        }

        let raw_ret = match &record.runtime_target {
            StagedRuntimeTarget::Local(runtime_symbol) => {
                let mut encoded_args = Vec::with_capacity(arg_nodes.len());
                for (i, &arg_node) in arg_nodes.iter().enumerate() {
                    if record.arg_is_type[i] {
                        encoded_args.push(self.staged_value_variant(node, value_ty, "None", None)?);
                        continue;
                    }
                    let arg_ty = record.arg_types[i];
                    let arg_val = self.expression(arg_node)?;
                    if arg_ty == value_ty {
                        encoded_args.push(arg_val);
                    } else {
                        let key = Key {
                            special: Special::Encode(arg_ty, value_ty),
                            callable: true,
                            ..self.plan.root
                        };
                        let fn_idx = *self
                            .plan
                            .functions
                            .get(&key)
                            .ok_or("WasmGC: staged call encoder not planned")?;
                        self.push_local(arg_val);
                        self.push_node_loc(arg_node)?;
                        self.emit(I::Call(fn_idx));
                        let encoded = self.unwrap_or_return_null(
                            self.types.valtype(value_ty, true),
                            self.current_return_valtype()?,
                        );
                        encoded_args.push(encoded);
                    }
                }
                let args_arr = self.build_gc_array(node, args_arr_ty, &encoded_args)?;
                let plan_val = self.emit_json_as_gc_value(node, value_ty, &record.plan)?;
                let rt_key = *self
                    .plan
                    .globals
                    .get(runtime_symbol)
                    .ok_or("WasmGC: staged_fn runtime function not in sealed plan")?;
                let rt_fn_ty = rt_key.ty(self.mir, rt_key.node)?;
                let rt_cb = self.call_demand(rt_key)?;
                self.invoke_closure(node, rt_cb, &[plan_val, args_arr], rt_fn_ty)?
            }
            StagedRuntimeTarget::External(op_name) => {
                let plan_bytes = serde_json::to_vec(&record.plan)
                    .map_err(|e| format!("WasmGC: staged plan JSON encode: {e}"))?;
                let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
                self.extend([
                    I::I32Const(INITIAL_JSON_BUF_CAP),
                    I::ArrayNewDefault(TY_BYTES),
                    I::I32Const(0),
                    I::StructNew(TY_JSON_BUF),
                    I::LocalSet(buf_l),
                ]);
                self.emit_json_write_static_bytes(buf_l, b"[");
                for (i, &arg_node) in arg_nodes.iter().enumerate() {
                    if i > 0 {
                        self.emit_json_write_static_bytes(buf_l, b",");
                    }
                    if record.arg_is_type[i] {
                        self.emit_json_write_static_bytes(buf_l, b"null");
                        continue;
                    }
                    let arg_ty = record.arg_types[i];
                    let arg_val = self.expression(arg_node)?;
                    let is_scalar = matches!(
                        self.mir.types[arg_ty.index()].constructor,
                        telora_core::mir::TypeConstructor::Int
                            | telora_core::mir::TypeConstructor::Float
                            | telora_core::mir::TypeConstructor::Bool
                            | telora_core::mir::TypeConstructor::String
                    );
                    if arg_ty == value_ty
                        || is_scalar
                        || self.plan.json_direct_encoders.contains_key(&arg_ty)
                    {
                        self.emit_json_encode_child(buf_l, arg_ty, arg_val)?;
                    } else {
                        let key = Key {
                            special: Special::Encode(arg_ty, value_ty),
                            callable: true,
                            ..self.plan.root
                        };
                        let fn_idx = *self
                            .plan
                            .functions
                            .get(&key)
                            .ok_or("WasmGC: staged call fallback encoder not planned")?;
                        self.push_local(arg_val);
                        self.push_node_loc(arg_node)?;
                        self.emit(I::Call(fn_idx));
                        let encoded = self.unwrap_or_return_null(
                            self.types.valtype(value_ty, true),
                            self.current_return_valtype()?,
                        );
                        self.emit_json_encode_child(buf_l, value_ty, encoded)?;
                    }
                }
                self.emit_json_write_static_bytes(buf_l, b"]");

                let value_wasm_ty = self
                    .types
                    .wasm_type(value_ty)
                    .ok_or("WasmGC: Value has no wasm type")?;
                self.emit_bytes_array(op_name.as_bytes());
                self.extend([I::I32Const(0), I::I32Const(op_name.len() as i32)]);
                self.emit_bytes_array(&plan_bytes);
                self.extend([I::I32Const(0), I::I32Const(plan_bytes.len() as i32)]);
                self.extend([
                    I::LocalGet(buf_l),
                    I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
                    I::I32Const(0),
                    I::LocalGet(buf_l),
                    I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
                ]);
                self.push_node_loc(node)?;
                self.emit(I::Call(IMP_SDK_STAGED_CALL));
                let raw_struct = self.unwrap_or_return_null(
                    ref_abstract(true, AbstractHeapType::Struct),
                    self.current_return_valtype()?,
                );
                let out = self.local_val(value_ty);
                self.push_local(raw_struct);
                self.extend([
                    I::RefCastNonNull(HeapType::Concrete(value_wasm_ty)),
                    I::LocalSet(out),
                ]);
                out
            }
        };

        if record.result_type == value_ty {
            return Ok(raw_ret);
        }

        let key = Key {
            special: Special::Decode(value_ty, record.result_type),
            callable: true,
            ..self.plan.root
        };
        let fn_idx = *self
            .plan
            .functions
            .get(&key)
            .ok_or("WasmGC: staged call result decoder not planned")?;
        let path = self.emit_string_lit(node, b"$")?;
        self.clear_decode_error();

        let dec = self.local_val(record.result_type);
        self.push_local(path);
        self.push_local(raw_ret);
        self.push_node_loc(node)?;
        self.extend([I::Call(fn_idx), I::LocalSet(dec)]);

        self.push_local_raw(dec);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        self.raise_staged_decode_blame(node)?;
        self.emit(I::End);

        let out = self.local_val(record.result_type);
        self.push_local(dec);
        self.emit(I::LocalSet(out));
        Ok(out)
    }

    pub fn emit_abi_import_call(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let op_name = crate::plan::abi_import_spec(self.mir, node)
            .ok_or("WasmGC: missing abi_import spec")?
            .op_name
            .clone();
        let value_ty = self
            .types
            .value_type_id
            .ok_or("WasmGC: abi_import requires std::value::Value")?;
        let fn_ty = self.key.ty(self.mir, node)?;
        let (ret_ty, param_tys) = {
            let (&r, ps) = self.mir.types[fn_ty.index()]
                .arguments
                .split_last()
                .ok_or("WasmGC: abi_import binding lacks Function type")?;
            (r, ps.to_vec())
        };

        let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
        self.extend([
            I::I32Const(INITIAL_JSON_BUF_CAP),
            I::ArrayNewDefault(TY_BYTES),
            I::I32Const(0),
            I::StructNew(TY_JSON_BUF),
            I::LocalSet(buf_l),
        ]);
        self.emit_json_write_static_bytes(buf_l, b"[");
        for (i, &arg_ty) in param_tys.iter().enumerate() {
            if i > 0 {
                self.emit_json_write_static_bytes(buf_l, b",");
            }
            let arg_val = (i as u32) + 1;
            let is_scalar = matches!(
                self.mir.types[arg_ty.index()].constructor,
                telora_core::mir::TypeConstructor::Int
                    | telora_core::mir::TypeConstructor::Float
                    | telora_core::mir::TypeConstructor::Bool
                    | telora_core::mir::TypeConstructor::String
            );
            if arg_ty == value_ty
                || is_scalar
                || self.plan.json_direct_encoders.contains_key(&arg_ty)
            {
                self.emit_json_encode_child(buf_l, arg_ty, arg_val)?;
            } else {
                let key = Key {
                    special: Special::Encode(arg_ty, value_ty),
                    callable: true,
                    ..self.plan.root
                };
                let fn_idx = *self
                    .plan
                    .functions
                    .get(&key)
                    .ok_or("WasmGC: abi_import fallback encoder not planned")?;
                self.push_local(arg_val);
                self.push_call_loc();
                self.emit(I::Call(fn_idx));
                let encoded = self.unwrap_or_return_null(
                    self.types.valtype(value_ty, true),
                    self.current_return_valtype()?,
                );
                self.emit_json_encode_child(buf_l, value_ty, encoded)?;
            }
        }
        self.emit_json_write_static_bytes(buf_l, b"]");

        let value_wasm_ty = self
            .types
            .wasm_type(value_ty)
            .ok_or("WasmGC: Value has no wasm type")?;
        let plan_bytes = b"null";
        self.emit_bytes_array(op_name.as_bytes());
        self.extend([I::I32Const(0), I::I32Const(op_name.len() as i32)]);
        self.emit_bytes_array(plan_bytes);
        self.extend([I::I32Const(0), I::I32Const(plan_bytes.len() as i32)]);
        self.extend([
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
            I::I32Const(0),
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
        ]);
        self.push_call_loc();
        self.emit(I::Call(IMP_SDK_STAGED_CALL));
        let raw_struct = self.unwrap_or_return_null(
            ref_abstract(true, AbstractHeapType::Struct),
            self.current_return_valtype()?,
        );
        let raw_ret = self.local_val(value_ty);
        self.push_local(raw_struct);
        self.extend([
            I::RefCastNonNull(HeapType::Concrete(value_wasm_ty)),
            I::LocalSet(raw_ret),
        ]);

        if ret_ty == value_ty {
            return Ok(raw_ret);
        }

        let key = Key {
            special: Special::Decode(value_ty, ret_ty),
            callable: true,
            ..self.plan.root
        };
        let fn_idx = *self
            .plan
            .functions
            .get(&key)
            .ok_or("WasmGC: abi_import result decoder not planned")?;
        let path = self.emit_string_lit(node, b"$")?;
        self.clear_decode_error();

        let dec = self.local_val(ret_ty);
        self.push_local(path);
        self.push_local(raw_ret);
        self.push_call_loc();
        self.extend([I::Call(fn_idx), I::LocalSet(dec)]);

        self.push_local_raw(dec);
        self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
        self.raise_staged_decode_blame(node)?;
        self.emit(I::End);

        let out = self.local_val(ret_ty);
        self.push_local(dec);
        self.emit(I::LocalSet(out));
        Ok(out)
    }

    pub fn emit_sdk_abi_wrapper(&mut self, rt_sym: SymbolId) -> Result<u32, String> {
        let rt_key = *self
            .plan
            .globals
            .get(&rt_sym)
            .ok_or("WasmGC SDK abi_export missing from sealed plan")?;
        let rt_fn_ty = rt_key.ty(self.mir, rt_key.node)?;
        let (ret_ty, param_tys) = {
            let (&r, ps) = self.mir.types[rt_fn_ty.index()]
                .arguments
                .split_last()
                .ok_or("WasmGC SDK abi_export lacks Function type")?;
            (r, ps.to_vec())
        };
        let value_ty = self
            .types
            .value_type_id
            .ok_or("WasmGC SDK abi_export requires std::value::Value")?;
        let arr_idx = self.types.layouts[value_ty.index()]
            .variant_names
            .iter()
            .position(|v| v == "Array")
            .ok_or("WasmGC SDK Value lacks Array variant")?;
        let arr_var_w = self.types.layouts[value_ty.index()].variant_types[arr_idx];
        let args_arr_ty = self.types.layouts[value_ty.index()].variant_payloads[arr_idx]
            .ok_or("WasmGC SDK Value.Array lacks payload")?;
        let arr_view_w = self
            .types
            .wasm_type(args_arr_ty)
            .ok_or("WasmGC SDK Array(Value) lacks wasm type")?;
        let arr_back_w = self.types.layouts[args_arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC SDK Array(Value) lacks backing array")?;

        let arr_view_l = self.local(ref_concrete(true, arr_view_w));
        let back_l = self.local(ref_concrete(true, arr_back_w));
        let start_l = self.local(ValType::I32);
        let len_l = self.local(ValType::I32);

        self.push_local(0);
        self.extend([
            I::RefCastNonNull(HeapType::Concrete(arr_var_w)),
            I::StructGet { struct_type_index: arr_var_w, field_index: 2 },
            I::LocalTee(arr_view_l),
            I::StructGet { struct_type_index: arr_view_w, field_index: 1 },
            I::LocalSet(back_l),
        ]);
        self.push_local(arr_view_l);
        self.extend([
            I::StructGet { struct_type_index: arr_view_w, field_index: 2 },
            I::LocalSet(start_l),
        ]);
        self.push_local(arr_view_l);
        self.extend([
            I::StructGet { struct_type_index: arr_view_w, field_index: 3 },
            I::LocalGet(start_l),
            I::I32Sub,
            I::LocalSet(len_l),
        ]);

        self.extend([
            I::LocalGet(len_l),
            I::I32Const(param_tys.len() as i32),
            I::I32Ne,
            I::If(BlockType::Empty),
        ]);
        self.codec_error(0, value_ty, "SDK ABI argument count mismatch")?;
        self.emit(I::End);

        let mut decoded_args = Vec::with_capacity(param_tys.len());
        for (i, &param_ty) in param_tys.iter().enumerate() {
            let elem_l = self.local_val(value_ty);
            self.push_local(back_l);
            self.extend([
                I::LocalGet(start_l),
                I::I32Const(i as i32),
                I::I32Add,
                I::ArrayGet(arr_back_w),
                I::RefAsNonNull,
                I::LocalSet(elem_l),
            ]);
            if param_ty == value_ty {
                decoded_args.push(elem_l);
            } else {
                let dec_key = Key {
                    special: Special::Decode(value_ty, param_ty),
                    callable: true,
                    ..self.plan.root
                };
                let dec_fn = *self
                    .plan
                    .functions
                    .get(&dec_key)
                    .ok_or("WasmGC SDK abi_export param decoder not planned")?;
                let path = self.emit_string_lit(rt_key.node, b"$")?;
                self.clear_decode_error();
                let dec_l = self.local_val(param_ty);
                self.push_local(path);
                self.push_local(elem_l);
                self.push_call_loc();
                self.extend([I::Call(dec_fn), I::LocalSet(dec_l)]);
                self.push_local_raw(dec_l);
                self.extend([I::RefIsNull, I::If(BlockType::Empty)]);
                self.raise_staged_decode_blame(rt_key.node)?;
                self.emit(I::End);
                decoded_args.push(dec_l);
            }
        }

        let rt_cb = self.call_demand(rt_key)?;
        let res = self.invoke_closure(rt_key.node, rt_cb, &decoded_args, rt_fn_ty)?;

        if ret_ty == value_ty {
            return Ok(res);
        }

        let enc_key = Key {
            special: Special::Encode(ret_ty, value_ty),
            callable: true,
            ..self.plan.root
        };
        let enc_fn = *self
            .plan
            .functions
            .get(&enc_key)
            .ok_or("WasmGC SDK abi_export return encoder not planned")?;
        self.push_local(res);
        self.push_call_loc();
        self.emit(I::Call(enc_fn));
        let encoded = self.unwrap_or_return_null(
            self.types.valtype(value_ty, true),
            self.current_return_valtype()?,
        );
        Ok(encoded)
    }

    fn raise_staged_decode_blame(&mut self, node: HirId) -> Result<(), String> {
        let blame_id = self.local(ValType::I32);
        self.extend([
            I::GlobalGet(GLOBAL_DECODE_BLAME),
            I::LocalTee(blame_id),
            I::If(BlockType::Empty),
        ]);
        self.push_node_loc(node)?;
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

        let nb = self.local(ValType::I32);
        self.push_node_loc(node)?;
        self.push_str_slice(msg_l);
        self.extend([
            I::Call(IMP_BLAME_NEW),
            I::LocalTee(nb),
            I::GlobalGet(GLOBAL_DECODE_SUBJ),
            I::Call(IMP_BLAME_ADD_SUBJECT),
        ]);
        self.push_node_loc(node)?;
        self.extend([I::LocalGet(nb), I::Call(IMP_BLAME_RAISE)]);
        self.return_failure()?;
        Ok(())
    }

    fn staged_value_variant(
        &mut self,
        node: HirId,
        value_ty: TypeId,
        name: &str,
        payload: Option<u32>,
    ) -> Result<u32, String> {
        let idx = self.types.layouts[value_ty.index()]
            .variant_names
            .iter()
            .position(|v| v == name)
            .ok_or_else(|| format!("WasmGC: Value lacks variant {name}"))?;
        self.enum_value(node, value_ty, idx as u32, payload)
    }

    fn build_gc_array(&mut self, node: HirId, arr_ty: TypeId, elems: &[u32]) -> Result<u32, String> {
        let d_view = self
            .types
            .wasm_type(arr_ty)
            .ok_or("WasmGC: Array(Value) has no wasm struct type")?;
        let d_back = self.types.layouts[arr_ty.index()]
            .backing_arr
            .ok_or("WasmGC: Array(Value) has no backing array")?;
        let len = elems.len() as i32;
        let back = self.local(ref_concrete(true, d_back));
        self.extend([
            I::I32Const(len),
            I::ArrayNewDefault(d_back),
            I::LocalSet(back),
        ]);
        for (i, &elem) in elems.iter().enumerate() {
            self.push_local(back);
            self.emit(I::I32Const(i as i32));
            self.push_local(elem);
            self.emit(I::ArraySet(d_back));
        }
        let arr_val = self.local_val(arr_ty);
        self.push_node_loc(node)?;
        self.push_local(back);
        self.extend([
            I::I32Const(0),
            I::I32Const(len),
            I::I32Const(len),
            I::StructNew(d_view),
            I::LocalSet(arr_val),
        ]);
        Ok(arr_val)
    }

    pub(crate) fn emit_json_as_gc_value(
        &mut self,
        node: HirId,
        value_ty: TypeId,
        json: &JsonValue,
    ) -> Result<u32, String> {
        match json {
            JsonValue::Null => self.staged_value_variant(node, value_ty, "None", None),
            JsonValue::Bool(true) => self.staged_value_variant(node, value_ty, "True", None),
            JsonValue::Bool(false) => self.staged_value_variant(node, value_ty, "False", None),
            JsonValue::Number(n) => {
                if let Some(i) = n.as_i64() {
                    let payload = self.scalar_int(node, i)?;
                    self.staged_value_variant(node, value_ty, "Int", Some(payload))
                } else if let Some(u) = n.as_u64() {
                    if let Ok(i) = i64::try_from(u) {
                        let payload = self.scalar_int(node, i)?;
                        self.staged_value_variant(node, value_ty, "Int", Some(payload))
                    } else {
                        let payload = self.scalar_float(node, u as f64)?;
                        self.staged_value_variant(node, value_ty, "Float", Some(payload))
                    }
                } else if let Some(f) = n.as_f64() {
                    let payload = self.scalar_float(node, f)?;
                    self.staged_value_variant(node, value_ty, "Float", Some(payload))
                } else {
                    Err("WasmGC: invalid JSON number in frozen staged plan".into())
                }
            }
            JsonValue::String(s) => {
                let payload = self.emit_string_lit(node, s.as_bytes())?;
                self.staged_value_variant(node, value_ty, "String", Some(payload))
            }
            JsonValue::Array(items) => {
                let arr_idx = self.types.layouts[value_ty.index()]
                    .variant_names
                    .iter()
                    .position(|v| v == "Array")
                    .ok_or("WasmGC: Value lacks Array")?;
                let v_arr_ty = self.types.layouts[value_ty.index()].variant_payloads[arr_idx]
                    .ok_or("WasmGC: Value.Array lacks payload")?;
                let mut gc_items = Vec::with_capacity(items.len());
                for item in items {
                    gc_items.push(self.emit_json_as_gc_value(node, value_ty, item)?);
                }
                let arr_val = self.build_gc_array(node, v_arr_ty, &gc_items)?;
                self.staged_value_variant(node, value_ty, "Array", Some(arr_val))
            }
            JsonValue::Object(map) => {
                let obj_idx = self.types.layouts[value_ty.index()]
                    .variant_names
                    .iter()
                    .position(|v| v == "Object")
                    .ok_or("WasmGC: Value lacks Object")?;
                let v_obj_ty = self.types.layouts[value_ty.index()].variant_payloads[obj_idx]
                    .ok_or("WasmGC: Value.Object lacks payload")?;
                let d_dict = self
                    .types
                    .wasm_type(v_obj_ty)
                    .ok_or("WasmGC: Value.Object Dict lacks wasm type")?;
                let d_karr = self.types.layouts[v_obj_ty.index()]
                    .backing_arr
                    .ok_or("WasmGC: Dict lacks backing_arr")?;
                let d_varr = self.types.layouts[v_obj_ty.index()]
                    .backing_val_arr
                    .ok_or("WasmGC: Dict lacks backing_val_arr")?;
                let len = map.len() as i32;
                let dk = self.local(ref_concrete(true, d_karr));
                let dv = self.local(ref_concrete(true, d_varr));
                self.extend([
                    I::I32Const(len),
                    I::ArrayNewDefault(d_karr),
                    I::LocalSet(dk),
                    I::I32Const(len),
                    I::ArrayNewDefault(d_varr),
                    I::LocalSet(dv),
                ]);
                for (i, (k, v)) in map.iter().enumerate() {
                    let ks = self.emit_string_lit(node, k.as_bytes())?;
                    let vs = self.emit_json_as_gc_value(node, value_ty, v)?;
                    self.push_local(dk);
                    self.emit(I::I32Const(i as i32));
                    self.push_local(ks);
                    self.emit(I::ArraySet(d_karr));
                    self.push_local(dv);
                    self.emit(I::I32Const(i as i32));
                    self.push_local(vs);
                    self.emit(I::ArraySet(d_varr));
                }
                let obj = self.local_val(v_obj_ty);
                self.push_node_loc(node)?;
                self.push_local(dk);
                self.push_local(dv);
                self.extend([I::I32Const(len), I::StructNew(d_dict), I::LocalSet(obj)]);
                self.staged_value_variant(node, value_ty, "Object", Some(obj))
            }
        }
    }
}
