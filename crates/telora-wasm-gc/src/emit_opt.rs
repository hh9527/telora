//! Direct static calls, automatic array chain fusion (deforestation), and call-site inlining
//! for `std::array` HOFs (`map`, `filter`, `fold`, `init`, `enumerate`, `any`, `all`, `find`) —
//! supporting both `array::*` free calls and inherent `.method(...)` chains.
use crate::{
    emit::Emitter,
    plan::{Key, child, native_identity, symbol},
    types::ref_concrete,
};
use telora_core::mir::{HirId, HirKind, MemberSelection, Role, SymbolId, TypeConstructor as T, TypeId};
use wasm_encoder::{AbstractHeapType, BlockType, HeapType, Instruction as I, ValType};

const MAX_FUSION_STAGES: usize = 16;

enum FusedSource {
    Init {
        n_expr: HirId,
        p_sym: SymbolId,
        p_ty: TypeId,
        body: HirId,
        elem_ty: TypeId,
    },
    Enumerate {
        xs_expr: HirId,
        xs_ty: TypeId,
        pair_ty: TypeId,
        elem_ty: TypeId,
    },
    Raw {
        xs_expr: HirId,
        xs_ty: TypeId,
        elem_ty: TypeId,
    },
}

enum FusedStage {
    Map {
        p_sym: SymbolId,
        p_ty: TypeId,
        body: HirId,
        out_ty: TypeId,
        clo_expr: HirId,
    },
    Filter {
        p_sym: SymbolId,
        p_ty: TypeId,
        body: HirId,
        clo_expr: HirId,
    },
}

impl Emitter<'_> {
    /// Entry point replacing the single `staged_calls` check in `emit_expr.rs`.
    pub(crate) fn try_emit_special_call(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        if self.mir.staged_calls.contains_key(&call_node) {
            return self.emit_staged_call(call_node).map(Some);
        }
        if let Some(v) = self.try_emit_inline_array_hof(call_node)? {
            return Ok(Some(v));
        }
        if crate::emit_expr::unwrap_method_call(self.mir, call_node).is_some() {
            return Ok(None);
        }
        if let Some(v) = self.try_emit_fused_json_stringify(call_node)? {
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

    /// Recognizes both `std::array::foo(...)` and inherent `xs.foo(...)` calls on `Array(T)`.
    pub(crate) fn resolve_array_hof_call(&self, call_node: HirId) -> Option<(String, Vec<HirId>)> {
        if let Some((5, name)) = self.resolve_native_call(call_node) {
            let args = self.call_arguments(call_node).ok()?;
            return Some((name.to_owned(), args));
        }
        if let Some((target, receiver)) = crate::emit_expr::unwrap_method_call(self.mir, call_node)
            && let Some(MemberSelection::InherentMethod { symbol: sym }) =
                self.mir.member_selections[target.index()]
        {
            let sdef = &self.mir.symbols[sym.index()];
            let is_std_array = sdef.module.is_some_and(|m| {
                self.mir.modules[m.index()]
                    .native
                    .as_ref()
                    .is_some_and(|n| n.id == 5)
            });
            let recv_ty = self.effective_ty(receiver).ok()?;
            if is_std_array
                && self.mir.types[recv_ty.index()].constructor == T::Array
                && matches!(
                    sdef.name.as_str(),
                    "map" | "filter" | "fold" | "enumerate" | "any" | "all" | "find"
                )
            {
                let mut args = Vec::new();
                args.push(receiver);
                args.extend(self.call_arguments(call_node).ok()?);
                return Some((sdef.name.clone(), args));
            }
        }
        None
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

    fn block_depth_from(&self, start_pos: usize) -> u32 {
        let mut d = 0i32;
        for insn in &self.code[start_pos..] {
            match insn {
                I::Block(_) | I::Loop(_) | I::If(_) => d += 1,
                I::End => d -= 1,
                _ => {}
            }
        }
        d.max(0) as u32
    }

    fn peel_fused_pipeline(&self, mut cur: HirId) -> Result<(FusedSource, Vec<FusedStage>), String> {
        let mut rev_stages = Vec::new();
        for _ in 0..MAX_FUSION_STAGES {
            if self.mir.value_adjustments[cur.index()].is_some() {
                break;
            }
            let Some((nm, args)) = self.resolve_array_hof_call(cur) else {
                break;
            };
            match nm.as_str() {
                "map" if args.len() == 2 => {
                    let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                        break;
                    };
                    let out_ty = self.effective_ty(cur)?;
                    let out_elem = self.mir.types[out_ty.index()].arguments[0];
                    rev_stages.push(FusedStage::Map {
                        p_sym: params[0].0,
                        p_ty: params[0].1,
                        body,
                        out_ty: out_elem,
                        clo_expr: args[1],
                    });
                    cur = args[0];
                }
                "filter" if args.len() == 2 => {
                    let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                        break;
                    };
                    rev_stages.push(FusedStage::Filter {
                        p_sym: params[0].0,
                        p_ty: params[0].1,
                        body,
                        clo_expr: args[1],
                    });
                    cur = args[0];
                }
                _ => break,
            }
        }
        rev_stages.reverse();

        if self.mir.value_adjustments[cur.index()].is_none()
            && let Some((nm, args)) = self.resolve_array_hof_call(cur)
        {
            match nm.as_str() {
                "init" if args.len() == 2 => {
                    if let Some((params, body)) = self.extract_inline_closure(args[1], 1) {
                        let out_ty = self.effective_ty(cur)?;
                        let elem_ty = self.mir.types[out_ty.index()].arguments[0];
                        return Ok((
                            FusedSource::Init {
                                n_expr: args[0],
                                p_sym: params[0].0,
                                p_ty: params[0].1,
                                body,
                                elem_ty,
                            },
                            rev_stages,
                        ));
                    }
                }
                "enumerate" if args.len() == 1 => {
                    let xs_ty = self.effective_ty(args[0])?;
                    let enum_ty = self.effective_ty(cur)?;
                    let pair_ty = self.mir.types[enum_ty.index()].arguments[0];
                    let elem_ty = self.mir.types[xs_ty.index()].arguments[0];
                    return Ok((
                        FusedSource::Enumerate {
                            xs_expr: args[0],
                            xs_ty,
                            pair_ty,
                            elem_ty,
                        },
                        rev_stages,
                    ));
                }
                _ => {}
            }
        }

        let xs_ty = self.effective_ty(cur)?;
        let elem_ty = self.mir.types[xs_ty.index()].arguments[0];
        Ok((
            FusedSource::Raw {
                xs_expr: cur,
                xs_ty,
                elem_ty,
            },
            rev_stages,
        ))
    }

    fn emit_fused_source_eval(
        &mut self,
        src: &FusedSource,
        sback: Option<(u32, u32, u32)>, // (sback, arr_w, start)
        i_local: u32,
        pair_opt: Option<(SymbolId, HirId, TypeId)>, // (p_sym, body, expected_ret)
    ) -> Result<(u32, TypeId, Option<u32>), String> {
        match src {
            FusedSource::Init {
                n_expr: _,
                p_sym,
                p_ty,
                body,
                elem_ty,
            } => {
                let i64_l = self.local(ValType::I64);
                self.extend([I::LocalGet(i_local), I::I64ExtendI32U, I::LocalSet(i64_l)]);
                let safe_unbox = self.mir.types[p_ty.index()].constructor == T::Int
                    && self.mir.value_adjustments[body.index()].is_none()
                    && !self.sym_captured_or_subject(*body, *p_sym);
                let val = if safe_unbox {
                    let prev = self.unboxed_i64_bindings.insert(*p_sym, i64_l);
                    let saved_tc = std::mem::take(&mut self.tail_calls);
                    let res = self.expression(*body);
                    self.tail_calls = saved_tc;
                    match prev {
                        Some(old) => {
                            self.unboxed_i64_bindings.insert(*p_sym, old);
                        }
                        None => {
                            self.unboxed_i64_bindings.remove(p_sym);
                        }
                    }
                    let v = res?;
                    self.adapt(*body, self.effective_ty(*body)?, *elem_ty, v)?
                } else {
                    let idx_s = self.scalar_int_from(*body, i64_l)?;
                    self.emit_inlined_body(&[(*p_sym, idx_s)], *body, *elem_ty)?
                };
                Ok((val, *elem_ty, None))
            }
            FusedSource::Enumerate {
                xs_expr,
                pair_ty,
                elem_ty,
                ..
            } => {
                let (sb, arr_w, start) = sback.unwrap();
                let i64_l = self.local(ValType::I64);
                let elem_v = self.local_val(*elem_ty);
                self.extend([I::LocalGet(i_local), I::I64ExtendI32U, I::LocalSet(i64_l)]);
                self.push_local(sb);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i_local),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(elem_v),
                ]);
                if let Some((p_sym, body, expected_ret)) = pair_opt
                    && self.pair_only_projected(body, p_sym)
                {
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
                    let mapped = self.adapt(body, self.effective_ty(body)?, expected_ret, v)?;
                    return Ok((mapped, expected_ret, Some(mapped)));
                }
                let idx_s = self.scalar_int_from(*xs_expr, i64_l)?;
                let pair = self.build_struct_from_locals(*xs_expr, *pair_ty, &[idx_s, elem_v])?;
                Ok((pair, *pair_ty, None))
            }
            FusedSource::Raw { elem_ty, .. } => {
                let (sb, arr_w, start) = sback.unwrap();
                let elem_v = self.local_val(*elem_ty);
                self.push_local(sb);
                self.extend([
                    I::LocalGet(start),
                    I::LocalGet(i_local),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::LocalSet(elem_v),
                ]);
                Ok((elem_v, *elem_ty, None))
            }
        }
    }

    fn emit_fused_source_header(
        &mut self,
        src: &FusedSource,
    ) -> Result<(u32, Option<(u32, u32, u32)>), String> {
        match src {
            FusedSource::Init { n_expr, .. } => {
                let n64 = self.eval_i64(*n_expr)?;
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
                Ok((len, None))
            }
            FusedSource::Enumerate { xs_expr, xs_ty, .. }
            | FusedSource::Raw { xs_expr, xs_ty, .. } => {
                let xs = self.expression(*xs_expr)?;
                let (view_w, arr_w, start, len) = self.array_len_parts(xs, *xs_ty);
                let sback = self.local(ref_concrete(true, arr_w));
                self.push_local(xs);
                self.extend([
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalSet(sback),
                ]);
                Ok((len, Some((sback, arr_w, start))))
            }
        }
    }

    fn emit_fused_stages(
        &mut self,
        stages: &[FusedStage],
        mut cur_val: u32,
        mut cur_ty: TypeId,
        skip_pos: usize,
        mut skip_first_map: bool,
    ) -> Result<(u32, TypeId), String> {
        for stage in stages {
            if skip_first_map {
                skip_first_map = false;
                if let FusedStage::Map { out_ty, .. } = stage {
                    cur_ty = *out_ty;
                    continue;
                }
            }
            match stage {
                FusedStage::Map {
                    p_sym,
                    p_ty,
                    body,
                    out_ty,
                    clo_expr,
                } => {
                    let arg = self.adapt(*clo_expr, cur_ty, *p_ty, cur_val)?;
                    cur_val = self.emit_inlined_body(&[(*p_sym, arg)], *body, *out_ty)?;
                    cur_ty = *out_ty;
                }
                FusedStage::Filter {
                    p_sym,
                    p_ty,
                    body,
                    clo_expr,
                } => {
                    let arg = self.adapt(*clo_expr, cur_ty, *p_ty, cur_val)?;
                    let keep = self.emit_eval_bool_inlined(*p_sym, arg, *body)?;
                    self.emit(I::LocalGet(keep));
                    self.emit(I::I32Eqz);
                    let d = self.block_depth_from(skip_pos);
                    self.emit(I::BrIf(d));
                }
            }
        }
        Ok((cur_val, cur_ty))
    }

    fn emit_eval_bool_inlined(
        &mut self,
        p_sym: SymbolId,
        arg: u32,
        body: HirId,
    ) -> Result<u32, String> {
        let prev = self.bindings.insert(p_sym, arg);
        let saved_tc = std::mem::take(&mut self.tail_calls);
        let res = self.eval_bool_i32(body);
        self.tail_calls = saved_tc;
        match prev {
            Some(old) => {
                self.bindings.insert(p_sym, old);
            }
            None => {
                self.bindings.remove(&p_sym);
            }
        }
        res
    }

    fn try_emit_inline_array_hof(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        let Some((name, args)) = self.resolve_array_hof_call(call_node) else {
            return Ok(None);
        };
        let output_ty = self.ty(call_node)?;

        match name.as_str() {
            "init" if args.len() == 2 => {
                let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                    return Ok(None);
                };
                let out_elem_ty = self.mir.types[output_ty.index()].arguments[0];
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();
                let src = FusedSource::Init {
                    n_expr: args[0],
                    p_sym: params[0].0,
                    p_ty: params[0].1,
                    body,
                    elem_ty: out_elem_ty,
                };
                let (len, _) = self.emit_fused_source_header(&src)?;
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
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
                let (mapped, _, _) = self.emit_fused_source_eval(&src, None, i, None)?;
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
                self.finish_array_view(call_node, output_ty, dback, z, len)
                    .map(Some)
            }
            "map" if args.len() == 2 => {
                let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let out_elem_ty = self.mir.types[output_ty.index()].arguments[0];
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();
                let (src, stages) = self.peel_fused_pipeline(args[0])?;
                let has_filter = stages.iter().any(|s| matches!(s, FusedStage::Filter { .. }));
                let (len, sback) = self.emit_fused_source_header(&src)?;
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
                let used = self.local(ValType::I32);
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(out_arr_w),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::Block(BlockType::Empty),
                ]);
                let skip_pos = self.code.len();
                let pair_opt = if stages.is_empty() && matches!(src, FusedSource::Enumerate { .. })
                {
                    Some((p_sym, body, out_elem_ty))
                } else {
                    None
                };
                let (sv, st, already_mapped) = self.emit_fused_source_eval(&src, sback, i, pair_opt)?;
                let mapped = if let Some(m) = already_mapped {
                    m
                } else {
                    let (cv, ct) = self.emit_fused_stages(&stages, sv, st, skip_pos, false)?;
                    let arg = self.adapt(args[1], ct, p_ty, cv)?;
                    self.emit_inlined_body(&[(p_sym, arg)], body, out_elem_ty)?
                };
                let idx_l = if has_filter { used } else { i };
                self.push_local(dback);
                self.emit(I::LocalGet(idx_l));
                self.push_local(mapped);
                self.emit(I::ArraySet(out_arr_w));
                if has_filter {
                    self.extend([
                        I::LocalGet(used),
                        I::I32Const(1),
                        I::I32Add,
                        I::LocalSet(used),
                    ]);
                }
                self.extend([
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
                let final_len = if has_filter { used } else { len };
                self.finish_array_view(call_node, output_ty, dback, z, final_len)
                    .map(Some)
            }
            "filter" if args.len() == 2 => {
                let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let out_elem_ty = self.mir.types[output_ty.index()].arguments[0];
                let out_arr_w = self.types.layouts[output_ty.index()].backing_arr.unwrap();
                let (src, stages) = self.peel_fused_pipeline(args[0])?;
                let (len, sback) = self.emit_fused_source_header(&src)?;
                let dback = self.local(ref_concrete(true, out_arr_w));
                let i = self.local(ValType::I32);
                let used = self.local(ValType::I32);
                self.extend([
                    I::LocalGet(len),
                    I::ArrayNewDefault(out_arr_w),
                    I::LocalSet(dback),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::I32Const(0),
                    I::LocalSet(used),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::Block(BlockType::Empty),
                ]);
                let skip_pos = self.code.len();
                let (sv, st, _) = self.emit_fused_source_eval(&src, sback, i, None)?;
                let (cv, ct) = self.emit_fused_stages(&stages, sv, st, skip_pos, false)?;
                let arg = self.adapt(args[1], ct, p_ty, cv)?;
                let keep = self.emit_eval_bool_inlined(p_sym, arg, body)?;
                let elem_out = self.adapt(call_node, ct, out_elem_ty, cv)?;
                self.emit(I::LocalGet(keep));
                self.emit(I::If(BlockType::Empty));
                self.push_local(dback);
                self.emit(I::LocalGet(used));
                self.push_local(elem_out);
                self.extend([
                    I::ArraySet(out_arr_w),
                    I::LocalGet(used),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(used),
                    I::End,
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
                self.finish_array_view(call_node, output_ty, dback, z, used)
                    .map(Some)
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
                let (src, stages) = self.peel_fused_pipeline(src_expr)?;
                let (len, sback) = self.emit_fused_source_header(&src)?;
                let i = self.local(ValType::I32);
                let is_unboxed_int_fold =
                    self.mir.types[output_ty.index()].constructor == T::Int
                        && acc_ty == output_ty
                        && self.mir.value_adjustments[body.index()].is_none();
                if is_unboxed_int_fold {
                    let init_i64 = self.eval_i64(init_expr)?;
                    let acc_i64 = self.local(ValType::I64);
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
                        I::Block(BlockType::Empty),
                    ]);
                    let skip_pos = self.code.len();
                    let (sv, st, _) = self.emit_fused_source_eval(&src, sback, i, None)?;
                    let (cv, ct) = self.emit_fused_stages(&stages, sv, st, skip_pos, false)?;
                    let elem_arg = self.adapt(clo_expr, ct, elem_ty, cv)?;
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
                        I::End,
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
                    I::Block(BlockType::Empty),
                ]);
                let skip_pos = self.code.len();
                let (sv, st, _) = self.emit_fused_source_eval(&src, sback, i, None)?;
                let (cv, ct) = self.emit_fused_stages(&stages, sv, st, skip_pos, false)?;
                let acc_arg = self.adapt(clo_expr, output_ty, acc_ty, acc)?;
                let elem_arg = self.adapt(clo_expr, ct, elem_ty, cv)?;
                let next = self.emit_inlined_body(
                    &[(acc_sym, acc_arg), (elem_sym, elem_arg)],
                    body,
                    output_ty,
                )?;
                self.push_local(next);
                self.extend([
                    I::LocalSet(acc),
                    I::End,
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
            "any" | "all" | "find" if args.len() == 2 => {
                let Some((params, body)) = self.extract_inline_closure(args[1], 1) else {
                    return Ok(None);
                };
                let (p_sym, p_ty) = params[0];
                let (src, stages) = self.peel_fused_pipeline(args[0])?;
                let (len, sback) = self.emit_fused_source_header(&src)?;
                let i = self.local(ValType::I32);
                let result = self.local_val(output_ty);
                let init_v = match name.as_str() {
                    "any" => self.scalar_bool(call_node, false)?,
                    "all" => self.scalar_bool(call_node, true)?,
                    "find" => self.enum_value(call_node, output_ty, 0, None)?,
                    _ => unreachable!(),
                };
                self.push_local(init_v);
                self.extend([
                    I::LocalSet(result),
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                ]);
                let done_pos = self.code.len();
                self.extend([
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                    I::Block(BlockType::Empty),
                ]);
                let skip_pos = self.code.len();
                let (sv, st, _) = self.emit_fused_source_eval(&src, sback, i, None)?;
                let (cv, ct) = self.emit_fused_stages(&stages, sv, st, skip_pos, false)?;
                let arg = self.adapt(args[1], ct, p_ty, cv)?;
                let pred = self.emit_eval_bool_inlined(p_sym, arg, body)?;
                match name.as_str() {
                    "any" => {
                        self.extend([I::LocalGet(pred), I::If(BlockType::Empty)]);
                        let tv = self.scalar_bool(call_node, true)?;
                        self.push_local(tv);
                        self.emit(I::LocalSet(result));
                        let d = self.block_depth_from(done_pos);
                        self.extend([I::Br(d), I::End]);
                    }
                    "all" => {
                        self.extend([I::LocalGet(pred), I::I32Eqz, I::If(BlockType::Empty)]);
                        let fv = self.scalar_bool(call_node, false)?;
                        self.push_local(fv);
                        self.emit(I::LocalSet(result));
                        let d = self.block_depth_from(done_pos);
                        self.extend([I::Br(d), I::End]);
                    }
                    "find" => {
                        self.extend([I::LocalGet(pred), I::If(BlockType::Empty)]);
                        let found = self.enum_value(call_node, output_ty, 1, Some(cv))?;
                        self.push_local(found);
                        self.emit(I::LocalSet(result));
                        let d = self.block_depth_from(done_pos);
                        self.extend([I::Br(d), I::End]);
                    }
                    _ => unreachable!(),
                }
                self.extend([
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                ]);
                Ok(Some(result))
            }
            _ => Ok(None),
        }
    }
}
