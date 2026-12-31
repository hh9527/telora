//! Execution closure planner for WasmGC code generation.
use crate::{host_abi::HOST_IMPORT_COUNT, sdk::SdkOpKind, types::TypeRegistry};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::mir::{
    AbiImportSpec, EvidenceNode, GenericInstanceId, HirId, HirKind, MemberSelection, Mir,
    ResolveState, Role, SealedExecutable, StagedCallRecord, SymbolId, TypeConstructor as T,
    TypeId, TypeState, ValueMaterialization,
};
use telora_core::syntax::kinds::{BinaryOperator as B, BindingKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub node: HirId,
    pub instance: Option<GenericInstanceId>,
    pub callable: bool,
    pub special: Special,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnboxedRet {
    I64,
    BoolI32,
}

#[derive(Clone, Debug)]
pub struct UnboxedSig {
    pub param_is_i64: Vec<bool>,
    pub param_is_bool: Vec<bool>,
    pub ret_kind: UnboxedRet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Special {
    Normal,
    Configured,
    Unboxed,
    JsonDecodeDirect(TypeId),
    JsonEncodeDirect(TypeId),
    JsonSink,
    StaticDecode(TypeId),
    RegexParser(usize),
    Equal(TypeId),
    Parse(TypeId),
    Encode(TypeId, TypeId),
    Decode(TypeId, TypeId),
    DecodeVariant(TypeId, TypeId, u32),
    NeverCoerce(TypeId, TypeId),
    SdkAbiWrapper(SymbolId),
}

impl Key {
    pub fn effective_ty(self, mir: &Mir, node: HirId) -> Result<TypeId, String> {
        if self.special != Special::Configured
            && let Some(slot) = mir.value_adjustments[node.index()]
        {
            return match self.instance {
                Some(id) => mir.generic_instances[id.index()]
                    .adjustment(node)
                    .ok_or_else(|| "WasmGC: missing sealed adjustment".into()),
                None => match mir.ty_slots[slot.index()] {
                    TypeState::Known(ty) => Ok(ty),
                    _ => Err("WasmGC: unsealed adjustment".into()),
                },
            };
        }
        self.ty(mir, node)
    }

    pub fn ty(self, mir: &Mir, node: HirId) -> Result<TypeId, String> {
        if self.special == Special::Configured && node == self.node {
            let original = Self {
                special: Special::Normal,
                ..self
            }
            .ty(mir, node)?;
            return mir.types[original.index()]
                .arguments
                .last()
                .copied()
                .ok_or_else(|| "WasmGC: missing configured signature".into());
        }
        if let Some(instance) = self.instance {
            return mir.generic_instances[instance.index()]
                .ty(node)
                .ok_or_else(|| format!("WasmGC: instance lacks sealed type for {node:?}"));
        }
        match mir.ty_slots[node.index()] {
            TypeState::Known(ty) => Ok(ty),
            _ => Err(format!("WasmGC: node {node:?} has no sealed type")),
        }
    }

    pub fn result_type(self, mir: &Mir) -> Result<TypeId, String> {
        Ok(match self.special {
            Special::Equal(_) => unreachable!("Equal returns i32"),
            Special::JsonEncodeDirect(_) => unreachable!("JsonEncodeDirect returns i32"),
            Special::JsonSink => unreachable!("JsonSink returns i32"),
            Special::Parse(target)
            | Special::Encode(_, target)
            | Special::Decode(_, target)
            | Special::DecodeVariant(_, target, _)
            | Special::JsonDecodeDirect(target)
            | Special::StaticDecode(target) => target,
            Special::RegexParser(index) => self.ty(mir, mir.regex_parsers[index].regex_expr)?,
            Special::NeverCoerce(_, expected) => *mir.types[expected.index()]
                .arguments
                .last()
                .ok_or("WasmGC: missing NeverCoerce return type")?,
            Special::SdkAbiWrapper(_) => {
                return Err("WasmGC: SdkAbiWrapper result type comes from Value type".into());
            }
            Special::Normal | Special::Configured | Special::Unboxed if self.callable => {
                let signature = self.effective_ty(mir, self.node)?;
                *mir.types[signature.index()]
                    .arguments
                    .last()
                    .ok_or("WasmGC: missing sealed function result")?
            }
            Special::Normal | Special::Configured | Special::Unboxed => {
                self.effective_ty(mir, self.node)?
            }
        })
    }

    pub fn reference(self, mir: &Mir, node: HirId) -> Option<GenericInstanceId> {
        match self.instance {
            Some(instance) => mir.generic_instances[instance.index()].reference(node),
            None => mir.generic_references[node.index()].and_then(|r| r.instance()),
        }
    }
}

pub fn abi_import_spec(mir: &Mir, node: HirId) -> Option<&AbiImportSpec> {
    if !matches!(
        mir.hir[node.index()].kind,
        HirKind::Binding {
            kind: BindingKind::Def,
            ..
        }
    ) {
        return None;
    }
    let sym = mir.hir_symbols[node.index()]?;
    mir.abi_imports.get(&sym)
}

pub fn native_identity(mir: &Mir, node: HirId) -> Option<(u32, &str)> {
    if !matches!(
        mir.hir[node.index()].kind,
        HirKind::Binding {
            kind: BindingKind::Native,
            ..
        }
    ) {
        return None;
    }
    let symbol = &mir.symbols[mir.hir_symbols[node.index()]?.index()];
    Some((
        mir.modules[symbol.module?.index()].native.as_ref()?.id,
        &symbol.name,
    ))
}

pub fn enum_selection(mir: &Mir, node: HirId) -> Option<MemberSelection> {
    mir.value_materializations[node.index()].map(|fact| match fact {
        ValueMaterialization::Boolean(v) => MemberSelection::Boolean(v),
        ValueMaterialization::EnumVariant { index } => MemberSelection::EnumVariant { index },
        ValueMaterialization::NewtypeConstructor => MemberSelection::NewtypeConstructor,
    })
}

pub fn child(mir: &Mir, node: HirId, role: Role) -> Result<HirId, String> {
    mir.hir[node.index()]
        .children
        .iter()
        .find(|e| e.role == role)
        .map(|e| e.node)
        .ok_or_else(|| format!("WasmGC: missing {role:?} child at {node:?}"))
}

pub fn symbol(mir: &Mir, node: HirId) -> Result<SymbolId, String> {
    let slot = mir.hir[node.index()]
        .resolution
        .ok_or("WasmGC: missing reference slot")?;
    match mir.resolve_slots[slot.index()] {
        ResolveState::Bound(symbol) => Ok(symbol),
        _ => Err("WasmGC: executable reference is not resolved".into()),
    }
}

pub struct Plan {
    pub root: Key,
    pub functions: BTreeMap<Key, u32>,
    pub constructor_aliases: BTreeMap<Key, Key>,
    pub globals: BTreeMap<SymbolId, Key>,
    pub instances: BTreeMap<GenericInstanceId, Key>,
    pub local_instances: BTreeSet<GenericInstanceId>,
    pub demands: BTreeMap<Key, u32>,
    pub captures: BTreeMap<Key, Vec<SymbolId>>,
    pub capture_types: BTreeMap<Key, Vec<TypeId>>,
    pub instance_captures: BTreeMap<Key, Vec<GenericInstanceId>>,
    pub env_types: BTreeMap<Key, u32>,
    pub regex_parsers: BTreeMap<usize, Key>,
    pub checks: BTreeMap<usize, Key>,
    pub comparisons: BTreeMap<TypeId, Key>,
    pub parsers: BTreeMap<TypeId, Key>,
    pub parser_evidence: BTreeMap<TypeId, usize>,
    pub display_evidence: BTreeMap<TypeId, usize>,
    pub parse_codecs: BTreeSet<TypeId>,
    pub display_codecs: BTreeSet<TypeId>,
    pub string_type: Option<TypeId>,
    pub service_diag_array_ty: Option<TypeId>,
    pub never_coercions: BTreeMap<(TypeId, TypeId), Key>,
    pub declared_funcs: BTreeSet<u32>,
    pub fn_bytes_eq: u32,
    pub fn_bytes_cmp: u32,
    pub fn_int_to_bytes: u32,
    pub fn_bytes_concat: u32,
    pub fn_int_dec_len: u32,
    pub fn_write_int_bytes: u32,
    pub fn_fmt_fill: u32,
    pub fn_fmt_render: u32,
    pub fn_fmt_json_escape: u32,
    pub fn_fmt_eq: u32,
    pub fn_json_parse_val: Option<u32>,
    pub fn_json_parse: Option<u32>,
    pub regex_dfas: Vec<crate::emit_regex_dfa::CompiledDfa>,
    pub fn_regex_dfa_match: Option<u32>,
    pub direct_def_fns: BTreeMap<Key, u32>,
    pub closure_owner_def: BTreeMap<Key, Key>,
    pub unboxed_def_fns: BTreeMap<Key, (u32, UnboxedSig)>,
    pub json_direct_decoders: BTreeMap<TypeId, u32>,
    pub static_decoders: BTreeMap<TypeId, u32>,
    pub json_decode_closures: BTreeMap<Key, (TypeId, TypeId, u32)>,
    pub fn_json_buf_ensure: Option<u32>,
    pub fn_json_buf_write_raw: Option<u32>,
    pub fn_json_buf_write_int: Option<u32>,
    pub fn_json_buf_write_str: Option<u32>,
    pub fn_json_stringify_val: Option<u32>,
    pub fn_par_grow_i32: Option<u32>,
    pub fn_par_lex_token: Option<u32>,
    pub fn_par_lex_one: Option<u32>,
    pub fn_par_ensure: Option<u32>,
    pub fn_par_peek_nt_slow: Option<u32>,
    pub custom_encode_types: BTreeSet<TypeId>,
    pub json_direct_encoders: BTreeMap<TypeId, u32>,
    pub json_encode_closures: BTreeMap<Key, (TypeId, u32)>,
    pub json_sink_fns: BTreeMap<Key, u32>,
}

impl Plan {
    pub fn new(executable: &SealedExecutable<'_>, types: &mut TypeRegistry) -> Result<Self, String> {
        Self::new_with_sdk(executable, types, &[])
    }

    pub fn new_with_sdk(
        executable: &SealedExecutable<'_>,
        types: &mut TypeRegistry,
        sdk_ops: &[(SymbolId, SdkOpKind)],
    ) -> Result<Self, String> {
        Self::new_with_sdk_and_js(executable, types, sdk_ops, &[], false)
    }

    pub fn new_with_sdk_and_js(
        executable: &SealedExecutable<'_>,
        types: &mut TypeRegistry,
        sdk_ops: &[(SymbolId, SdkOpKind)],
        sdk_stage0: &[SymbolId],
        emit_js_json: bool,
    ) -> Result<Self, String> {
        let mir = executable.sealed_mir().mir();
        let root = Key {
            node: executable.root(),
            instance: None,
            callable: false,
            special: Special::Normal,
        };
        let mut plan = Self {
            root,
            functions: BTreeMap::new(),
            constructor_aliases: BTreeMap::new(),
            globals: BTreeMap::new(),
            instances: BTreeMap::new(),
            local_instances: BTreeSet::new(),
            demands: BTreeMap::new(),
            captures: BTreeMap::new(),
            capture_types: BTreeMap::new(),
            instance_captures: BTreeMap::new(),
            env_types: BTreeMap::new(),
            regex_parsers: BTreeMap::new(),
            checks: BTreeMap::new(),
            comparisons: BTreeMap::new(),
            parsers: BTreeMap::new(),
            parser_evidence: BTreeMap::new(),
            display_evidence: BTreeMap::new(),
            parse_codecs: BTreeSet::new(),
            display_codecs: BTreeSet::new(),
            string_type: types.string_type,
            service_diag_array_ty: None,
            never_coercions: BTreeMap::new(),
            declared_funcs: BTreeSet::new(),
            fn_bytes_eq: 0,
            fn_bytes_cmp: 0,
            fn_int_to_bytes: 0,
            fn_bytes_concat: 0,
            fn_int_dec_len: 0,
            fn_write_int_bytes: 0,
            fn_fmt_fill: 0,
            fn_fmt_render: 0,
            fn_fmt_json_escape: 0,
            fn_fmt_eq: 0,
            fn_json_parse_val: None,
            fn_json_parse: None,
            regex_dfas: Vec::new(),
            fn_regex_dfa_match: None,
            direct_def_fns: BTreeMap::new(),
            closure_owner_def: BTreeMap::new(),
            unboxed_def_fns: BTreeMap::new(),
            json_direct_decoders: BTreeMap::new(),
            static_decoders: BTreeMap::new(),
            json_decode_closures: BTreeMap::new(),
            fn_json_buf_ensure: None,
            fn_json_buf_write_raw: None,
            fn_json_buf_write_int: None,
            fn_json_buf_write_str: None,
            fn_json_stringify_val: None,
            fn_par_grow_i32: None,
            fn_par_lex_token: None,
            fn_par_lex_one: None,
            fn_par_ensure: None,
            fn_par_peek_nt_slow: None,
            custom_encode_types: BTreeSet::new(),
            json_direct_encoders: BTreeMap::new(),
            json_encode_closures: BTreeMap::new(),
            json_sink_fns: BTreeMap::new(),
        };

        for &sym in executable.globals() {
            if !mir.symbol_generics[sym.index()].is_empty() {
                continue;
            }
            let node = *mir.symbols[sym.index()]
                .declarations
                .last()
                .ok_or("WasmGC: missing global declaration")?;
            if executable
                .closure()
                .nodes()
                .binary_search(&telora_core::mir::ExecutionRoot {
                    node,
                    instance: None,
                })
                .is_err()
            {
                continue;
            }
            let key = Key {
                node,
                instance: None,
                callable: false,
                special: Special::Normal,
            };
            plan.globals.insert(sym, key);
            plan.functions.insert(key, 0);
            plan.demands.insert(key, 0);
        }

        for &instance in executable.instances() {
            let sym = mir.generic_instances[instance.index()].symbol;
            let node = *mir.symbols[sym.index()]
                .declarations
                .last()
                .ok_or("WasmGC: missing instance declaration")?;
            let key = Key {
                node,
                instance: Some(instance),
                callable: false,
                special: Special::Normal,
            };
            plan.instances.insert(instance, key);
            if !executable.globals().contains(&sym) {
                plan.local_instances.insert(instance);
                continue;
            }
            plan.functions.insert(key, 0);
            plan.demands.insert(key, 0);
        }

        for r in executable.closure().nodes() {
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            let is_ctor = enum_selection(mir, r.node).is_some_and(|s| {
                matches!(
                    s,
                    MemberSelection::EnumVariant { .. } | MemberSelection::NewtypeConstructor
                )
            }) && mir.required_types[r.node.index()]
                && key.ty(mir, r.node).is_ok_and(|ty| mir.types[ty.index()].constructor == T::Function);
            if matches!(
                mir.hir[r.node.index()].kind,
                HirKind::Closure
                    | HirKind::Binding {
                        kind: BindingKind::Native,
                        ..
                    }
            ) || abi_import_spec(mir, r.node).is_some()
                || is_ctor
            {
                plan.functions.insert(key, 0);
                if matches!(native_identity(mir, r.node), Some((17, "stringify_pretty"))) {
                    plan.functions.insert(
                        Key {
                            special: Special::Configured,
                            ..key
                        },
                        0,
                    );
                } else if matches!(native_identity(mir, r.node), Some((26, "service_reply")))
                    && let Ok(fn_ty) = key.ty(mir, r.node)
                    && mir.types[fn_ty.index()].arguments.len() == 4
                {
                    plan.service_diag_array_ty = Some(mir.types[fn_ty.index()].arguments[2]);
                }
            }
        }

        for &index in executable.regex_parsers() {
            let parser = &mir.regex_parsers[index];
            let key = Key {
                node: parser.regex_expr,
                instance: parser.instance,
                callable: false,
                special: Special::RegexParser(index),
            };
            plan.regex_parsers.insert(index, key);
            plan.functions.insert(key, 0);
            plan.demands.insert(key, 0);
        }

        for &index in executable.checks() {
            let check = &mir.construction_checks[index];
            let key = Key {
                node: check.checker,
                instance: check.instance,
                callable: false,
                special: Special::Normal,
            };
            if !check.concrete || key.ty(mir, key.node)? != check.signature {
                return Err("WasmGC: checker signature is not sealed".into());
            }
            plan.checks.insert(index, key);
            plan.functions.insert(key, 0);
            plan.demands.insert(key, 0);
        }

        plan.functions.insert(plan.root, 0);
        plan.demands.insert(plan.root, 0);

        plan.plan_comparisons(executable, types)?;
        plan.plan_encoders(executable, types, sdk_ops)?;
        plan.plan_decoders(executable, types, sdk_ops, sdk_stage0, emit_js_json)?;
        plan.plan_parsers(executable, types)?;
        plan.plan_never_coercions(executable, types);

        for &(rt_sym, kind) in sdk_ops {
            if kind != SdkOpKind::AbiExport {
                continue;
            }
            let rt_key = *plan
                .globals
                .get(&rt_sym)
                .ok_or("WasmGC SDK abi_export missing from sealed plan")?;
            let wrapper_key = Key {
                node: rt_key.node,
                instance: None,
                callable: true,
                special: Special::SdkAbiWrapper(rt_sym),
            };
            plan.functions.insert(wrapper_key, 0);
        }

        // Canonicalize constructor aliases.
        let mut constructors = BTreeMap::new();
        for key in plan.functions.keys().copied().collect::<Vec<_>>() {
            if !key.callable || key.special != Special::Normal {
                continue;
            }
            let Some(fact @ ValueMaterialization::EnumVariant { .. }) =
                mir.value_materializations[key.node.index()]
            else {
                continue;
            };
            let identity = (key.ty(mir, key.node)?, fact);
            let canonical = *constructors.entry(identity).or_insert(key);
            plan.constructor_aliases.insert(key, canonical);
            if canonical != key {
                plan.functions.remove(&key);
            }
        }

        for (index, function) in plan.functions.values_mut().enumerate() {
            *function = HOST_IMPORT_COUNT + index as u32;
        }
        for (index, slot) in plan.demands.values_mut().enumerate() {
            *slot = index as u32;
        }

        // Compute closure captures and register closure env structs inside `types` rec group.
        for &key in plan.functions.keys().filter(|k| k.callable) {
            if matches!(
                key.special,
                Special::Equal(_)
                    | Special::Parse(_)
                    | Special::Encode(_, _)
                    | Special::Decode(_, _)
                    | Special::DecodeVariant(_, _, _)
                    | Special::NeverCoerce(_, _)
                    | Special::SdkAbiWrapper(_)
            ) || abi_import_spec(mir, key.node).is_some()
            {
                continue;
            }
            let mut pending = vec![key.node];
            let mut declared = BTreeSet::new();
            let mut referenced = BTreeMap::new();
            let mut instances = BTreeSet::new();
            while let Some(node) = pending.pop() {
                let syntax = &mir.hir[node.index()];
                if matches!(
                    syntax.kind,
                    HirKind::Binding { .. } | HirKind::Parameter | HirKind::PatternName(_)
                ) && let Some(sym) = mir.hir_symbols[node.index()]
                {
                    declared.insert(sym);
                }
                if let Some(slot) = syntax.resolution
                    && let ResolveState::Bound(sym) = mir.resolve_slots[slot.index()]
                    && !executable.globals().contains(&sym)
                    && !(matches!(syntax.kind, HirKind::ConstructorPattern | HirKind::PatternName(_))
                        && matches!(
                            mir.member_selections[node.index()],
                            Some(
                                MemberSelection::Boolean(_)
                                    | MemberSelection::EnumVariant { .. }
                                    | MemberSelection::NewtypePattern
                            )
                        ))
                    && !matches!(
                        enum_selection(mir, node),
                        Some(
                            MemberSelection::Boolean(_)
                                | MemberSelection::EnumVariant { .. }
                                | MemberSelection::NewtypeConstructor
                                | MemberSelection::NewtypePattern
                        )
                    )
                    && matches!(
                        mir.symbols[sym.index()].kind,
                        telora_core::mir::SymbolKind::Parameter
                            | telora_core::mir::SymbolKind::Pattern
                            | telora_core::mir::SymbolKind::Declaration(
                                BindingKind::Let | BindingKind::Def | BindingKind::Decl
                            )
                    )
                {
                    if let Some(inst) = key.reference(mir, node)
                        && plan.local_instances.contains(&inst)
                    {
                        instances.insert(inst);
                    } else if mir.symbol_generics[sym.index()].is_empty() {
                        referenced.insert(sym, key.effective_ty(mir, node)?);
                    }
                }
                if matches!(syntax.kind, HirKind::Quote) {
                    pending.extend(mir.quote_runtime_splices(node));
                } else {
                    pending.extend(syntax.children.iter().map(|e| e.node));
                }
            }
            let captures: Vec<_> = referenced
                .into_iter()
                .filter(|(s, _)| !declared.contains(s))
                .collect();
            let inst_caps: Vec<_> = instances
                .into_iter()
                .filter(|id| !declared.contains(&mir.generic_instances[id.index()].symbol))
                .collect();
            let mut env_fields: Vec<TypeId> = captures.iter().map(|(_, ty)| *ty).collect();
            for inst in &inst_caps {
                env_fields.push(mir.generic_instances[inst.index()].signature);
            }
            if !env_fields.is_empty() {
                let env_ty = types.alloc_env_struct(&env_fields);
                plan.env_types.insert(key, env_ty);
            }
            plan.captures
                .insert(key, captures.iter().map(|(s, _)| *s).collect());
            plan.capture_types
                .insert(key, captures.into_iter().map(|(_, t)| t).collect());
            plan.instance_captures.insert(key, inst_caps);
        }

        // Collect all functions potentially referenced by ref.func (all callable keys in functions).
        // First plan unboxed specializations for eligible zero-capture `def` closures and re-index.
        let unboxed_candidates: Vec<(Key, Key, UnboxedSig)> = plan
            .globals
            .values()
            .chain(plan.instances.values())
            .copied()
            .filter_map(|k| {
                let HirKind::Binding {
                    kind: BindingKind::Def,
                    ..
                } = mir.hir[k.node.index()].kind
                else {
                    return None;
                };
                let rhs = child(mir, k.node, Role::Value).ok()?;
                if !matches!(mir.hir[rhs.index()].kind, HirKind::Closure)
                    || k.ty(mir, k.node).ok() != k.effective_ty(mir, k.node).ok()
                    || k.ty(mir, rhs).ok() != k.effective_ty(mir, rhs).ok()
                {
                    return None;
                }
                let clo_key = Key {
                    node: rhs,
                    instance: k.instance,
                    callable: true,
                    special: Special::Normal,
                };
                let actual = plan.constructor_aliases.get(&clo_key).copied().unwrap_or(clo_key);
                if plan.env_types.contains_key(&actual) || !plan.functions.contains_key(&actual) {
                    return None;
                }
                let sig = crate::emit_unboxed::is_unboxed_def_eligible(mir, rhs, k.instance)?;
                let unboxed_key = Key {
                    node: rhs,
                    instance: k.instance,
                    callable: true,
                    special: Special::Unboxed,
                };
                Some((k, unboxed_key, sig))
            })
            .collect();
        let mut json_direct_types = BTreeSet::new();
        let mut json_decode_entries: Vec<(Key, TypeId, TypeId)> = Vec::new();
        for (&inst_id, &k) in &plan.instances {
            let sym = mir.generic_instances[inst_id.index()].symbol;
            let def = &mir.symbols[sym.index()];
            let is_json_decode = def.name == "decode"
                && def.module.is_some_and(|m| {
                    mir.modules[m.index()]
                        .native
                        .as_ref()
                        .is_some_and(|n| n.id == 17)
                });
            if !is_json_decode {
                continue;
            }
            let Ok(rhs) = child(mir, k.node, Role::Value) else {
                continue;
            };
            if !matches!(mir.hir[rhs.index()].kind, HirKind::Closure) {
                continue;
            }
            let clo_key = Key {
                node: rhs,
                instance: k.instance,
                callable: true,
                special: Special::Normal,
            };
            if !plan.functions.contains_key(&clo_key) {
                continue;
            }
            let Ok(fn_ty) = clo_key.effective_ty(mir, rhs) else {
                continue;
            };
            if mir.types[fn_ty.index()].constructor != T::Function
                || mir.types[fn_ty.index()].arguments.len() != 2
            {
                continue;
            }
            let res_ty = mir.types[fn_ty.index()].arguments[1];
            let Some(&target_ty) = mir.types[res_ty.index()].arguments.first() else {
                continue;
            };
            if crate::emit_json_decode::is_direct_json_target(mir, &plan, types, target_ty, 0) {
                crate::emit_json_decode::collect_direct_json_types(
                    mir,
                    &plan,
                    types,
                    target_ty,
                    &mut json_direct_types,
                );
                json_decode_entries.push((clo_key, target_ty, res_ty));
            }
        }
        if let Some(encode_sym) = find_trait_symbol(mir, "Encode", 13) {
            for ev in &mir.evidence {
                if !is_trait_evidence(mir, encode_sym, ev) {
                    continue;
                }
                if let Some(imp) = ev.implementation {
                    let is_stdlib_codec = mir.symbols[imp.index()].module.is_some_and(|m| {
                        mir.modules[m.index()]
                            .native
                            .as_ref()
                            .is_some_and(|n| n.id == 13)
                    });
                    if !is_stdlib_codec {
                        plan.custom_encode_types.insert(ev.subject);
                    }
                }
            }
        }
        let mut json_direct_encode_types = BTreeSet::new();
        let mut json_encode_entries: Vec<(Key, TypeId)> = Vec::new();
        for (&inst_id, &k) in &plan.instances {
            let sym = mir.generic_instances[inst_id.index()].symbol;
            let def = &mir.symbols[sym.index()];
            let is_json_encode = def.name == "encode"
                && def.module.is_some_and(|m| {
                    mir.modules[m.index()]
                        .native
                        .as_ref()
                        .is_some_and(|n| n.id == 17)
                });
            if !is_json_encode {
                continue;
            }
            let Ok(rhs) = child(mir, k.node, Role::Value) else {
                continue;
            };
            if !matches!(mir.hir[rhs.index()].kind, HirKind::Closure) {
                continue;
            }
            let clo_key = Key {
                node: rhs,
                instance: k.instance,
                callable: true,
                special: Special::Normal,
            };
            if !plan.functions.contains_key(&clo_key) {
                continue;
            }
            let Ok(fn_ty) = clo_key.effective_ty(mir, rhs) else {
                continue;
            };
            if mir.types[fn_ty.index()].constructor != T::Function
                || mir.types[fn_ty.index()].arguments.len() != 2
            {
                continue;
            }
            let src_ty = mir.types[fn_ty.index()].arguments[0];
            if plan.custom_encode_types.contains(&src_ty) {
                continue;
            }
            if crate::emit_json_encode::is_direct_json_encode_target(
                mir,
                &plan,
                types,
                src_ty,
                &mut BTreeSet::new(),
            ) {
                crate::emit_json_encode::collect_direct_json_encode_types(
                    mir,
                    &plan,
                    types,
                    src_ty,
                    true,
                    &mut json_direct_encode_types,
                );
                json_encode_entries.push((clo_key, src_ty));
            }
        }
        let mut has_external_staged_call = false;
        let mut fallback_encode_pairs: Vec<(TypeId, TypeId)> = Vec::new();
        for r in executable.closure().nodes() {
            if abi_import_spec(mir, r.node).is_some() {
                has_external_staged_call = true;
                let value_ty = types
                    .value_type_id
                    .ok_or("WasmGC: abi_import requires std::value::Value")?;
                let rkey = Key {
                    node: r.node,
                    instance: r.instance,
                    callable: true,
                    special: Special::Normal,
                };
                let fn_ty = rkey.ty(mir, r.node)?;
                let Some((_, param_tys)) = mir.types[fn_ty.index()].arguments.split_last() else {
                    return Err("WasmGC: abi_import binding lacks Function type".into());
                };
                for &param_ty in param_tys {
                    if param_ty == value_ty {
                        continue;
                    }
                    if crate::emit_json_encode::is_direct_json_encode_target(
                        mir,
                        &plan,
                        types,
                        param_ty,
                        &mut BTreeSet::new(),
                    ) {
                        crate::emit_json_encode::collect_direct_json_encode_types(
                            mir,
                            &plan,
                            types,
                            param_ty,
                            false,
                            &mut json_direct_encode_types,
                        );
                    } else {
                        fallback_encode_pairs.push((param_ty, value_ty));
                    }
                }
            }
            if let Some(record) = mir.staged_calls.get(&r.node)
                && matches!(
                    record.runtime_target,
                    telora_core::mir::StagedRuntimeTarget::External(_)
                )
            {
                has_external_staged_call = true;
                let value_ty = record.value_type;
                for (&arg_ty, &is_type) in record.arg_types.iter().zip(&record.arg_is_type) {
                    if is_type || arg_ty == value_ty {
                        continue;
                    }
                    if crate::emit_json_encode::is_direct_json_encode_target(
                        mir,
                        &plan,
                        types,
                        arg_ty,
                        &mut BTreeSet::new(),
                    ) {
                        crate::emit_json_encode::collect_direct_json_encode_types(
                            mir,
                            &plan,
                            types,
                            arg_ty,
                            false,
                            &mut json_direct_encode_types,
                        );
                    } else {
                        fallback_encode_pairs.push((arg_ty, value_ty));
                    }
                }
            }
            let rkey = Key {
                node: r.node,
                instance: r.instance,
                callable: false,
                special: Special::Normal,
            };
            if let Some((_, src_ty)) = crate::emit_json_encode::match_fused_stringify_encode_arg(
                mir,
                rkey,
                &plan.custom_encode_types,
                r.node,
            ) && crate::emit_json_encode::is_direct_json_encode_target(
                mir,
                &plan,
                types,
                src_ty,
                &mut BTreeSet::new(),
            ) {
                crate::emit_json_encode::collect_direct_json_encode_types(
                    mir,
                    &plan,
                    types,
                    src_ty,
                    true,
                    &mut json_direct_encode_types,
                );
            }
        }
        if emit_js_json {
            let mut extra_json_roots = Vec::new();
            if let Ok(root_ty) = plan.root.result_type(mir) {
                extra_json_roots.push(root_ty);
                if sdk_ops.is_empty()
                    && sdk_stage0.is_empty()
                    && mir.types[root_ty.index()].constructor == T::Function
                    && mir.types[root_ty.index()].arguments.len() == 2
                {
                    extra_json_roots.push(mir.types[root_ty.index()].arguments[1]);
                }
            }
            for &s0_sym in sdk_stage0 {
                if let Some(&s0_key) = plan.globals.get(&s0_sym)
                    && let Ok(s0_fn_ty) = s0_key.ty(mir, s0_key.node)
                    && mir.types[s0_fn_ty.index()].constructor == T::Function
                    && mir.types[s0_fn_ty.index()].arguments.len() == 2
                {
                    extra_json_roots.push(mir.types[s0_fn_ty.index()].arguments[1]);
                }
            }
            for et in extra_json_roots {
                if crate::emit_json_encode::is_direct_json_encode_target(
                    mir,
                    &plan,
                    types,
                    et,
                    &mut BTreeSet::new(),
                ) {
                    crate::emit_json_encode::collect_direct_json_encode_types(
                        mir,
                        &plan,
                        types,
                        et,
                        true,
                        &mut json_direct_encode_types,
                    );
                }
            }
        }
        while let Some((src, dst)) = fallback_encode_pairs.pop() {
            let ek = Key {
                special: Special::Encode(src, dst),
                callable: true,
                ..plan.root
            };
            if plan.functions.contains_key(&ek) {
                continue;
            }
            plan.functions.insert(ek, 0);
            if src == dst {
                continue;
            }
            if matches!(
                mir.types[src.index()].constructor,
                T::Array | T::Dict | T::Tuple | T::Option
            ) {
                fallback_encode_pairs
                    .extend(mir.types[src.index()].arguments.iter().map(|&c| (c, dst)));
            }
            let lay = &types.layouts[src.index()];
            fallback_encode_pairs.extend(lay.field_types.iter().map(|&t| (t, dst)));
            fallback_encode_pairs.extend(lay.variant_payloads.iter().flatten().map(|&t| (t, dst)));
        }

        // Fixed-point JsonSink specialization seeded from every `json::stringify(arg)`.
        let mut sink_seen: BTreeSet<Key> = BTreeSet::new();
        let mut sink_worklist: Vec<Key> = Vec::new();
        for r in executable.closure().nodes() {
            let rkey = Key {
                node: r.node,
                instance: r.instance,
                callable: false,
                special: Special::Normal,
            };
            if let Some(arg) = crate::emit_json_encode::is_json_stringify_call(mir, rkey, r.node) {
                crate::emit_json_encode::collect_json_sink_expr(
                    mir,
                    &plan,
                    types,
                    rkey,
                    arg,
                    &mut json_direct_encode_types,
                    &mut sink_worklist,
                    &mut sink_seen,
                );
            }
        }
        let mut sink_processed = 0usize;
        while sink_processed < sink_worklist.len() {
            let ck = sink_worklist[sink_processed];
            sink_processed += 1;
            if let Ok(body) = child(mir, ck.node, Role::Body) {
                crate::emit_json_encode::collect_json_sink_expr(
                    mir,
                    &plan,
                    types,
                    ck,
                    body,
                    &mut json_direct_encode_types,
                    &mut sink_worklist,
                    &mut sink_seen,
                );
            }
        }

        let mut static_decode_types = BTreeSet::new();
        for (&sym, &k) in &plan.globals {
            if mir.static_values.contains_key(&sym)
                && let Ok(ty) = k.effective_ty(mir, k.node)
            {
                crate::emit_static::collect_static_decode_types(
                    mir,
                    types,
                    ty,
                    &mut static_decode_types,
                );
            }
        }
        if !unboxed_candidates.is_empty()
            || !json_direct_types.is_empty()
            || !json_direct_encode_types.is_empty()
            || !sink_worklist.is_empty()
            || !static_decode_types.is_empty()
        {
            for &(_, uk, _) in &unboxed_candidates {
                plan.functions.insert(uk, 0);
            }
            for &st in &static_decode_types {
                plan.functions.insert(
                    Key {
                        special: Special::StaticDecode(st),
                        callable: false,
                        ..plan.root
                    },
                    0,
                );
            }
            for &dt in &json_direct_types {
                plan.functions.insert(
                    Key {
                        special: Special::JsonDecodeDirect(dt),
                        callable: true,
                        ..plan.root
                    },
                    0,
                );
            }
            for &et in &json_direct_encode_types {
                plan.functions.insert(
                    Key {
                        special: Special::JsonEncodeDirect(et),
                        callable: true,
                        ..plan.root
                    },
                    0,
                );
            }
            for &ck in &sink_worklist {
                plan.functions.insert(
                    Key {
                        special: Special::JsonSink,
                        ..ck
                    },
                    0,
                );
            }
            for (index, function) in plan.functions.values_mut().enumerate() {
                *function = HOST_IMPORT_COUNT + index as u32;
            }
            for (def_k, uk, sig) in unboxed_candidates {
                let fn_idx = plan.functions[&uk];
                plan.unboxed_def_fns.insert(def_k, (fn_idx, sig));
            }
            for st in static_decode_types {
                let sk = Key {
                    special: Special::StaticDecode(st),
                    callable: false,
                    ..plan.root
                };
                plan.static_decoders.insert(st, plan.functions[&sk]);
            }
            for dt in json_direct_types {
                let dk = Key {
                    special: Special::JsonDecodeDirect(dt),
                    callable: true,
                    ..plan.root
                };
                plan.json_direct_decoders.insert(dt, plan.functions[&dk]);
            }
            for (clo_key, target_ty, res_ty) in json_decode_entries {
                let fn_idx = plan.json_direct_decoders[&target_ty];
                plan.json_decode_closures
                    .insert(clo_key, (target_ty, res_ty, fn_idx));
            }
            for et in json_direct_encode_types {
                let ek = Key {
                    special: Special::JsonEncodeDirect(et),
                    callable: true,
                    ..plan.root
                };
                plan.json_direct_encoders.insert(et, plan.functions[&ek]);
            }
            for (clo_key, src_ty) in json_encode_entries {
                let fn_idx = plan.json_direct_encoders[&src_ty];
                plan.json_encode_closures.insert(clo_key, (src_ty, fn_idx));
            }
            for ck in sink_worklist {
                let sk = Key {
                    special: Special::JsonSink,
                    ..ck
                };
                plan.json_sink_fns.insert(ck, plan.functions[&sk]);
            }
        }
        for (&key, &fidx) in &plan.functions {
            if key.callable
                && !matches!(
                    key.special,
                    Special::Unboxed
                        | Special::JsonDecodeDirect(_)
                        | Special::StaticDecode(_)
                        | Special::JsonEncodeDirect(_)
                        | Special::JsonSink
                        | Special::SdkAbiWrapper(_)
                )
            {
                plan.declared_funcs.insert(fidx);
            }
        }

        let helper_base = HOST_IMPORT_COUNT + plan.functions.len() as u32;
        plan.fn_bytes_eq = helper_base;
        plan.fn_bytes_cmp = helper_base + 1;
        plan.fn_int_to_bytes = helper_base + 2;
        plan.fn_bytes_concat = helper_base + 3;
        plan.fn_int_dec_len = helper_base + 4;
        plan.fn_write_int_bytes = helper_base + 5;
        plan.fn_fmt_fill = helper_base + 6;
        plan.fn_fmt_render = helper_base + 7;
        plan.fn_fmt_json_escape = helper_base + 8;
        plan.fn_fmt_eq = helper_base + 9;
        let mut next_helper = helper_base + 10;

        let mut has_json_parse = false;
        let mut has_json_stringify = false;
        let mut has_regex_compile = false;
        let mut has_regex_is_match = false;
        let mut has_parser_vm = false;
        for r in executable.closure().nodes() {
            match native_identity(mir, r.node) {
                Some((17, "parse_raw")) => has_json_parse = true,
                Some((17, "stringify")) => has_json_stringify = true,
                Some((19, "compile")) => has_regex_compile = true,
                Some((19, "is_match")) => has_regex_is_match = true,
                Some((44, "parse_source" | "parse_cst_native")) => has_parser_vm = true,
                _ => {}
            }
        }
        if emit_js_json {
            if !sdk_ops.is_empty() || !sdk_stage0.is_empty() || has_external_staged_call {
                has_json_parse = true;
            }
            if !sdk_ops.is_empty() {
                has_json_stringify = true;
            }
            if types.value_type_id.is_some()
                && sdk_ops.is_empty()
                && sdk_stage0.is_empty()
                && let Ok(root_ty) = plan.root.result_type(mir)
                && mir.types[root_ty.index()].constructor == T::Function
                && mir.types[root_ty.index()].arguments.len() == 2
            {
                has_json_parse = true;
            }
        }
        if has_regex_compile && has_regex_is_match {
            let mut lits = BTreeSet::new();
            for r in executable.closure().nodes() {
                if !matches!(mir.hir[r.node.index()].kind, HirKind::Call) {
                    continue;
                }
                let Ok(callee) = child(mir, r.node, Role::Callee) else {
                    continue;
                };
                let is_compile = mir.hir[callee.index()]
                    .resolution
                    .and_then(|slot| match mir.resolve_slots[slot.index()] {
                        ResolveState::Bound(sym) => Some(sym),
                        _ => None,
                    })
                    .is_some_and(|sym| {
                        mir.symbols[sym.index()]
                            .declarations
                            .iter()
                            .any(|&d| native_identity(mir, d) == Some((19, "compile")))
                    });
                if !is_compile {
                    continue;
                }
                let Some(arg0) = mir.hir[r.node.index()]
                    .children
                    .iter()
                    .find(|e| e.role == Role::Argument)
                    .map(|e| e.node)
                else {
                    continue;
                };
                let lit = match &mir.hir[arg0.index()].kind {
                    HirKind::String(s) => Some(s.as_str()),
                    _ => mir.hir[arg0.index()]
                        .resolution
                        .and_then(|slot| match mir.resolve_slots[slot.index()] {
                            ResolveState::Bound(sym) => mir.symbols[sym.index()].declarations.last().copied(),
                            _ => None,
                        })
                        .and_then(|decl| child(mir, decl, Role::Value).ok())
                        .and_then(|val| match &mir.hir[val.index()].kind {
                            HirKind::String(s) => Some(s.as_str()),
                            _ => None,
                        }),
                };
                if let Some(s) = lit {
                    lits.insert(s.to_owned());
                    if lits.len() >= 32 {
                        break;
                    }
                }
            }
            for pat in lits {
                if let Some(dfa) = crate::emit_regex_dfa::compile_dfa(&pat) {
                    plan.regex_dfas.push(dfa);
                }
            }
        }
        if has_json_parse && crate::emit_json_parse::extract_value_json_types(types).is_some() {
            plan.fn_json_parse_val = Some(next_helper);
            plan.fn_json_parse = Some(next_helper + 1);
            next_helper += 2;
        }
        if !plan.regex_dfas.is_empty() {
            plan.fn_regex_dfa_match = Some(next_helper);
            next_helper += 1;
        }
        if has_json_stringify
            || has_external_staged_call
            || !plan.json_direct_encoders.is_empty()
            || !plan.json_sink_fns.is_empty()
        {
            plan.fn_json_buf_ensure = Some(next_helper);
            plan.fn_json_buf_write_raw = Some(next_helper + 1);
            plan.fn_json_buf_write_int = Some(next_helper + 2);
            plan.fn_json_buf_write_str = Some(next_helper + 3);
            next_helper += 4;
            if crate::emit_json_encode::extract_value_json_encode_types(types).is_some() {
                plan.fn_json_stringify_val = Some(next_helper);
                next_helper += 1;
            }
        }
        if has_parser_vm {
            plan.fn_par_grow_i32 = Some(next_helper);
            plan.fn_par_lex_token = Some(next_helper + 1);
            plan.fn_par_lex_one = Some(next_helper + 2);
            plan.fn_par_ensure = Some(next_helper + 3);
            plan.fn_par_peek_nt_slow = Some(next_helper + 4);
            let _ = next_helper + 5;
        }

        let def_keys: Vec<Key> = plan
            .globals
            .values()
            .chain(plan.instances.values())
            .copied()
            .collect();
        for k in def_keys {
            let target = match mir.hir[k.node.index()].kind {
                HirKind::Binding {
                    kind: BindingKind::Native,
                    ..
                } => Some(Key {
                    node: k.node,
                    instance: k.instance,
                    callable: true,
                    special: Special::Normal,
                }),
                HirKind::Binding {
                    kind: BindingKind::Def,
                    ..
                } => {
                    if abi_import_spec(mir, k.node).is_some() {
                        Some(Key {
                            node: k.node,
                            instance: k.instance,
                            callable: true,
                            special: Special::Normal,
                        })
                    } else if let Ok(rhs) = child(mir, k.node, Role::Value)
                        && matches!(mir.hir[rhs.index()].kind, HirKind::Closure)
                        && k.ty(mir, k.node).ok() == k.effective_ty(mir, k.node).ok()
                        && k.ty(mir, rhs).ok() == k.effective_ty(mir, rhs).ok()
                    {
                        Some(Key {
                            node: rhs,
                            instance: k.instance,
                            callable: true,
                            special: Special::Normal,
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(t) = target {
                let actual = plan.constructor_aliases.get(&t).copied().unwrap_or(t);
                if plan.env_types.get(&actual).is_none()
                    && let Some(&fn_idx) = plan.functions.get(&actual)
                {
                    plan.direct_def_fns.insert(k, fn_idx);
                    if matches!(mir.hir[actual.node.index()].kind, HirKind::Closure) {
                        plan.closure_owner_def.insert(actual, k);
                    }
                }
            }
        }

        Ok(plan)
    }

    fn plan_comparisons(
        &mut self,
        executable: &SealedExecutable<'_>,
        types: &TypeRegistry,
    ) -> Result<(), String> {
        let mir = executable.sealed_mir().mir();
        let mut pending = Vec::new();
        for r in executable.closure().nodes() {
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            if matches!(
                mir.hir[r.node.index()].kind,
                HirKind::Binary(B::Equal | B::NotEqual)
            ) {
                let left = key.effective_ty(mir, child(mir, r.node, Role::Left)?)?;
                let right = key.effective_ty(mir, child(mir, r.node, Role::Right)?)?;
                if left == right {
                    pending.push(left);
                }
            } else if native_identity(mir, r.node) == Some((1, "equal")) {
                let sig = &mir.types[key.ty(mir, r.node)?.index()];
                pending.push(sig.arguments[0]);
            }
        }
        while let Some(ty) = pending.pop() {
            if self.comparisons.contains_key(&ty) {
                continue;
            }
            let key = Key {
                callable: true,
                special: Special::Equal(ty),
                ..self.root
            };
            self.comparisons.insert(ty, key);
            self.functions.insert(key, 0);
            if mir.types[ty.index()].constructor == T::Never {
                continue;
            }
            if matches!(mir.types[ty.index()].constructor, T::Array | T::Dict) {
                pending.extend(mir.types[ty.index()].arguments.iter().copied());
            } else {
                let lay = &types.layouts[ty.index()];
                pending.extend(lay.field_types.iter().copied());
                pending.extend(lay.variant_payloads.iter().flatten().copied());
            }
        }
        Ok(())
    }

    fn plan_never_coercions(
        &mut self,
        executable: &SealedExecutable<'_>,
        types: &TypeRegistry,
    ) {
        let mir = executable.sealed_mir().mir();
        let mut seen = BTreeSet::new();
        let mut work = Vec::new();
        for &inst_id in executable.instances() {
            work.push(mir.generic_instances[inst_id.index()].signature);
        }
        for r in executable.closure().nodes() {
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            if let Ok(ty) = key.ty(mir, r.node) {
                work.push(ty);
            }
            if let Ok(ty) = key.effective_ty(mir, r.node) {
                work.push(ty);
            }
        }
        while let Some(ty) = work.pop() {
            if !seen.insert(ty) {
                continue;
            }
            work.extend(mir.types[ty.index()].arguments.iter().copied());
            let lay = &types.layouts[ty.index()];
            work.extend(lay.field_types.iter().copied());
            work.extend(lay.variant_payloads.iter().flatten().copied());
        }
        let mut never_fns = Vec::new();
        let mut other_fns = Vec::new();
        for tid in seen {
            let ty = &mir.types[tid.index()];
            if ty.constructor != T::Function
                || types.layouts[tid.index()].sig_type.is_none()
                || types.layouts[tid.index()].wasm_type.is_none()
            {
                continue;
            }
            let Some(&ret) = ty.arguments.last() else { continue };
            if mir.types[ret.index()].constructor == T::Never {
                never_fns.push(tid);
            } else {
                other_fns.push(tid);
            }
        }
        for actual in never_fns {
            let a_args = &mir.types[actual.index()].arguments;
            let a_params = &a_args[..a_args.len() - 1];
            for &expected in &other_fns {
                let e_args = &mir.types[expected.index()].arguments;
                if a_params == &e_args[..e_args.len() - 1] {
                    let key = Key {
                        node: self.root.node,
                        instance: None,
                        callable: true,
                        special: Special::NeverCoerce(actual, expected),
                    };
                    self.never_coercions.insert((actual, expected), key);
                    self.functions.insert(key, 0);
                }
            }
        }
    }

    fn staged_call_value_ty(&self, _mir: &Mir, record: &StagedCallRecord) -> Result<TypeId, String> {
        Ok(record.value_type)
    }

    fn plan_encoders(
        &mut self,
        executable: &SealedExecutable<'_>,
        types: &TypeRegistry,
        sdk_ops: &[(SymbolId, SdkOpKind)],
    ) -> Result<(), String> {
        let mir = executable.sealed_mir().mir();
        self.display_codecs.extend(bridge_subjects(mir, 20));
        if let Some(sym) = find_trait_symbol(mir, "Display", 20) {
            for (idx, ev) in mir.evidence.iter().enumerate() {
                if is_trait_evidence(mir, sym, ev) {
                    self.display_evidence.insert(ev.subject, idx);
                }
            }
        }
        let mut pending = Vec::new();
        for &(rt_sym, kind) in sdk_ops {
            if kind != SdkOpKind::AbiExport {
                continue;
            }
            let rt_key = *self
                .globals
                .get(&rt_sym)
                .ok_or("WasmGC SDK abi_export missing from sealed plan")?;
            let fn_ty = rt_key.ty(mir, rt_key.node)?;
            let Some(&ret_ty) = mir.types[fn_ty.index()].arguments.last() else {
                return Err("WasmGC SDK abi_export lacks Function return type".into());
            };
            let value_ty = types
                .value_type_id
                .ok_or("WasmGC SDK abi_export requires std::value::Value")?;
            if ret_ty != value_ty {
                pending.push((ret_ty, value_ty));
            }
        }
        for r in executable.closure().nodes() {
            if let Some(record) = mir.staged_calls.get(&r.node)
                && matches!(
                    record.runtime_target,
                    telora_core::mir::StagedRuntimeTarget::Local(_)
                )
            {
                let value_ty = self.staged_call_value_ty(mir, record)?;
                for (&arg_ty, &is_type) in record.arg_types.iter().zip(&record.arg_is_type) {
                    if !is_type && arg_ty != value_ty {
                        pending.push((arg_ty, value_ty));
                    }
                }
            }
            if native_identity(mir, r.node) != Some((13, "encode_with")) {
                continue;
            }
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            let args = &mir.types[key.ty(mir, r.node)?.index()].arguments;
            pending.push((args[1], args[2]));
        }
        while let Some((src, dst)) = pending.pop() {
            let key = Key {
                special: Special::Encode(src, dst),
                callable: true,
                ..self.root
            };
            if self.functions.contains_key(&key) {
                continue;
            }
            self.functions.insert(key, 0);
            if src == dst {
                continue;
            }
            if matches!(
                mir.types[src.index()].constructor,
                T::Array | T::Dict | T::Tuple | T::Option
            ) {
                pending.extend(mir.types[src.index()].arguments.iter().map(|&c| (c, dst)));
            }
            let lay = &types.layouts[src.index()];
            pending.extend(lay.field_types.iter().map(|&t| (t, dst)));
            pending.extend(lay.variant_payloads.iter().flatten().map(|&t| (t, dst)));
        }
        Ok(())
    }

    fn plan_decoders(
        &mut self,
        executable: &SealedExecutable<'_>,
        types: &TypeRegistry,
        sdk_ops: &[(SymbolId, SdkOpKind)],
        sdk_stage0: &[SymbolId],
        emit_js_json: bool,
    ) -> Result<(), String> {
        let mir = executable.sealed_mir().mir();
        self.parse_codecs.extend(bridge_subjects(mir, 27));
        let mut pending = Vec::new();
        if emit_js_json && let Some(value_ty) = types.value_type_id {
            let is_decodable = |ty: TypeId| -> bool {
                let mut visited = BTreeSet::new();
                let mut stack = vec![ty];
                while let Some(cur) = stack.pop() {
                    if !visited.insert(cur) {
                        continue;
                    }
                    match &mir.types[cur.index()].constructor {
                        T::Function
                        | T::Type
                        | T::TypeOf
                        | T::Never
                        | T::Namespace(_)
                        | T::Parameter(_)
                        | T::Native(_) => return false,
                        T::Int | T::Float | T::String | T::Bool | T::Bytes => {}
                        _ => {
                            stack.extend(mir.types[cur.index()].arguments.iter().copied());
                            let lay = &types.layouts[cur.index()];
                            stack.extend(lay.field_types.iter().copied());
                            stack.extend(lay.variant_payloads.iter().flatten().copied());
                        }
                    }
                }
                true
            };
            for &s0_sym in sdk_stage0 {
                if let Some(&s0_key) = self.globals.get(&s0_sym)
                    && let Ok(s0_fn_ty) = s0_key.ty(mir, s0_key.node)
                    && mir.types[s0_fn_ty.index()].constructor == T::Function
                    && mir.types[s0_fn_ty.index()].arguments.len() == 2
                {
                    let arg_ty = mir.types[s0_fn_ty.index()].arguments[0];
                    if is_decodable(arg_ty) {
                        pending.push((value_ty, arg_ty));
                    }
                }
            }
            if sdk_ops.is_empty()
                && sdk_stage0.is_empty()
                && let Ok(root_ty) = self.root.result_type(mir)
                && mir.types[root_ty.index()].constructor == T::Function
                && mir.types[root_ty.index()].arguments.len() == 2
            {
                let arg_ty = mir.types[root_ty.index()].arguments[0];
                if is_decodable(arg_ty) {
                    pending.push((value_ty, arg_ty));
                }
            }
        }
        for &(rt_sym, kind) in sdk_ops {
            if kind != SdkOpKind::AbiExport {
                continue;
            }
            let rt_key = *self
                .globals
                .get(&rt_sym)
                .ok_or("WasmGC SDK abi_export missing from sealed plan")?;
            let fn_ty = rt_key.ty(mir, rt_key.node)?;
            let Some((_, param_tys)) = mir.types[fn_ty.index()].arguments.split_last() else {
                return Err("WasmGC SDK abi_export lacks Function type".into());
            };
            let value_ty = types
                .value_type_id
                .ok_or("WasmGC SDK abi_export requires std::value::Value")?;
            for &param_ty in param_tys {
                if param_ty != value_ty {
                    pending.push((value_ty, param_ty));
                }
            }
        }
        for r in executable.closure().nodes() {
            if abi_import_spec(mir, r.node).is_some() {
                let value_ty = types
                    .value_type_id
                    .ok_or("WasmGC: abi_import requires std::value::Value")?;
                let rkey = Key {
                    node: r.node,
                    instance: r.instance,
                    callable: true,
                    special: Special::Normal,
                };
                let fn_ty = rkey.ty(mir, r.node)?;
                let Some(&ret_ty) = mir.types[fn_ty.index()].arguments.last() else {
                    return Err("WasmGC: abi_import binding lacks Function return type".into());
                };
                if ret_ty != value_ty {
                    pending.push((value_ty, ret_ty));
                }
            }
            if let Some(record) = mir.staged_calls.get(&r.node) {
                let value_ty = self.staged_call_value_ty(mir, record)?;
                if record.result_type != value_ty {
                    pending.push((value_ty, record.result_type));
                }
            }
            if native_identity(mir, r.node) != Some((13, "decode_with")) {
                continue;
            }
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            let args = &mir.types[key.ty(mir, r.node)?.index()].arguments;
            pending.push((args[1], mir.types[args[0].index()].arguments[0]));
        }
        while let Some((src, dst)) = pending.pop() {
            let key = Key {
                special: Special::Decode(src, dst),
                callable: true,
                ..self.root
            };
            if self.functions.contains_key(&key) {
                continue;
            }
            self.functions.insert(key, 0);
            if src == dst {
                continue;
            }
            let lay = &types.layouts[dst.index()];
            for (vi, vp) in lay.variant_payloads.iter().enumerate() {
                if vp.is_some() {
                    self.functions.insert(
                        Key {
                            special: Special::DecodeVariant(src, dst, vi as u32),
                            callable: true,
                            ..self.root
                        },
                        0,
                    );
                }
            }
            if matches!(
                mir.types[dst.index()].constructor,
                T::Array | T::Dict | T::Tuple | T::Option
            ) {
                pending.extend(mir.types[dst.index()].arguments.iter().map(|&c| (src, c)));
            }
            pending.extend(lay.field_types.iter().map(|&t| (src, t)));
            pending.extend(lay.variant_payloads.iter().flatten().map(|&t| (src, t)));
        }
        Ok(())
    }

    fn plan_parsers(
        &mut self,
        executable: &SealedExecutable<'_>,
        types: &TypeRegistry,
    ) -> Result<(), String> {
        let mir = executable.sealed_mir().mir();
        if let Some(sym) = find_trait_symbol(mir, "FromStr", 27) {
            for (idx, ev) in mir.evidence.iter().enumerate() {
                if is_trait_evidence(mir, sym, ev) {
                    self.parser_evidence.insert(ev.subject, idx);
                }
            }
        }
        let mut pending: Vec<TypeId> = self
            .functions
            .keys()
            .filter_map(|k| match k.special {
                Special::Decode(_, target)
                    if matches!(mir.types[target.index()].constructor, T::Nominal(_) | T::Record(_))
                        && self.parse_codecs.contains(&target) =>
                {
                    Some(target)
                }
                _ => None,
            })
            .collect();
        for r in executable.closure().nodes() {
            if native_identity(mir, r.node) != Some((27, "parse_with")) {
                continue;
            }
            let key = Key {
                node: r.node,
                instance: r.instance,
                callable: true,
                special: Special::Normal,
            };
            let sig = &mir.types[key.ty(mir, r.node)?.index()];
            let target = mir.types[sig.arguments[0].index()].arguments[0];
            pending.push(target);
        }
        while let Some(ty) = pending.pop() {
            if self.parsers.contains_key(&ty) {
                continue;
            }
            let key = Key {
                special: Special::Parse(ty),
                callable: true,
                ..self.root
            };
            self.parsers.insert(ty, key);
            self.functions.insert(key, 0);
            if mir.types[ty.index()].constructor == T::Option {
                pending.extend(&mir.types[ty.index()].arguments);
            } else if self
                .parser_evidence
                .get(&ty)
                .is_some_and(|&ev| regex_fallback(mir, ev))
            {
                pending.extend(types.layouts[ty.index()].field_types.iter().copied());
            }
        }
        Ok(())
    }
}

fn bridge_subjects(mir: &Mir, capability_module: u32) -> Vec<TypeId> {
    mir.evidence
        .iter()
        .filter_map(|evidence| {
            let implementation = evidence.implementation?;
            let definition = &mir.symbols[implementation.index()];
            if !definition.module.is_some_and(|module| {
                mir.modules[module.index()]
                    .native
                    .as_ref()
                    .is_some_and(|native| native.id == 13)
            }) {
                return None;
            }
            let impl_def = mir
                .trait_implementations
                .iter()
                .find(|candidate| candidate.symbol == implementation)?;
            impl_def
                .requirements
                .iter()
                .any(|(_, bound)| {
                    let bound = &mir.types[bound.index()];
                    if bound.constructor != T::Meta || bound.arguments.len() != 1 {
                        return false;
                    }
                    let raw = &mir.types[bound.arguments[0].index()];
                    let T::Nominal(symbol) = raw.constructor else {
                        return false;
                    };
                    mir.symbols[symbol.index()].module.is_some_and(|module| {
                        mir.modules[module.index()]
                            .native
                            .as_ref()
                            .is_some_and(|native| native.id == capability_module)
                    })
                })
                .then_some(evidence.subject)
        })
        .collect()
}

fn find_trait_symbol(mir: &Mir, name: &str, module_id: u32) -> Option<SymbolId> {
    mir.types.iter().find_map(|ty| {
        let T::Nominal(sym) = ty.constructor else {
            return None;
        };
        let def = &mir.symbols[sym.index()];
        (def.name == name
            && def.module.is_some_and(|m| {
                mir.modules[m.index()]
                    .native
                    .as_ref()
                    .is_some_and(|n| n.id == module_id)
            }))
        .then_some(sym)
    })
}

fn is_trait_evidence(mir: &Mir, sym: SymbolId, ev: &EvidenceNode) -> bool {
    let bound = &mir.types[ev.bound.index()];
    if bound.constructor != T::Meta || bound.arguments.len() != 1 {
        return false;
    }
    let raw = &mir.types[bound.arguments[0].index()];
    raw.constructor == T::Nominal(sym) && raw.arguments == [ev.subject]
}

pub fn regex_fallback(mir: &Mir, evidence: usize) -> bool {
    let Some(sym) = mir.evidence[evidence].implementation else {
        return false;
    };
    mir.symbols[sym.index()].module.is_some_and(|m| {
        mir.modules[m.index()]
            .native
            .as_ref()
            .is_some_and(|n| n.id == 19)
    })
}
