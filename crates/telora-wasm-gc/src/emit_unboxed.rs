//! Expression-level scalar unboxing (`i64` for `Int`, `i32` for `Bool`), constant-operand
//! overflow/div check specialization, and `Special::Unboxed` private function codegen.
use crate::{
    codegen::GLOBAL_CALL_DEPTH,
    emit::Emitter,
    host_abi::*,
    plan::{Key, Special, UnboxedRet, UnboxedSig, child, enum_selection, native_identity, symbol},
    types::{TY_BOOL, TY_INT},
};
use telora_core::{
    mir::{HirId, HirKind, MemberSelection, Role, SymbolId, TypeConstructor as T, TypeId},
    syntax::kinds::{BinaryOperator as B, BindingKind, UnaryOperator as U},
};
use wasm_encoder::{BlockType, Instruction as I, ValType};

const MAX_UNBOX_DEPTH: usize = 16;

impl Emitter<'_> {
    pub(crate) fn emit_unboxed_closure(&mut self) -> Result<(), String> {
        let Some((_, sig)) = self.lookup_own_unboxed_sig() else {
            return Err("WasmGC: missing UnboxedSig for Special::Unboxed closure".into());
        };
        self.plan_tail_calls()?;
        self.extend([
            I::GlobalGet(GLOBAL_CALL_DEPTH),
            I::I32Const(1),
            I::I32Add,
            I::GlobalSet(GLOBAL_CALL_DEPTH),
            I::GlobalGet(GLOBAL_CALL_DEPTH),
            I::I32Const(512),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::I32Const(ERROR_CALL_DEPTH), I::Call(IMP_FAIL_CODE)]);
        self.return_failure()?;
        self.emit(I::End);

        let params: Vec<HirId> = self.mir.hir[self.key.node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Parameter)
            .map(|e| e.node)
            .collect();
        for (i, p_node) in params.into_iter().enumerate() {
            let sym = self.mir.hir_symbols[p_node.index()]
                .ok_or("WasmGC: unboxed parameter has no stable symbol")?;
            if sig.param_is_i64[i] {
                self.unboxed_i64_bindings.insert(sym, i as u32);
            } else if sig.param_is_bool[i] {
                self.unboxed_bool_bindings.insert(sym, i as u32);
            } else {
                self.bindings.insert(sym, i as u32);
            }
        }

        let body = child(self.mir, self.key.node, Role::Body)?;
        match sig.ret_kind {
            UnboxedRet::I64 => {
                let val = self.eval_i64_depth(body, 0)?;
                self.dec_call_depth();
                self.extend([I::LocalGet(val), I::I32Const(1)]);
            }
            UnboxedRet::BoolI32 => {
                let val = self.eval_bool_depth(body, 0)?;
                self.dec_call_depth();
                self.extend([I::LocalGet(val), I::I32Const(1)]);
            }
        }
        Ok(())
    }

    pub(crate) fn lookup_own_unboxed_sig(&self) -> Option<(u32, UnboxedSig)> {
        let normal_fn = *self.plan.functions.get(&self.key)?;
        self.plan
            .unboxed_def_fns
            .values()
            .find(|(f, _)| *f == normal_fn)
            .cloned()
    }

    pub(crate) fn try_read_unboxed_var(&mut self, node: HirId) -> Result<Option<u32>, String> {
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Variable(_)) {
            return Ok(None);
        }
        if self.key.reference(self.mir, node).is_some() {
            return Ok(None);
        }
        let Ok(sym) = symbol(self.mir, node) else {
            return Ok(None);
        };
        if let Some(&l) = self.unboxed_i64_bindings.get(&sym) {
            return self.scalar_int_from(node, l).map(Some);
        }
        if let Some(&l) = self.unboxed_bool_bindings.get(&sym) {
            return self.scalar_bool_from(node, l).map(Some);
        }
        Ok(None)
    }

    pub(crate) fn try_emit_fused_pair_proj(
        &mut self,
        node: HirId,
        idx: usize,
    ) -> Result<Option<u32>, String> {
        let Ok(recv) = child(self.mir, node, Role::Receiver) else {
            return Ok(None);
        };
        if !matches!(self.mir.hir[recv.index()].kind, HirKind::Variable(_))
            || self.key.reference(self.mir, recv).is_some()
        {
            return Ok(None);
        }
        let Ok(sym) = symbol(self.mir, recv) else {
            return Ok(None);
        };
        let Some(&(idx_i64, elem_l)) = self.fused_pair_bindings.get(&sym) else {
            return Ok(None);
        };
        match idx {
            0 => self.scalar_int_from(node, idx_i64).map(Some),
            1 => {
                let target_ty = self.effective_ty(node)?;
                let recv_ty = self.effective_ty(recv)?;
                let elem_ty = self.types.layouts[recv_ty.index()].field_types[1];
                self.adapt(node, elem_ty, target_ty, elem_l).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn emit_if_start(&mut self, node: HirId) -> Result<u32, String> {
        let cond_node = child(self.mir, node, Role::Condition)?;
        if self.mir.types[self.ty(cond_node)?.index()].constructor != T::Bool {
            return Err("WasmGC: condition is not sealed Bool".into());
        }
        let cond = self.eval_bool_i32(cond_node)?;
        let res = self.local_val(self.effective_ty(node)?);
        self.extend([I::LocalGet(cond), I::I32Eqz, I::If(BlockType::Empty)]);
        Ok(res)
    }

    pub(crate) fn try_emit_unboxed_binary(
        &mut self,
        node: HirId,
        op: B,
    ) -> Result<Option<u32>, String> {
        if self.mir.value_adjustments[node.index()].is_some()
            || self.skip_unbox_node == Some(node)
            || self.unbox_depth >= MAX_UNBOX_DEPTH
        {
            return Ok(None);
        }
        let out_ty = self.ty(node)?;
        match &self.mir.types[out_ty.index()].constructor {
            T::Int if matches!(
                op,
                B::Add | B::Subtract | B::Multiply | B::Divide | B::Remainder
                    | B::BitAnd | B::BitOr | B::BitXor
            ) => {
                let raw = self.eval_i64_depth(node, 0)?;
                self.scalar_int_from(node, raw).map(Some)
            }
            T::Bool if matches!(
                op,
                B::Equal | B::NotEqual | B::LessThan | B::LessThanOrEqual
                    | B::GreaterThan | B::GreaterThanOrEqual | B::And | B::Or
            ) => {
                let lhs = child(self.mir, node, Role::Left)?;
                let rhs = child(self.mir, node, Role::Right)?;
                let lt = &self.mir.types[self.effective_ty(lhs)?.index()].constructor;
                let rt = &self.mir.types[self.effective_ty(rhs)?.index()].constructor;
                if matches!(op, B::And | B::Or)
                    || (*lt == T::Int && *rt == T::Int)
                    || (matches!(op, B::Equal | B::NotEqual) && *lt == T::Bool && *rt == T::Bool)
                {
                    let raw = self.eval_bool_depth(node, 0)?;
                    return self.scalar_bool_from(node, raw).map(Some);
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub(crate) fn resolve_unboxed_call(
        &self,
        call_node: HirId,
    ) -> Option<(u32, UnboxedSig, Vec<TypeId>, Vec<HirId>)> {
        if !matches!(self.mir.hir[call_node.index()].kind, HirKind::Call) {
            return None;
        }
        let mut callee_node = child(self.mir, call_node, Role::Callee).ok()?;
        let orig_callee = callee_node;
        while matches!(self.mir.hir[callee_node.index()].kind, HirKind::TypeApply) {
            callee_node = child(self.mir, callee_node, Role::Callee).ok()?;
        }
        let def_key = if let Some(inst) = self.key.reference(self.mir, callee_node) {
            if self.local_instances.contains_key(&inst) || self.plan.local_instances.contains(&inst) {
                return None;
            }
            *self.plan.instances.get(&inst)?
        } else if matches!(self.mir.hir[callee_node.index()].kind, HirKind::Variable(_)) {
            let sym = symbol(self.mir, callee_node).ok()?;
            if self.bindings.contains_key(&sym) {
                return None;
            }
            *self.plan.globals.get(&sym)?
        } else {
            return None;
        };
        let (fn_idx, sig) = self.plan.unboxed_def_fns.get(&def_key)?.clone();
        let callee_ty = self.ty(orig_callee).ok()?;
        let def_res_ty = def_key.result_type(self.mir).ok()?;
        if self.effective_ty(orig_callee).ok()? != def_res_ty
            || self.mir.types[callee_ty.index()].constructor != T::Function
        {
            return None;
        }
        let arg_tys = self.mir.types[callee_ty.index()].arguments.clone();
        let args = self.call_arguments(call_node).ok()?;
        if args.len() + 1 != arg_tys.len() || args.len() != sig.param_is_i64.len() {
            return None;
        }
        Some((fn_idx, sig, arg_tys, args))
    }

    /// Calls an unboxed specialization and returns `(value_local, ok)` — or emits `return_call`.
    fn emit_unboxed_call_raw(
        &mut self,
        call_node: HirId,
        fn_idx: u32,
        sig: &UnboxedSig,
        arg_tys: &[TypeId],
        args: &[HirId],
    ) -> Result<u32, String> {
        enum ReadyArg {
            I64(u32),
            Bool(u32),
            Boxed(u32),
        }
        let mut ready = Vec::with_capacity(args.len());
        for (i, &arg_node) in args.iter().enumerate() {
            if sig.param_is_i64[i] && self.effective_ty(arg_node)? == arg_tys[i] {
                ready.push(ReadyArg::I64(self.eval_i64_depth(arg_node, 0)?));
            } else if sig.param_is_bool[i] && self.effective_ty(arg_node)? == arg_tys[i] {
                ready.push(ReadyArg::Bool(self.eval_bool_depth(arg_node, 0)?));
            } else {
                let raw = self.expression(arg_node)?;
                let adapted = self.adapt(arg_node, self.effective_ty(arg_node)?, arg_tys[i], raw)?;
                ready.push(ReadyArg::Boxed(adapted));
            }
        }
        for a in ready {
            match a {
                ReadyArg::I64(l) | ReadyArg::Bool(l) => self.emit(I::LocalGet(l)),
                ReadyArg::Boxed(l) => self.push_local(l),
            }
        }
        self.push_node_loc(call_node)?;

        let out_vt = match sig.ret_kind {
            UnboxedRet::I64 => ValType::I64,
            UnboxedRet::BoolI32 => ValType::I32,
        };
        let can_tail = self.key.special == Special::Unboxed
            && self.tail_calls.contains(&call_node)
            && self.ty(call_node)? == self.effective_ty(call_node)?
            && self
                .lookup_own_unboxed_sig()
                .is_some_and(|(_, own)| own.ret_kind == sig.ret_kind);
        if can_tail {
            self.dec_call_depth();
            self.emit(I::ReturnCall(fn_idx));
            return Ok(self.local(out_vt));
        }

        let val_l = self.local(out_vt);
        let ok_l = self.local(ValType::I32);
        self.extend([I::Call(fn_idx), I::LocalSet(ok_l), I::LocalSet(val_l)]);
        self.extend([I::LocalGet(ok_l), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);
        Ok(val_l)
    }

    pub(crate) fn try_emit_unboxed_call_boxed(
        &mut self,
        call_node: HirId,
    ) -> Result<Option<u32>, String> {
        let Some((fn_idx, sig, arg_tys, args)) = self.resolve_unboxed_call(call_node) else {
            return Ok(None);
        };
        let val_l = self.emit_unboxed_call_raw(call_node, fn_idx, &sig, &arg_tys, &args)?;
        match sig.ret_kind {
            UnboxedRet::I64 => self.scalar_int_from(call_node, val_l).map(Some),
            UnboxedRet::BoolI32 => self.scalar_bool_from(call_node, val_l).map(Some),
        }
    }

    pub(crate) fn eval_i64(&mut self, node: HirId) -> Result<u32, String> {
        self.eval_i64_depth(node, 0)
    }

    pub(crate) fn eval_bool_i32(&mut self, node: HirId) -> Result<u32, String> {
        self.eval_bool_depth(node, 0)
    }

    fn const_int(&self, node: HirId) -> Option<i64> {
        match &self.mir.hir[node.index()].kind {
            HirKind::Int(v) if self.mir.value_adjustments[node.index()].is_none() => Some(*v),
            _ => None,
        }
    }

    fn emit_i64_binary(
        &mut self,
        node: HirId,
        op: B,
        lhs: HirId,
        rhs: HirId,
        depth: usize,
    ) -> Result<u32, String> {
        // Constant-operand fast path for Multiply
        if op == B::Multiply {
            let pair = if let Some(c) = self.const_int(rhs) {
                Some((lhs, c))
            } else {
                self.const_int(lhs).map(|c| (rhs, c))
            };
            if let Some((other, c)) = pair {
                if c == 0 {
                    let _ = self.eval_i64_depth(other, depth + 1)?;
                    let out = self.local(ValType::I64);
                    self.extend([I::I64Const(0), I::LocalSet(out)]);
                    return Ok(out);
                }
                let a = self.eval_i64_depth(other, depth + 1)?;
                if c == 1 {
                    return Ok(a);
                }
                let out = self.local(ValType::I64);
                if c == -1 {
                    self.extend([I::LocalGet(a), I::I64Const(i64::MIN), I::I64Eq]);
                    self.fail_if_i32(node, ERROR_OVERFLOW)?;
                    self.extend([I::I64Const(0), I::LocalGet(a), I::I64Sub, I::LocalSet(out)]);
                    return Ok(out);
                }
                let (lo, hi) = if c > 0 {
                    (i64::MIN / c, i64::MAX / c)
                } else {
                    (i64::MAX / c, i64::MIN / c)
                };
                self.extend([
                    I::LocalGet(a),
                    I::I64Const(lo),
                    I::I64LtS,
                    I::LocalGet(a),
                    I::I64Const(hi),
                    I::I64GtS,
                    I::I32Or,
                ]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
                self.extend([
                    I::LocalGet(a),
                    I::I64Const(c),
                    I::I64Mul,
                    I::LocalSet(out),
                ]);
                return Ok(out);
            }
        }

        let a = self.eval_i64_depth(lhs, depth + 1)?;
        let rhs_const = self.const_int(rhs);
        let b = if matches!(op, B::Divide | B::Remainder) && rhs_const.is_some() {
            let c = rhs_const.unwrap();
            if c == 0 {
                self.emit_fail_code(node, ERROR_DIVISION)?;
            } else if op == B::Divide && c == -1 {
                self.extend([I::LocalGet(a), I::I64Const(i64::MIN), I::I64Eq]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
            }
            let out = self.local(ValType::I64);
            let insn = if op == B::Divide {
                I::I64DivS
            } else {
                I::I64RemS
            };
            self.extend([I::LocalGet(a), I::I64Const(c), insn, I::LocalSet(out)]);
            return Ok(out);
        } else {
            self.eval_i64_depth(rhs, depth + 1)?
        };

        if matches!(op, B::Divide | B::Remainder) {
            self.extend([I::LocalGet(b), I::I64Eqz]);
            self.fail_if_i32(node, ERROR_DIVISION)?;
            if op == B::Divide {
                self.extend([
                    I::LocalGet(a),
                    I::I64Const(i64::MIN),
                    I::I64Eq,
                    I::LocalGet(b),
                    I::I64Const(-1),
                    I::I64Eq,
                    I::I32And,
                ]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
            }
        }

        let insn = match op {
            B::Add => I::I64Add,
            B::Subtract => I::I64Sub,
            B::Multiply => I::I64Mul,
            B::Divide => I::I64DivS,
            B::Remainder => I::I64RemS,
            B::BitAnd => I::I64And,
            B::BitOr => I::I64Or,
            B::BitXor => I::I64Xor,
            _ => return Err("WasmGC: unsupported unboxed Int operator".into()),
        };
        let result = self.local(ValType::I64);
        self.extend([I::LocalGet(a), I::LocalGet(b), insn, I::LocalSet(result)]);
        match op {
            B::Add | B::Subtract => {
                self.extend([I::LocalGet(a), I::LocalGet(result), I::I64Xor]);
                if op == B::Add {
                    self.extend([I::LocalGet(b), I::LocalGet(result), I::I64Xor]);
                } else {
                    self.extend([I::LocalGet(a), I::LocalGet(b), I::I64Xor]);
                }
                self.extend([I::I64And, I::I64Const(0), I::I64LtS]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
            }
            B::Multiply => {
                self.extend([
                    I::LocalGet(a),
                    I::I64Eqz,
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                    I::LocalGet(result),
                    I::I64Const(i64::MIN),
                    I::I64Eq,
                    I::LocalGet(a),
                    I::I64Const(-1),
                    I::I64Eq,
                    I::I32And,
                ]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
                self.extend([
                    I::LocalGet(result),
                    I::LocalGet(a),
                    I::I64DivS,
                    I::LocalGet(b),
                    I::I64Ne,
                ]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
                self.emit(I::End);
            }
            _ => {}
        }
        Ok(result)
    }

    fn eval_i64_fallback(&mut self, node: HirId) -> Result<u32, String> {
        let saved_tc = std::mem::take(&mut self.tail_calls);
        let saved_skip = self.skip_unbox_node.replace(node);
        let res = self.expression(node);
        self.tail_calls = saved_tc;
        self.skip_unbox_node = saved_skip;
        let v = res?;
        if self.mir.types[self.effective_ty(node)?.index()].constructor == T::Never {
            self.emit(I::Unreachable);
            return Ok(self.local(ValType::I64));
        }
        let out = self.local(ValType::I64);
        self.push_local(v);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn eval_bool_fallback(&mut self, node: HirId) -> Result<u32, String> {
        let saved_tc = std::mem::take(&mut self.tail_calls);
        let saved_skip = self.skip_unbox_node.replace(node);
        let res = self.expression(node);
        self.tail_calls = saved_tc;
        self.skip_unbox_node = saved_skip;
        let v = res?;
        if self.mir.types[self.effective_ty(node)?.index()].constructor == T::Never {
            self.emit(I::Unreachable);
            return Ok(self.local(ValType::I32));
        }
        let out = self.local(ValType::I32);
        self.push_local(v);
        self.extend([
            I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn block_captures_sym(&self, node: HirId, sym: SymbolId) -> bool {
        let mut stack = vec![node];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            if matches!(h.kind, HirKind::Closure) {
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    let ih = &self.mir.hir[ic.index()];
                    if matches!(ih.kind, HirKind::Variable(_))
                        && symbol(self.mir, ic).ok() == Some(sym)
                    {
                        return true;
                    }
                    for e in &ih.children {
                        inner.push(e.node);
                    }
                }
                continue;
            }
            for e in &h.children {
                stack.push(e.node);
            }
        }
        false
    }

    pub(crate) fn eval_i64_depth(&mut self, node: HirId, depth: usize) -> Result<u32, String> {
        if depth > MAX_UNBOX_DEPTH
            || self.unbox_depth >= MAX_UNBOX_DEPTH
            || self.mir.value_adjustments[node.index()].is_some()
        {
            return self.eval_i64_fallback(node);
        }
        self.unbox_depth += 1;
        let r = self.eval_i64_inner(node, depth);
        self.unbox_depth -= 1;
        r
    }

    fn eval_i64_inner(&mut self, node: HirId, depth: usize) -> Result<u32, String> {
        match self.mir.hir[node.index()].kind {
            HirKind::Int(v) => {
                let out = self.local(ValType::I64);
                self.extend([I::I64Const(v), I::LocalSet(out)]);
                Ok(out)
            }
            HirKind::Variable(_) if self.key.reference(self.mir, node).is_none() => {
                if let Ok(sym) = symbol(self.mir, node)
                    && let Some(&l) = self.unboxed_i64_bindings.get(&sym)
                {
                    return Ok(l);
                }
                self.eval_i64_fallback(node)
            }
            HirKind::TupleProjection(idx) => {
                if let Ok(recv) = child(self.mir, node, Role::Receiver)
                    && matches!(self.mir.hir[recv.index()].kind, HirKind::Variable(_))
                    && self.key.reference(self.mir, recv).is_none()
                    && let Ok(sym) = symbol(self.mir, recv)
                    && let Some(&(i64_idx, elem_l)) = self.fused_pair_bindings.get(&sym)
                {
                    if idx == 0 {
                        return Ok(i64_idx);
                    }
                    if idx == 1 {
                        let out = self.local(ValType::I64);
                        self.push_local(elem_l);
                        self.extend([
                            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                            I::LocalSet(out),
                        ]);
                        return Ok(out);
                    }
                }
                if let Ok(recv) = child(self.mir, node, Role::Receiver)
                    && let Some(sf) = self.lookup_sroa_field(recv, "", Some(idx))
                    && let crate::emit_tco::SroaFieldKind::I64(l) = sf.kind
                {
                    return Ok(l);
                }
                self.eval_i64_fallback(node)
            }
            HirKind::Field => {
                if let (Ok(recv), Ok(name_node)) = (
                    child(self.mir, node, Role::Receiver),
                    child(self.mir, node, Role::Name),
                ) && let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind
                    && let Some(sf) = self.lookup_sroa_field(recv, name, None)
                    && let crate::emit_tco::SroaFieldKind::I64(l) = sf.kind
                {
                    return Ok(l);
                }
                self.eval_i64_fallback(node)
            }
            HirKind::Unary(op @ (U::Negate | U::BitNot | U::Not)) => {
                let op_node = child(self.mir, node, Role::Operand)?;
                if self.mir.types[self.ty(op_node)?.index()].constructor != T::Int {
                    return self.eval_i64_fallback(node);
                }
                let x = self.eval_i64_depth(op_node, depth + 1)?;
                let out = self.local(ValType::I64);
                if op == U::Negate {
                    self.extend([I::LocalGet(x), I::I64Const(i64::MIN), I::I64Eq]);
                    self.fail_if_i32(node, ERROR_OVERFLOW)?;
                    self.extend([I::I64Const(0), I::LocalGet(x), I::I64Sub, I::LocalSet(out)]);
                } else {
                    self.extend([I::LocalGet(x), I::I64Const(-1), I::I64Xor, I::LocalSet(out)]);
                }
                Ok(out)
            }
            HirKind::Binary(
                op @ (B::Add
                | B::Subtract
                | B::Multiply
                | B::Divide
                | B::Remainder
                | B::BitAnd
                | B::BitOr
                | B::BitXor),
            ) => {
                let lhs = child(self.mir, node, Role::Left)?;
                let rhs = child(self.mir, node, Role::Right)?;
                if self.mir.types[self.ty(lhs)?.index()].constructor != T::Int
                    || self.mir.types[self.ty(rhs)?.index()].constructor != T::Int
                {
                    return self.eval_i64_fallback(node);
                }
                self.emit_i64_binary(node, op, lhs, rhs, depth)
            }
            HirKind::If => {
                let cond_node = child(self.mir, node, Role::Condition)?;
                let then_node = child(self.mir, node, Role::Then)?;
                let else_node = child(self.mir, node, Role::Else)?;
                let cond = self.eval_bool_depth(cond_node, depth + 1)?;
                let res = self.local(ValType::I64);
                self.extend([I::LocalGet(cond), I::I32Eqz, I::If(BlockType::Empty)]);
                let no = self.eval_i64_depth(else_node, depth + 1)?;
                self.extend([I::LocalGet(no), I::LocalSet(res), I::Else]);
                let yes = self.eval_i64_depth(then_node, depth + 1)?;
                self.extend([I::LocalGet(yes), I::LocalSet(res), I::End]);
                Ok(res)
            }
            HirKind::Block => {
                let bindings: Vec<HirId> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Binding)
                    .map(|e| e.node)
                    .collect();
                let has_non_let = bindings.iter().any(|&b_node| {
                    !matches!(
                        self.mir.hir[b_node.index()].kind,
                        HirKind::Binding {
                            kind: BindingKind::Let | BindingKind::Type | BindingKind::Trait,
                            ..
                        }
                    )
                });
                let mut saved: Vec<(SymbolId, Option<u32>)> = Vec::new();
                if has_non_let {
                    let saved_tc = std::mem::take(&mut self.tail_calls);
                    let res = self.block_bindings(node);
                    self.tail_calls = saved_tc;
                    res?;
                } else {
                    for b_node in bindings {
                        if matches!(
                            self.mir.hir[b_node.index()].kind,
                            HirKind::Binding {
                                kind: BindingKind::Type | BindingKind::Trait,
                                ..
                            }
                        ) {
                            continue;
                        }
                        if self.mir.value_adjustments[b_node.index()].is_none()
                            && let Some(sym) = self.mir.hir_symbols[b_node.index()]
                            && self.mir.symbol_generics[sym.index()].is_empty()
                            && self.effective_ty(b_node).is_ok_and(|t| {
                                self.mir.types[t.index()].constructor == T::Int
                            })
                            && !self.block_captures_sym(node, sym)
                            && let Ok(rhs) = child(self.mir, b_node, Role::Value)
                        {
                            let saved_tc = std::mem::take(&mut self.tail_calls);
                            let raw_res = self.eval_i64_depth(rhs, depth + 1);
                            self.tail_calls = saved_tc;
                            let raw = raw_res?;
                            saved.push((sym, self.unboxed_i64_bindings.insert(sym, raw)));
                        } else {
                            let saved_tc = std::mem::take(&mut self.tail_calls);
                            let res = self.expression(b_node);
                            self.tail_calls = saved_tc;
                            res?;
                        }
                    }
                }
                let res_node = child(self.mir, node, Role::Result)?;
                let out = self.eval_i64_depth(res_node, depth + 1);
                for (sym, prev) in saved {
                    match prev {
                        Some(old) => {
                            self.unboxed_i64_bindings.insert(sym, old);
                        }
                        None => {
                            self.unboxed_i64_bindings.remove(&sym);
                        }
                    }
                }
                out
            }
            HirKind::Call => {
                if let Some((fn_idx, sig, arg_tys, args)) = self.resolve_unboxed_call(node)
                    && sig.ret_kind == UnboxedRet::I64
                {
                    return self.emit_unboxed_call_raw(node, fn_idx, &sig, &arg_tys, &args);
                }
                // Fast unboxed `array::length(arr)` -> raw i64
                if let Some((5, "length")) = self.resolve_native_call(node)
                    && let Ok(args) = self.call_arguments(node)
                    && args.len() == 1
                {
                    let arr_ty = self.effective_ty(args[0])?;
                    let view_w = self.types.wasm_type(arr_ty).unwrap();
                    let arr = self.expression(args[0])?;
                    let out = self.local(ValType::I64);
                    self.push_local(arr);
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 3 });
                    self.push_local(arr);
                    self.extend([
                        I::StructGet { struct_type_index: view_w, field_index: 2 },
                        I::I32Sub,
                        I::I64ExtendI32U,
                        I::LocalSet(out),
                    ]);
                    return Ok(out);
                }
                self.eval_i64_fallback(node)
            }
            _ => self.eval_i64_fallback(node),
        }
    }

    pub(crate) fn eval_bool_depth(&mut self, node: HirId, depth: usize) -> Result<u32, String> {
        if depth > MAX_UNBOX_DEPTH
            || self.unbox_depth >= MAX_UNBOX_DEPTH
            || self.mir.value_adjustments[node.index()].is_some()
        {
            return self.eval_bool_fallback(node);
        }
        self.unbox_depth += 1;
        let r = self.eval_bool_inner(node, depth);
        self.unbox_depth -= 1;
        r
    }

    fn eval_bool_inner(&mut self, node: HirId, depth: usize) -> Result<u32, String> {
        if let Some(MemberSelection::Boolean(v)) = enum_selection(self.mir, node) {
            let out = self.local(ValType::I32);
            self.extend([I::I32Const(i32::from(v)), I::LocalSet(out)]);
            return Ok(out);
        }
        match self.mir.hir[node.index()].kind {
            HirKind::Variable(_) if self.key.reference(self.mir, node).is_none() => {
                if let Ok(sym) = symbol(self.mir, node)
                    && let Some(&l) = self.unboxed_bool_bindings.get(&sym)
                {
                    return Ok(l);
                }
                self.eval_bool_fallback(node)
            }
            HirKind::TupleProjection(idx) => {
                if let Ok(recv) = child(self.mir, node, Role::Receiver)
                    && let Some(sf) = self.lookup_sroa_field(recv, "", Some(idx))
                    && let crate::emit_tco::SroaFieldKind::Bool(l) = sf.kind
                {
                    return Ok(l);
                }
                self.eval_bool_fallback(node)
            }
            HirKind::Field => {
                if let (Ok(recv), Ok(name_node)) = (
                    child(self.mir, node, Role::Receiver),
                    child(self.mir, node, Role::Name),
                ) && let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind
                    && let Some(sf) = self.lookup_sroa_field(recv, name, None)
                    && let crate::emit_tco::SroaFieldKind::Bool(l) = sf.kind
                {
                    return Ok(l);
                }
                self.eval_bool_fallback(node)
            }
            HirKind::Unary(U::LogicalNot | U::Not) => {
                let op_node = child(self.mir, node, Role::Operand)?;
                if self.mir.types[self.ty(op_node)?.index()].constructor != T::Bool {
                    return self.eval_bool_fallback(node);
                }
                let x = self.eval_bool_depth(op_node, depth + 1)?;
                let out = self.local(ValType::I32);
                self.extend([I::LocalGet(x), I::I32Eqz, I::LocalSet(out)]);
                Ok(out)
            }
            HirKind::Binary(op @ (B::And | B::Or)) => {
                let lhs = child(self.mir, node, Role::Left)?;
                let rhs = child(self.mir, node, Role::Right)?;
                let l = self.eval_bool_depth(lhs, depth + 1)?;
                let out = self.local(ValType::I32);
                self.extend([I::LocalGet(l), I::LocalTee(out)]);
                if op == B::Or {
                    self.emit(I::I32Eqz);
                }
                self.emit(I::If(BlockType::Empty));
                let r = self.eval_bool_depth(rhs, depth + 1)?;
                self.extend([I::LocalGet(r), I::LocalSet(out), I::End]);
                Ok(out)
            }
            HirKind::Binary(
                op @ (B::Equal
                | B::NotEqual
                | B::LessThan
                | B::LessThanOrEqual
                | B::GreaterThan
                | B::GreaterThanOrEqual),
            ) => {
                let lhs = child(self.mir, node, Role::Left)?;
                let rhs = child(self.mir, node, Role::Right)?;
                let lt = &self.mir.types[self.effective_ty(lhs)?.index()].constructor;
                let rt = &self.mir.types[self.effective_ty(rhs)?.index()].constructor;
                if *lt == T::Int && *rt == T::Int {
                    let a = self.eval_i64_depth(lhs, depth + 1)?;
                    let b = self.eval_i64_depth(rhs, depth + 1)?;
                    let cmp = match op {
                        B::Equal => I::I64Eq,
                        B::NotEqual => I::I64Ne,
                        B::LessThan => I::I64LtS,
                        B::LessThanOrEqual => I::I64LeS,
                        B::GreaterThan => I::I64GtS,
                        B::GreaterThanOrEqual => I::I64GeS,
                        _ => unreachable!(),
                    };
                    let out = self.local(ValType::I32);
                    self.extend([I::LocalGet(a), I::LocalGet(b), cmp, I::LocalSet(out)]);
                    return Ok(out);
                }
                if matches!(op, B::Equal | B::NotEqual) && *lt == T::Bool && *rt == T::Bool {
                    let a = self.eval_bool_depth(lhs, depth + 1)?;
                    let b = self.eval_bool_depth(rhs, depth + 1)?;
                    let cmp = if op == B::Equal { I::I32Eq } else { I::I32Ne };
                    let out = self.local(ValType::I32);
                    self.extend([I::LocalGet(a), I::LocalGet(b), cmp, I::LocalSet(out)]);
                    return Ok(out);
                }
                self.eval_bool_fallback(node)
            }
            HirKind::Call => {
                if let Some((fn_idx, sig, arg_tys, args)) = self.resolve_unboxed_call(node)
                    && sig.ret_kind == UnboxedRet::BoolI32
                {
                    return self.emit_unboxed_call_raw(node, fn_idx, &sig, &arg_tys, &args);
                }
                // Direct unboxed `regex::is_match(pat, text)` -> raw i32
                if let Some((19, "is_match")) = self.resolve_native_call(node)
                    && let Ok(args) = self.call_arguments(node)
                    && args.len() == 2
                {
                    let pat = self.expression(args[0])?;
                    let text = self.expression(args[1])?;
                    let out = self.local(ValType::I32);
                    self.emit_regex_is_match_fast(pat, text, out);
                    return Ok(out);
                }
                self.eval_bool_fallback(node)
            }
            _ => self.eval_bool_fallback(node),
        }
    }

    /// Checks whether every occurrence of `pair_sym` in `body` is a direct `.0` or `.1` projection
    /// (not captured by a nested closure and not passed as a whole tuple).
    pub(crate) fn pair_only_projected(&self, body: HirId, pair_sym: SymbolId) -> bool {
        let mut stack: Vec<(HirId, bool)> = vec![(body, false)];
        while let Some((cur, parent_is_tuple_proj)) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            if matches!(h.kind, HirKind::Closure) {
                // Reject if nested closure mentions pair_sym at all
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    let ih = &self.mir.hir[ic.index()];
                    if matches!(ih.kind, HirKind::Variable(_))
                        && symbol(self.mir, ic).ok() == Some(pair_sym)
                    {
                        return false;
                    }
                    for e in &ih.children {
                        inner.push(e.node);
                    }
                }
                continue;
            }
            if matches!(h.kind, HirKind::Variable(_))
                && symbol(self.mir, cur).ok() == Some(pair_sym)
                && !parent_is_tuple_proj
            {
                return false;
            }
            let is_proj01 = matches!(h.kind, HirKind::TupleProjection(0 | 1));
            for e in &h.children {
                stack.push((e.node, e.role == Role::Receiver && is_proj01));
            }
        }
        true
    }
}

pub(crate) fn is_unboxed_def_eligible(
    mir: &telora_core::mir::Mir,
    clo_node: HirId,
    instance: Option<telora_core::mir::GenericInstanceId>,
) -> Option<UnboxedSig> {
    let key = Key {
        node: clo_node,
        instance,
        callable: true,
        special: Special::Normal,
    };
    let fn_ty = key.effective_ty(mir, clo_node).ok()?;
    if mir.types[fn_ty.index()].constructor != T::Function {
        return None;
    }
    let (&ret_ty, arg_tys) = mir.types[fn_ty.index()].arguments.split_last()?;
    let ret_kind = match mir.types[ret_ty.index()].constructor {
        T::Int => UnboxedRet::I64,
        T::Bool => UnboxedRet::BoolI32,
        _ => return None,
    };
    let body = child(mir, clo_node, Role::Body).ok()?;
    if mir.value_adjustments[body.index()].is_some() {
        return None;
    }
    let param_nodes: Vec<HirId> = mir.hir[clo_node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Parameter)
        .map(|e| e.node)
        .collect();
    if param_nodes.len() != arg_tys.len() {
        return None;
    }
    let mut param_is_i64 = Vec::with_capacity(arg_tys.len());
    let mut param_is_bool = Vec::with_capacity(arg_tys.len());
    let mut unboxed_syms = Vec::new();
    for (&arg_ty, &p_node) in arg_tys.iter().zip(&param_nodes) {
        let is_i = mir.types[arg_ty.index()].constructor == T::Int
            && mir.value_adjustments[p_node.index()].is_none();
        let is_b = mir.types[arg_ty.index()].constructor == T::Bool
            && mir.value_adjustments[p_node.index()].is_none();
        param_is_i64.push(is_i);
        param_is_bool.push(is_b);
        if is_i || is_b {
            unboxed_syms.push(mir.hir_symbols[p_node.index()]?);
        }
    }
    // Check body safety: no Return/Debug/Quote, no local generics, no nested closure
    // or Raise subject referencing unboxed param symbols. Also skip pure forwarding
    // wrappers so boxed return values preserve the callee's production origin.
    let mut stack = vec![body];
    let mut has_unboxed_work = false;
    while let Some(cur) = stack.pop() {
        let h = &mir.hir[cur.index()];
        match h.kind {
            HirKind::Binary(_)
            | HirKind::Unary(_)
            | HirKind::If
            | HirKind::IfLet
            | HirKind::Match
            | HirKind::Int(_) => {
                has_unboxed_work = true;
            }
            HirKind::Return | HirKind::Debug { .. } | HirKind::Quote => return None,
            HirKind::Closure => {
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    let ih = &mir.hir[ic.index()];
                    if matches!(ih.kind, HirKind::Variable(_))
                        && let Ok(s) = symbol(mir, ic)
                        && unboxed_syms.contains(&s)
                    {
                        return None;
                    }
                    for e in &ih.children {
                        inner.push(e.node);
                    }
                }
                continue;
            }
            HirKind::Raise(_) | HirKind::Panic => {
                for e in &h.children {
                    if e.role == Role::Subject {
                        let mut sub = vec![e.node];
                        while let Some(sc) = sub.pop() {
                            let sh = &mir.hir[sc.index()];
                            if matches!(sh.kind, HirKind::Variable(_))
                                && let Ok(s) = symbol(mir, sc)
                                && unboxed_syms.contains(&s)
                            {
                                return None;
                            }
                            for se in &sh.children {
                                sub.push(se.node);
                            }
                        }
                    }
                }
            }
            HirKind::Binding { .. } => {
                if let Some(sym) = mir.hir_symbols[cur.index()]
                    && !mir.symbol_generics[sym.index()].is_empty()
                {
                    return None;
                }
            }
            _ => {}
        }
        for e in &h.children {
            stack.push(e.node);
        }
    }
    if !has_unboxed_work {
        return None;
    }
    // Ensure native_identity isn't misclassified
    let _ = native_identity(mir, clo_node);
    Some(UnboxedSig {
        param_is_i64,
        param_is_bool,
        ret_kind,
    })
}
