//! Function emitter context, demand caching, tail-call planning, and @check verification.
use crate::{
    codegen::{
        GLOBAL_CALL_DEPTH, GLOBAL_DECODE_BLAME, PassiveData, demand_state_global,
        demand_value_global,
    },
    host_abi::*,
    loc,
    plan::{Key, Plan, Special, abi_import_spec, child, native_identity},
    types::{TY_BYTES, TY_HANDLE, TY_STR, TypeRegistry, ref_abstract, ref_concrete},
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    HirId, HirKind, Mir, PropertySite, Role, SymbolId, TypeConstructor as T, TypeId,
};
use wasm_encoder::{AbstractHeapType, BlockType, Function, HeapType, Instruction as I, ValType};

pub struct PreparedClosure {
    pub fn_local: u32,
    pub env_local: u32,
    pub sig_idx: u32,
    pub ret_field: TypeId,
}

pub struct Emitter<'a> {
    pub mir: &'a Mir,
    pub plan: &'a Plan,
    pub types: &'a TypeRegistry,
    pub data: &'a mut PassiveData,
    pub key: Key,
    pub code: Vec<I<'static>>,
    pub param_types: Vec<ValType>,
    pub locals: Vec<ValType>,
    pub bindings: BTreeMap<SymbolId, u32>,
    pub unboxed_i64_bindings: BTreeMap<SymbolId, u32>,
    pub unboxed_bool_bindings: BTreeMap<SymbolId, u32>,
    pub fused_pair_bindings: BTreeMap<SymbolId, (u32, u32)>,
    pub unbox_depth: usize,
    pub skip_unbox_node: Option<HirId>,
    pub local_instances: BTreeMap<telora_core::mir::GenericInstanceId, u32>,
    pub tail_calls: BTreeSet<HirId>,
    pub self_tco: Option<crate::emit_tco::SelfTcoCtx>,
    pub fbip_unique_structs: BTreeSet<SymbolId>,
    pub call_loc_param: Option<u32>,
}

fn make_nullable(vt: ValType) -> ValType {
    match vt {
        ValType::Ref(mut rt) => {
            rt.nullable = true;
            ValType::Ref(rt)
        }
        other => other,
    }
}

impl<'a> Emitter<'a> {
    pub fn new(
        mir: &'a Mir,
        plan: &'a Plan,
        types: &'a TypeRegistry,
        data: &'a mut PassiveData,
        key: Key,
    ) -> Result<Self, String> {
        let (param_types, call_loc_param) = match key.special {
            Special::Unboxed => {
                let fn_ty = key.effective_ty(mir, key.node)?;
                let (&_, args) = mir.types[fn_ty.index()]
                    .arguments
                    .split_last()
                    .ok_or("WasmGC: unboxed callable lacks return type")?;
                let mut params = Vec::with_capacity(args.len() + 1);
                for &arg in args {
                    match mir.types[arg.index()].constructor {
                        T::Int => params.push(ValType::I64),
                        T::Bool => params.push(ValType::I32),
                        _ => params.push(types.valtype(arg, false)),
                    }
                }
                params.push(ValType::I64);
                let loc_idx = params.len() as u32 - 1;
                (params, Some(loc_idx))
            }
            Special::StaticDecode(_) => (
                vec![
                    ref_concrete(false, TY_BYTES),
                    ref_concrete(false, crate::types::TY_I32_ARR),
                    ValType::I64,
                ],
                Some(2),
            ),
            Special::JsonDecodeDirect(_) => (
                vec![
                    ref_concrete(false, TY_BYTES),
                    ValType::I32,
                    ValType::I32,
                    ValType::I64,
                ],
                Some(3),
            ),
            Special::JsonEncodeDirect(src) => (
                vec![
                    ref_concrete(false, crate::types::TY_JSON_BUF),
                    types.valtype(src, false),
                    ValType::I64,
                ],
                Some(2),
            ),
            Special::JsonSink => {
                let fn_ty = key.effective_ty(mir, key.node)?;
                let (&_, args) = mir.types[fn_ty.index()]
                    .arguments
                    .split_last()
                    .ok_or("WasmGC: JsonSink callable lacks return type")?;
                let mut params = Vec::with_capacity(args.len() + 2);
                for &arg in args {
                    params.push(types.valtype(arg, false));
                }
                params.push(ref_concrete(false, crate::types::TY_JSON_BUF));
                params.push(ValType::I64);
                let loc_idx = params.len() as u32 - 1;
                (params, Some(loc_idx))
            }
            Special::Equal(ty) => {
                let vt = types.valtype(ty, false);
                (vec![vt, vt], None)
            }
            Special::Encode(src, _) => {
                let vt = types.valtype(src, false);
                (vec![vt, ValType::I64], Some(1))
            }
            Special::Decode(src, _) | Special::DecodeVariant(src, _, _) => {
                let p = ref_concrete(false, TY_STR);
                let s = types.valtype(src, false);
                (vec![p, s, ValType::I64], Some(2))
            }
            Special::Parse(_) => {
                let p = ref_concrete(false, TY_STR);
                (vec![p, p, ValType::I64], Some(2))
            }
            Special::SdkAbiWrapper(_) => {
                let vty = types
                    .value_type_id
                    .ok_or("WasmGC: SdkAbiWrapper missing std::value::Value")?;
                (vec![types.valtype(vty, false), ValType::I64], Some(1))
            }
            Special::NeverCoerce(_, expected) => {
                let (&_, args) = mir.types[expected.index()]
                    .arguments
                    .split_last()
                    .ok_or("WasmGC: NeverCoerce lacks return type")?;
                let mut params = Vec::with_capacity(args.len() + 2);
                params.push(ref_abstract(true, wasm_encoder::AbstractHeapType::Any));
                for &arg in args {
                    params.push(types.valtype(arg, false));
                }
                params.push(ValType::I64);
                let loc_idx = params.len() as u32 - 1;
                (params, Some(loc_idx))
            }
            _ if key.callable => {
                let fn_ty = key.effective_ty(mir, key.node)?;
                let (&_, args) = mir.types[fn_ty.index()]
                    .arguments
                    .split_last()
                    .ok_or("WasmGC: callable lacks return type")?;
                let mut params = Vec::with_capacity(args.len() + 2);
                params.push(crate::types::ref_abstract(
                    true,
                    wasm_encoder::AbstractHeapType::Any,
                ));
                for &arg in args {
                    params.push(types.valtype(arg, false));
                }
                params.push(ValType::I64);
                let loc_idx = params.len() as u32 - 1;
                (params, Some(loc_idx))
            }
            _ => (vec![], None),
        };
        Ok(Self {
            mir,
            plan,
            types,
            data,
            key,
            code: Vec::new(),
            param_types,
            locals: Vec::new(),
            bindings: BTreeMap::new(),
            unboxed_i64_bindings: BTreeMap::new(),
            unboxed_bool_bindings: BTreeMap::new(),
            fused_pair_bindings: BTreeMap::new(),
            unbox_depth: 0,
            skip_unbox_node: None,
            local_instances: BTreeMap::new(),
            tail_calls: BTreeSet::new(),
            self_tco: None,
            fbip_unique_structs: BTreeSet::new(),
            call_loc_param,
        })
    }

    pub fn ty(&self, node: HirId) -> Result<TypeId, String> {
        self.key.ty(self.mir, node)
    }

    pub fn effective_ty(&self, node: HirId) -> Result<TypeId, String> {
        self.key.effective_ty(self.mir, node)
    }

    pub fn string_type(&self) -> Result<TypeId, String> {
        self.plan
            .string_type
            .ok_or_else(|| "WasmGC: module has no String type".into())
    }

    pub fn local(&mut self, ty: ValType) -> u32 {
        let index = self.param_types.len() as u32 + self.locals.len() as u32;
        self.locals.push(make_nullable(ty));
        index
    }

    pub fn local_val(&mut self, ty: TypeId) -> u32 {
        self.local(self.types.valtype(ty, true))
    }

    pub fn emit(&mut self, insn: I<'static>) {
        self.code.push(insn);
    }

    pub fn extend(&mut self, insns: impl IntoIterator<Item = I<'static>>) {
        self.code.extend(insns);
    }

    /// Push non-null value stored in parameter or scratch local.
    pub fn push_local(&mut self, idx: u32) {
        self.emit(I::LocalGet(idx));
        let pcount = self.param_types.len() as u32;
        if idx >= pcount {
            if matches!(self.locals[(idx - pcount) as usize], ValType::Ref(_)) {
                self.emit(I::RefAsNonNull);
            }
        } else if matches!(self.param_types[idx as usize], ValType::Ref(rt) if rt.nullable) {
            self.emit(I::RefAsNonNull);
        }
    }

    pub fn push_local_raw(&mut self, idx: u32) {
        self.emit(I::LocalGet(idx));
    }

    pub fn is_native_body(&self) -> bool {
        self.key.callable
            && matches!(self.key.special, Special::Normal | Special::Configured)
            && (native_identity(self.mir, self.key.node).is_some()
                || abi_import_spec(self.mir, self.key.node).is_some())
    }

    pub fn push_node_loc(&mut self, node: HirId) -> Result<(), String> {
        if self.is_native_body()
            && node == self.key.node
            && let Some(loc_param) = self.call_loc_param
        {
            self.emit(I::LocalGet(loc_param));
            return Ok(());
        }
        let packed = loc::pack_loc(self.mir.hir[node.index()].location)?;
        self.emit(I::I64Const(packed));
        Ok(())
    }

    pub fn push_call_loc(&mut self) {
        if let Some(p) = self.call_loc_param {
            self.emit(I::LocalGet(p));
        } else {
            let packed = loc::pack_loc(self.mir.hir[self.key.node.index()].location).unwrap_or(0);
            self.emit(I::I64Const(packed));
        }
    }

    pub fn is_user_closure(&self) -> bool {
        (self.key.callable
            && matches!(self.key.special, Special::Normal | Special::Unboxed)
            && matches!(self.mir.hir[self.key.node.index()].kind, HirKind::Closure))
            || matches!(
                self.key.special,
                Special::JsonEncodeDirect(_) | Special::JsonSink
            )
    }

    pub fn dec_call_depth(&mut self) {
        if self.is_user_closure() {
            self.extend([
                I::GlobalGet(GLOBAL_CALL_DEPTH),
                I::I32Const(1),
                I::I32Sub,
                I::GlobalSet(GLOBAL_CALL_DEPTH),
            ]);
        }
    }

    /// Return failure from the current function, caching state = 3 if inside a demand.
    pub fn return_failure(&mut self) -> Result<(), String> {
        self.dec_call_depth();
        if self.key.special == Special::Unboxed {
            let rty = self.key.result_type(self.mir)?;
            if self.mir.types[rty.index()].constructor == T::Int {
                self.emit(I::I64Const(0));
            } else {
                self.emit(I::I32Const(0));
            }
            self.extend([I::I32Const(0), I::Return]);
            return Ok(());
        }
        if !self.key.callable {
            let slot = self.plan.demands[&self.key];
            if self.plan.globals.values().any(|&k| k == self.key) {
                self.emit(I::Call(IMP_GLOBAL_LEAVE));
            }
            self.extend([I::I32Const(3), I::GlobalSet(demand_state_global(slot))]);
        }
        let ret = self.current_return_valtype()?;
        if ret == ValType::I32 {
            self.emit(I::I32Const(0));
        } else {
            self.push_null(ret);
        }
        self.emit(I::Return);
        Ok(())
    }

    /// Null-check a nullable function result into a non-null local (early-returns failure on null).
    pub fn unwrap_or_return_null(&mut self, val_ty: ValType, result_ret_ty: ValType) -> u32 {
        let tmp = self.local(val_ty);
        self.emit(I::LocalTee(tmp));
        self.emit(I::RefIsNull);
        self.emit(I::If(BlockType::Empty));
        let _ = (result_ret_ty, self.return_failure());
        self.emit(I::End);
        tmp
    }

    pub fn push_null(&mut self, ty: ValType) {
        let heap_ty = match ty {
            ValType::Ref(rt) => rt.heap_type,
            _ => HeapType::Abstract {
                shared: false,
                ty: wasm_encoder::AbstractHeapType::Any,
            },
        };
        self.emit(I::RefNull(heap_ty));
    }

    pub fn current_return_valtype(&self) -> Result<ValType, String> {
        match self.key.special {
            Special::Equal(_) | Special::JsonEncodeDirect(_) | Special::JsonSink => Ok(ValType::I32),
            Special::Parse(t)
            | Special::Encode(_, t)
            | Special::Decode(_, t)
            | Special::DecodeVariant(_, t, _) => Ok(self.types.valtype(t, true)),
            Special::SdkAbiWrapper(_) => {
                let vty = self
                    .types
                    .value_type_id
                    .ok_or("WasmGC: SdkAbiWrapper missing std::value::Value")?;
                Ok(self.types.valtype(vty, true))
            }
            _ => {
                let rty = self.key.result_type(self.mir)?;
                Ok(self.types.valtype(rty, true))
            }
        }
    }

    pub fn emit_fail_code(&mut self, node: HirId, code: i32) -> Result<(), String> {
        self.push_node_loc(node)?;
        self.emit(I::I32Const(code));
        self.emit(I::Call(IMP_FAIL_CODE));
        self.return_failure()
    }

    pub fn fail_if_i32(&mut self, node: HirId, code: i32) -> Result<(), String> {
        self.emit(I::If(BlockType::Empty));
        self.emit_fail_code(node, code)?;
        self.emit(I::End);
        Ok(())
    }

    pub fn emit_bytes_array(&mut self, bytes: &[u8]) {
        if bytes.len() <= 64 {
            let g = self.data.intern_const_bytes(bytes);
            self.emit(I::GlobalGet(g));
        } else {
            let seg = self.data.intern(bytes);
            self.extend([
                I::I32Const(0),
                I::I32Const(bytes.len() as i32),
                I::ArrayNewData {
                    array_type_index: TY_BYTES,
                    array_data_index: seg,
                },
            ]);
        }
    }

    pub fn emit_string_lit(&mut self, node: HirId, bytes: &[u8]) -> Result<u32, String> {
        let local = self.local_val(self.string_type()?);
        self.push_node_loc(node)?;
        self.emit_bytes_array(bytes);
        self.extend([
            I::I32Const(0),
            I::I32Const(bytes.len() as i32),
            I::StructNew(crate::types::TY_STR),
            I::LocalSet(local),
        ]);
        Ok(local)
    }

    pub fn emit_bytes_lit(&mut self, node: HirId, bytes: &[u8]) -> Result<u32, String> {
        let local = self.local(ref_concrete(true, crate::types::TY_BYTES_VAL));
        self.push_node_loc(node)?;
        self.emit_bytes_array(bytes);
        self.extend([
            I::I32Const(0),
            I::I32Const(bytes.len() as i32),
            I::StructNew(crate::types::TY_BYTES_VAL),
            I::LocalSet(local),
        ]);
        Ok(local)
    }

    pub fn call_demand(&mut self, key: Key) -> Result<u32, String> {
        let fn_idx = *self
            .plan
            .functions
            .get(&key)
            .ok_or_else(|| format!("WasmGC: missing demand function for {key:?}"))?;
        let rty = key.result_type(self.mir)?;
        let ret_ty = self.current_return_valtype()?;
        self.emit(I::Call(fn_idx));
        Ok(self.unwrap_or_return_null(self.types.valtype(rty, true), ret_ty))
    }

    pub fn prepare_closure(
        &mut self,
        node: HirId,
        callee: u32,
        callee_ty: TypeId,
    ) -> Result<PreparedClosure, String> {
        let sig_idx = self.types.layouts[callee_ty.index()]
            .sig_type
            .ok_or("WasmGC: callee lacks sig_type")?;
        let clo_idx = self.types.layouts[callee_ty.index()]
            .wasm_type
            .ok_or("WasmGC: callee lacks closure wasm_type")?;
        let ret_field = *self.mir.types[callee_ty.index()]
            .arguments
            .last()
            .ok_or("WasmGC: missing callee return type")?;
        let fn_local = self.local(ref_concrete(true, sig_idx));
        let env_local = self.local(ref_abstract(true, AbstractHeapType::Any));
        self.push_local(callee);
        self.emit(I::StructGet {
            struct_type_index: clo_idx,
            field_index: 1,
        });
        self.emit(I::LocalTee(fn_local));
        self.emit(I::RefIsNull);
        self.fail_if_i32(node, ERROR_UNINITIALIZED_CALL)?;
        self.push_local(callee);
        self.emit(I::StructGet {
            struct_type_index: clo_idx,
            field_index: 2,
        });
        self.emit(I::LocalSet(env_local));
        Ok(PreparedClosure {
            fn_local,
            env_local,
            sig_idx,
            ret_field,
        })
    }

    pub fn invoke_prepared_closure(
        &mut self,
        node: HirId,
        prep: &PreparedClosure,
        args: &[u32],
    ) -> Result<u32, String> {
        let callee_ret_ty = self.types.valtype(prep.ret_field, true);
        self.emit(I::LocalGet(prep.env_local));
        for &a in args {
            self.push_local(a);
        }
        self.push_node_loc(node)?;
        self.push_local(prep.fn_local);
        if self.tail_calls.contains(&node) {
            self.dec_call_depth();
            self.emit(I::ReturnCallRef(prep.sig_idx));
            return Ok(self.local_val(prep.ret_field));
        }
        self.emit(I::CallRef(prep.sig_idx));
        let cur_ret = self.current_return_valtype()?;
        Ok(self.unwrap_or_return_null(callee_ret_ty, cur_ret))
    }

    pub fn invoke_closure(
        &mut self,
        node: HirId,
        callee: u32,
        args: &[u32],
        callee_ty: TypeId,
    ) -> Result<u32, String> {
        let prep = self.prepare_closure(node, callee, callee_ty)?;
        self.invoke_prepared_closure(node, &prep, args)
    }

    pub fn adapt(
        &mut self,
        node: HirId,
        actual: TypeId,
        expected: TypeId,
        value: u32,
    ) -> Result<u32, String> {
        if actual == expected
            || self.types.valtype(actual, true) == self.types.valtype(expected, true)
        {
            return Ok(value);
        }
        if let Some(&coerce_key) = self.plan.never_coercions.get(&(actual, expected)) {
            let fn_idx = self.plan.functions[&coerce_key];
            let expected_clo = self.types.layouts[expected.index()]
                .wasm_type
                .ok_or("WasmGC: NeverCoerce expected lacks wasm_type")?;
            let out = self.local_val(expected);
            self.push_node_loc(node)?;
            self.emit(I::RefFunc(fn_idx));
            self.push_local(value);
            self.extend([I::StructNew(expected_clo), I::LocalSet(out)]);
            return Ok(out);
        }
        if self.mir.types[actual.index()].constructor == T::Never {
            // Convert bottom `(ref null any)` to expected ref type via unreachable
            self.emit(I::Unreachable);
            return Ok(self.local_val(expected));
        }
        if self.mir.types[expected.index()].constructor == T::Never {
            let out = self.local_val(expected);
            self.push_local_raw(value);
            self.emit(I::LocalSet(out));
            return Ok(out);
        }
        if self.mir.types[actual.index()].constructor == T::TypeOf
            && self.mir.types[expected.index()].constructor == T::Type
        {
            // Both T::TypeOf and T::Type share TY_META (`7`) in WasmGC!
            return Ok(value);
        }
        Err(format!(
            "WasmGC: sealed boundary adaptation missing: {actual:?} ({:?}) -> {expected:?} ({:?}) at {node:?}",
            self.mir.types[actual.index()].constructor,
            self.mir.types[expected.index()].constructor,
        ))
    }

    pub fn construction_check(
        &mut self,
        node: HirId,
        owner: TypeId,
        site: PropertySite,
        value: u32,
        decode_blame_mode: bool,
    ) -> Result<(), String> {
        for (&index, &key) in &self.plan.checks {
            let check = &self.mir.construction_checks[index];
            if check.owner != owner || check.site != site {
                continue;
            }
            let signature = &self.mir.types[check.signature.index()];
            let output = signature.arguments[1];
            // Both `owner` and `Unchecked(owner)` share the exact same WasmGC StructType!
            let closure = self.call_demand(key)?;
            let res = self.invoke_closure(node, closure, &[value], check.signature)?;
            let err_idx = self.types.layouts[output.index()]
                .variant_names
                .iter()
                .position(|n| n == "Err")
                .ok_or("WasmGC: Result.Err missing")?;
            let base_idx = self.types.wasm_type(output).unwrap();
            let err_v_idx = self.types.layouts[output.index()].variant_types[err_idx];

            self.push_local(res);
            self.emit(I::StructGet {
                struct_type_index: base_idx,
                field_index: 1,
            });
            self.emit(I::I32Const(err_idx as i32));
            self.emit(I::I32Eq);
            self.emit(I::If(BlockType::Empty));

            self.push_local(res);
            self.emit(I::RefCastNonNull(HeapType::Concrete(err_v_idx)));
            self.emit(I::StructGet {
                struct_type_index: err_v_idx,
                field_index: 2,
            });
            let blame_local = self.local(ref_concrete(true, TY_HANDLE));
            self.emit(I::LocalSet(blame_local));
            self.push_local(blame_local);
            self.emit(I::StructGet {
                struct_type_index: TY_HANDLE,
                field_index: 1,
            });
            if decode_blame_mode {
                self.emit(I::GlobalSet(GLOBAL_DECODE_BLAME));
                self.return_failure()?;
            } else {
                let bval = self.local(ValType::I32);
                self.emit(I::LocalSet(bval));
                self.push_node_loc(node)?;
                self.extend([I::LocalGet(bval), I::Call(IMP_BLAME_RAISE)]);
                self.return_failure()?;
            }
            self.emit(I::End);
        }
        Ok(())
    }

    pub fn plan_tail_calls(&mut self) -> Result<(), String> {
        let signature = self.effective_ty(self.key.node)?;
        let output = *self.mir.types[signature.index()]
            .arguments
            .last()
            .ok_or("WasmGC: tail call requires sealed return type")?;
        let body = child(self.mir, self.key.node, Role::Body)?;
        self.mark_tail(body, output)?;
        let mut pending = vec![body];
        while let Some(node) = pending.pop() {
            if matches!(self.mir.hir[node.index()].kind, HirKind::Closure) {
                continue;
            }
            if matches!(self.mir.hir[node.index()].kind, HirKind::Return) {
                self.mark_tail(child(self.mir, node, Role::Value)?, output)?;
            }
            pending.extend(self.mir.hir[node.index()].children.iter().map(|e| e.node));
        }
        Ok(())
    }

    fn mark_tail(&mut self, node: HirId, output: TypeId) -> Result<(), String> {
        let mut pending = vec![node];
        while let Some(node) = pending.pop() {
            if matches!(self.mir.hir[node.index()].kind, HirKind::Return) {
                pending.push(child(self.mir, node, Role::Value)?);
                continue;
            }
            if self.mir.value_adjustments[node.index()].is_some() || self.ty(node)? != output {
                continue;
            }
            let roles: &[Role] = match self.mir.hir[node.index()].kind {
                HirKind::Call => {
                    if !self.mir.staged_calls.contains_key(&node) {
                        self.tail_calls.insert(node);
                    }
                    continue;
                }
                HirKind::Block => &[Role::Result],
                HirKind::If | HirKind::IfLet => &[Role::Then, Role::Else],
                HirKind::LetElse => &[Role::Body, Role::Else],
                HirKind::TypeAscription => &[Role::Value],
                HirKind::Match => {
                    let bodies = self.mir.hir[node.index()]
                        .children
                        .iter()
                        .filter(|e| e.role == Role::Arm)
                        .map(|e| child(self.mir, e.node, Role::Value))
                        .collect::<Result<Vec<_>, _>>()?;
                    pending.extend(bodies.into_iter().rev());
                    continue;
                }
                _ => continue,
            };
            for role in roles.iter().rev() {
                pending.push(child(self.mir, node, *role)?);
            }
        }
        Ok(())
    }

    pub fn emit_never_coerce(&mut self, actual: TypeId, expected: TypeId) -> Result<(), String> {
        let actual_clo = self.types.layouts[actual.index()]
            .wasm_type
            .ok_or("WasmGC: NeverCoerce actual lacks wasm_type")?;
        let actual_sig = self.types.layouts[actual.index()]
            .sig_type
            .ok_or("WasmGC: NeverCoerce actual lacks sig_type")?;
        let expected_ret = *self.mir.types[expected.index()]
            .arguments
            .last()
            .ok_or("WasmGC: NeverCoerce expected lacks return type")?;
        let args_len = self.mir.types[expected.index()].arguments.len() - 1;
        let loc_param = self.call_loc_param.ok_or("WasmGC: missing call loc")?;

        let orig_clo = self.local(ref_concrete(true, actual_clo));
        let fn_ref = self.local(ref_concrete(true, actual_sig));
        self.extend([
            I::LocalGet(0),
            I::RefCastNonNull(HeapType::Concrete(actual_clo)),
            I::LocalSet(orig_clo),
        ]);
        self.push_local(orig_clo);
        self.emit(I::StructGet {
            struct_type_index: actual_clo,
            field_index: 1,
        });
        self.emit(I::LocalTee(fn_ref));
        self.emit(I::RefIsNull);
        self.emit(I::If(BlockType::Empty));
        self.emit(I::LocalGet(loc_param));
        self.emit(I::I32Const(ERROR_UNINITIALIZED_CALL));
        self.emit(I::Call(IMP_FAIL_CODE));
        self.return_failure()?;
        self.emit(I::End);

        self.push_local(orig_clo);
        self.emit(I::StructGet {
            struct_type_index: actual_clo,
            field_index: 2,
        });
        for i in 0..args_len {
            self.push_local(i as u32 + 1);
        }
        self.emit(I::LocalGet(loc_param));
        self.push_local(fn_ref);
        self.emit(I::CallRef(actual_sig));
        let any_opt = ref_abstract(true, wasm_encoder::AbstractHeapType::Any);
        let ret_vt = self.types.valtype(expected_ret, true);
        let _ = self.unwrap_or_return_null(any_opt, ret_vt);
        self.emit(I::Unreachable);
        Ok(())
    }

    pub fn finish(self) -> Function {
        let mut func = Function::new(self.locals.into_iter().map(|t| (1, t)));
        for insn in self.code {
            func.instruction(&insn);
        }
        func.instruction(&I::End);
        func
    }
}

pub fn compile_function(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    data: &mut PassiveData,
    key: Key,
) -> Result<Function, String> {
    let mut emit = Emitter::new(mir, plan, types, data, key)?;
    match key.special {
        Special::Unboxed => emit.emit_unboxed_closure()?,
        Special::StaticDecode(target) => {
            let v = emit.emit_static_decode(target)?;
            emit.push_local(v);
        }
        Special::JsonDecodeDirect(target) => emit.emit_json_decode_direct(target)?,
        Special::JsonEncodeDirect(src) => emit.emit_json_encode_direct(src)?,
        Special::JsonSink => emit.emit_json_sink_closure()?,
        Special::Equal(ty) => emit.emit_compare_type(ty)?,
        Special::Parse(ty) => {
            let v = emit.emit_parse_type(ty)?;
            emit.push_local(v);
        }
        Special::Encode(src, dst) => {
            let v = emit.emit_codec_encode_type(src, dst, 0)?;
            emit.push_local(v);
        }
        Special::Decode(src, dst) => {
            let v = emit.emit_codec_decode_type(src, dst, 0, 1)?;
            emit.push_local(v);
        }
        Special::DecodeVariant(src, dst, idx) => {
            let v = emit.emit_codec_decode_variant(src, dst, idx, 0, 1)?;
            emit.push_local(v);
        }
        Special::NeverCoerce(actual, expected) => {
            emit.emit_never_coerce(actual, expected)?;
        }
        Special::SdkAbiWrapper(rt_sym) => {
            let v = emit.emit_sdk_abi_wrapper(rt_sym)?;
            emit.push_local(v);
        }
        _ if key.callable && native_identity(mir, key.node).is_some() => {
            let v = emit.emit_native()?;
            emit.push_local(v);
        }
        _ if key.callable && abi_import_spec(mir, key.node).is_some() => {
            let v = emit.emit_abi_import_call()?;
            emit.push_local(v);
        }
        _ if key.callable && !matches!(mir.hir[key.node.index()].kind, HirKind::Closure) => {
            let v = emit.emit_constructor()?;
            emit.push_local(v);
        }
        _ if key.callable => {
            emit.plan_tail_calls()?;
            emit.extend([
                I::GlobalGet(GLOBAL_CALL_DEPTH),
                I::I32Const(1),
                I::I32Add,
                I::GlobalSet(GLOBAL_CALL_DEPTH),
                I::GlobalGet(GLOBAL_CALL_DEPTH),
                I::I32Const(512),
                I::I32GtU,
                I::If(BlockType::Empty),
            ]);
            emit.push_call_loc();
            emit.extend([
                I::I32Const(ERROR_CALL_DEPTH),
                I::Call(IMP_FAIL_CODE),
            ]);
            emit.return_failure()?;
            emit.emit(I::End);
            let env_ty_opt = plan.env_types.get(&key).copied();
            if let Some(env_ty) = env_ty_opt {
                let mut fidx = 0u32;
                for (&sym, &cty) in plan.captures[&key].iter().zip(&plan.capture_types[&key]) {
                    let loc_v = emit.local_val(cty);
                    emit.extend([
                        I::LocalGet(0),
                        I::RefCastNonNull(HeapType::Concrete(env_ty)),
                        I::StructGet {
                            struct_type_index: env_ty,
                            field_index: fidx,
                        },
                        I::LocalSet(loc_v),
                    ]);
                    emit.bindings.insert(sym, loc_v);
                    fidx += 1;
                }
                for &inst in &plan.instance_captures[&key] {
                    let cty = mir.generic_instances[inst.index()].signature;
                    let loc_v = emit.local_val(cty);
                    emit.extend([
                        I::LocalGet(0),
                        I::RefCastNonNull(HeapType::Concrete(env_ty)),
                        I::StructGet {
                            struct_type_index: env_ty,
                            field_index: fidx,
                        },
                        I::LocalSet(loc_v),
                    ]);
                    emit.local_instances.insert(inst, loc_v);
                    fidx += 1;
                }
            }
            for (index, edge) in mir.hir[key.node.index()]
                .children
                .iter()
                .filter(|e| e.role == Role::Parameter)
                .enumerate()
            {
                let sym = mir.hir_symbols[edge.node.index()]
                    .ok_or("WasmGC: parameter has no stable symbol")?;
                emit.bindings.insert(sym, index as u32 + 1);
            }
            if let Some(&(target_ty, res_ty, direct_fn)) = plan.json_decode_closures.get(&key) {
                emit.emit_json_decode_fast_prefix(target_ty, res_ty, direct_fn)?;
            }
            if let Some(&(_, direct_fn)) = plan.json_encode_closures.get(&key) {
                emit.emit_json_encode_fast_body(direct_fn)?;
            } else {
                if let Some(tco_plan) =
                    crate::emit_tco::detect_self_tco(mir, plan, types, key, &emit.tail_calls)
                {
                    emit.enter_self_tco(tco_plan)?;
                }
                let body = child(mir, key.node, Role::Body)?;
                let val = emit.expression(body)?;
                let expected_ret = key.result_type(mir)?;
                let val = emit.adapt(body, emit.effective_ty(body)?, expected_ret, val)?;
                emit.exit_self_tco();
                emit.dec_call_depth();
                emit.push_local(val);
            }
        }
        _ => {
            let slot = plan.demands[&key];
            let vg = demand_value_global(slot);
            let sg = demand_state_global(slot);
            // 0 = empty, 1 = evaluating, 2 = ready, 3 = failed.
            emit.extend([
                I::GlobalGet(sg),
                I::I32Const(2),
                I::I32Eq,
                I::If(BlockType::Empty),
                I::GlobalGet(vg),
                I::Return,
                I::End,
                I::GlobalGet(sg),
                I::I32Const(3),
                I::I32Eq,
                I::If(BlockType::Empty),
                I::GlobalGet(vg),
                I::Return,
                I::End,
                I::GlobalGet(sg),
            ]);
            emit.fail_if_i32(key.node, ERROR_CYCLE)?;
            let global_idx = plan
                .globals
                .iter()
                .position(|(_, &k)| k == key);
            if let Some(gi) = global_idx {
                emit.extend([I::I32Const(gi as i32), I::Call(IMP_GLOBAL_ENTER)]);
            }
            emit.extend([I::I32Const(1), I::GlobalSet(sg)]);

            let ret_ty = key.result_type(mir)?;
            let val = match key.special {
                Special::RegexParser(idx) => emit.regex_parser_init(idx)?,
                _ => emit.expression(key.node)?,
            };
            let val = emit.adapt(key.node, emit.effective_ty(key.node)?, ret_ty, val)?;
            emit.push_local(val);
            emit.emit(I::GlobalSet(vg));
            if global_idx.is_some() {
                emit.emit(I::Call(IMP_GLOBAL_LEAVE));
            }
            emit.extend([I::I32Const(2), I::GlobalSet(sg), I::GlobalGet(vg)]);
        }
    }
    Ok(emit.finish())
}
