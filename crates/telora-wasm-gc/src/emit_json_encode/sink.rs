//! `Special::JsonSink` exit specialization for `TransformService` / `ServiceCollection`
//! and inline `Value::Object` / `Value::Array` streaming directly into `TY_JSON_BUF` (L3).
use super::buffer::INITIAL_JSON_BUF_CAP;
use super::direct::{
    canonical_symbol, collect_direct_json_encode_types, is_direct_json_encode_target,
    pre_quoted_bytes, resolve_module_def, unwrap_type_apply,
};
use crate::{
    codegen::GLOBAL_CALL_DEPTH,
    emit::Emitter,
    host_abi::*,
    plan::{Key, Plan, Special, child, enum_selection, native_identity, symbol},
    types::{TY_BYTES, TY_JSON_BUF, TY_STR, TypeRegistry, ref_concrete},
};
use std::collections::BTreeSet;
use telora_core::mir::{
    HirId, HirKind, MemberSelection, Mir, Role, TypeConstructor as T, TypeId,
};
use wasm_encoder::{BlockType, Instruction as I};

impl Emitter<'_> {
    pub(crate) fn emit_json_sink_call_node(
        &mut self,
        loc_node: HirId,
        arg: HirId,
    ) -> Result<u32, String> {
        let buf_l = self.local(ref_concrete(true, TY_JSON_BUF));
        self.extend([
            I::I32Const(INITIAL_JSON_BUF_CAP),
            I::ArrayNewDefault(TY_BYTES),
            I::I32Const(0),
            I::StructNew(TY_JSON_BUF),
            I::LocalSet(buf_l),
        ]);
        self.emit_value_to_json_buf(buf_l, arg)?;
        let out = self.local(ref_concrete(true, TY_STR));
        self.push_node_loc(loc_node)?;
        self.extend([
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 0 },
            I::I32Const(0),
            I::LocalGet(buf_l),
            I::StructGet { struct_type_index: TY_JSON_BUF, field_index: 1 },
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    pub(crate) fn emit_json_sink_closure(&mut self) -> Result<(), String> {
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
        for (i, p_node) in params.iter().enumerate() {
            let sym = self.mir.hir_symbols[p_node.index()]
                .ok_or("WasmGC: JsonSink parameter has no stable symbol")?;
            self.bindings.insert(sym, i as u32);
        }
        let buf_l = params.len() as u32;
        let body = child(self.mir, self.key.node, Role::Body)?;
        self.emit_value_to_json_buf(buf_l, body)?;
        self.dec_call_depth();
        self.emit(I::I32Const(1));
        Ok(())
    }

    fn emit_value_to_json_buf(&mut self, buf_l: u32, node: HirId) -> Result<(), String> {
        let Some(value_ty_u32) = self.types.value_type else {
            return self.emit_value_to_json_fallback(buf_l, node);
        };
        match self.mir.hir[node.index()].kind {
            HirKind::TypeAscription => {
                return self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Value)?);
            }
            HirKind::Block => {
                let saved = self.bindings.clone();
                let saved_inst = self.local_instances.clone();
                self.block_bindings(node)?;
                let res = self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Result)?);
                self.bindings = saved;
                self.local_instances = saved_inst;
                return res;
            }
            HirKind::If => {
                let cond = self.eval_bool_i32(child(self.mir, node, Role::Condition)?)?;
                self.extend([I::LocalGet(cond), I::If(BlockType::Empty)]);
                self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Then)?)?;
                self.emit(I::Else);
                self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Else)?)?;
                self.emit(I::End);
                return Ok(());
            }
            HirKind::Match => {
                let input = self.expression(child(self.mir, node, Role::Value)?)?;
                let arms: Vec<HirId> = self.mir.hir[node.index()]
                    .children
                    .iter()
                    .filter(|e| e.role == Role::Arm)
                    .map(|e| e.node)
                    .collect();
                self.emit(I::Block(BlockType::Empty));
                for arm in arms {
                    let saved = self.bindings.clone();
                    self.emit(I::Block(BlockType::Empty));
                    self.pattern(child(self.mir, arm, Role::Pattern)?, input)?;
                    if let Ok(guard) = child(self.mir, arm, Role::Guard) {
                        let g = self.eval_bool_i32(guard)?;
                        self.extend([I::LocalGet(g), I::I32Eqz, I::BrIf(0)]);
                    }
                    self.emit_value_to_json_buf(buf_l, child(self.mir, arm, Role::Value)?)?;
                    self.extend([I::Br(1), I::End]);
                    self.bindings = saved;
                }
                self.emit_fail_code(node, ERROR_MATCH)?;
                self.emit(I::End);
                return Ok(());
            }
            HirKind::IfLet => {
                let val = self.expression(child(self.mir, node, Role::Value)?)?;
                let saved = self.bindings.clone();
                self.extend([I::Block(BlockType::Empty), I::Block(BlockType::Empty)]);
                self.pattern(child(self.mir, node, Role::Pattern)?, val)?;
                self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Then)?)?;
                self.extend([I::Br(1), I::End]);
                self.bindings = saved;
                self.emit_value_to_json_buf(buf_l, child(self.mir, node, Role::Else)?)?;
                self.emit(I::End);
                return Ok(());
            }
            HirKind::Field | HirKind::MethodTarget | HirKind::Variable(_) => {
                if let Some((variant_name, None)) =
                    match_value_variant_unit(self.mir, self.types, self.key, node)
                {
                    match variant_name {
                        "None" => self.emit_json_write_static_bytes(buf_l, b"null"),
                        "True" => self.emit_json_write_static_bytes(buf_l, b"true"),
                        "False" => self.emit_json_write_static_bytes(buf_l, b"false"),
                        _ => return self.emit_value_to_json_fallback(buf_l, node),
                    }
                    return Ok(());
                }
            }
            HirKind::Call => {
                if let Some((val_arg, src_ty)) =
                    match_codec_encode_call(self.mir, self.key, &self.plan.custom_encode_types, node)
                    && (self.plan.json_direct_encoders.contains_key(&src_ty)
                        || is_json_scalar(self.mir, src_ty)
                        || src_ty.index() as u32 == value_ty_u32)
                {
                    let v = self.expression(val_arg)?;
                    let v = self.adapt(val_arg, self.effective_ty(val_arg)?, src_ty, v)?;
                    return self.emit_json_encode_child(buf_l, src_ty, v);
                }
                if let Some((variant_name, arg_node)) =
                    match_value_variant_call(self.mir, self.types, self.key, node)
                {
                    match variant_name {
                        "Int" => {
                            let v = self.eval_i64(arg_node)?;
                            let write_int =
                                self.plan.fn_json_buf_write_int.expect("fn_json_buf_write_int");
                            self.push_buf_nonnull(buf_l);
                            self.extend([I::LocalGet(v), I::Call(write_int)]);
                            return Ok(());
                        }
                        "Float" => {
                            let v = self.expression(arg_node)?;
                            let fty = self.effective_ty(arg_node)?;
                            return self.emit_json_encode_child(buf_l, fty, v);
                        }
                        "String" => {
                            let v = self.expression(arg_node)?;
                            let write_str =
                                self.plan.fn_json_buf_write_str.expect("fn_json_buf_write_str");
                            self.push_buf_nonnull(buf_l);
                            self.push_str_slice(v);
                            self.emit(I::Call(write_str));
                            return Ok(());
                        }
                        "Array" if matches!(self.mir.hir[arg_node.index()].kind, HirKind::Array) => {
                            let items: Vec<HirId> = self.mir.hir[arg_node.index()]
                                .children
                                .iter()
                                .filter(|e| e.role == Role::Item)
                                .map(|e| e.node)
                                .collect();
                            if items
                                .iter()
                                .all(|&it| !matches!(self.mir.hir[it.index()].kind, HirKind::Spread))
                            {
                                self.emit_json_write_static_bytes(buf_l, b"[");
                                for (idx, item) in items.into_iter().enumerate() {
                                    if idx > 0 {
                                        self.emit_json_write_static_bytes(buf_l, b",");
                                    }
                                    self.emit_value_to_json_buf(buf_l, item)?;
                                }
                                self.emit_json_write_static_bytes(buf_l, b"]");
                                return Ok(());
                            }
                        }
                        "Object" => {
                            if let Some(fields) = static_dict_fields(self.mir, arg_node) {
                                return self.emit_value_object_to_json_buf(buf_l, fields);
                            }
                        }
                        _ => {}
                    }
                }
                if let Ok(callee) = child(self.mir, node, Role::Callee)
                    && let Some((impl_key, clo_key)) =
                        resolve_static_value_closure(self.mir, self.plan, self.types, self.key, callee)
                    && let Some(&sink_fn) = self.plan.json_sink_fns.get(&clo_key)
                {
                    let fn_ty = clo_key.effective_ty(self.mir, clo_key.node)?;
                    let sig = &self.mir.types[fn_ty.index()].arguments;
                    let arg_nodes: Vec<HirId> = self.mir.hir[node.index()]
                        .children
                        .iter()
                        .filter(|e| e.role == Role::Argument)
                        .map(|e| e.node)
                        .collect();
                    if arg_nodes.len() + 1 == sig.len() {
                        if let Some(ik) = impl_key {
                            let _ = self.call_demand(ik)?;
                        }
                        let mut adapted = Vec::with_capacity(arg_nodes.len());
                        for (i, &an) in arg_nodes.iter().enumerate() {
                            let raw = self.expression(an)?;
                            adapted.push(self.adapt(an, self.effective_ty(an)?, sig[i], raw)?);
                        }
                        for a in adapted {
                            self.push_local(a);
                        }
                        self.push_buf_nonnull(buf_l);
                        self.push_node_loc(node)?;
                        self.extend([I::Call(sink_fn), I::I32Eqz, I::If(BlockType::Empty)]);
                        self.return_failure()?;
                        self.emit(I::End);
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
        self.emit_value_to_json_fallback(buf_l, node)
    }

    fn emit_value_object_to_json_buf(
        &mut self,
        buf_l: u32,
        fields: Vec<(String, HirId)>,
    ) -> Result<(), String> {
        if fields.is_empty() {
            self.emit_json_write_static_bytes(buf_l, b"{}");
            return Ok(());
        }
        let sorted = fields.windows(2).all(|w| w[0].0 < w[1].0);
        if sorted {
            for (pos, (k, v_node)) in fields.into_iter().enumerate() {
                let prefix = pre_quoted_bytes(&k, if pos == 0 { b'{' } else { b',' }, b':');
                self.emit_json_write_static_bytes(buf_l, &prefix);
                self.emit_value_to_json_buf(buf_l, v_node)?;
            }
            self.emit_json_write_static_bytes(buf_l, b"}");
            return Ok(());
        }
        // Unsorted keys: pre-evaluate every field in source order so fail!/warn!/dbg! order is preserved.
        enum Prepared {
            Lit(&'static [u8]),
            Int(u32),
            Direct(TypeId, u32),
            Val(u32),
        }
        let mut prepared = Vec::with_capacity(fields.len());
        for (k, v_node) in fields {
            let p = if let Some((vn, None)) =
                match_value_variant_unit(self.mir, self.types, self.key, v_node)
            {
                match vn {
                    "None" => Prepared::Lit(b"null"),
                    "True" => Prepared::Lit(b"true"),
                    "False" => Prepared::Lit(b"false"),
                    _ => Prepared::Val(self.expression(v_node)?),
                }
            } else if let Some((vn, arg)) =
                match_value_variant_call(self.mir, self.types, self.key, v_node)
            {
                match vn {
                    "Int" => Prepared::Int(self.eval_i64(arg)?),
                    "Float" | "String" => {
                        let v = self.expression(arg)?;
                        Prepared::Direct(self.effective_ty(arg)?, v)
                    }
                    _ => Prepared::Val(self.expression(v_node)?),
                }
            } else if let Some((val_arg, src_ty)) =
                match_codec_encode_call(self.mir, self.key, &self.plan.custom_encode_types, v_node)
                && (self.plan.json_direct_encoders.contains_key(&src_ty)
                    || is_json_scalar(self.mir, src_ty)
                    || Some(src_ty.index() as u32) == self.types.value_type)
            {
                let v = self.expression(val_arg)?;
                let v = self.adapt(val_arg, self.effective_ty(val_arg)?, src_ty, v)?;
                Prepared::Direct(src_ty, v)
            } else {
                Prepared::Val(self.expression(v_node)?)
            };
            prepared.push((k, p));
        }
        prepared.sort_by(|a, b| a.0.cmp(&b.0));
        let write_int = self.plan.fn_json_buf_write_int.expect("fn_json_buf_write_int");
        let fn_val = self.plan.fn_json_stringify_val.expect("fn_json_stringify_val");
        for (pos, (k, p)) in prepared.into_iter().enumerate() {
            let prefix = pre_quoted_bytes(&k, if pos == 0 { b'{' } else { b',' }, b':');
            self.emit_json_write_static_bytes(buf_l, &prefix);
            match p {
                Prepared::Lit(b) => self.emit_json_write_static_bytes(buf_l, b),
                Prepared::Int(l) => {
                    self.push_buf_nonnull(buf_l);
                    self.extend([I::LocalGet(l), I::Call(write_int)]);
                }
                Prepared::Direct(ty, l) => self.emit_json_encode_child(buf_l, ty, l)?,
                Prepared::Val(l) => {
                    self.push_buf_nonnull(buf_l);
                    self.push_local(l);
                    self.push_call_loc();
                    self.extend([I::Call(fn_val), I::I32Eqz, I::If(BlockType::Empty)]);
                    self.return_failure()?;
                    self.emit(I::End);
                }
            }
        }
        self.emit_json_write_static_bytes(buf_l, b"}");
        Ok(())
    }

    fn emit_value_to_json_fallback(&mut self, buf_l: u32, node: HirId) -> Result<(), String> {
        let v = self.expression(node)?;
        if self.mir.types[self.effective_ty(node)?.index()].constructor == T::Never {
            self.emit(I::Unreachable);
            return Ok(());
        }
        let fn_val = self.plan.fn_json_stringify_val.expect("fn_json_stringify_val");
        self.push_buf_nonnull(buf_l);
        self.push_local(v);
        self.push_call_loc();
        self.extend([I::Call(fn_val), I::I32Eqz, I::If(BlockType::Empty)]);
        self.return_failure()?;
        self.emit(I::End);
        Ok(())
    }
}

#[inline]
pub(crate) fn is_json_scalar(mir: &Mir, ty: TypeId) -> bool {
    matches!(
        mir.types[ty.index()].constructor,
        T::Int | T::Float | T::Bool | T::String
    )
}

pub(crate) fn match_codec_encode_call(
    mir: &Mir,
    key: Key,
    custom_encode_types: &BTreeSet<TypeId>,
    call_node: HirId,
) -> Option<(HirId, TypeId)> {
    if !matches!(mir.hir[call_node.index()].kind, HirKind::Call) {
        return None;
    }
    let inner_callee = child(mir, call_node, Role::Callee).ok()?;
    let (inner_sym, inner_decl) = resolve_module_def(mir, key, inner_callee)?;
    let inner_def = &mir.symbols[inner_sym.index()];
    let inner_mod_id = inner_def
        .module
        .and_then(|m| mir.modules[m.index()].native.as_ref().map(|n| n.id))?;
    if inner_mod_id != 13 {
        return None;
    }
    let inner_args: Vec<HirId> = mir.hir[call_node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect();
    if native_identity(mir, inner_decl) == Some((13, "encode_with")) {
        let [_, val_arg] = inner_args.as_slice() else {
            return None;
        };
        Some((*val_arg, key.effective_ty(mir, *val_arg).ok()?))
    } else if inner_def.name == "encode" {
        let [val_arg] = inner_args.as_slice() else {
            return None;
        };
        let src_ty = key.effective_ty(mir, *val_arg).ok()?;
        (!custom_encode_types.contains(&src_ty)).then_some((*val_arg, src_ty))
    } else {
        None
    }
}

fn match_value_variant_unit<'a>(
    mir: &'a Mir,
    types: &'a TypeRegistry,
    key: Key,
    node: HirId,
) -> Option<(&'a str, Option<()>)> {
    let vty = types.value_type?;
    if key.effective_ty(mir, node).ok()?.index() as u32 != vty {
        return None;
    }
    let MemberSelection::EnumVariant { index } = enum_selection(mir, node)? else {
        return None;
    };
    let name = types.layouts[vty as usize].variant_names.get(index as usize)?;
    matches!(name.as_str(), "None" | "True" | "False").then_some((name.as_str(), None))
}

fn match_value_variant_call<'a>(
    mir: &'a Mir,
    types: &'a TypeRegistry,
    key: Key,
    node: HirId,
) -> Option<(&'a str, HirId)> {
    let vty = types.value_type?;
    if key.effective_ty(mir, node).ok()?.index() as u32 != vty {
        return None;
    }
    let callee = child(mir, node, Role::Callee).ok()?;
    let MemberSelection::EnumVariant { index } = enum_selection(mir, callee)? else {
        return None;
    };
    let args: Vec<HirId> = mir.hir[node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect();
    let [arg] = args.as_slice() else {
        return None;
    };
    let name = types.layouts[vty as usize].variant_names.get(index as usize)?;
    Some((name.as_str(), *arg))
}

fn static_dict_fields(mir: &Mir, node: HirId) -> Option<Vec<(String, HirId)>> {
    if !matches!(mir.hir[node.index()].kind, HirKind::Dict) {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for edge in &mir.hir[node.index()].children {
        if edge.role != Role::Field {
            continue;
        }
        let name_node = child(mir, edge.node, Role::Name).ok()?;
        let HirKind::Name(name) = &mir.hir[name_node.index()].kind else {
            return None;
        };
        let val = child(mir, edge.node, Role::Value).ok()?;
        if matches!(mir.hir[val.index()].kind, HirKind::Spread) || !seen.insert(name.clone()) {
            return None;
        }
        out.push((name.clone(), val));
    }
    Some(out)
}

fn closure_has_return(mir: &Mir, body: HirId) -> bool {
    let mut stack = vec![body];
    while let Some(cur) = stack.pop() {
        let h = &mir.hir[cur.index()];
        match h.kind {
            HirKind::Return => return true,
            HirKind::Closure => continue,
            _ => stack.extend(h.children.iter().map(|e| e.node)),
        }
    }
    false
}

fn unwrap_ascription(mir: &Mir, mut node: HirId) -> HirId {
    while matches!(mir.hir[node.index()].kind, HirKind::TypeAscription) {
        let Ok(next) = child(mir, node, Role::Value) else {
            break;
        };
        node = next;
    }
    node
}

pub(crate) fn resolve_static_value_closure(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    key: Key,
    callee: HirId,
) -> Option<(Option<Key>, Key)> {
    let vty = types.value_type?;
    let target = unwrap_type_apply(mir, callee)?;
    let (impl_key, clo_key) =
        if let Some(MemberSelection::TraitMember { implementation, .. }) =
            mir.member_selections[target.index()]
        {
            let inst = key
                .instance
                .and_then(|id| mir.generic_instances[id.index()].implementation(target))
                .or(mir.implementation_instances[target.index()]);
            let ik = inst
                .and_then(|id| plan.instances.get(&id))
                .or_else(|| implementation.and_then(|sym| plan.globals.get(&sym)))
                .copied()?;
            let name_node = child(mir, target, Role::Name).ok()?;
            let HirKind::Name(mname) = &mir.hir[name_node.index()].kind else {
                return None;
            };
            let mut dict = unwrap_ascription(mir, child(mir, ik.node, Role::Value).ok()?);
            while matches!(mir.hir[dict.index()].kind, HirKind::Block) {
                dict = unwrap_ascription(mir, child(mir, dict, Role::Result).ok()?);
            }
            if !matches!(mir.hir[dict.index()].kind, HirKind::Dict) {
                return None;
            }
            let field_val = mir.hir[dict.index()].children.iter().find_map(|e| {
                if e.role != Role::Field {
                    return None;
                }
                let nn = child(mir, e.node, Role::Name).ok()?;
                match &mir.hir[nn.index()].kind {
                    HirKind::Name(n) if n == mname => child(mir, e.node, Role::Value).ok(),
                    _ => None,
                }
            })?;
            let fv = unwrap_ascription(mir, field_val);
            let ck = if matches!(mir.hir[fv.index()].kind, HirKind::Closure) {
                Key {
                    node: fv,
                    instance: ik.instance,
                    callable: true,
                    special: Special::Normal,
                }
            } else {
                let (_, inner) = resolve_static_value_closure(mir, plan, types, ik, fv)?;
                inner
            };
            (Some(ik), ck)
        } else {
            let def_key = if let Some(inst) = key.reference(mir, target) {
                if plan.local_instances.contains(&inst) {
                    return None;
                }
                *plan.instances.get(&inst)?
            } else if matches!(
                mir.hir[target.index()].kind,
                HirKind::Variable(_) | HirKind::Field | HirKind::MethodTarget
            ) {
                let sym = canonical_symbol(mir, symbol(mir, target).ok()?);
                *plan.globals.get(&sym)?
            } else {
                return None;
            };
            let rhs = unwrap_ascription(mir, child(mir, def_key.node, Role::Value).ok()?);
            if !matches!(mir.hir[rhs.index()].kind, HirKind::Closure) {
                return None;
            }
            let ck = Key {
                node: rhs,
                instance: def_key.instance,
                callable: true,
                special: Special::Normal,
            };
            (None, ck)
        };
    if !plan.functions.contains_key(&clo_key) || plan.env_types.contains_key(&clo_key) {
        return None;
    }
    let fn_ty = clo_key.effective_ty(mir, clo_key.node).ok()?;
    let ret_ty = *mir.types[fn_ty.index()].arguments.last()?;
    if mir.types[fn_ty.index()].constructor != T::Function || ret_ty.index() as u32 != vty {
        return None;
    }
    let body = child(mir, clo_key.node, Role::Body).ok()?;
    if closure_has_return(mir, body) {
        return None;
    }
    Some((impl_key, clo_key))
}

pub(crate) fn is_json_stringify_call(mir: &Mir, key: Key, node: HirId) -> Option<HirId> {
    if !matches!(mir.hir[node.index()].kind, HirKind::Call) {
        return None;
    }
    let callee = child(mir, node, Role::Callee).ok()?;
    let (_, decl) = resolve_module_def(mir, key, callee)?;
    if native_identity(mir, decl) != Some((17, "stringify")) {
        return None;
    }
    let args: Vec<HirId> = mir.hir[node.index()]
        .children
        .iter()
        .filter(|e| e.role == Role::Argument)
        .map(|e| e.node)
        .collect();
    let [arg] = args.as_slice() else {
        return None;
    };
    Some(*arg)
}

pub(crate) fn expr_benefits_from_json_sink(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    key: Key,
    node: HirId,
) -> bool {
    match mir.hir[node.index()].kind {
        HirKind::TypeAscription => child(mir, node, Role::Value)
            .is_ok_and(|v| expr_benefits_from_json_sink(mir, plan, types, key, v)),
        HirKind::Block => child(mir, node, Role::Result)
            .is_ok_and(|v| expr_benefits_from_json_sink(mir, plan, types, key, v)),
        HirKind::If | HirKind::IfLet => {
            child(mir, node, Role::Then)
                .is_ok_and(|v| expr_benefits_from_json_sink(mir, plan, types, key, v))
                || child(mir, node, Role::Else)
                    .is_ok_and(|v| expr_benefits_from_json_sink(mir, plan, types, key, v))
        }
        HirKind::Match => mir.hir[node.index()]
            .children
            .iter()
            .filter(|e| e.role == Role::Arm)
            .any(|e| {
                child(mir, e.node, Role::Value)
                    .is_ok_and(|b| expr_benefits_from_json_sink(mir, plan, types, key, b))
            }),
        HirKind::Field | HirKind::MethodTarget | HirKind::Variable(_) => {
            match_value_variant_unit(mir, types, key, node).is_some()
        }
        HirKind::Call => {
            if match_codec_encode_call(mir, key, &plan.custom_encode_types, node).is_some() {
                return true;
            }
            if let Some((vn, arg)) = match_value_variant_call(mir, types, key, node)
                && matches!(vn, "Int" | "Float" | "String" | "Array" | "Object")
            {
                let _ = arg;
                return true;
            }
            child(mir, node, Role::Callee)
                .ok()
                .and_then(|c| resolve_static_value_closure(mir, plan, types, key, c))
                .is_some_and(|(_, ck)| plan.json_sink_fns.contains_key(&ck))
        }
        _ => false,
    }
}

pub(crate) fn collect_json_sink_expr(
    mir: &Mir,
    plan: &Plan,
    types: &TypeRegistry,
    key: Key,
    node: HirId,
    direct_encode_types: &mut BTreeSet<TypeId>,
    sink_worklist: &mut Vec<Key>,
    sink_seen: &mut BTreeSet<Key>,
) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        match mir.hir[cur.index()].kind {
            HirKind::TypeAscription => {
                if let Ok(v) = child(mir, cur, Role::Value) {
                    stack.push(v);
                }
            }
            HirKind::Block => {
                if let Ok(r) = child(mir, cur, Role::Result) {
                    stack.push(r);
                }
            }
            HirKind::If | HirKind::IfLet => {
                if let Ok(t) = child(mir, cur, Role::Then) {
                    stack.push(t);
                }
                if let Ok(e) = child(mir, cur, Role::Else) {
                    stack.push(e);
                }
            }
            HirKind::Match => {
                for edge in &mir.hir[cur.index()].children {
                    if edge.role == Role::Arm
                        && let Ok(b) = child(mir, edge.node, Role::Value)
                    {
                        stack.push(b);
                    }
                }
            }
            HirKind::Call => {
                if let Some((_, src_ty)) =
                    match_codec_encode_call(mir, key, &plan.custom_encode_types, cur)
                    && is_direct_json_encode_target(mir, plan, types, src_ty, &mut BTreeSet::new())
                {
                    collect_direct_json_encode_types(
                        mir,
                        plan,
                        types,
                        src_ty,
                        false,
                        direct_encode_types,
                    );
                    continue;
                }
                if let Some((vn, arg)) = match_value_variant_call(mir, types, key, cur) {
                    match vn {
                        "Array" if matches!(mir.hir[arg.index()].kind, HirKind::Array) => {
                            for e in &mir.hir[arg.index()].children {
                                if e.role == Role::Item
                                    && !matches!(mir.hir[e.node.index()].kind, HirKind::Spread)
                                {
                                    stack.push(e.node);
                                }
                            }
                            continue;
                        }
                        "Object" => {
                            if let Some(fields) = static_dict_fields(mir, arg) {
                                for (_, v) in fields {
                                    stack.push(v);
                                }
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
                if let Ok(callee) = child(mir, cur, Role::Callee)
                    && let Some((_, ck)) = resolve_static_value_closure(mir, plan, types, key, callee)
                    && sink_seen.insert(ck)
                {
                    sink_worklist.push(ck);
                }
            }
            _ => {}
        }
    }
}
