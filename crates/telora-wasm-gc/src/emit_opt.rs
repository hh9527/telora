//! Direct static calls and call-site inlining for `std::array` HOFs
//! (`map`, `filter`, `fold`, plus fused `map(enumerate(xs), ...)`).
use crate::{
    emit::Emitter,
    plan::{Key, child, native_identity, symbol},
    types::ref_concrete,
};
use telora_core::mir::{HirId, HirKind, Role, SymbolId, TypeConstructor as T, TypeId};
use wasm_encoder::{AbstractHeapType, BlockType, HeapType, Instruction as I, ValType};

impl Emitter<'_> {
    /// Entry point replacing the single `staged_calls` check in `emit_expr.rs`.
    pub(crate) fn try_emit_special_call(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        if crate::emit_expr::unwrap_method_call(self.mir, call_node).is_some() {
            return Ok(None);
        }
        if self.mir.staged_calls.contains_key(&call_node) {
            return self.emit_staged_call(call_node).map(Some);
        }
        if let Some(v) = self.try_emit_fused_json_stringify(call_node)? {
            return Ok(Some(v));
        }
        if let Some(v) = self.try_emit_inline_array_hof(call_node)? {
            return Ok(Some(v));
        }
        if let Some(v) = self.try_emit_unboxed_call_boxed(call_node)? {
            return Ok(Some(v));
        }
        if let Some(v) = self.try_emit_self_tco_call(call_node)? {
            return Ok(Some(v));
        }
        self.try_emit_direct_call(call_node)
    }

    fn try_emit_fused_json_stringify(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        if let Some((val_arg, src_ty)) = crate::emit_json_encode::match_fused_stringify_encode_arg(
            self.mir,
            self.key,
            &self.plan.custom_encode_types,
            call_node,
        ) && let Some(&direct_fn) = self.plan.json_direct_encoders.get(&src_ty)
        {
            let val_l = self.expression(val_arg)?;
            let actual_ty = self.effective_ty(val_arg)?;
            let adapted = self.adapt(val_arg, actual_ty, src_ty, val_l)?;
            return self
                .emit_json_encode_buf_call(call_node, adapted, direct_fn)
                .map(Some);
        }
        if let Some(arg) = crate::emit_json_encode::is_json_stringify_call(self.mir, self.key, call_node)
            && self.plan.fn_json_stringify_val.is_some()
            && crate::emit_json_encode::expr_benefits_from_json_sink(
                self.mir,
                self.plan,
                self.types,
                self.key,
                arg,
            )
        {
            return self.emit_json_sink_call_node(call_node, arg).map(Some);
        }
        Ok(None)
    }

    fn unwrap_type_apply(&self, mut node: HirId) -> Option<HirId> {
        while matches!(self.mir.hir[node.index()].kind, HirKind::TypeApply) {
            node = child(self.mir, node, Role::Callee).ok()?;
        }
        Some(node)
    }

    fn resolve_static_def_key(&self, callee: HirId) -> Option<Key> {
        let target = self.unwrap_type_apply(callee)?;
        if let Some(inst) = self.key.reference(self.mir, target) {
            if self.local_instances.contains_key(&inst) || self.plan.local_instances.contains(&inst) {
                return None;
            }
            return self.plan.instances.get(&inst).copied();
        }
        if matches!(self.mir.hir[target.index()].kind, HirKind::Variable(_)) {
            let sym = symbol(self.mir, target).ok()?;
            if self.bindings.contains_key(&sym) {
                return None;
            }
            return self.plan.globals.get(&sym).copied();
        }
        None
    }

    pub(crate) fn resolve_native_call(&self, call_node: HirId) -> Option<(u32, &str)> {
        if !matches!(self.mir.hir[call_node.index()].kind, HirKind::Call) {
            return None;
        }
        let callee = self.unwrap_type_apply(child(self.mir, call_node, Role::Callee).ok()?)?;
        let def_key = if let Some(inst) = self.key.reference(self.mir, callee) {
            if self.local_instances.contains_key(&inst) || self.plan.local_instances.contains(&inst) {
                return None;
            }
            *self.plan.instances.get(&inst)?
        } else if matches!(self.mir.hir[callee.index()].kind, HirKind::Variable(_)) {
            let sym = symbol(self.mir, callee).ok()?;
            if self.bindings.contains_key(&sym) {
                return None;
            }
            *self.plan.globals.get(&sym)?
        } else {
            return None;
        };
        native_identity(self.mir, def_key.node)
    }

    /// Direct `call` / `return_call` for statically known zero-capture `def` and `native` targets.
    fn try_emit_direct_call(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        let callee_node = child(self.mir, call_node, Role::Callee)?;
        let Some(def_key) = self.resolve_static_def_key(callee_node) else {
            return Ok(None);
        };
        let Some(&fn_idx) = self.plan.direct_def_fns.get(&def_key) else {
            return Ok(None);
        };
        let callee_ty = self.ty(callee_node)?;
        let Ok(def_res_ty) = def_key.result_type(self.mir) else {
            return Ok(None);
        };
        if self.effective_ty(callee_node)? != def_res_ty
            || self.mir.types[callee_ty.index()].constructor != T::Function
        {
            return Ok(None);
        }
        let sig = self.mir.types[callee_ty.index()].arguments.clone();
        let ret_field = *sig.last().ok_or("WasmGC: missing direct call return type")?;
        let arg_nodes = self.call_arguments(call_node)?;
        if arg_nodes.len() + 1 != sig.len() {
            return Ok(None);
        }

        let mut adapted = Vec::with_capacity(arg_nodes.len());
        for (i, &arg_node) in arg_nodes.iter().enumerate() {
            let raw = self.expression(arg_node)?;
            let a = self.adapt(arg_node, self.effective_ty(arg_node)?, sig[i], raw)?;
            adapted.push(a);
        }

        self.emit(I::RefNull(HeapType::Abstract {
            shared: false,
            ty: AbstractHeapType::Any,
        }));
        for a in adapted {
            self.push_local(a);
        }
        self.push_node_loc(call_node)?;

        if self.tail_calls.contains(&call_node)
            && self.ty(call_node)? == self.effective_ty(call_node)?
        {
            self.dec_call_depth();
            self.emit(I::ReturnCall(fn_idx));
            return Ok(Some(self.local_val(ret_field)));
        }

        self.emit(I::Call(fn_idx));
        let cur_ret = self.current_return_valtype()?;
        let callee_ret_ty = self.types.valtype(ret_field, true);
        Ok(Some(self.unwrap_or_return_null(callee_ret_ty, cur_ret)))
    }

    fn sym_captured_or_subject(&self, root: HirId, sym: SymbolId) -> bool {
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Closure => {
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
                HirKind::Raise(_) | HirKind::Panic => {
                    for e in &h.children {
                        if e.role == Role::Subject {
                            let mut sub = vec![e.node];
                            while let Some(sc) = sub.pop() {
                                let sh = &self.mir.hir[sc.index()];
                                if matches!(sh.kind, HirKind::Variable(_))
                                    && symbol(self.mir, sc).ok() == Some(sym)
                                {
                                    return true;
                                }
                                for se in &sh.children {
                                    sub.push(se.node);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            for e in &h.children {
                stack.push(e.node);
            }
        }
        false
    }

    fn closure_body_is_inlinable(&self, body: HirId) -> bool {
        let mut stack = vec![body];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Return => return false,
                HirKind::Closure => continue, // `return` inside nested closure doesn't escape outer
                HirKind::Binding { .. } => {
                    if let Some(sym) = self.mir.hir_symbols[cur.index()]
                        && !self.mir.symbol_generics[sym.index()].is_empty()
                    {
                        return false;
                    }
                }
                _ => {}
            }
            for e in &h.children {
                stack.push(e.node);
            }
        }
        true
    }

    fn extract_inline_closure(
        &self,
        clo_node: HirId,
        expected_params: usize,
    ) -> Option<(Vec<(SymbolId, TypeId)>, HirId)> {
        if !matches!(self.mir.hir[clo_node.index()].kind, HirKind::Closure) {
            return None;
        }
        let param_nodes: Vec<HirId> = self.mir.hir[clo_node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Parameter)
            .map(|e| e.node)
            .collect();
        if param_nodes.len() != expected_params {
            return None;
        }
        let mut params = Vec::with_capacity(expected_params);
        for p in param_nodes {
            if !matches!(self.mir.hir[p.index()].kind, HirKind::Parameter) {
                return None;
            }
            let sym = self.mir.hir_symbols[p.index()]?;
            let p_ty = self.effective_ty(p).ok()?;
            params.push((sym, p_ty));
        }
        let body = child(self.mir, clo_node, Role::Body).ok()?;
        if !self.closure_body_is_inlinable(body) {
            return None;
        }
        Some((params, body))
    }

    fn emit_inlined_body(
        &mut self,
        params: &[(SymbolId, u32)],
        body: HirId,
        expected_ret: TypeId,
    ) -> Result<u32, String> {
        let mut saved: Vec<(SymbolId, Option<u32>)> = Vec::with_capacity(params.len());
        for &(sym, local) in params {
            saved.push((sym, self.bindings.insert(sym, local)));
        }
        let saved_tc = std::mem::take(&mut self.tail_calls);
        let res = self.expression(body);
        self.tail_calls = saved_tc;
        let out = res.and_then(|v| self.adapt(body, self.effective_ty(body)?, expected_ret, v));
        for (sym, prev) in saved {
            match prev {
                Some(old) => {
                    self.bindings.insert(sym, old);
                }
                None => {
                    self.bindings.remove(&sym);
                }
            }
        }
        out
    }

    fn try_emit_inline_array_hof(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        let Some((5, name)) = self.resolve_native_call(call_node) else {
            return Ok(None);
        };
        let name = name.to_owned();
        if !matches!(name.as_str(), "map" | "filter" | "fold" | "init") {
            return Ok(None);
        }
        let args = self.call_arguments(call_node)?;
        let output_ty = self.ty(call_node)?;
        match name.as_str() {
            "init" if args.len() == 2 => {
                let n_expr = args[0];
                let clo_expr = args[1];
                let Some((params, body)) = self.extract_inline_closure(clo_expr, 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let out_elem_ty = self.mir.types[output_ty.index()].arguments[0];
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();
                let n64 = self.eval_i64(n_expr)?;
                let len = self.local(ValType::I32);
                self.extend([
                    I::LocalGet(n64),
                    I::I64Const(0),
                    I::I64LeS,
                    I::If(BlockType::Result(ValType::I32)),
                    I::I32Const(0),
                    I::Else,
                    I::LocalGet(n64),
                    I::I32WrapI64,
                    I::End,
                    I::LocalSet(len),
                ]);
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
                let i64_l = self.local(ValType::I64);
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(out_arr_w),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::LocalGet(i),
                    I::I64ExtendI32U,
                    I::LocalSet(i64_l),
                ]);
                let safe_unbox = self.mir.types[p_ty.index()].constructor == T::Int
                    && self.mir.value_adjustments[body.index()].is_none()
                    && !self.sym_captured_or_subject(body, p_sym);
                let mapped = if safe_unbox {
                    let prev = self.unboxed_i64_bindings.insert(p_sym, i64_l);
                    let saved_tc = std::mem::take(&mut self.tail_calls);
                    let res = self.expression(body);
                    self.tail_calls = saved_tc;
                    match prev {
                        Some(old) => {
                            self.unboxed_i64_bindings.insert(p_sym, old);
                        }
                        None => {
                            self.unboxed_i64_bindings.remove(&p_sym);
                        }
                    }
                    let v = res?;
                    self.adapt(body, self.effective_ty(body)?, out_elem_ty, v)?
                } else {
                    let idx_s = self.scalar_int_from(clo_expr, i64_l)?;
                    self.emit_inlined_body(&[(p_sym, idx_s)], body, out_elem_ty)?
                };
                self.push_local(dback);
                self.emit(I::LocalGet(i));
                self.push_local(mapped);
                self.extend([
                    I::ArraySet(out_arr_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let z = self.local(ValType::I32);
                self.extend([I::I32Const(0), I::LocalSet(z)]);
                self.finish_array_view(call_node, output_ty, dback, z, len).map(Some)
            }
            "map" if args.len() == 2 => {
                let src_expr = args[0];
                let clo_expr = args[1];
                let Some((params, body)) = self.extract_inline_closure(clo_expr, 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let out_elem_ty = self.mir.types[output_ty.index()].arguments[0];
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();

                // Fused `array::map(array::enumerate(xs), fn(pair) { ... })`
                if self.resolve_native_call(src_expr) == Some((5, "enumerate"))
                    && let Ok(enum_args) = self.call_arguments(src_expr)
                    && enum_args.len() == 1
                {
                    let xs_expr = enum_args[0];
                    let xs_ty = self.effective_ty(xs_expr)?;
                    let xs_elem = self.mir.types[xs_ty.index()].arguments[0];
                    let enum_ty = self.effective_ty(src_expr)?;
                    let pair_ty = self.mir.types[enum_ty.index()].arguments[0];
                    let xs = self.expression(xs_expr)?;
                    let (view_w, arr_w, start, len) = self.array_len_parts(xs, xs_ty);
                    let sback = self.local(ref_concrete(true, arr_w));
                    let dback = self.local(ref_concrete(true, out_arr_w));
                    let i = self.local(ValType::I32);
                    let elem_v = self.local_val(xs_elem);
                    self.push_local(xs);
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                    self.emit(I::LocalSet(sback));
                    self.extend([
                        I::LocalGet(len),
                        I::ArrayNewDefault(out_arr_w),
                        I::LocalSet(dback),
                        I::I32Const(0),
                        I::LocalSet(i),
                        I::Block(BlockType::Empty),
                        I::Loop(BlockType::Empty),
                        I::LocalGet(i),
                        I::LocalGet(len),
                        I::I32GeU,
                        I::BrIf(1),
                    ]);
                    let i64_l = self.local(ValType::I64);
                    self.extend([I::LocalGet(i), I::I64ExtendI32U, I::LocalSet(i64_l)]);
                    self.push_local(sback);
                    self.extend([
                        I::LocalGet(start),
                        I::LocalGet(i),
                        I::I32Add,
                        I::ArrayGet(arr_w),
                        I::LocalSet(elem_v),
                    ]);
                    let mapped = if self.pair_only_projected(body, p_sym) {
                        let prev = self.fused_pair_bindings.insert(p_sym, (i64_l, elem_v));
                        let saved_tc = std::mem::take(&mut self.tail_calls);
                        let res = self.expression(body);
                        self.tail_calls = saved_tc;
                        match prev {
                            Some(old) => {
                                self.fused_pair_bindings.insert(p_sym, old);
                            }
                            None => {
                                self.fused_pair_bindings.remove(&p_sym);
                            }
                        }
                        let v = res?;
                        self.adapt(body, self.effective_ty(body)?, out_elem_ty, v)?
                    } else {
                        let idx_s = self.scalar_int_from(src_expr, i64_l)?;
                        let pair = self.build_struct_from_locals(src_expr, pair_ty, &[idx_s, elem_v])?;
                        let pair_arg = self.adapt(clo_expr, pair_ty, p_ty, pair)?;
                        self.emit_inlined_body(&[(p_sym, pair_arg)], body, out_elem_ty)?
                    };
                    self.push_local(dback);
                    self.emit(I::LocalGet(i));
                    self.push_local(mapped);
                    self.extend([
                        I::ArraySet(out_arr_w),
                        I::LocalGet(i),
                        I::I32Const(1),
                        I::I32Add,
                        I::LocalSet(i),
                        I::Br(0),
                        I::End,
                        I::End,
                    ]);
                    let z = self.local(ValType::I32);
                    self.extend([I::I32Const(0), I::LocalSet(z)]);
                    return self.finish_array_view(call_node, output_ty, dback, z, len).map(Some);
                }

                // Standard inlined `array::map(src, fn(x) { ... })`
                let src_ty = self.effective_ty(src_expr)?;
                let src_elem = self.mir.types[src_ty.index()].arguments[0];
                let src = self.expression(src_expr)?;
                let (view_w, arr_w, start, len) = self.array_len_parts(src, src_ty);
                let sback = self.local(ref_concrete(true, arr_w));
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
                let elem_v = self.local_val(src_elem);
                self.push_local(src);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(out_arr_w),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(elem_v),
                ]);
                let p_arg = self.adapt(clo_expr, src_elem, p_ty, elem_v)?;
                let mapped = self.emit_inlined_body(&[(p_sym, p_arg)], body, out_elem_ty)?;
                self.push_local(dback);
                self.emit(I::LocalGet(i));
                self.push_local(mapped);
                self.extend([
                    I::ArraySet(out_arr_w),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let z = self.local(ValType::I32);
                self.extend([I::I32Const(0), I::LocalSet(z)]);
                self.finish_array_view(call_node, output_ty, dback, z, len).map(Some)
            }
            "filter" if args.len() == 2 => {
                let src_expr = args[0];
                let clo_expr = args[1];
                let Some((params, body)) = self.extract_inline_closure(clo_expr, 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let src_ty = self.effective_ty(src_expr)?;
                let src_elem = self.mir.types[src_ty.index()].arguments[0];
                let src = self.expression(src_expr)?;
                let (view_w, arr_w, start, len) = self.array_len_parts(src, src_ty);
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();
                let sback = self.local(ref_concrete(true, arr_w));
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
                let kept = self.local(ValType::I32);
                let elem_v = self.local_val(src_elem);
                self.push_local(src);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(out_arr_w),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(kept),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(elem_v),
                ]);
                let p_arg = self.adapt(clo_expr, src_elem, p_ty, elem_v)?;
                let prev = self.bindings.insert(p_sym, p_arg);
                let saved_tc = std::mem::take(&mut self.tail_calls);
                let keep_res = self.eval_bool_i32(body);
                self.tail_calls = saved_tc;
                match prev {
                    Some(old) => {
                        self.bindings.insert(p_sym, old);
                    }
                    None => {
                        self.bindings.remove(&p_sym);
                    }
                }
                let keep = keep_res?;
                self.extend([
                    I::LocalGet(keep),
                    I::If(BlockType::Empty),
                ]);
                self.push_local(dback);
                self.emit(I::LocalGet(kept));
                self.push_local(elem_v);
                self.extend([
                    I::ArraySet(out_arr_w),
                    I::LocalGet(kept),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(kept),
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                let z = self.local(ValType::I32);
                self.extend([I::I32Const(0), I::LocalSet(z)]);
                self.finish_array_view(call_node, output_ty, dback, z, kept).map(Some)
            }
            "fold" if args.len() == 3 => {
                let src_expr = args[0];
                let init_expr = args[1];
                let clo_expr = args[2];
                let Some((params, body)) = self.extract_inline_closure(clo_expr, 2) else {
                    return Ok(None);
                };
                let (acc_sym, acc_ty) = params[0];
                let (elem_sym, elem_ty) = params[1];
                let src_ty = self.effective_ty(src_expr)?;
                let src_elem = self.mir.types[src_ty.index()].arguments[0];
                // Evaluate in source order: src, then init
                let src = self.expression(src_expr)?;
                let (view_w, arr_w, start, len) = self.array_len_parts(src, src_ty);
                let sback = self.local(ref_concrete(true, arr_w));
                let i = self.local(ValType::I32);
                let elem_v = self.local_val(src_elem);
                let is_unboxed_int_fold =
                    self.mir.types[output_ty.index()].constructor == T::Int
                        && acc_ty == output_ty
                        && self.mir.value_adjustments[body.index()].is_none();
                if is_unboxed_int_fold {
                    let init_i64 = self.eval_i64(init_expr)?;
                    let acc_i64 = self.local(ValType::I64);
                    self.push_local(src);
                    self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                    self.emit(I::LocalSet(sback));
                    self.extend([
                        I::LocalGet(init_i64),
                        I::LocalSet(acc_i64),
                        I::I32Const(0),
                        I::LocalSet(i),
                        I::Block(BlockType::Empty),
                        I::Loop(BlockType::Empty),
                        I::LocalGet(i),
                        I::LocalGet(len),
                        I::I32GeU,
                        I::BrIf(1),
                    ]);
                    self.push_local(sback);
                    self.extend([
                        I::LocalGet(start),
                        I::LocalGet(i),
                        I::I32Add,
                        I::ArrayGet(arr_w),
                        I::LocalSet(elem_v),
                    ]);
                    let elem_arg = self.adapt(clo_expr, src_elem, elem_ty, elem_v)?;
                    let prev_acc = self.unboxed_i64_bindings.insert(acc_sym, acc_i64);
                    let prev_elem = self.bindings.insert(elem_sym, elem_arg);
                    let saved_tc = std::mem::take(&mut self.tail_calls);
                    let next_res = self.eval_i64(body);
                    self.tail_calls = saved_tc;
                    match prev_acc {
                        Some(old) => {
                            self.unboxed_i64_bindings.insert(acc_sym, old);
                        }
                        None => {
                            self.unboxed_i64_bindings.remove(&acc_sym);
                        }
                    }
                    match prev_elem {
                        Some(old) => {
                            self.bindings.insert(elem_sym, old);
                        }
                        None => {
                            self.bindings.remove(&elem_sym);
                        }
                    }
                    let next_i64 = next_res?;
                    self.extend([
                        I::LocalGet(next_i64),
                        I::LocalSet(acc_i64),
                        I::LocalGet(i),
                        I::I32Const(1),
                        I::I32Add,
                        I::LocalSet(i),
                        I::Br(0),
                        I::End,
                        I::End,
                    ]);
                    return self.scalar_int_from(call_node, acc_i64).map(Some);
                }
                let init_raw = self.expression(init_expr)?;
                let init = self.adapt(init_expr, self.effective_ty(init_expr)?, output_ty, init_raw)?;
                let acc = self.local_val(output_ty);
                self.push_local(src);
                self.emit(I::StructGet { struct_type_index: view_w, field_index: 1 });
                self.emit(I::LocalSet(sback));
                self.push_local(init);
                self.extend([
                    I::LocalSet(acc),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(sback);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(elem_v),
                ]);
                let acc_arg = self.adapt(clo_expr, output_ty, acc_ty, acc)?;
                let elem_arg = self.adapt(clo_expr, src_elem, elem_ty, elem_v)?;
                let next = self.emit_inlined_body(
                    &[(acc_sym, acc_arg), (elem_sym, elem_arg)],
                    body,
                    output_ty,
                )?;
                self.push_local(next);
                self.extend([
                    I::LocalSet(acc),
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                Ok(Some(acc))
            }
            _ => Ok(None),
        }
    }
}
