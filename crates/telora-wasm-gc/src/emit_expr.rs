//! Core HIR expression lowering, closures, aggregates, diagnostics, and calls.
use crate::{
    emit::Emitter,
    host_abi::*,
    plan::{Key, Special, child, enum_selection, symbol},
    types::{
        TY_BOOL, TY_BYTES_VAL, TY_FLOAT, TY_HANDLE, TY_INT, TY_META, TY_STR, TY_UNIT,
        ref_abstract, ref_concrete,
    },
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::{
    mir::{GenericInstanceId, HirId, HirKind, MemberSelection, ModuleKind, PropertySite, Role, SymbolId, TypeConstructor as T, TypeId},
    syntax::kinds::{BinaryOperator as B, BindingKind, BlameAction, UnaryOperator as U},
};
use wasm_encoder::{AbstractHeapType, HeapType, Instruction as I, ValType};

pub(crate) fn unwrap_method_call(
    mir: &telora_core::mir::Mir,
    call_node: HirId,
) -> Option<(HirId, HirId)> {
    let mut target = child(mir, call_node, Role::Callee).ok()?;
    while matches!(mir.hir[target.index()].kind, HirKind::TypeApply) {
        target = child(mir, target, Role::Callee).ok()?;
    }
    if matches!(
        mir.member_selections[target.index()],
        Some(MemberSelection::InherentMethod { .. } | MemberSelection::TraitMethod { .. })
    ) {
        let receiver = child(mir, target, Role::Receiver).ok()?;
        Some((target, receiver))
    } else {
        None
    }
}

impl Emitter<'_> {
    pub fn scalar_int(&mut self, node: HirId, v: i64) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_INT));
        self.push_node_loc(node)?;
        self.extend([I::I64Const(v), I::StructNew(TY_INT), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn scalar_int_from(&mut self, node: HirId, bits_i64: u32) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_INT));
        self.push_node_loc(node)?;
        self.extend([I::LocalGet(bits_i64), I::StructNew(TY_INT), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn scalar_float(&mut self, node: HirId, v: f64) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_FLOAT));
        self.push_node_loc(node)?;
        self.extend([I::F64Const(v.into()), I::StructNew(TY_FLOAT), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn scalar_float_from(&mut self, node: HirId, f64_local: u32) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_FLOAT));
        self.push_node_loc(node)?;
        self.extend([
            I::LocalGet(f64_local),
            I::StructNew(TY_FLOAT),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn scalar_bool(&mut self, node: HirId, v: bool) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_BOOL));
        self.push_node_loc(node)?;
        self.extend([
            I::I32Const(i32::from(v)),
            I::StructNew(TY_BOOL),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn scalar_bool_from(&mut self, node: HirId, i32_local: u32) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_BOOL));
        self.push_node_loc(node)?;
        self.extend([
            I::LocalGet(i32_local),
            I::StructNew(TY_BOOL),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn scalar_unit(&mut self, node: HirId) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_UNIT));
        self.push_node_loc(node)?;
        self.extend([I::StructNew(TY_UNIT), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn scalar_meta(&mut self, node: HirId, type_idx: u32) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_META));
        self.push_node_loc(node)?;
        self.extend([
            I::I32Const(type_idx as i32),
            I::StructNew(TY_META),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn scalar_handle_from(&mut self, node: HirId, handle_i32: u32) -> Result<u32, String> {
        let out = self.local(ref_concrete(true, TY_HANDLE));
        self.push_node_loc(node)?;
        self.extend([
            I::LocalGet(handle_i32),
            I::StructNew(TY_HANDLE),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn push_str_slice(&mut self, s: u32) {
        self.push_local(s);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 1 });
        self.push_local(s);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 2 });
        self.push_local(s);
        self.emit(I::StructGet { struct_type_index: TY_STR, field_index: 3 });
    }

    pub fn push_bytes_slice(&mut self, b: u32) {
        self.push_local(b);
        self.emit(I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 1 });
        self.push_local(b);
        self.emit(I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 2 });
        self.push_local(b);
        self.emit(I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 3 });
    }

    pub fn push_struct_loc(&mut self, node: HirId, val: u32, ty: TypeId) -> Result<(), String> {
        if let Some(w_idx) = self.types.wasm_type(ty) {
            self.push_local(val);
            self.emit(I::StructGet { struct_type_index: w_idx, field_index: 0 });
            Ok(())
        } else {
            self.push_node_loc(node)
        }
    }

    pub fn make_str_from_cast(&mut self) -> u32 {
        let out = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::RefCastNonNull(HeapType::Concrete(TY_STR)),
            I::LocalSet(out),
        ]);
        out
    }

    pub fn make_bytes_val_from_cast(&mut self) -> u32 {
        let out = self.local(ref_concrete(true, TY_BYTES_VAL));
        self.extend([
            I::RefCastNonNull(HeapType::Concrete(TY_BYTES_VAL)),
            I::LocalSet(out),
        ]);
        out
    }

    pub fn build_struct_from_locals(
        &mut self,
        node: HirId,
        ty: TypeId,
        fields: &[u32],
    ) -> Result<u32, String> {
        let w_idx = self
            .types
            .wasm_type(ty)
            .ok_or_else(|| format!("WasmGC: aggregate {ty:?} has no wasm_type"))?;
        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        for &f in fields {
            self.push_local(f);
        }
        self.extend([I::StructNew(w_idx), I::LocalSet(out)]);
        Ok(out)
    }

    pub fn enum_value(
        &mut self,
        node: HirId,
        enum_ty: TypeId,
        v_idx: u32,
        payload: Option<u32>,
    ) -> Result<u32, String> {
        self.enum_value_impl(node, enum_ty, v_idx, payload, false)
    }

    pub fn enum_value_checked(
        &mut self,
        node: HirId,
        enum_ty: TypeId,
        v_idx: u32,
        payload: Option<u32>,
    ) -> Result<u32, String> {
        self.enum_value_impl(node, enum_ty, v_idx, payload, true)
    }

    fn enum_value_impl(
        &mut self,
        node: HirId,
        enum_ty: TypeId,
        v_idx: u32,
        payload: Option<u32>,
        check_variant: bool,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[enum_ty.index()];
        let v_wasm = *lay
            .variant_types
            .get(v_idx as usize)
            .ok_or_else(|| format!("WasmGC: variant {v_idx} missing on {enum_ty:?}"))?;
        let out = self.local_val(enum_ty);
        self.push_node_loc(node)?;
        self.emit(I::I32Const(v_idx as i32));
        if let Some(p) = payload {
            self.push_local(p);
        }
        self.extend([I::StructNew(v_wasm), I::LocalSet(out)]);
        if check_variant {
            let site = PropertySite::Variant(v_idx);
            if let Some(p) = payload {
                self.construction_check(node, enum_ty, site, p, false)?;
            } else if self.plan.checks.keys().any(|&i| {
                let c = &self.mir.construction_checks[i];
                c.owner == enum_ty && c.site == site
            }) {
                let unit_v = self.scalar_unit(node)?;
                self.construction_check(node, enum_ty, site, unit_v, false)?;
            }
        }
        Ok(out)
    }

    pub fn enum_payload(
        &mut self,
        enum_ty: TypeId,
        v_idx: u32,
        val: u32,
    ) -> Result<u32, String> {
        let lay = &self.types.layouts[enum_ty.index()];
        let v_wasm = lay.variant_types[v_idx as usize];
        let p_ty = lay.variant_payloads[v_idx as usize]
            .ok_or("WasmGC: enum variant has no payload")?;
        let out = self.local_val(p_ty);
        self.push_local(val);
        self.extend([
            I::RefCastNonNull(HeapType::Concrete(v_wasm)),
            I::StructGet { struct_type_index: v_wasm, field_index: 2 },
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub fn emit_constructor(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let sel = enum_selection(self.mir, node)
            .ok_or("WasmGC: constructor lacks member selection")?;
        let signature = self.ty(node)?;
        let ret_ty = *self.mir.types[signature.index()]
            .arguments
            .last()
            .ok_or("WasmGC: constructor lacks sealed return type")?;
        let arg = 1u32;
        match sel {
            MemberSelection::EnumVariant { index } => {
                self.enum_value_checked(node, ret_ty, index, Some(arg))
            }
            MemberSelection::NewtypeConstructor => {
                self.construction_check(node, ret_ty, PropertySite::Type, arg, false)?;
                self.build_struct_from_locals(node, ret_ty, &[arg])
            }
            _ => Err("WasmGC: invalid callable constructor".into()),
        }
    }

    pub fn closure(&mut self, node: HirId) -> Result<u32, String> {
        let key = Key {
            node,
            instance: self.key.instance,
            callable: true,
            special: Special::Normal,
        };
        let captures = self
            .plan
            .captures
            .get(&key)
            .ok_or_else(|| format!("WasmGC: closure absent from sealed plan: {key:?}"))?;
        let mut values = Vec::new();
        for (sym, &cty) in captures.iter().zip(&self.plan.capture_types[&key]) {
            let cap = *self.bindings.get(sym).ok_or_else(|| {
                format!(
                    "WasmGC: unavailable capture {sym:?} ({}) for {key:?}",
                    self.mir.symbols[sym.index()].name
                )
            })?;
            values.push((cap, cty));
        }
        for inst in &self.plan.instance_captures[&key] {
            let cap = *self
                .local_instances
                .get(inst)
                .ok_or_else(|| format!("WasmGC: missing local instance capture {inst:?}"))?;
            values.push((cap, self.mir.generic_instances[inst.index()].signature));
        }
        self.function_value(node, key, self.effective_ty(node)?, &values)
    }

    pub fn function_value(
        &mut self,
        node: HirId,
        key: Key,
        ty: TypeId,
        captures: &[(u32, TypeId)],
    ) -> Result<u32, String> {
        let actual_key = self.plan.constructor_aliases.get(&key).copied().unwrap_or(key);
        let fn_idx = *self
            .plan
            .functions
            .get(&actual_key)
            .ok_or_else(|| format!("WasmGC: callable absent from plan: {actual_key:?}"))?;
        let clo_idx = self
            .types
            .wasm_type(ty)
            .ok_or("WasmGC: function type missing clo wasm_type")?;
        let env_local = self.local(ref_abstract(true, AbstractHeapType::Any));
        if let Some(&env_ty) = self.plan.env_types.get(&actual_key) {
            for &(cap, _) in captures {
                self.push_local(cap);
            }
            self.extend([I::StructNew(env_ty), I::LocalSet(env_local)]);
        }
        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        self.emit(I::RefFunc(fn_idx));
        self.emit(I::LocalGet(env_local));
        self.extend([I::StructNew(clo_idx), I::LocalSet(out)]);
        Ok(out)
    }

    fn reserve_closure_shell(&mut self, node: HirId, ty: TypeId) -> Result<u32, String> {
        let clo_idx = self
            .types
            .wasm_type(ty)
            .ok_or("WasmGC: closure shell lacks clo wasm_type")?;
        let sig_idx = self.types.layouts[ty.index()]
            .sig_type
            .ok_or("WasmGC: closure shell lacks sig_type")?;
        let out = self.local_val(ty);
        self.push_node_loc(node)?;
        self.extend([
            I::RefNull(HeapType::Concrete(sig_idx)),
            I::RefNull(HeapType::Abstract { shared: false, ty: AbstractHeapType::Any }),
            I::StructNew(clo_idx),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn copy_closure_into_shell(&mut self, ty: TypeId, dst: u32, src: u32) -> Result<(), String> {
        let clo_idx = self
            .types
            .wasm_type(ty)
            .ok_or("WasmGC: closure target lacks clo wasm_type")?;
        self.push_local(dst);
        self.push_local(src);
        self.emit(I::StructGet { struct_type_index: clo_idx, field_index: 1 });
        self.emit(I::StructSet { struct_type_index: clo_idx, field_index: 1 });
        self.push_local(dst);
        self.push_local(src);
        self.emit(I::StructGet { struct_type_index: clo_idx, field_index: 2 });
        self.emit(I::StructSet { struct_type_index: clo_idx, field_index: 2 });
        Ok(())
    }

    fn check_closure_initialized(&mut self, node: HirId, ty: TypeId, clo: u32) -> Result<(), String> {
        let clo_idx = self
            .types
            .wasm_type(ty)
            .ok_or("WasmGC: function type missing clo wasm_type")?;
        self.push_local(clo);
        self.emit(I::StructGet { struct_type_index: clo_idx, field_index: 1 });
        self.emit(I::RefIsNull);
        self.fail_if_i32(node, ERROR_UNINITIALIZED_FUNCTION)
    }

    fn callee_full_fn_ty(&self, call_node: HirId) -> Result<TypeId, String> {
        if let Some((target, _)) = unwrap_method_call(self.mir, call_node) {
            match self.mir.member_selections[target.index()] {
                Some(MemberSelection::InherentMethod { symbol }) => {
                    let k = if let Some(instance) = self.key.reference(self.mir, target) {
                        *self
                            .plan
                            .instances
                            .get(&instance)
                            .ok_or("WasmGC: missing sealed inherent method instance")?
                    } else {
                        *self
                            .plan
                            .globals
                            .get(&symbol)
                            .ok_or("WasmGC: missing sealed inherent method global")?
                    };
                    return k.result_type(self.mir);
                }
                Some(MemberSelection::TraitMethod { implementation, .. }) => {
                    let instance = self
                        .key
                        .instance
                        .and_then(|id| self.mir.generic_instances[id.index()].implementation(target))
                        .or(self.mir.implementation_instances[target.index()]);
                    let key = instance
                        .and_then(|inst| self.plan.instances.get(&inst))
                        .or_else(|| implementation.and_then(|sym| self.plan.globals.get(&sym)))
                        .copied()
                        .ok_or("WasmGC: trait method has no sealed implementation")?;
                    let owner = key.ty(self.mir, key.node)?;
                    let name_node = child(self.mir, target, Role::Name)?;
                    let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                        return Err("WasmGC: trait method name missing".into());
                    };
                    let lay = &self.types.layouts[owner.index()];
                    let idx = lay
                        .field_names
                        .iter()
                        .position(|f| f == name)
                        .ok_or("WasmGC: sealed impl method missing")?;
                    return Ok(lay.field_types[idx]);
                }
                _ => {}
            }
        }
        let callee_node = child(self.mir, call_node, Role::Callee)?;
        self.ty(callee_node)
    }

    pub fn call_arguments(&self, node: HirId) -> Result<Vec<HirId>, String> {
        let callee_ty = self.callee_full_fn_ty(node)?;
        if self.mir.types[callee_ty.index()].constructor != T::Function {
            return Err("WasmGC: call target does not have Function type".into());
        }
        let mut arguments: Vec<_> = Vec::new();
        if let Some((_, receiver)) = unwrap_method_call(self.mir, node) {
            arguments.push(receiver);
        }
        arguments.extend(
            self.mir.hir[node.index()]
                .children
                .iter()
                .filter(|edge| edge.role == Role::Argument)
                .map(|edge| edge.node),
        );
        let signature = &self.mir.types[callee_ty.index()].arguments;
        if signature.len() != arguments.len() + 1 {
            return Err("WasmGC: call arity mismatch".into());
        }
        Ok(arguments)
    }

    pub fn call_values(&mut self, node: HirId, callee: u32, values: &[u32]) -> Result<u32, String> {
        let callee_ty = self.callee_full_fn_ty(node)?;
        let args_types = &self.mir.types[callee_ty.index()].arguments;
        let arg_nodes = self.call_arguments(node)?;
        let mut adapted = Vec::with_capacity(values.len());
        for (i, &v) in values.iter().enumerate() {
            let arg_node = arg_nodes[i];
            adapted.push(self.adapt(arg_node, self.effective_ty(arg_node)?, args_types[i], v)?);
        }
        let out = self.invoke_closure(node, callee, &adapted, callee_ty)?;
        self.adapt(node, self.ty(node)?, self.effective_ty(node)?, out)
    }

    pub fn expression(&mut self, node: HirId) -> Result<u32, String> {
        enum Pending {
            BlockResult(HirId, HirId),
            RaiseMessage(HirId, BlameAction),
            RaiseSubject(HirId, BlameAction, u32, Vec<HirId>, Vec<u32>),
            MatchInput(HirId),
            MatchArm(HirId, u32, u32, Vec<HirId>, usize),
            CallCallee(HirId, Vec<HirId>),
            CallArgument(HirId, u32, Vec<HirId>, Vec<u32>),
            Debug(HirId),
            LetElse(HirId, u32),
            Index(HirId),
            Propagate(HirId),
            Field(HirId),
            Projection(HirId, usize),
            FieldProjection(HirId),
            StructUpdate(HirId),
            Ascription(HirId),
            IfLet(HirId, u32),
            Binary(HirId, B),
            Unary(HirId, U),
            If(HirId, u32),
        }

        let mut pending = Vec::new();
        let mut current = node;
        'evaluate: loop {
            let mut prepared = None;
            loop {
                match self.mir.hir[current.index()].kind {
                    HirKind::Raise(action) => {
                        pending.push(Pending::RaiseMessage(current, action));
                        current = child(self.mir, current, Role::Value)?;
                    }
                    HirKind::Panic => {
                        pending.push(Pending::RaiseMessage(current, BlameAction::Fail));
                        current = child(self.mir, current, Role::Value)?;
                    }
                    HirKind::Debug { .. } => {
                        pending.push(Pending::Debug(current));
                        current = child(self.mir, current, Role::Value)?;
                    }
                    HirKind::Match => {
                        pending.push(Pending::MatchInput(current));
                        current = child(self.mir, current, Role::Value)?;
                    }
                    HirKind::LetElse => {
                        let res = self.let_start(current)?;
                        pending.push(Pending::LetElse(current, res));
                        current = child(self.mir, current, Role::Body)?;
                    }
                    HirKind::Index => {
                        pending.push(Pending::Index(current));
                        current = child(self.mir, current, Role::Receiver)?;
                    }
                    HirKind::Propagate => {
                        pending.push(Pending::Propagate(current));
                        current = child(self.mir, current, Role::Operand)?;
                    }
                    HirKind::Field | HirKind::MethodTarget => {
                        if enum_selection(self.mir, current).is_some() {
                            break;
                        }
                        if let Some(val) = self.field_start(current)? {
                            prepared = Some(val);
                            break;
                        }
                        pending.push(Pending::Field(current));
                        current = child(self.mir, current, Role::Receiver)?;
                    }
                    HirKind::TupleProjection(idx) => {
                        if let Some(v) = self.try_emit_fused_pair_proj(current, idx)? { prepared = Some(v); break; }
                        if let Ok(recv) = child(self.mir, current, Role::Receiver)
                            && let Some(v) = self.try_emit_sroa_field_boxed(current, recv, "", Some(idx))?
                        {
                            prepared = Some(v);
                            break;
                        }
                        pending.push(Pending::Projection(current, idx));
                        current = child(self.mir, current, Role::Receiver)?;
                    }
                    HirKind::FieldProjection => {
                        let recv = child(self.mir, current, Role::Receiver)?;
                        if matches!(
                            self.mir.types[self.effective_ty(recv)?.index()].constructor,
                            T::Record(_)
                        ) {
                            break;
                        }
                        pending.push(Pending::FieldProjection(current));
                        current = recv;
                    }
                    HirKind::Binary(B::StructUpdate) => {
                        pending.push(Pending::StructUpdate(current));
                        current = child(self.mir, current, Role::Left)?;
                    }
                    HirKind::Call => {
                        if let Some(v) = self.try_emit_special_call(current)? { prepared = Some(v); break; }
                        let arguments = self.call_arguments(current)?;
                        pending.push(Pending::CallCallee(current, arguments));
                        current = child(self.mir, current, Role::Callee)?;
                    }
                    HirKind::TypeAscription => {
                        pending.push(Pending::Ascription(current));
                        current = child(self.mir, current, Role::Value)?;
                    }
                    HirKind::IfLet => {
                        let res = self.if_let_start(current)?;
                        pending.push(Pending::IfLet(current, res));
                        current = child(self.mir, current, Role::Else)?;
                    }
                    HirKind::Binary(op) if op != B::StructUpdate => {
                        if let Some(v) = self.try_emit_unboxed_binary(current, op)? { prepared = Some(v); break; }
                        pending.push(Pending::Binary(current, op));
                        current = child(self.mir, current, Role::Left)?;
                    }
                    HirKind::Block => {
                        self.block_bindings(current)?;
                        let res_node = child(self.mir, current, Role::Result)?;
                        pending.push(Pending::BlockResult(current, res_node));
                        current = res_node;
                    }
                    HirKind::Unary(op) => {
                        pending.push(Pending::Unary(current, op));
                        current = child(self.mir, current, Role::Operand)?;
                    }
                    HirKind::If => {
                        let res = self.emit_if_start(current)?;
                        pending.push(Pending::If(current, res));
                        current = child(self.mir, current, Role::Else)?;
                    }
                    _ => break,
                }
            }

            let mut value = match prepared {
                Some(v) => self.adjust_value(current, v)?,
                None => {
                    let v = self.raw_expression(current)?;
                    self.adjust_value(current, v)?
                }
            };

            while let Some(frame) = pending.pop() {
                let node = match frame {
                    Pending::RaiseMessage(node, action) => {
                        let subjects: Vec<_> = self.mir.hir[node.index()]
                            .children
                            .iter()
                            .filter(|e| e.role == Role::Subject)
                            .map(|e| e.node)
                            .collect();
                        if let Some(&subj) = subjects.first() {
                            pending.push(Pending::RaiseSubject(
                                node,
                                action,
                                value,
                                subjects,
                                Vec::new(),
                            ));
                            current = subj;
                            continue 'evaluate;
                        }
                        value = self.raise_values(node, action, value, &[])?;
                        node
                    }
                    Pending::RaiseSubject(node, action, msg, subjects, mut values) => {
                        values.push(value);
                        if let Some(&subj) = subjects.get(values.len()) {
                            pending.push(Pending::RaiseSubject(
                                node, action, msg, subjects, values,
                            ));
                            current = subj;
                            continue 'evaluate;
                        }
                        value = self.raise_values(node, action, msg, &values)?;
                        node
                    }
                    Pending::MatchInput(node) => {
                        let arms: Vec<_> = self.mir.hir[node.index()]
                            .children
                            .iter()
                            .filter(|e| e.role == Role::Arm)
                            .map(|e| e.node)
                            .collect();
                        let res = self.match_start(self.effective_ty(node)?)?;
                        if let Some(&arm) = arms.first() {
                            current = self.match_arm_start(arm, value)?;
                            pending.push(Pending::MatchArm(node, res, value, arms, 0));
                            continue 'evaluate;
                        }
                        self.match_finish(node)?;
                        value = res;
                        node
                    }
                    Pending::MatchArm(node, res, input, arms, idx) => {
                        self.match_arm_finish(node, arms[idx], res, value)?;
                        if let Some(&arm) = arms.get(idx + 1) {
                            current = self.match_arm_start(arm, input)?;
                            pending.push(Pending::MatchArm(node, res, input, arms, idx + 1));
                            continue 'evaluate;
                        }
                        self.match_finish(node)?;
                        value = res;
                        node
                    }
                    Pending::CallCallee(node, arguments) => {
                        if let Some(&arg) = arguments.first() {
                            pending.push(Pending::CallArgument(node, value, arguments, Vec::new()));
                            current = arg;
                            continue 'evaluate;
                        }
                        value = self.call_values(node, value, &[])?;
                        node
                    }
                    Pending::CallArgument(node, callee, arguments, mut values) => {
                        values.push(value);
                        if let Some(&arg) = arguments.get(values.len()) {
                            pending.push(Pending::CallArgument(node, callee, arguments, values));
                            current = arg;
                            continue 'evaluate;
                        }
                        value = self.call_values(node, callee, &values)?;
                        node
                    }
                    Pending::BlockResult(node, res_node) => {
                        value = self.adapt(
                            res_node,
                            self.effective_ty(res_node)?,
                            self.effective_ty(node)?,
                            value,
                        )?;
                        node
                    }
                    Pending::Debug(node) => {
                        value = self.debug_value(node, value)?;
                        node
                    }
                    Pending::LetElse(node, res) => {
                        let body = child(self.mir, node, Role::Body)?;
                        self.let_success(node, body, res, value)?;
                        let no = self.expression(child(self.mir, node, Role::Else)?)?;
                        value = self.if_let_finish(node, res, no)?;
                        node
                    }
                    Pending::Index(node) => {
                        value = self.index_receiver(node, value)?;
                        node
                    }
                    Pending::Propagate(node) => {
                        value = self.propagate_value(node, value)?;
                        node
                    }
                    Pending::Field(node) => {
                        value = self.field_value(node, value)?;
                        node
                    }
                    Pending::Projection(node, idx) => {
                        value = self.projection_value(node, idx, value)?;
                        node
                    }
                    Pending::FieldProjection(node) => {
                        value = self.field_projection_value(node, value)?;
                        node
                    }
                    Pending::StructUpdate(node) => {
                        value = self.struct_update_left(node, value)?;
                        node
                    }
                    Pending::Ascription(node) => {
                        let inner = child(self.mir, node, Role::Value)?;
                        value = self.adapt(
                            node,
                            self.effective_ty(inner)?,
                            self.effective_ty(node)?,
                            value,
                        )?;
                        node
                    }
                    Pending::IfLet(node, res) => {
                        value = self.if_let_finish(node, res, value)?;
                        node
                    }
                    Pending::Binary(node, op) => {
                        value = self.binary_left(node, op, value)?;
                        node
                    }
                    Pending::Unary(node, op) => {
                        value = self.unary_value(node, op, value)?;
                        node
                    }
                    Pending::If(node, res) => {
                        let else_node = child(self.mir, node, Role::Else)?;
                        let adapted = self.adapt(
                            else_node,
                            self.effective_ty(else_node)?,
                            self.effective_ty(node)?,
                            value,
                        )?;
                        self.push_local_raw(adapted);
                        self.extend([I::LocalSet(res), I::Else]);
                        let then_node = child(self.mir, node, Role::Then)?;
                        let yes = self.expression(then_node)?;
                        let yes = self.adapt(
                            then_node,
                            self.effective_ty(then_node)?,
                            self.effective_ty(node)?,
                            yes,
                        )?;
                        self.push_local_raw(yes);
                        self.extend([I::LocalSet(res), I::End]);
                        value = res;
                        node
                    }
                };
                value = self.adjust_value(node, value)?;
            }
            return Ok(value);
        }
    }

    fn adjust_value(&mut self, node: HirId, value: u32) -> Result<u32, String> {
        if self.mir.value_adjustments[node.index()].is_some() {
            let target = self.effective_ty(node)?;
            self.construction_check(node, target, PropertySite::Type, value, false)?;
        }
        Ok(value)
    }

    fn selected_local_instances(&self, symbol: SymbolId) -> Vec<GenericInstanceId> {
        let mut selected = BTreeSet::new();
        let mut nodes = vec![self.key.node];
        while let Some(n) = nodes.pop() {
            if let Some(id) = self.key.reference(self.mir, n) {
                selected.insert(id);
            }
            nodes.extend(self.mir.hir[n.index()].children.iter().map(|e| e.node));
        }
        let mut pending: Vec<_> = selected.iter().copied().collect();
        while let Some(id) = pending.pop() {
            for &(_, next) in &self.mir.generic_instances[id.index()].references {
                if selected.insert(next) {
                    pending.push(next);
                }
            }
        }
        selected
            .into_iter()
            .filter(|id| {
                self.plan.local_instances.contains(id)
                    && self.mir.generic_instances[id.index()].symbol == symbol
            })
            .collect()
    }

    pub(crate) fn block_bindings(&mut self, node: HirId) -> Result<(), String> {
        for edge in &self.mir.hir[node.index()].children {
            if edge.role != Role::Binding {
                continue;
            }
            let Some(sym) = self.mir.hir_symbols[edge.node.index()] else {
                continue;
            };
            if !self.mir.symbol_generics[sym.index()].is_empty() {
                for id in self.selected_local_instances(sym) {
                    if !self.local_instances.contains_key(&id) {
                        let ty = Key { instance: Some(id), ..self.key }.ty(self.mir, edge.node)?;
                        let shell = if self.mir.types[ty.index()].constructor == T::Function {
                            self.reserve_closure_shell(edge.node, ty)?
                        } else {
                            self.local_val(ty)
                        };
                        self.local_instances.insert(id, shell);
                    }
                }
            } else if match &self.mir.hir[edge.node.index()].kind {
                HirKind::Binding { kind: BindingKind::Decl, .. } => true,
                HirKind::Binding { kind: BindingKind::Def, .. } => {
                    child(self.mir, edge.node, Role::Value).is_ok_and(|rhs| {
                        matches!(self.mir.hir[rhs.index()].kind, HirKind::Closure)
                    })
                }
                _ => false,
            } && self.mir.types[self.effective_ty(edge.node)?.index()].constructor == T::Function
            {
                let shell = self.reserve_closure_shell(edge.node, self.effective_ty(edge.node)?)?;
                self.bindings.insert(sym, shell);
            }
        }

        let block_bindings_list: Vec<HirId> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Binding)
            .map(|e| e.node)
            .collect();
        let block_result_node = child(self.mir, node, Role::Result).ok();
        let mut added_fbip: Vec<SymbolId> = Vec::new();
        for (bi, &b_node) in block_bindings_list.iter().enumerate() {
            if matches!(
                self.mir.hir[b_node.index()].kind,
                HirKind::Binding {
                    kind: BindingKind::Type | BindingKind::Trait,
                    ..
                }
            ) {
                continue;
            }
            if let Some(sym) = self.mir.hir_symbols[b_node.index()]
                && !self.mir.symbol_generics[sym.index()].is_empty()
            {
                if matches!(
                    self.mir.hir[b_node.index()].kind,
                    HirKind::Binding { kind: BindingKind::Decl, .. }
                ) {
                    continue;
                }
                let body = child(self.mir, b_node, Role::Value)?;
                let instances = self.selected_local_instances(sym);
                let prev = self.key;
                for inst in instances {
                    self.key.instance = Some(inst);
                    let val_res = self.expression(body);
                    let ty_res = self.key.ty(self.mir, b_node);
                    self.key = prev;
                    let val = val_res?;
                    let ty = ty_res?;
                    let target = *self
                        .local_instances
                        .get(&inst)
                        .ok_or("WasmGC: local instance not reserved")?;
                    if self.mir.types[ty.index()].constructor == T::Function {
                        self.copy_closure_into_shell(ty, target, val)?;
                    } else {
                        self.push_local_raw(val);
                        self.emit(I::LocalSet(target));
                    }
                }
                continue;
            }
            self.expression(b_node)?;
            if let HirKind::Binding { kind: BindingKind::Let, .. } = self.mir.hir[b_node.index()].kind
                && let Some(sym) = self.mir.hir_symbols[b_node.index()]
                && self.mir.value_adjustments[b_node.index()].is_none()
                && let Ok(rhs) = child(self.mir, b_node, Role::Value)
                && let Ok(b_ty) = self.effective_ty(b_node)
                && let lay = &self.types.layouts[b_ty.index()]
                && lay.variant_types.is_empty()
                && lay.wasm_type.is_some_and(|w| w >= crate::types::REC_BASE)
                && !crate::emit_tco::has_construction_checks(self.plan, self.mir, b_ty)
                && crate::emit_tco::is_fresh_struct_expr(self.mir, self.types, rhs, b_ty)
            {
                let mut rest: Vec<HirId> = block_bindings_list[bi + 1..].to_vec();
                if let Some(rn) = block_result_node {
                    rest.push(rn);
                }
                if crate::emit_tco::is_unique_fbip_let(self.mir, sym, &rest) {
                    self.fbip_unique_structs.insert(sym);
                    added_fbip.push(sym);
                }
            }
        }
        // Note: any consumed symbols were already removed in `struct_update_left`.
        let _ = added_fbip;
        Ok(())
    }

    fn raw_expression(&mut self, node: HirId) -> Result<u32, String> {
        if let Some(MemberSelection::Boolean(v)) = enum_selection(self.mir, node) {
            return self.scalar_bool(node, v);
        }
        if let Some(sel @ (MemberSelection::EnumVariant { .. } | MemberSelection::NewtypeConstructor)) =
            enum_selection(self.mir, node)
        {
            if self.mir.types[self.ty(node)?.index()].constructor == T::Function {
                let key = Key {
                    node,
                    instance: self.key.instance,
                    callable: true,
                    special: Special::Normal,
                };
                return self.function_value(node, key, self.ty(node)?, &[]);
            }
            if let MemberSelection::EnumVariant { index } = sel {
                return self.enum_value_checked(node, self.effective_ty(node)?, index, None);
            }
        }
        match &self.mir.hir[node.index()].kind {
            HirKind::TypeMetadata => {
                let ty = self.ty(node)?;
                let shape = &self.mir.types[ty.index()];
                if shape.constructor != T::TypeOf || shape.arguments.len() != 1 {
                    return Err("WasmGC: TypeMetadata lacks sealed TypeOf".into());
                }
                self.scalar_meta(node, shape.arguments[0].index() as u32)
            }
            HirKind::Binding { kind: BindingKind::Native, .. } => {
                let key = Key {
                    node,
                    instance: self.key.instance,
                    callable: true,
                    special: Special::Normal,
                };
                self.function_value(node, key, self.ty(node)?, &[])
            }
            HirKind::Int(v) => self.scalar_int(node, *v),
            HirKind::Float(v) => self.scalar_float(node, *v),
            HirKind::String(s) => self.emit_string_lit(node, s.as_bytes()),
            HirKind::InterpolatedString => self.interpolate(node),
            HirKind::Bytes(b) => self.emit_bytes_lit(node, b),
            HirKind::Quote => self.emit_quote_expression(node),
            HirKind::Array => self.array_expression(node),
            HirKind::Dict => {
                if self.mir.types[self.effective_ty(node)?.index()].constructor == T::Dict {
                    self.dictionary(node)
                } else {
                    self.record(node)
                }
            }
            HirKind::FieldProjection => self.field_projection(node),
            HirKind::Tuple => self.tuple_expression(node),
            HirKind::Binding { kind: BindingKind::Def, .. }
                if crate::plan::abi_import_spec(self.mir, node).is_some() =>
            {
                let key = Key {
                    node,
                    instance: self.key.instance,
                    callable: true,
                    special: Special::Normal,
                };
                self.function_value(node, key, self.ty(node)?, &[])
            }
            HirKind::Binding { kind: BindingKind::Def, .. }
                if self.mir.hir_symbols[node.index()]
                    .is_some_and(|sym| self.mir.static_values.contains_key(&sym)) =>
            {
                let sym = self.mir.hir_symbols[node.index()].unwrap();
                let static_val = &self.mir.static_values[&sym];
                let node_ty = self.effective_ty(node)?;
                let result = self.emit_static_binding_value(node, node_ty, static_val)?;
                self.bindings.insert(sym, result);
                Ok(result)
            }
            HirKind::Binding { kind, .. } => {
                if *kind == BindingKind::Decl
                    && self.mir.modules[self.mir.hir[node.index()].module.index()].kind
                        == ModuleKind::Data
                {
                    self.emit_fail_code(node, ERROR_DATA)?;
                    return Ok(self.local_val(self.effective_ty(node)?));
                }
                if *kind == BindingKind::Decl {
                    let sym = self.mir.hir_symbols[node.index()]
                        .ok_or("WasmGC: local decl missing symbol")?;
                    return self
                        .bindings
                        .get(&sym)
                        .copied()
                        .ok_or_else(|| format!("WasmGC: decl {sym:?} missing reserved binding"));
                }
                if !matches!(kind, BindingKind::Let | BindingKind::Def | BindingKind::Impl) {
                    return Err(format!("WasmGC: unsupported binding {kind:?}"));
                }
                let rhs = child(self.mir, node, Role::Value)?;
                let raw_result = self.expression(rhs)?;
                let result = self.adapt(rhs, self.effective_ty(rhs)?, self.effective_ty(node)?, raw_result)?;
                let node_ty = self.effective_ty(node)?;
                if self.mir.types[node_ty.index()].constructor == T::Function {
                    self.check_closure_initialized(node, node_ty, result)?;
                }
                if let Some(sym) = self.mir.hir_symbols[node.index()] {
                    if let Some(&reserved) = self.bindings.get(&sym)
                        && self.mir.types[node_ty.index()].constructor == T::Function
                    {
                        self.copy_closure_into_shell(node_ty, reserved, result)?;
                        return Ok(reserved);
                    }
                    self.bindings.insert(sym, result);
                }
                Ok(result)
            }
            HirKind::Variable(_) | HirKind::TypeApply => {
                if let Some(v) = self.try_read_unboxed_var(node)? { return Ok(v); }
                if let Some(v) = self.try_read_sroa_var(node)? { return Ok(v); }
                let (actual_ty, raw) = if let Some(instance) = self.key.reference(self.mir, node) {
                    if let Some(&v) = self.local_instances.get(&instance) {
                        (self.mir.generic_instances[instance.index()].signature, v)
                    } else if self.plan.local_instances.contains(&instance) {
                        return Err(format!("WasmGC: local instance {instance:?} unavailable"));
                    } else {
                        let k = *self
                            .plan
                            .instances
                            .get(&instance)
                            .ok_or("WasmGC: missing sealed instance")?;
                        (k.result_type(self.mir)?, self.call_demand(k)?)
                    }
                } else if matches!(self.mir.hir[node.index()].kind, HirKind::TypeApply) {
                    let callee = child(self.mir, node, Role::Callee)?;
                    (self.effective_ty(callee)?, self.expression(callee)?)
                } else {
                    let sym = symbol(self.mir, node)?;
                    if let Some(&local) = self.bindings.get(&sym) {
                        let decl_ty = self.mir.symbols[sym.index()]
                            .declarations
                            .last()
                            .and_then(|&d| self.key.effective_ty(self.mir, d).ok())
                            .unwrap_or(self.ty(node)?);
                        (decl_ty, local)
                    } else {
                        let k = *self.plan.globals.get(&sym).ok_or_else(|| {
                            format!(
                                "WasmGC: capture {} ({sym:?}) missing in {:?}",
                                self.mir.symbols[sym.index()].name, self.key
                            )
                        })?;
                        (k.result_type(self.mir)?, self.call_demand(k)?)
                    }
                };
                self.adapt(node, actual_ty, self.effective_ty(node)?, raw)
            }
            HirKind::Return => {
                let v_node = child(self.mir, node, Role::Value)?;
                let val = self.expression(v_node)?;
                let ret_ty = self.key.result_type(self.mir)?;
                let val = self.adapt(v_node, self.effective_ty(v_node)?, ret_ty, val)?;
                self.dec_call_depth();
                self.push_local(val);
                self.emit(I::Return);
                Ok(val)
            }
            HirKind::Closure => self.closure(node),
            other => Err(format!(
                "WasmGC: unsupported expression {other:?} at {:?}",
                self.mir.hir[node.index()].location
            )),
        }
    }

    pub fn tuple_expression(&mut self, node: HirId) -> Result<u32, String> {
        let ty = self.effective_ty(node)?;
        let ftypes = self.types.layouts[ty.index()].field_types.clone();
        let items: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Item)
            .map(|e| e.node)
            .collect();
        let mut vals = Vec::with_capacity(ftypes.len());
        for item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::Spread) {
                let op = child(self.mir, item, Role::Operand)?;
                let sv = self.expression(op)?;
                let st = self.effective_ty(op)?;
                let s_ftypes = self.types.layouts[st.index()].field_types.clone();
                if s_ftypes.is_empty() {
                    continue;
                }
                let st_w = self
                    .types
                    .wasm_type(st)
                    .ok_or("WasmGC: spread tuple lacks struct type")?;
                for (fi, &s_elem_ty) in s_ftypes.iter().enumerate() {
                    let ev = self.local_val(s_elem_ty);
                    self.push_local(sv);
                    self.extend([
                        I::StructGet {
                            struct_type_index: st_w,
                            field_index: fi as u32 + 1,
                        },
                        I::LocalSet(ev),
                    ]);
                    let idx = vals.len();
                    let target_ty = *ftypes
                        .get(idx)
                        .ok_or("WasmGC: tuple arity mismatch")?;
                    vals.push(self.adapt(item, s_elem_ty, target_ty, ev)?);
                }
            } else {
                let v = self.expression(item)?;
                let idx = vals.len();
                let target_ty = *ftypes
                    .get(idx)
                    .ok_or("WasmGC: tuple arity mismatch")?;
                vals.push(self.adapt(item, self.effective_ty(item)?, target_ty, v)?);
            }
        }
        if ftypes.is_empty() && vals.is_empty() {
            if self.mir.types[ty.index()].constructor == T::Tuple {
                return self.scalar_unit(node);
            }
            self.emit(I::Unreachable);
            return Ok(self.local_val(ty));
        }
        if vals.len() != ftypes.len() {
            return Err("WasmGC: tuple arity mismatch".into());
        }
        self.build_struct_from_locals(node, ty, &vals)
    }

    pub fn projection_value(
        &mut self,
        node: HirId,
        index: usize,
        receiver: u32,
    ) -> Result<u32, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv_ty = self.effective_ty(recv_node)?;
        let recv_wasm = self
            .types
            .wasm_type(recv_ty)
            .ok_or("WasmGC: projection receiver lacks struct type")?;
        let field_ty = *self.types.layouts[recv_ty.index()]
            .field_types
            .get(index)
            .ok_or("WasmGC: projection index out of range")?;
        let val = self.local_val(field_ty);
        self.push_local(receiver);
        self.extend([
            I::StructGet {
                struct_type_index: recv_wasm,
                field_index: index as u32 + 1,
            },
            I::LocalSet(val),
        ]);
        self.adapt(node, field_ty, self.effective_ty(node)?, val)
    }

    pub fn field_start(&mut self, node: HirId) -> Result<Option<u32>, String> {
        let Some((actual_ty, val)) = self.field_start_raw(node)? else {
            return Ok(None);
        };
        if matches!(
            self.mir.member_selections[node.index()],
            Some(MemberSelection::InherentMethod { .. } | MemberSelection::TraitMethod { .. })
        ) {
            return Ok(Some(val));
        }
        self.adapt(node, actual_ty, self.effective_ty(node)?, val)
            .map(Some)
    }

    fn field_start_raw(&mut self, node: HirId) -> Result<Option<(TypeId, u32)>, String> {
        if let Some(
            MemberSelection::InherentMethod { symbol } | MemberSelection::InherentAssoc { symbol },
        ) = self.mir.member_selections[node.index()]
        {
            let k = if let Some(instance) = self.key.reference(self.mir, node) {
                *self
                    .plan
                    .instances
                    .get(&instance)
                    .ok_or("WasmGC: missing sealed inherent member instance")?
            } else {
                *self
                    .plan
                    .globals
                    .get(&symbol)
                    .ok_or("WasmGC: missing sealed inherent member global")?
            };
            return Ok(Some((k.result_type(self.mir)?, self.call_demand(k)?)));
        }
        if let Some(sel @ (MemberSelection::TraitMember { implementation, .. } | MemberSelection::TraitMethod { implementation, .. })) =
            self.mir.member_selections[node.index()]
        {
            let is_method = matches!(sel, MemberSelection::TraitMethod { .. });
            let instance = self
                .key
                .instance
                .and_then(|id| self.mir.generic_instances[id.index()].implementation(node))
                .or(self.mir.implementation_instances[node.index()]);
            let key = instance
                .and_then(|inst| self.plan.instances.get(&inst))
                .or_else(|| implementation.and_then(|sym| self.plan.globals.get(&sym)))
                .copied()
                .ok_or("WasmGC: trait member has no sealed implementation")?;
            let owner = key.ty(self.mir, key.node)?;
            let name_node = child(self.mir, node, Role::Name)?;
            let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                return Err("WasmGC: trait member name missing".into());
            };
            let lay = &self.types.layouts[owner.index()];
            let idx = lay
                .field_names
                .iter()
                .position(|f| f == name)
                .ok_or("WasmGC: sealed impl member missing")?;
            let field_ty = lay.field_types[idx];
            if !is_method && field_ty != self.ty(node)? {
                return Err("WasmGC: impl member type differs from selection".into());
            }
            let owner_wasm = self.types.wasm_type(owner).ok_or("WasmGC: impl lacks wasm_type")?;
            let record = self.call_demand(key)?;
            let val = self.local_val(field_ty);
            self.push_local(record);
            self.extend([
                I::StructGet { struct_type_index: owner_wasm, field_index: idx as u32 + 1 },
                I::LocalSet(val),
            ]);
            return Ok(Some((field_ty, val)));
        }
        if let Some(instance) = self.key.reference(self.mir, node) {
            let k = *self.plan.instances.get(&instance).ok_or("WasmGC: missing sealed member instance")?;
            return Ok(Some((k.result_type(self.mir)?, self.call_demand(k)?)));
        }
        if let Some(slot) = self.mir.hir[node.index()].resolution
            && let telora_core::mir::ResolveState::Bound(sym) = self.mir.resolve_slots[slot.index()]
            && let Some(&k) = self.plan.globals.get(&sym)
        {
            return Ok(Some((k.result_type(self.mir)?, self.call_demand(k)?)));
        }
        if let (Ok(recv), Ok(name_node)) = (child(self.mir, node, Role::Receiver), child(self.mir, node, Role::Name))
            && let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind
            && let Some(v) = self.try_emit_sroa_field_boxed(node, recv, name, None)?
        {
            return Ok(Some((self.effective_ty(node)?, v)));
        }
        Ok(None)
    }

    pub fn field_value(&mut self, node: HirId, receiver: u32) -> Result<u32, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let ty = self.effective_ty(recv_node)?;
        let name_node = child(self.mir, node, Role::Name)?;
        let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
            return Err("WasmGC: missing field name".into());
        };
        if self.mir.types[ty.index()].constructor == T::Dict {
            return self.dictionary_field(node, name, receiver);
        }
        let idx = self.types.layouts[ty.index()]
            .field_names
            .iter()
            .position(|f| f == name)
            .ok_or("WasmGC: field is not in sealed layout")?;
        self.projection_value(node, idx, receiver)
    }

    fn record_inputs(
        &mut self,
        node: HirId,
        depth: usize,
    ) -> Result<BTreeMap<String, (HirId, TypeId, u32)>, String> {
        if depth > 512 {
            return Err("WasmGC: record nesting limit".into());
        }
        if matches!(self.mir.types[self.effective_ty(node)?.index()].constructor, T::Record(_)) {
            return match self.mir.hir[node.index()].kind {
                HirKind::Dict => self.literal_fields(node, depth + 1),
                HirKind::FieldProjection => self.projected_fields(node, depth + 1),
                _ => Err("WasmGC: record evidence is not a runtime value".into()),
            };
        }
        let value = self.expression(node)?;
        self.record_value(node, value)
    }

    fn record_value(
        &mut self,
        node: HirId,
        value: u32,
    ) -> Result<BTreeMap<String, (HirId, TypeId, u32)>, String> {
        let ty = self.effective_ty(node)?;
        let w_idx = self
            .types
            .wasm_type(ty)
            .ok_or("WasmGC: record source has no struct type")?;
        let members: Vec<_> = self.types.layouts[ty.index()]
            .field_names
            .iter()
            .cloned()
            .zip(self.types.layouts[ty.index()].field_types.iter().copied())
            .collect();
        let mut fields = BTreeMap::new();
        for (i, (name, fty)) in members.into_iter().enumerate() {
            let local_v = self.local_val(fty);
            self.push_local(value);
            self.extend([
                I::StructGet { struct_type_index: w_idx, field_index: i as u32 + 1 },
                I::LocalSet(local_v),
            ]);
            fields.insert(name, (node, fty, local_v));
        }
        Ok(fields)
    }

    fn literal_fields(
        &mut self,
        node: HirId,
        depth: usize,
    ) -> Result<BTreeMap<String, (HirId, TypeId, u32)>, String> {
        let contribs: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Field)
            .map(|e| e.node)
            .collect();
        let mut fields = BTreeMap::new();
        for field in contribs {
            let item = child(self.mir, field, Role::Value)?;
            if let Ok(name_node) = child(self.mir, field, Role::Name) {
                let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                    return Err("WasmGC: record field name missing".into());
                };
                let name = name.clone();
                let val = self.expression(item)?;
                fields.insert(name, (item, self.effective_ty(item)?, val));
            } else {
                fields.extend(self.record_inputs(child(self.mir, item, Role::Operand)?, depth + 1)?);
            }
        }
        Ok(fields)
    }

    fn projected_fields(
        &mut self,
        node: HirId,
        depth: usize,
    ) -> Result<BTreeMap<String, (HirId, TypeId, u32)>, String> {
        let recv = child(self.mir, node, Role::Receiver)?;
        let src = self.record_inputs(recv, depth + 1)?;
        self.select_fields(node, src)
    }

    fn select_fields(
        &self,
        node: HirId,
        source: BTreeMap<String, (HirId, TypeId, u32)>,
    ) -> Result<BTreeMap<String, (HirId, TypeId, u32)>, String> {
        let names: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Name)
            .map(|e| e.node)
            .collect();
        let targets: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Target)
            .map(|e| e.node)
            .collect();
        if names.len() != targets.len() {
            return Err("WasmGC: projection source/target arity mismatch".into());
        }
        let mut out = BTreeMap::new();
        for (name_node, target_node) in names.into_iter().zip(targets) {
            let (HirKind::Name(name), HirKind::Name(target)) = (
                &self.mir.hir[name_node.index()].kind,
                &self.mir.hir[target_node.index()].kind,
            ) else {
                return Err("WasmGC: projection names missing".into());
            };
            out.insert(
                target.clone(),
                *source.get(name).ok_or("WasmGC: projection field not sealed")?,
            );
        }
        Ok(out)
    }

    fn finish_record(
        &mut self,
        node: HirId,
        mut fields: BTreeMap<String, (HirId, TypeId, u32)>,
    ) -> Result<u32, String> {
        let ty = self.effective_ty(node)?;
        let members: Vec<_> = self.types.layouts[ty.index()]
            .field_names
            .iter()
            .cloned()
            .zip(self.types.layouts[ty.index()].field_types.iter().copied())
            .collect();
        if members.len() != fields.len() {
            return Err("WasmGC: record contributions mismatch sealed layout".into());
        }
        let mut values = Vec::with_capacity(members.len());
        for (name, target) in members {
            let (src_node, actual, val) =
                fields.remove(&name).ok_or("WasmGC: sealed record field missing")?;
            values.push(self.adapt(src_node, actual, target, val)?);
        }
        let result = self.build_struct_from_locals(node, ty, &values)?;
        if self.mir.value_adjustments[node.index()].is_none() {
            self.construction_check(node, ty, PropertySite::Type, result, false)?;
        }
        Ok(result)
    }

    pub fn record(&mut self, node: HirId) -> Result<u32, String> {
        let fields = self.literal_fields(node, 0)?;
        self.finish_record(node, fields)
    }

    pub fn field_projection(&mut self, node: HirId) -> Result<u32, String> {
        let fields = self.projected_fields(node, 0)?;
        self.finish_record(node, fields)
    }

    pub fn field_projection_value(&mut self, node: HirId, value: u32) -> Result<u32, String> {
        let recv = child(self.mir, node, Role::Receiver)?;
        let src = self.record_value(recv, value)?;
        let fields = self.select_fields(node, src)?;
        self.finish_record(node, fields)
    }

    pub fn struct_update_left(&mut self, node: HirId, value: u32) -> Result<u32, String> {
        let left = child(self.mir, node, Role::Left)?;
        let right = child(self.mir, node, Role::Right)?;
        let owner_ty = self.effective_ty(node)?;
        if self.effective_ty(left)? != owner_ty {
            return Err("WasmGC: struct update changed owner identity".into());
        }
        // Local FBIP: mutate freshly allocated or uniquely owned structs in-place via StructSet.
        let is_unique_left = if matches!(self.mir.hir[left.index()].kind, HirKind::Variable(_))
            && self.key.reference(self.mir, left).is_none()
            && let Ok(sym) = symbol(self.mir, left)
        {
            self.fbip_unique_structs.remove(&sym)
                || self
                    .self_tco
                    .as_ref()
                    .is_some_and(|ctx| ctx.sroa_by_sym.contains_key(&sym))
        } else {
            crate::emit_tco::is_fresh_struct_expr(self.mir, self.types, left, owner_ty)
        };
        if is_unique_left
            && self.mir.value_adjustments[node.index()].is_none()
            && !crate::emit_tco::has_construction_checks(self.plan, self.mir, owner_ty)
            && let Some(patches) = crate::emit_tco::plain_dict_fields(self.mir, right)
            && let Some(w_idx) = self.types.wasm_type(owner_ty)
            && w_idx >= crate::types::REC_BASE
        {
            let lay = self.types.layouts[owner_ty.index()].clone();
            // Phase 1: evaluate all patched field values before mutating (safe for swaps!).
            let mut updates: Vec<(u32, u32)> = Vec::with_capacity(patches.len());
            for (fname, fexpr) in patches {
                let Some(fidx) = lay.field_names.iter().position(|n| n == &fname) else {
                    return Err("WasmGC: FBIP update field missing".into());
                };
                let fty = lay.field_types[fidx];
                let raw = self.expression(fexpr)?;
                let adapted = self.adapt(fexpr, self.effective_ty(fexpr)?, fty, raw)?;
                updates.push((fidx as u32 + 1, adapted));
            }
            // Phase 2: apply StructSet directly onto the owned struct.
            for (field_index, val) in updates {
                self.push_local(value);
                self.push_local(val);
                self.emit(I::StructSet {
                    struct_type_index: w_idx,
                    field_index,
                });
            }
            return Ok(value);
        }
        let mut fields = self.record_value(left, value)?;
        fields.extend(self.record_inputs(right, 0)?);
        self.finish_record(node, fields)
    }

    fn raise_values(
        &mut self,
        node: HirId,
        action: BlameAction,
        message: u32,
        subject_vals: &[u32],
    ) -> Result<u32, String> {
        let msg_node = child(self.mir, node, Role::Value)?;
        let msg_ty = self.ty(msg_node)?;
        let subj_nodes: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Subject)
            .map(|e| e.node)
            .collect();

        if self.mir.types[msg_ty.index()].constructor == T::String {
            if action == BlameAction::Warn && subject_vals.is_empty() {
                self.push_node_loc(node)?;
                self.push_str_slice(message);
                self.emit(I::Call(IMP_WARN));
                let out_ty = self.effective_ty(node)?;
                return if self.types.layouts[out_ty.index()].variant_types.is_empty() {
                    self.scalar_unit(node)
                } else {
                    self.enum_value(node, out_ty, 0, None)
                };
            }
            let create_blame = |this: &mut Self| -> Result<u32, String> {
                let id = this.local(ValType::I32);
                this.push_node_loc(node)?;
                this.push_str_slice(message);
                this.extend([I::Call(IMP_BLAME_NEW), I::LocalSet(id)]);
                for (&val, &s_node) in subject_vals.iter().zip(&subj_nodes) {
                    let s_ty = this.effective_ty(s_node)?;
                    this.emit(I::LocalGet(id));
                    this.push_struct_loc(s_node, val, s_ty)?;
                    this.emit(I::Call(IMP_BLAME_ADD_SUBJECT));
                }
                Ok(id)
            };
            match action {
                BlameAction::Build => {
                    let id = create_blame(self)?;
                    self.scalar_handle_from(node, id)
                }
                BlameAction::Warn => {
                    let id = create_blame(self)?;
                    self.push_node_loc(node)?;
                    self.extend([I::LocalGet(id), I::Call(IMP_BLAME_WARN)]);
                    let out_ty = self.effective_ty(node)?;
                    if self.types.layouts[out_ty.index()].variant_types.is_empty() {
                        self.scalar_unit(node)
                    } else {
                        self.enum_value(node, out_ty, 0, None)
                    }
                }
                BlameAction::Fail | BlameAction::Raise => {
                    if subject_vals.is_empty() {
                        self.push_node_loc(node)?;
                        self.push_str_slice(message);
                        self.emit(I::Call(IMP_FAIL));
                    } else {
                        let id = create_blame(self)?;
                        self.push_node_loc(node)?;
                        self.extend([I::LocalGet(id), I::Call(IMP_BLAME_RAISE)]);
                    }
                    self.return_failure()?;
                    Ok(self.local_val(self.effective_ty(node)?))
                }
            }
        } else if matches!(action, BlameAction::Warn | BlameAction::Raise)
            && self.mir.types[msg_ty.index()].constructor == T::Native(telora_core::mir::NativeTypeId::BLAME_ERROR)
        {
            let blame_id = self.local(ValType::I32);
            self.push_local(message);
            self.extend([
                I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                I::LocalSet(blame_id),
            ]);
            if action == BlameAction::Warn {
                self.push_node_loc(node)?;
                self.extend([I::LocalGet(blame_id), I::Call(IMP_BLAME_WARN)]);
                let out_ty = self.effective_ty(node)?;
                if self.types.layouts[out_ty.index()].variant_types.is_empty() {
                    self.scalar_unit(node)
                } else {
                    self.enum_value(node, out_ty, 0, None)
                }
            } else {
                self.push_node_loc(node)?;
                self.extend([I::LocalGet(blame_id), I::Call(IMP_BLAME_RAISE)]);
                self.return_failure()?;
                Ok(self.local_val(self.effective_ty(node)?))
            }
        } else {
            Err("WasmGC: raise/warn message does not match sealed contract".into())
        }
    }

    fn debug_value(&mut self, node: HirId, input: u32) -> Result<u32, String> {
        let (has_msg, msg_bytes, expr_bytes) = match &self.mir.hir[node.index()].kind {
            HirKind::Debug { message, expression } => (
                message.is_some(),
                message.as_deref().unwrap_or("").as_bytes().to_vec(),
                expression.as_bytes().to_vec(),
            ),
            _ => (false, Vec::new(), Vec::new()),
        };
        let ty = self.effective_ty(node)?;
        self.push_node_loc(node)?;
        self.emit_bytes_array(&msg_bytes);
        if has_msg {
            self.extend([I::I32Const(0), I::I32Const(msg_bytes.len() as i32)]);
        } else {
            self.extend([I::I32Const(-1), I::I32Const(0)]);
        }
        self.emit_bytes_array(&expr_bytes);
        self.extend([I::I32Const(0), I::I32Const(expr_bytes.len() as i32)]);
        self.push_local(input);
        self.emit(I::I32Const(ty.index() as i32));
        self.emit(I::Call(IMP_DEBUG_EMIT));
        Ok(input)
    }

    pub fn interpolate(&mut self, node: HirId) -> Result<u32, String> {
        let string_ty = self.ty(node)?;
        if self.mir.types[string_ty.index()].constructor != T::String {
            return Err("WasmGC: interpolation result is not sealed String".into());
        }
        if let Some(fast) = self.try_interpolate_fast(node)? { return Ok(fast); }
        let mut acc = self.emit_fmt_empty(node)?;
        let children: Vec<_> = self.mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Part)
            .map(|e| e.node)
            .collect();
        for part in children {
            let val = self.expression(part)?;
            let kind = &self.mir.types[self.effective_ty(part)?.index()].constructor;
            if *kind == T::String {
                acc = self.emit_fmt_append_str(node, acc, val, crate::types::FMT_KIND_STR)?;
            } else if matches!(kind, T::Native(id) if (id.module, id.slot) == (20, 1)) {
                acc = self.emit_fmt_append_fmt(node, acc, val, crate::types::FMT_KIND_FMT)?;
            } else {
                return Err("WasmGC: interpolation part lacks String/Fmt type".into());
            }
        }
        let out = self.local(ref_concrete(true, TY_STR));
        self.push_local_raw(acc);
        self.push_node_loc(node)?;
        self.extend([I::Call(self.plan.fn_fmt_render), I::LocalSet(out)]);
        Ok(out)
    }
}
