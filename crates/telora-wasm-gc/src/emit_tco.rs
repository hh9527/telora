//! Self-tail-call loop lowering with parameter unboxing (`Int`/`Bool`) and struct/tuple SROA.
//! Also hosts local FBIP (`StructUpdate` `<~` in-place mutation) analysis helpers.
use crate::{
    emit::Emitter,
    plan::{Key, Plan, Special, child, symbol},
    types::{REC_BASE, TY_BOOL, TY_INT, TypeRegistry},
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::{
    mir::{HirId, HirKind, Mir, Role, SymbolId, TypeConstructor as T, TypeId},
    syntax::kinds::BinaryOperator as B,
};
use wasm_encoder::{BlockType, Instruction as I, ValType};

const MAX_SROA_FIELDS: usize = 12;

#[derive(Clone)]
pub enum SroaFieldKind {
    I64(u32),
    Bool(u32),
    Ref(u32),
}

#[derive(Clone)]
pub struct SroaField {
    pub name: String,
    pub ty: TypeId,
    pub kind: SroaFieldKind,
}

#[derive(Clone)]
pub enum TcoParamMode {
    Boxed(u32),
    UnboxedI64(u32),
    UnboxedBool(u32),
    SroaStruct {
        ty: TypeId,
        wasm_type: u32,
        loc_local: u32,
        fields: Vec<SroaField>,
    },
}

pub struct SelfTcoCtx {
    pub owner_def: Key,
    pub loop_code_pos: usize,
    pub param_syms: Vec<SymbolId>,
    pub param_modes: Vec<TcoParamMode>,
    pub sroa_by_sym: BTreeMap<SymbolId, usize>,
    pub self_calls: BTreeSet<HirId>,
}

enum ParamPlanKind {
    Boxed,
    UnboxedI64,
    UnboxedBool,
    SroaStruct(TypeId),
}

pub struct SelfTcoPlan {
    owner_def: Key,
    param_syms: Vec<SymbolId>,
    param_kinds: Vec<ParamPlanKind>,
    self_calls: BTreeSet<HirId>,
}

pub(crate) fn has_construction_checks(plan: &Plan, mir: &Mir, owner: TypeId) -> bool {
    plan.checks
        .keys()
        .any(|&idx| mir.construction_checks[idx].owner == owner)
}

pub(crate) fn plain_dict_fields(mir: &Mir, node: HirId) -> Option<Vec<(String, HirId)>> {
    if !matches!(mir.hir[node.index()].kind, HirKind::Dict) {
        return None;
    }
    let mut out = Vec::new();
    for e in &mir.hir[node.index()].children {
        if e.role != Role::Field {
            continue;
        }
        let name_node = child(mir, e.node, Role::Name).ok()?;
        let HirKind::Name(name) = &mir.hir[name_node.index()].kind else {
            return None;
        };
        let val_node = child(mir, e.node, Role::Value).ok()?;
        out.push((name.clone(), val_node));
    }
    Some(out)
}

pub(crate) fn plain_tuple_items(mir: &Mir, node: HirId) -> Option<Vec<HirId>> {
    if !matches!(mir.hir[node.index()].kind, HirKind::Tuple) {
        return None;
    }
    let mut out = Vec::new();
    for e in &mir.hir[node.index()].children {
        if e.role == Role::Item {
            if matches!(mir.hir[e.node.index()].kind, HirKind::Spread) {
                return None;
            }
            out.push(e.node);
        }
    }
    Some(out)
}

fn unwrap_type_apply(mir: &Mir, mut node: HirId) -> Option<HirId> {
    while matches!(mir.hir[node.index()].kind, HirKind::TypeApply) {
        node = child(mir, node, Role::Callee).ok()?;
    }
    Some(node)
}

fn call_targets_owner_def(
    mir: &Mir,
    plan: &Plan,
    key: Key,
    call_node: HirId,
    owner_def: Key,
) -> bool {
    let Ok(callee) = child(mir, call_node, Role::Callee) else {
        return false;
    };
    let Some(target) = unwrap_type_apply(mir, callee) else {
        return false;
    };
    let resolved = if let Some(inst) = key.reference(mir, target) {
        if plan.local_instances.contains(&inst) {
            None
        } else {
            plan.instances.get(&inst).copied()
        }
    } else if matches!(mir.hir[target.index()].kind, HirKind::Variable(_)) {
        symbol(mir, target)
            .ok()
            .and_then(|sym| plan.globals.get(&sym).copied())
    } else {
        None
    };
    resolved == Some(owner_def)
}

fn body_safe_for_self_tco(mir: &Mir, body: HirId) -> bool {
    let mut stack = vec![body];
    while let Some(cur) = stack.pop() {
        let h = &mir.hir[cur.index()];
        match h.kind {
            HirKind::Return | HirKind::Quote => return false,
            HirKind::Closure => continue,
            HirKind::Binding { .. } => {
                if let Some(sym) = mir.hir_symbols[cur.index()]
                    && !mir.symbol_generics[sym.index()].is_empty()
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

fn param_captured_or_subject(mir: &Mir, body: HirId, sym: SymbolId) -> bool {
    let mut stack = vec![body];
    while let Some(cur) = stack.pop() {
        let h = &mir.hir[cur.index()];
        match h.kind {
            HirKind::Closure => {
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    let ih = &mir.hir[ic.index()];
                    if matches!(ih.kind, HirKind::Variable(_))
                        && symbol(mir, ic).ok() == Some(sym)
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
                            let sh = &mir.hir[sc.index()];
                            if matches!(sh.kind, HirKind::Variable(_))
                                && symbol(mir, sc).ok() == Some(sym)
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

fn call_args_of(mir: &Mir, call_node: HirId) -> Vec<HirId> {
    mir.hir[call_node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect()
}

fn param_updated_in_self_calls(
    mir: &Mir,
    self_calls: &BTreeSet<HirId>,
    param_idx: usize,
) -> bool {
    for &cn in self_calls {
        let args = call_args_of(mir, cn);
        let Some(&arg) = args.get(param_idx) else {
            continue;
        };
        match mir.hir[arg.index()].kind {
            HirKind::Binary(B::StructUpdate) => return true,
            HirKind::Dict | HirKind::Tuple => return true,
            _ => {}
        }
    }
    false
}

fn is_sroa_eligible_ty(plan: &Plan, mir: &Mir, types: &TypeRegistry, ty: TypeId) -> bool {
    if has_construction_checks(plan, mir, ty) {
        return false;
    }
    let ctor = &mir.types[ty.index()].constructor;
    if !matches!(ctor, T::Tuple | T::Nominal(_)) {
        return false;
    }
    let lay = &types.layouts[ty.index()];
    if !lay.variant_types.is_empty() {
        return false;
    }
    let Some(w_idx) = lay.wasm_type else {
        return false;
    };
    if w_idx < REC_BASE {
        return false;
    }
    let n = lay.field_types.len();
    n >= 1 && n <= MAX_SROA_FIELDS && lay.field_names.len() == n
}

pub fn detect_self_tco(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    key: Key,
    tail_calls: &BTreeSet<HirId>,
) -> Option<SelfTcoPlan> {
    if key.special != Special::Normal
        || !key.callable
        || plan.json_decode_closures.contains_key(&key)
        || plan.json_encode_closures.contains_key(&key)
    {
        return None;
    }
    let &owner_def = plan.closure_owner_def.get(&key)?;
    if !plan.direct_def_fns.contains_key(&owner_def) {
        return None;
    }
    let body = child(mir, key.node, Role::Body).ok()?;
    if !body_safe_for_self_tco(mir, body) {
        return None;
    }
    let self_calls: BTreeSet<HirId> = tail_calls
        .iter()
        .copied()
        .filter(|&cn| {
            let Ok(c_ty) = key.ty(mir, cn) else { return false };
            let Ok(c_eff) = key.effective_ty(mir, cn) else { return false };
            c_ty == c_eff
                && mir.value_adjustments[cn.index()].is_none()
                && call_targets_owner_def(mir, plan, key, cn, owner_def)
        })
        .collect();
    if self_calls.is_empty() {
        return None;
    }

    let param_nodes: Vec<HirId> = mir.hir[key.node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Parameter)
        .map(|e| e.node)
        .collect();
    let fn_ty = key.effective_ty(mir, key.node).ok()?;
    let arg_tys = &mir.types[fn_ty.index()].arguments;
    if param_nodes.len() + 1 != arg_tys.len() {
        return None;
    }
    for &cn in &self_calls {
        if call_args_of(mir, cn).len() != param_nodes.len() {
            return None;
        }
    }

    let mut param_syms = Vec::with_capacity(param_nodes.len());
    let mut param_kinds = Vec::with_capacity(param_nodes.len());
    for (i, &p_node) in param_nodes.iter().enumerate() {
        let sym = mir.hir_symbols[p_node.index()]?;
        let p_ty = arg_tys[i];
        let can_opt = mir.value_adjustments[p_node.index()].is_none()
            && !param_captured_or_subject(mir, body, sym);
        let kind = if !can_opt {
            ParamPlanKind::Boxed
        } else if mir.types[p_ty.index()].constructor == T::Int {
            ParamPlanKind::UnboxedI64
        } else if mir.types[p_ty.index()].constructor == T::Bool {
            ParamPlanKind::UnboxedBool
        } else if is_sroa_eligible_ty(plan, mir, types, p_ty)
            && param_updated_in_self_calls(mir, &self_calls, i)
        {
            ParamPlanKind::SroaStruct(p_ty)
        } else {
            ParamPlanKind::Boxed
        };
        param_syms.push(sym);
        param_kinds.push(kind);
    }

    Some(SelfTcoPlan {
        owner_def,
        param_syms,
        param_kinds,
        self_calls,
    })
}

/// Checks whether a `let` binding's RHS is a freshly allocated struct/tuple expression.
pub(crate) fn is_fresh_struct_expr(mir: &Mir, types: &TypeRegistry, node: HirId, ty: TypeId) -> bool {
    match mir.hir[node.index()].kind {
        HirKind::Dict => {
            !matches!(mir.types[ty.index()].constructor, T::Dict)
                && plain_dict_fields(mir, node).is_some()
        }
        HirKind::Tuple => {
            let lay = &types.layouts[ty.index()];
            !lay.field_types.is_empty() && plain_tuple_items(mir, node).is_some()
        }
        HirKind::Binary(B::StructUpdate) => true,
        _ => false,
    }
}

/// Conservative local uniqueness check for FBIP `let x = fresh; ... x <~ { ... }`:
/// returns true iff `sym` is never captured, appears EXACTLY ONCE in `rest_nodes`
/// as `Role::Left` of a plain non-spread `StructUpdate` (no value_adjustments),
/// and nowhere else outside that update's `Role::Right`.
pub(crate) fn is_unique_fbip_let(mir: &Mir, sym: SymbolId, rest_nodes: &[HirId]) -> bool {
    let mut update_left_count = 0usize;
    let mut stack: Vec<(HirId, bool)> = rest_nodes.iter().map(|&n| (n, false)).collect();
    while let Some((cur, in_patch_right)) = stack.pop() {
        let h = &mir.hir[cur.index()];
        match h.kind {
            HirKind::Closure => {
                // Any reference inside a nested closure disqualifies unique in-place mutation.
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    let ih = &mir.hir[ic.index()];
                    if matches!(ih.kind, HirKind::Variable(_))
                        && symbol(mir, ic).ok() == Some(sym)
                    {
                        return false;
                    }
                    for e in &ih.children {
                        inner.push(e.node);
                    }
                }
                continue;
            }
            HirKind::Binary(B::StructUpdate) if !in_patch_right => {
                if let (Ok(left), Ok(right)) = (
                    child(mir, cur, Role::Left),
                    child(mir, cur, Role::Right),
                ) && matches!(mir.hir[left.index()].kind, HirKind::Variable(_))
                    && symbol(mir, left).ok() == Some(sym)
                {
                    if mir.value_adjustments[cur.index()].is_some()
                        || plain_dict_fields(mir, right).is_none()
                    {
                        return false;
                    }
                    update_left_count += 1;
                    if update_left_count > 1 {
                        return false;
                    }
                    // References to `sym` inside `right` are safe because all patched
                    // field values are evaluated into temps before any `StructSet`.
                    stack.push((right, true));
                    continue;
                }
            }
            HirKind::Variable(_) if !in_patch_right => {
                if symbol(mir, cur).ok() == Some(sym) {
                    return false;
                }
            }
            _ => {}
        }
        for e in &h.children {
            stack.push((e.node, in_patch_right));
        }
    }
    update_left_count == 1
}

impl Emitter<'_> {
    pub(crate) fn enter_self_tco(&mut self, plan: SelfTcoPlan) -> Result<(), String> {
        let mut param_modes = Vec::with_capacity(plan.param_syms.len());
        let mut sroa_by_sym = BTreeMap::new();
        for (i, (sym, kind)) in plan
            .param_syms
            .iter()
            .copied()
            .zip(plan.param_kinds)
            .enumerate()
        {
            let orig_local = i as u32 + 1;
            match kind {
                ParamPlanKind::Boxed => {
                    self.bindings.insert(sym, orig_local);
                    param_modes.push(TcoParamMode::Boxed(orig_local));
                }
                ParamPlanKind::UnboxedI64 => {
                    let ul = self.local(ValType::I64);
                    self.extend([
                        I::LocalGet(orig_local),
                        I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                        I::LocalSet(ul),
                    ]);
                    self.unboxed_i64_bindings.insert(sym, ul);
                    param_modes.push(TcoParamMode::UnboxedI64(ul));
                }
                ParamPlanKind::UnboxedBool => {
                    let ul = self.local(ValType::I32);
                    self.extend([
                        I::LocalGet(orig_local),
                        I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                        I::LocalSet(ul),
                    ]);
                    self.unboxed_bool_bindings.insert(sym, ul);
                    param_modes.push(TcoParamMode::UnboxedBool(ul));
                }
                ParamPlanKind::SroaStruct(ty) => {
                    let lay = self.types.layouts[ty.index()].clone();
                    let w_idx = lay.wasm_type.unwrap();
                    let loc_local = self.local(ValType::I64);
                    self.extend([
                        I::LocalGet(orig_local),
                        I::StructGet { struct_type_index: w_idx, field_index: 0 },
                        I::LocalSet(loc_local),
                    ]);
                    let mut fields = Vec::with_capacity(lay.field_types.len());
                    for (fi, (fname, &fty)) in lay
                        .field_names
                        .iter()
                        .zip(&lay.field_types)
                        .enumerate()
                    {
                        let f_idx = fi as u32 + 1;
                        let f_kind = match self.mir.types[fty.index()].constructor {
                            T::Int => {
                                let l = self.local(ValType::I64);
                                self.extend([
                                    I::LocalGet(orig_local),
                                    I::StructGet { struct_type_index: w_idx, field_index: f_idx },
                                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                                    I::LocalSet(l),
                                ]);
                                SroaFieldKind::I64(l)
                            }
                            T::Bool => {
                                let l = self.local(ValType::I32);
                                self.extend([
                                    I::LocalGet(orig_local),
                                    I::StructGet { struct_type_index: w_idx, field_index: f_idx },
                                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                                    I::LocalSet(l),
                                ]);
                                SroaFieldKind::Bool(l)
                            }
                            _ => {
                                let l = self.local_val(fty);
                                self.extend([
                                    I::LocalGet(orig_local),
                                    I::StructGet { struct_type_index: w_idx, field_index: f_idx },
                                    I::LocalSet(l),
                                ]);
                                SroaFieldKind::Ref(l)
                            }
                        };
                        fields.push(SroaField {
                            name: fname.clone(),
                            ty: fty,
                            kind: f_kind,
                        });
                    }
                    sroa_by_sym.insert(sym, i);
                    param_modes.push(TcoParamMode::SroaStruct {
                        ty,
                        wasm_type: w_idx,
                        loc_local,
                        fields,
                    });
                }
            }
        }
        self.emit(I::Block(BlockType::Empty));
        self.emit(I::Loop(BlockType::Empty));
        let loop_code_pos = self.code.len();
        self.self_tco = Some(SelfTcoCtx {
            owner_def: plan.owner_def,
            loop_code_pos,
            param_syms: plan.param_syms,
            param_modes,
            sroa_by_sym,
            self_calls: plan.self_calls,
        });
        Ok(())
    }

    pub(crate) fn exit_self_tco(&mut self) {
        if self.self_tco.take().is_some() {
            self.emit(I::End); // Loop
            self.emit(I::End); // Block
        }
    }

    fn tco_rel_depth(&self, loop_code_pos: usize) -> u32 {
        let mut depth = 0i32;
        for insn in &self.code[loop_code_pos..] {
            match insn {
                I::Block(_) | I::Loop(_) | I::If(_) => depth += 1,
                I::End => depth -= 1,
                _ => {}
            }
        }
        depth.max(0) as u32
    }

    pub(crate) fn try_read_sroa_var(&mut self, node: HirId) -> Result<Option<u32>, String> {
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Variable(_))
            || self.key.reference(self.mir, node).is_some()
        {
            return Ok(None);
        }
        let Ok(sym) = symbol(self.mir, node) else {
            return Ok(None);
        };
        let Some((ty, wasm_type, loc_local, fields)) = self.self_tco.as_ref().and_then(|ctx| {
            let &idx = ctx.sroa_by_sym.get(&sym)?;
            match &ctx.param_modes[idx] {
                TcoParamMode::SroaStruct {
                    ty,
                    wasm_type,
                    loc_local,
                    fields,
                } => Some((*ty, *wasm_type, *loc_local, fields.clone())),
                _ => None,
            }
        }) else {
            return Ok(None);
        };
        // Materialize struct on demand when escaping or returned.
        let mut boxed_fields = Vec::with_capacity(fields.len());
        for f in &fields {
            let v = match f.kind {
                SroaFieldKind::I64(l) => self.scalar_int_from(node, l)?,
                SroaFieldKind::Bool(l) => self.scalar_bool_from(node, l)?,
                SroaFieldKind::Ref(l) => l,
            };
            boxed_fields.push(v);
        }
        let out = self.local_val(ty);
        self.emit(I::LocalGet(loc_local));
        for v in boxed_fields {
            self.push_local(v);
        }
        self.extend([I::StructNew(wasm_type), I::LocalSet(out)]);
        Ok(Some(out))
    }

    pub(crate) fn lookup_sroa_field(
        &self,
        recv_node: HirId,
        field_name: &str,
        proj_idx: Option<usize>,
    ) -> Option<SroaField> {
        if !matches!(self.mir.hir[recv_node.index()].kind, HirKind::Variable(_))
            || self.key.reference(self.mir, recv_node).is_some()
        {
            return None;
        }
        let sym = symbol(self.mir, recv_node).ok()?;
        let ctx = self.self_tco.as_ref()?;
        let &pidx = ctx.sroa_by_sym.get(&sym)?;
        let TcoParamMode::SroaStruct { fields, .. } = &ctx.param_modes[pidx] else {
            return None;
        };
        if let Some(idx) = proj_idx {
            fields.get(idx).cloned()
        } else {
            fields.iter().find(|f| f.name == field_name).cloned()
        }
    }

    pub(crate) fn try_emit_sroa_field_boxed(
        &mut self,
        node: HirId,
        recv_node: HirId,
        field_name: &str,
        proj_idx: Option<usize>,
    ) -> Result<Option<u32>, String> {
        let Some(sf) = self.lookup_sroa_field(recv_node, field_name, proj_idx) else {
            return Ok(None);
        };
        let boxed = match sf.kind {
            SroaFieldKind::I64(l) => self.scalar_int_from(node, l)?,
            SroaFieldKind::Bool(l) => self.scalar_bool_from(node, l)?,
            SroaFieldKind::Ref(l) => l,
        };
        self.adapt(node, sf.ty, self.effective_ty(node)?, boxed)
            .map(Some)
    }

    pub(crate) fn try_emit_self_tco_call(&mut self, call_node: HirId) -> Result<Option<u32>, String> {
        let (loop_code_pos, param_syms, param_modes) = match &self.self_tco {
            Some(ctx) if ctx.self_calls.contains(&call_node) => (
                ctx.loop_code_pos,
                ctx.param_syms.clone(),
                ctx.param_modes.clone(),
            ),
            _ => return Ok(None),
        };
        let arg_nodes = self.call_arguments(call_node)?;
        if arg_nodes.len() != param_modes.len() {
            return Ok(None);
        }
        let fn_ty = self.key.effective_ty(self.mir, self.key.node)?;
        let ret_ty = *self.mir.types[fn_ty.index()].arguments.last().unwrap();

        // Phase 1: evaluate all argument updates into fresh temps (parallel semantics).
        enum PendingAssign {
            Set(u32, u32), // dst = src
        }
        let mut assigns: Vec<PendingAssign> = Vec::new();
        for (i, (&arg_node, mode)) in arg_nodes.iter().zip(&param_modes).enumerate() {
            match mode {
                TcoParamMode::Boxed(dst) => {
                    let arg_ty = self.mir.types[fn_ty.index()].arguments[i];
                    let raw = self.expression(arg_node)?;
                    let adapted = self.adapt(arg_node, self.effective_ty(arg_node)?, arg_ty, raw)?;
                    let tmp = self.local_val(arg_ty);
                    self.push_local(adapted);
                    self.emit(I::LocalSet(tmp));
                    assigns.push(PendingAssign::Set(*dst, tmp));
                }
                TcoParamMode::UnboxedI64(dst) => {
                    let tmp = self.local(ValType::I64);
                    let v = self.eval_i64_depth(arg_node, 0)?;
                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                    assigns.push(PendingAssign::Set(*dst, tmp));
                }
                TcoParamMode::UnboxedBool(dst) => {
                    let tmp = self.local(ValType::I32);
                    let v = self.eval_bool_depth(arg_node, 0)?;
                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                    assigns.push(PendingAssign::Set(*dst, tmp));
                }
                TcoParamMode::SroaStruct {
                    ty: s_ty,
                    wasm_type,
                    loc_local,
                    fields,
                } => {
                    let p_sym = param_syms[i];
                    // Fast path 1: `st <~ { f: e, ... }` where `st` is the exact same SROA param.
                    if matches!(self.mir.hir[arg_node.index()].kind, HirKind::Binary(B::StructUpdate))
                        && let (Ok(left), Ok(right)) = (
                            child(self.mir, arg_node, Role::Left),
                            child(self.mir, arg_node, Role::Right),
                        )
                        && matches!(self.mir.hir[left.index()].kind, HirKind::Variable(_))
                        && self.key.reference(self.mir, left).is_none()
                        && symbol(self.mir, left).ok() == Some(p_sym)
                        && self.mir.value_adjustments[arg_node.index()].is_none()
                        && let Some(patches) = plain_dict_fields(self.mir, right)
                    {
                        for (fname, fexpr) in patches {
                            let Some(sf) = fields.iter().find(|f| f.name == fname) else {
                                return Err("WasmGC: SROA patch field missing".into());
                            };
                            match sf.kind {
                                SroaFieldKind::I64(dst) => {
                                    let tmp = self.local(ValType::I64);
                                    let v = self.eval_i64_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Bool(dst) => {
                                    let tmp = self.local(ValType::I32);
                                    let v = self.eval_bool_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Ref(dst) => {
                                    let raw = self.expression(fexpr)?;
                                    let ad = self.adapt(fexpr, self.effective_ty(fexpr)?, sf.ty, raw)?;
                                    let tmp = self.local_val(sf.ty);
                                    self.push_local(ad);
                                    self.emit(I::LocalSet(tmp));
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                            }
                        }
                        continue;
                    }
                    // Fast path 2: plain struct/record literal (no StructNew).
                    if self.mir.value_adjustments[arg_node.index()].is_none()
                        && let Some(dict_fields) = plain_dict_fields(self.mir, arg_node)
                        && dict_fields.len() == fields.len()
                    {
                        let tmp_loc = self.local(ValType::I64);
                        self.push_node_loc(arg_node)?;
                        self.emit(I::LocalSet(tmp_loc));
                        assigns.push(PendingAssign::Set(*loc_local, tmp_loc));
                        for (fname, fexpr) in dict_fields {
                            let Some(sf) = fields.iter().find(|f| f.name == fname) else {
                                return Err("WasmGC: SROA literal field missing".into());
                            };
                            match sf.kind {
                                SroaFieldKind::I64(dst) => {
                                    let tmp = self.local(ValType::I64);
                                    let v = self.eval_i64_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Bool(dst) => {
                                    let tmp = self.local(ValType::I32);
                                    let v = self.eval_bool_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Ref(dst) => {
                                    let raw = self.expression(fexpr)?;
                                    let ad = self.adapt(fexpr, self.effective_ty(fexpr)?, sf.ty, raw)?;
                                    let tmp = self.local_val(sf.ty);
                                    self.push_local(ad);
                                    self.emit(I::LocalSet(tmp));
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                            }
                        }
                        continue;
                    }
                    // Fast path 3: plain tuple literal (no StructNew).
                    if self.mir.value_adjustments[arg_node.index()].is_none()
                        && let Some(items) = plain_tuple_items(self.mir, arg_node)
                        && items.len() == fields.len()
                    {
                        let tmp_loc = self.local(ValType::I64);
                        self.push_node_loc(arg_node)?;
                        self.emit(I::LocalSet(tmp_loc));
                        assigns.push(PendingAssign::Set(*loc_local, tmp_loc));
                        for (sf, fexpr) in fields.iter().zip(items) {
                            match sf.kind {
                                SroaFieldKind::I64(dst) => {
                                    let tmp = self.local(ValType::I64);
                                    let v = self.eval_i64_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Bool(dst) => {
                                    let tmp = self.local(ValType::I32);
                                    let v = self.eval_bool_depth(fexpr, 0)?;
                                    self.extend([I::LocalGet(v), I::LocalSet(tmp)]);
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                                SroaFieldKind::Ref(dst) => {
                                    let raw = self.expression(fexpr)?;
                                    let ad = self.adapt(fexpr, self.effective_ty(fexpr)?, sf.ty, raw)?;
                                    let tmp = self.local_val(sf.ty);
                                    self.push_local(ad);
                                    self.emit(I::LocalSet(tmp));
                                    assigns.push(PendingAssign::Set(dst, tmp));
                                }
                            }
                        }
                        continue;
                    }
                    // Fallback: evaluate struct expression and unpack fields.
                    let raw = self.expression(arg_node)?;
                    let sv = self.adapt(arg_node, self.effective_ty(arg_node)?, *s_ty, raw)?;
                    let tmp_loc = self.local(ValType::I64);
                    self.push_local(sv);
                    self.extend([
                        I::StructGet { struct_type_index: *wasm_type, field_index: 0 },
                        I::LocalSet(tmp_loc),
                    ]);
                    assigns.push(PendingAssign::Set(*loc_local, tmp_loc));
                    for (fi, sf) in fields.iter().enumerate() {
                        let f_idx = fi as u32 + 1;
                        match sf.kind {
                            SroaFieldKind::I64(dst) => {
                                let tmp = self.local(ValType::I64);
                                self.push_local(sv);
                                self.extend([
                                    I::StructGet { struct_type_index: *wasm_type, field_index: f_idx },
                                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                                    I::LocalSet(tmp),
                                ]);
                                assigns.push(PendingAssign::Set(dst, tmp));
                            }
                            SroaFieldKind::Bool(dst) => {
                                let tmp = self.local(ValType::I32);
                                self.push_local(sv);
                                self.extend([
                                    I::StructGet { struct_type_index: *wasm_type, field_index: f_idx },
                                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                                    I::LocalSet(tmp),
                                ]);
                                assigns.push(PendingAssign::Set(dst, tmp));
                            }
                            SroaFieldKind::Ref(dst) => {
                                let tmp = self.local_val(sf.ty);
                                self.push_local(sv);
                                self.extend([
                                    I::StructGet { struct_type_index: *wasm_type, field_index: f_idx },
                                    I::LocalSet(tmp),
                                ]);
                                assigns.push(PendingAssign::Set(dst, tmp));
                            }
                        }
                    }
                }
            }
        }

        // Phase 2: commit all temps simultaneously and jump to loop head.
        for PendingAssign::Set(dst, tmp) in assigns {
            self.push_local(tmp);
            self.emit(I::LocalSet(dst));
        }
        let depth = self.tco_rel_depth(loop_code_pos);
        self.emit(I::Br(depth));
        Ok(Some(self.local_val(ret_ty)))
    }
}
