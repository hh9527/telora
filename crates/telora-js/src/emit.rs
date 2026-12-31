//! Statement-oriented JS AST/HIR code emitter.
use crate::{
    layout::{JsTypeKind, JsTypeRegistry},
    plan::{JsKey, JsPlan, child, children_with_role, enum_selection, symbol},
    sourcemap::EmittedLine,
};
use std::collections::{BTreeMap, BTreeSet};
use telora_core::{
    mir::{
        GenericInstanceId, HirId, HirKind, MemberSelection, Mir, ModuleKind, PropertySite,
        ResolveState, Role, StagedRuntimeTarget, SymbolId, TypeConstructor as T, TypeId,
    },
    source::Location,
    syntax::kinds::{BinaryOperator as B, BindingKind, BlameAction, UnaryOperator as U},
};

pub fn encode_base64(bytes: &[u8]) -> String {
    const LUT: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(LUT[((n >> 18) & 63) as usize]));
        out.push(char::from(LUT[((n >> 12) & 63) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(LUT[((n >> 6) & 63) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(LUT[(n & 63) as usize])
        } else {
            '='
        });
    }
    out
}

pub fn format_js_float(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        if f.is_sign_positive() {
            "Infinity".into()
        } else {
            "-Infinity".into()
        }
    } else if f == 0.0 && f.is_sign_negative() {
        "-0".into()
    } else {
        let s = f.to_string();
        if s.contains('.') || s.contains('e') || s.contains('E') {
            s
        } else {
            format!("{s}.0")
        }
    }
}

#[derive(Clone, Copy)]
pub struct SelfTailTarget {
    pub sym: SymbolId,
    pub inst: Option<GenericInstanceId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JsSroaKind {
    Record,
    Tuple,
}

#[derive(Clone)]
pub struct JsSroaParam {
    pub kind: JsSroaKind,
    pub fields: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct TcoContext {
    pub label: String,
    pub param_vars: Vec<String>,
    pub calls: BTreeSet<HirId>,
    pub linear_arrays: BTreeMap<usize, (SymbolId, String)>,
    pub sroa_params: BTreeMap<SymbolId, JsSroaParam>,
    pub sroa_by_idx: BTreeMap<usize, SymbolId>,
}

pub struct Emitter<'a> {
    pub mir: &'a Mir,
    pub plan: &'a JsPlan,
    pub layout: &'a JsTypeRegistry,
    pub key: JsKey,
    pub stmts: Vec<EmittedLine>,
    pub bindings: BTreeMap<SymbolId, String>,
    pub local_instances: BTreeMap<GenericInstanceId, String>,
    pub demand_names: BTreeMap<JsKey, String>,
    pub demands: Vec<EmittedLine>,
    pub extra_fns: Vec<String>,
    pub encoded_codecs: BTreeSet<TypeId>,
    pub decoded_codecs: BTreeSet<TypeId>,
    pub parsed_types: BTreeSet<TypeId>,
    pub needs_map: bool,
    pub needs_regex: bool,
    pub needs_parse: bool,
    pub needs_path: bool,
    pub needs_uri: bool,
    pub needs_hash: bool,
    pub needs_lexer: bool,
    pub needs_parser: bool,
    pub next_tmp: u32,
    pub cur_loc: Option<Location>,
    pub pending_fn_name: Option<String>,
    pub pending_fn_target: Option<SelfTailTarget>,
    pub tco_ctx: Option<TcoContext>,
    pub linear_push_targets: BTreeMap<HirId, String>,
    pub linear_set_targets: BTreeSet<HirId>,
    pub provenance: bool,
    pub root_source_id: Option<telora_core::source::SourceId>,
    pub root_source_name: Option<String>,
    pub loc_sources: Vec<String>,
    loc_source_map: BTreeMap<telora_core::source::SourceId, usize>,
    pub loc_entries: Vec<[u32; 7]>,
    loc_entry_map: BTreeMap<(telora_core::source::SourceId, u32, u32), u32>,
}

fn push_indented(dst: &mut Vec<EmittedLine>, lines: Vec<EmittedLine>) {
    for mut line in lines {
        if !line.text.is_empty() {
            line.text.insert_str(0, "  ");
        }
        dst.push(line);
    }
}

fn sanitize_js_ident(name: &str) -> Option<String> {
    const RESERVED: &[&str] = &[
        "arguments", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
        "default", "delete", "do", "else", "enum", "eval", "export", "extends", "false",
        "finally", "for", "function", "if", "implements", "import", "in", "instanceof",
        "interface", "let", "new", "null", "package", "private", "protected", "public",
        "return", "static", "super", "switch", "this", "throw", "true", "try", "typeof",
        "var", "void", "while", "with", "yield",
    ];
    if name.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for (i, ch) in name.chars().enumerate() {
        let valid = if i == 0 {
            ch.is_ascii_alphabetic() || ch == '_' || ch == '$'
        } else {
            ch.is_ascii_alphanumeric() || ch == '_' || ch == '$'
        };
        out.push(if valid { ch } else { '_' });
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) || RESERVED.contains(&out.as_str()) {
        out.insert(0, '_');
    }
    Some(out)
}

impl<'a> Emitter<'a> {
    pub fn new(
        mir: &'a Mir,
        plan: &'a JsPlan,
        layout: &'a JsTypeRegistry,
        provenance: bool,
        root_source_id: Option<telora_core::source::SourceId>,
        root_source_name: Option<&str>,
    ) -> Self {
        Self {
            mir,
            plan,
            layout,
            key: plan.roots[0].1,
            stmts: Vec::new(),
            bindings: BTreeMap::new(),
            local_instances: BTreeMap::new(),
            demand_names: BTreeMap::new(),
            demands: Vec::new(),
            extra_fns: Vec::new(),
            encoded_codecs: BTreeSet::new(),
            decoded_codecs: BTreeSet::new(),
            parsed_types: BTreeSet::new(),
            needs_map: false,
            needs_regex: false,
            needs_parse: false,
            needs_path: false,
            needs_uri: false,
            needs_hash: false,
            needs_lexer: false,
            needs_parser: false,
            next_tmp: 0,
            cur_loc: None,
            pending_fn_name: None,
            pending_fn_target: None,
            tco_ctx: None,
            linear_push_targets: BTreeMap::new(),
            linear_set_targets: BTreeSet::new(),
            provenance,
            root_source_id,
            root_source_name: root_source_name.map(str::to_owned),
            loc_sources: Vec::new(),
            loc_source_map: BTreeMap::new(),
            loc_entries: Vec::new(),
            loc_entry_map: BTreeMap::new(),
        }
    }

    pub fn intern_loc(&mut self, loc: Location) -> u32 {
        let key = (loc.source, loc.start, loc.end);
        if let Some(&id) = self.loc_entry_map.get(&key) {
            return id;
        }
        let src_idx = if let Some(&idx) = self.loc_source_map.get(&loc.source) {
            idx
        } else {
            let file = self.mir.sources.get(loc.source);
            let display_name = if Some(loc.source) == self.root_source_id {
                self.root_source_name
                    .as_deref()
                    .unwrap_or(file.name.as_ref())
            } else {
                file.name.as_ref()
            };
            let idx = self.loc_sources.len();
            self.loc_sources.push(display_name.to_owned());
            self.loc_source_map.insert(loc.source, idx);
            idx
        };
        let file = self.mir.sources.get(loc.source);
        let start_pos = file.position(loc.start);
        let end_pos = file.position(loc.end);
        let id = self.loc_entries.len() as u32;
        self.loc_entries.push([
            src_idx as u32,
            loc.start,
            loc.end,
            start_pos.line as u32,
            start_pos.column as u32,
            end_pos.line as u32,
            end_pos.column as u32,
        ]);
        self.loc_entry_map.insert(key, id);
        id
    }

    pub fn intern_cur_loc(&mut self) -> i64 {
        match self.cur_loc {
            Some(loc) => self.intern_loc(loc) as i64,
            None => -1,
        }
    }

    pub fn intern_node_loc(&mut self, node: HirId) -> u32 {
        let loc = self.mir.hir[node.index()].location;
        self.intern_loc(loc)
    }

    pub fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_tmp;
        self.next_tmp += 1;
        format!("_{prefix}{id}")
    }

    pub fn push(&mut self, stmt: String) {
        for line in stmt.lines() {
            self.stmts.push(EmittedLine {
                text: line.to_owned(),
                loc: self.cur_loc,
            });
        }
        if stmt.ends_with('\n') {
            self.stmts.push(EmittedLine {
                text: String::new(),
                loc: self.cur_loc,
            });
        }
    }

    pub fn ty(&self, node: HirId) -> Result<TypeId, String> {
        self.key.ty(self.mir, node)
    }

    pub fn effective_ty(&self, node: HirId) -> Result<TypeId, String> {
        self.key.effective_ty(self.mir, node)
    }

    pub fn demand_name(&mut self, key: JsKey, hint: &str) -> Result<String, String> {
        if let Some(existing) = self.demand_names.get(&key) {
            return Ok(existing.clone());
        }
        let name = self.fresh(hint);
        self.demand_names.insert(key, name.clone());

        let saved_key = self.key;
        let saved_stmts = std::mem::take(&mut self.stmts);
        let saved_bindings = self.bindings.clone();
        let saved_local = self.local_instances.clone();
        let saved_loc = self.cur_loc;
        let saved_fn_name = self.pending_fn_name.take();
        let saved_fn_target = self.pending_fn_target.take();
        let saved_tco = self.tco_ctx.take();
        self.key = key;

        let val_expr = self.emit_expr(key.node)?;
        self.cur_loc = None;
        self.push(format!("{name}_v = {val_expr};"));
        let body_stmts = std::mem::replace(&mut self.stmts, saved_stmts);

        self.key = saved_key;
        self.bindings = saved_bindings;
        self.local_instances = saved_local;
        self.cur_loc = saved_loc;
        self.pending_fn_name = saved_fn_name;
        self.pending_fn_target = saved_fn_target;
        self.tco_ctx = saved_tco;

        for line in [
            format!("let {name}_s = 0, {name}_v;"),
            format!("function {name}() {{"),
            format!("  if ({name}_s === 2) return {name}_v;"),
            format!("  if ({name}_s === 1) __fail(\"cyclic global initialization\");"),
            format!("  {name}_s = 1;"),
        ] {
            self.demands.push(EmittedLine { text: line, loc: None });
        }
        push_indented(&mut self.demands, body_stmts);
        for line in [
            format!("  {name}_s = 2;"),
            format!("  return {name}_v;"),
            "}".to_owned(),
        ] {
            self.demands.push(EmittedLine { text: line, loc: None });
        }
        Ok(name)
    }

    pub fn emit_exports(&mut self) -> Result<Vec<(String, String)>, String> {
        let roots = self.plan.roots.clone();
        let mut out = Vec::with_capacity(roots.len());
        for (i, (name, key)) in roots.into_iter().enumerate() {
            let demand = self.demand_name(key, &format!("_exp_{i}"))?;
            out.push((name, demand));
        }
        Ok(out)
    }

    pub fn emit_construction_check(
        &mut self,
        owner: TypeId,
        site: PropertySite,
        val_expr: &str,
    ) -> Result<(), String> {
        let matching: Vec<(usize, JsKey)> = self
            .plan
            .checks
            .iter()
            .filter_map(|(&idx, &key)| {
                let chk = &self.mir.construction_checks[idx];
                (chk.owner == owner && chk.site == site).then_some((idx, key))
            })
            .collect();
        for (idx, key) in matching {
            let demand = self.demand_name(key, &format!("chk{idx}"))?;
            let cr = self.fresh("cr");
            let site_loc = self.intern_cur_loc();
            self.push(format!(
                "const {cr} = ({demand}())({val_expr});\n\
                 if ({cr}.tag === \"Err\") __failBlame({cr}.value, {site_loc});"
            ));
        }
        Ok(())
    }

    fn adjust_value(&mut self, node: HirId, val_expr: String) -> Result<String, String> {
        if self.mir.value_adjustments[node.index()].is_some() {
            let target = self.effective_ty(node)?;
            self.emit_construction_check(target, PropertySite::Type, &val_expr)?;
        }
        Ok(val_expr)
    }

    pub fn emit_expr(&mut self, node: HirId) -> Result<String, String> {
        let saved_loc = self.cur_loc.replace(self.mir.hir[node.index()].location);
        let res = match self.emit_raw_expr(node) {
            Ok(val) => self.adjust_value(node, val),
            Err(err) => Err(err),
        };
        self.cur_loc = saved_loc;
        res
    }

    fn emit_raw_expr(&mut self, node: HirId) -> Result<String, String> {
        if let Some(sel) = enum_selection(self.mir, node) {
            match sel {
                MemberSelection::Boolean(v) => {
                    return Ok(if v { "true" } else { "false" }.into());
                }
                MemberSelection::EnumVariant { index } => {
                    let ty = self.ty(node)?;
                    if self.mir.types[ty.index()].constructor == T::Function {
                        let ret_ty = *self.mir.types[ty.index()]
                            .arguments
                            .last()
                            .ok_or("telora-js: constructor lacks return type")?;
                        let vname = self.layout.info(ret_ty).variant_names[index as usize].clone();
                        let vlit = serde_json::to_string(&vname).unwrap();
                        let saved_stmts = std::mem::take(&mut self.stmts);
                        self.emit_construction_check(ret_ty, PropertySite::Variant(index), "_p")?;
                        let check_stmts = std::mem::replace(&mut self.stmts, saved_stmts);
                        let check_body = check_stmts
                            .into_iter()
                            .map(|l| l.text)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let fn_var = self.fresh("ctor");
                        if self.provenance {
                            let site_loc = self.intern_node_loc(node);
                            self.push(format!(
                                "const {fn_var} = (_p) => {{ {check_body} return __tag({{ tag: {vlit}, value: _p }}, {site_loc}); }};"
                            ));
                        } else {
                            self.push(format!(
                                "const {fn_var} = (_p) => {{ {check_body} return {{ tag: {vlit}, value: _p }}; }};"
                            ));
                        }
                        return Ok(fn_var);
                    }
                    let eff = self.effective_ty(node)?;
                    let vname = self.layout.info(eff).variant_names[index as usize].clone();
                    let vlit = serde_json::to_string(&vname).unwrap();
                    self.emit_construction_check(eff, PropertySite::Variant(index), "null")?;
                    if self.provenance {
                        let site_loc = self.intern_node_loc(node);
                        return Ok(format!("__tag({{ tag: {vlit} }}, {site_loc})"));
                    }
                    return Ok(format!("{{ tag: {vlit} }}"));
                }
                MemberSelection::NewtypeConstructor => {
                    let ty = self.ty(node)?;
                    if self.mir.types[ty.index()].constructor == T::Function {
                        let ret_ty = *self.mir.types[ty.index()]
                            .arguments
                            .last()
                            .ok_or("telora-js: constructor lacks return type")?;
                        let saved_stmts = std::mem::take(&mut self.stmts);
                        self.emit_construction_check(ret_ty, PropertySite::Type, "_p")?;
                        let check_stmts = std::mem::replace(&mut self.stmts, saved_stmts);
                        let check_body = check_stmts
                            .into_iter()
                            .map(|l| l.text)
                            .collect::<Vec<_>>()
                            .join("\n");
                        let fn_var = self.fresh("new");
                        self.push(format!(
                            "const {fn_var} = (_p) => {{ {check_body} return _p; }};"
                        ));
                        return Ok(fn_var);
                    }
                }
                _ => {}
            }
        }

        match &self.mir.hir[node.index()].kind {
            HirKind::Binding { kind: BindingKind::Native, .. } => self.emit_native_fn(),
            HirKind::Binding { kind: BindingKind::Def, .. }
                if crate::plan::abi_import_spec(self.mir, node).is_some() =>
            {
                self.emit_abi_import_fn(node)
            }
            HirKind::Binding { kind: BindingKind::Def, .. }
                if self.mir.hir_symbols[node.index()]
                    .is_some_and(|sym| self.mir.static_values.contains_key(&sym)) =>
            {
                let sym = self.mir.hir_symbols[node.index()].unwrap();
                let static_val = &self.mir.static_values[&sym];
                let node_ty = self.effective_ty(node)?;
                let val_expr = self.emit_static_value(static_val, node_ty)?;
                let var = self.fresh(&format!("static_{}", sym.index()));
                self.push(format!("const {var} = {val_expr};"));
                self.bindings.insert(sym, var.clone());
                Ok(var)
            }
            HirKind::TypeMetadata => {
                let ty = self.ty(node)?;
                let shape = &self.mir.types[ty.index()];
                if shape.constructor != T::TypeOf || shape.arguments.len() != 1 {
                    return Err("telora-js: TypeMetadata lacks sealed TypeOf".into());
                }
                Ok(format!("{{ __telora_type: {} }}", shape.arguments[0].index()))
            }
            HirKind::Int(v) => Ok(format!("{v}")),
            HirKind::Float(v) => Ok(format_js_float(*v)),
            HirKind::String(s) => Ok(serde_json::to_string(s).unwrap()),
            HirKind::Bytes(b) => {
                if b.len() <= 64 {
                    let elems: Vec<_> = b.iter().map(|x| x.to_string()).collect();
                    Ok(format!("Uint8Array.from([{}])", elems.join(",")))
                } else {
                    let encoded = encode_base64(b);
                    Ok(format!("__b64(\"{encoded}\")"))
                }
            }
            HirKind::InterpolatedString => self.emit_interpolate(node),
            HirKind::Array => self.emit_array(node),
            HirKind::Tuple => self.emit_tuple(node),
            HirKind::Dict => self.emit_dict_or_record(node),
            HirKind::FieldProjection => self.emit_field_projection(node),
            HirKind::Binary(B::StructUpdate) => self.emit_struct_update(node),
            HirKind::Binary(op) => self.emit_binary(node, *op),
            HirKind::Unary(op) => self.emit_unary(node, *op),
            HirKind::Field | HirKind::MethodTarget => self.emit_field(node),
            HirKind::TupleProjection(idx) => self.emit_tuple_projection(node, *idx),
            HirKind::Index => self.emit_index(node),
            HirKind::TypeAscription => self.emit_expr(child(self.mir, node, Role::Value)?),
            HirKind::Block => self.emit_block(node),
            HirKind::Binding { kind, .. } => self.emit_binding(node, *kind),
            HirKind::Variable(_) | HirKind::TypeApply => self.emit_variable_or_type_apply(node),
            HirKind::Closure => self.emit_closure(node),
            HirKind::Call => {
                if self.mir.staged_calls.contains_key(&node) {
                    self.emit_staged_call(node)
                } else {
                    self.emit_call(node)
                }
            }
            HirKind::If => self.emit_if(node),
            HirKind::Match => self.emit_match(node),
            HirKind::IfLet => self.emit_if_let(node),
            HirKind::LetElse => self.emit_let_else(node),
            HirKind::Propagate => self.emit_propagate(node),
            HirKind::Return => {
                let v = self.emit_expr(child(self.mir, node, Role::Value)?)?;
                self.push(format!("return {v};"));
                Ok("undefined".into())
            }
            HirKind::Debug { message, expression } => {
                let v = self.emit_expr(child(self.mir, node, Role::Value)?)?;
                let tmp = self.fresh("dbg");
                let msg_lit = serde_json::to_string(message).unwrap();
                let expr_lit = serde_json::to_string(expression).unwrap();
                self.push(format!(
                    "const {tmp} = {v}; if (ctx && typeof ctx.onDebug === \"function\") ctx.onDebug({{ message: {msg_lit}, expr: {expr_lit}, value: {tmp} }});"
                ));
                Ok(tmp)
            }
            HirKind::Raise(action) => self.emit_raise(node, *action),
            HirKind::Panic => self.emit_raise(node, BlameAction::Fail),
            HirKind::Quote => self.emit_quote_expression(node),
            other => Err(format!("telora-js: unsupported expression {other:?}")),
        }
    }

    fn emit_interpolate(&mut self, node: HirId) -> Result<String, String> {
        let parts = children_with_role(self.mir, node, Role::Part);
        let mut items = Vec::with_capacity(parts.len());
        for part in parts {
            let val = self.emit_expr(part)?;
            let pty = self.effective_ty(part)?;
            match self.mir.types[pty.index()].constructor {
                T::String => items.push(val),
                T::Native(id) if (id.module, id.slot) == (20, 1) => {
                    items.push(format!("({val}).__fmt"));
                }
                _ => return Err("telora-js: interpolation part lacks String/Fmt type".into()),
            }
        }
        let out = self.fresh("str");
        let joined = if items.is_empty() {
            "\"\"".into()
        } else {
            items.join(" + ")
        };
        self.push(format!("const {out} = {joined};"));
        Ok(out)
    }

    fn emit_static_value(
        &mut self,
        val: &telora_core::mir::StaticValue,
        ty: TypeId,
    ) -> Result<String, String> {
        use telora_core::mir::StaticValue as SV;
        let info = self.layout.info(ty).clone();
        match val {
            SV::Int(v) => Ok(v.to_string()),
            SV::FloatBits(bits) => Ok(format_js_float(f64::from_bits(*bits))),
            SV::Bool(b) => Ok(if *b { "true" } else { "false" }.into()),
            SV::Unit => Ok("null".into()),
            SV::String(s) => Ok(serde_json::to_string(s).unwrap()),
            SV::Bytes(b) => {
                if b.len() <= 64 {
                    let elems: Vec<_> = b.iter().map(|x| x.to_string()).collect();
                    Ok(format!("Uint8Array.from([{}])", elems.join(",")))
                } else {
                    let encoded = encode_base64(b);
                    Ok(format!("__b64(\"{encoded}\")"))
                }
            }
            SV::Array(items) => {
                let elem_ty = info.elem.ok_or("telora-js: static array missing elem")?;
                let mut parts = Vec::with_capacity(items.len());
                for item in items {
                    parts.push(self.emit_static_value(item, elem_ty)?);
                }
                Ok(format!("[{}]", parts.join(", ")))
            }
            SV::Tuple(items) => {
                let mut parts = Vec::with_capacity(items.len());
                for (item, &ft) in items.iter().zip(&info.field_types) {
                    parts.push(self.emit_static_value(item, ft)?);
                }
                Ok(format!("[{}]", parts.join(", ")))
            }
            SV::Newtype(inner) => {
                let ft = *info
                    .field_types
                    .first()
                    .ok_or("telora-js: static newtype missing inner type")?;
                self.emit_static_value(inner, ft)
            }
            SV::Record(fields) => {
                if fields.len() != info.field_names.len() {
                    return Err("telora-js: static record arity mismatch".into());
                }
                let has_proto = info.field_names.iter().any(|n| n == "__proto__");
                if has_proto {
                    let out = self.fresh("srec");
                    self.push(format!("const {out} = {{}};"));
                    for ((name, &ft), fv) in info
                        .field_names
                        .iter()
                        .zip(&info.field_types)
                        .zip(fields)
                    {
                        let nlit = serde_json::to_string(name).unwrap();
                        let expr = self.emit_static_value(fv, ft)?;
                        if name == "__proto__" {
                            self.push(format!(
                                "Object.defineProperty({out}, \"__proto__\", {{ value: {expr}, writable: true, enumerable: true, configurable: true }});"
                            ));
                        } else {
                            self.push(format!("{out}[{nlit}] = {expr};"));
                        }
                    }
                    Ok(out)
                } else {
                    let mut entries = Vec::with_capacity(fields.len());
                    for ((name, &ft), fv) in info
                        .field_names
                        .iter()
                        .zip(&info.field_types)
                        .zip(fields)
                    {
                        let nlit = serde_json::to_string(name).unwrap();
                        let expr = self.emit_static_value(fv, ft)?;
                        entries.push(format!("{nlit}: {expr}"));
                    }
                    Ok(format!("{{ {} }}", entries.join(", ")))
                }
            }
            SV::Enum { variant, payload } => {
                let vidx = *variant as usize;
                let vname = info
                    .variant_names
                    .get(vidx)
                    .ok_or("telora-js: static enum variant out of range")?;
                let vlit = serde_json::to_string(vname).unwrap();
                match (info.variant_payloads.get(vidx).copied().flatten(), payload) {
                    (Some(pty), Some(pv)) => {
                        let pexpr = self.emit_static_value(pv, pty)?;
                        Ok(format!("{{ tag: {vlit}, value: {pexpr} }}"))
                    }
                    (None, None) => Ok(format!("{{ tag: {vlit} }}")),
                    _ => Err("telora-js: static enum payload mismatch".into()),
                }
            }
            SV::Dict(pairs) => {
                let key_ty = info.key.ok_or("telora-js: static dict missing key type")?;
                let val_ty = info.elem.ok_or("telora-js: static dict missing value type")?;
                let mut entries = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let ke = self.emit_static_value(k, key_ty)?;
                    let ve = self.emit_static_value(v, val_ty)?;
                    entries.push(format!("[{ke}, {ve}]"));
                }
                if info.kind == JsTypeKind::Dict {
                    Ok(format!("__dictNew([{}], 0)", entries.join(", ")))
                } else {
                    self.needs_map = true;
                    Ok(format!("[{}]", entries.join(", ")))
                }
            }
        }
    }

    fn emit_array(&mut self, node: HirId) -> Result<String, String> {
        let items = children_with_role(self.mir, node, Role::Item);
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::Spread) {
                let op = self.emit_expr(child(self.mir, item, Role::Operand)?)?;
                parts.push(format!("...{op}"));
            } else {
                parts.push(self.emit_expr(item)?);
            }
        }
        let arr = self.fresh("arr");
        self.push(format!("const {arr} = [{}];", parts.join(", ")));
        Ok(arr)
    }

    fn emit_tuple(&mut self, node: HirId) -> Result<String, String> {
        let ty = self.effective_ty(node)?;
        if self.layout.info(ty).kind == JsTypeKind::Unit {
            return Ok("null".into());
        }
        let items = children_with_role(self.mir, node, Role::Item);
        let mut parts = Vec::with_capacity(items.len());
        for item in items {
            if matches!(self.mir.hir[item.index()].kind, HirKind::Spread) {
                let op = self.emit_expr(child(self.mir, item, Role::Operand)?)?;
                parts.push(format!("...{op}"));
            } else {
                parts.push(self.emit_expr(item)?);
            }
        }
        let tup = self.fresh("tup");
        self.push(format!("const {tup} = [{}];", parts.join(", ")));
        Ok(tup)
    }

    fn emit_dict_or_record(&mut self, node: HirId) -> Result<String, String> {
        let ty = self.effective_ty(node)?;
        let kind = self.layout.info(ty).kind;
        let fields = children_with_role(self.mir, node, Role::Field);
        let site_loc = self.intern_node_loc(node);
        if kind == JsTypeKind::Dict {
            let out = self.fresh("dict");
            let mut acc: Option<String> = None;
            let mut pairs = Vec::new();
            for field in fields {
                let item = child(self.mir, field, Role::Value)?;
                if let Ok(name_node) = child(self.mir, field, Role::Name) {
                    let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                        return Err("telora-js: dict key missing".into());
                    };
                    let nlit = serde_json::to_string(name).unwrap();
                    let val = self.emit_expr(item)?;
                    pairs.push(format!("[{nlit}, {val}]"));
                } else {
                    if !pairs.is_empty() {
                        let p = format!("__dictNew([{}], {site_loc})", pairs.join(", "));
                        pairs.clear();
                        acc = Some(match acc {
                            Some(prev) => format!("__dictMerge({prev}, {p})"),
                            None => p,
                        });
                    }
                    let spread = self.emit_expr(child(self.mir, item, Role::Operand)?)?;
                    acc = Some(match acc {
                        Some(prev) => format!("__dictMerge({prev}, {spread})"),
                        None => spread,
                    });
                }
            }
            if !pairs.is_empty() || acc.is_none() {
                let p = format!("__dictNew([{}], {site_loc})", pairs.join(", "));
                acc = Some(match acc {
                    Some(prev) => format!("__dictMerge({prev}, {p})"),
                    None => p,
                });
            }
            let init = acc.unwrap();
            if self.provenance {
                self.push(format!("const {out} = __tag({init}, {site_loc});"));
            } else {
                self.push(format!("const {out} = {init};"));
            }
            return Ok(out);
        }

        let mut plain_fields = Vec::with_capacity(fields.len());
        let mut can_use_literal = true;
        for &field in &fields {
            let item = child(self.mir, field, Role::Value)?;
            if let Ok(name_node) = child(self.mir, field, Role::Name)
                && let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind
                && name != "__proto__"
            {
                plain_fields.push((name.clone(), item));
            } else {
                can_use_literal = false;
                break;
            }
        }
        let out = self.fresh("rec");
        if can_use_literal {
            let mut entries = Vec::with_capacity(plain_fields.len());
            for (name, item) in plain_fields {
                let nlit = serde_json::to_string(&name).unwrap();
                let val = self.emit_expr(item)?;
                entries.push(format!("{nlit}: {val}"));
            }
            self.push(format!("const {out} = {{ {} }};", entries.join(", ")));
        } else {
            self.push(format!("const {out} = {{}};"));
            for field in fields {
                let item = child(self.mir, field, Role::Value)?;
                if let Ok(name_node) = child(self.mir, field, Role::Name) {
                    let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                        return Err("telora-js: record field name missing".into());
                    };
                    let nlit = serde_json::to_string(name).unwrap();
                    let val = self.emit_expr(item)?;
                    self.push(format!(
                        "Object.defineProperty({out}, {nlit}, {{ value: {val}, enumerable: true, configurable: true, writable: true }});"
                    ));
                } else {
                    let spread = self.emit_expr(child(self.mir, item, Role::Operand)?)?;
                    self.push(format!(
                        "for (const _sk of Object.keys({spread})) Object.defineProperty({out}, _sk, {{ value: {spread}[_sk], enumerable: true, configurable: true, writable: true }});"
                    ));
                }
            }
        }
        if self.provenance {
            self.push(format!("__tag({out}, {site_loc});"));
        }
        if self.mir.value_adjustments[node.index()].is_none() {
            self.emit_construction_check(ty, PropertySite::Type, &out)?;
        }
        Ok(out)
    }

    fn emit_field_projection(&mut self, node: HirId) -> Result<String, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv = self.emit_expr(recv_node)?;
        let names = children_with_role(self.mir, node, Role::Name);
        let targets = children_with_role(self.mir, node, Role::Target);
        if names.len() != targets.len() {
            return Err("telora-js: projection source/target arity mismatch".into());
        }
        let out = self.fresh("proj");
        self.push(format!("const {out} = {{}};"));
        for (n_node, t_node) in names.into_iter().zip(targets) {
            let (HirKind::Name(src_n), HirKind::Name(dst_n)) = (
                &self.mir.hir[n_node.index()].kind,
                &self.mir.hir[t_node.index()].kind,
            ) else {
                return Err("telora-js: projection names missing".into());
            };
            let src_lit = serde_json::to_string(src_n).unwrap();
            let dst_lit = serde_json::to_string(dst_n).unwrap();
            self.push(format!(
                "Object.defineProperty({out}, {dst_lit}, {{ value: {recv}[{src_lit}], enumerable: true, configurable: true, writable: true }});"
            ));
        }
        let ty = self.effective_ty(node)?;
        if self.provenance {
            let site_loc = self.intern_node_loc(node);
            self.push(format!("__tag({out}, {site_loc});"));
        }
        if self.mir.value_adjustments[node.index()].is_none() {
            self.emit_construction_check(ty, PropertySite::Type, &out)?;
        }
        Ok(out)
    }

    fn emit_struct_update(&mut self, node: HirId) -> Result<String, String> {
        let left = self.emit_expr(child(self.mir, node, Role::Left)?)?;
        let right = self.emit_expr(child(self.mir, node, Role::Right)?)?;
        let out = self.fresh("upd");
        if self.provenance {
            let site_loc = self.intern_node_loc(node);
            self.push(format!("const {out} = __tag({{ ...{left}, ...{right} }}, {site_loc});"));
        } else {
            self.push(format!("const {out} = {{ ...{left}, ...{right} }};"));
        }
        let ty = self.effective_ty(node)?;
        if self.mir.value_adjustments[node.index()].is_none() {
            self.emit_construction_check(ty, PropertySite::Type, &out)?;
        }
        Ok(out)
    }

    fn emit_unary(&mut self, node: HirId, op: U) -> Result<String, String> {
        let op_node = child(self.mir, node, Role::Operand)?;
        let val = self.emit_expr(op_node)?;
        let ty = self.ty(op_node)?;
        let out = self.fresh("un");
        match (&self.mir.types[ty.index()].constructor, op) {
            (T::Int, U::Negate) => {
                let loc_id = self.intern_node_loc(node);
                self.push(format!("const {out} = __int(-({val}), {loc_id});"));
            }
            (T::Int, U::BitNot | U::Not) => {
                self.push(format!("const {out} = Number(~BigInt({val}));"));
            }
            (T::Bool, U::LogicalNot | U::Not) => self.push(format!("const {out} = !{val};")),
            (T::Float, U::Negate) => self.push(format!("const {out} = -({val});")),
            _ => return Err("telora-js: unsupported unary operator".into()),
        }
        Ok(out)
    }

    fn emit_binary(&mut self, node: HirId, op: B) -> Result<String, String> {
        let lhs_node = child(self.mir, node, Role::Left)?;
        let rhs_node = child(self.mir, node, Role::Right)?;
        let out = self.fresh("bin");

        if matches!(op, B::Equal | B::NotEqual) {
            let left = self.emit_expr(lhs_node)?;
            let right = self.emit_expr(rhs_node)?;
            let eq = format!("__eq({left}, {right})");
            let expr = if op == B::NotEqual { format!("!{eq}") } else { eq };
            self.push(format!("const {out} = {expr};"));
            return Ok(out);
        }

        if matches!(op, B::And | B::Or) {
            let left = self.emit_expr(lhs_node)?;
            self.push(format!("let {out} = {left};"));
            if op == B::And {
                self.push(format!("if ({out}) {{"));
            } else {
                self.push(format!("if (!{out}) {{"));
            }
            let right = self.emit_expr(rhs_node)?;
            self.push(format!("{out} = {right}; }}"));
            return Ok(out);
        }

        let ty = self.ty(lhs_node)?;
        let left = self.emit_expr(lhs_node)?;
        let right = self.emit_expr(rhs_node)?;
        match &self.mir.types[ty.index()].constructor {
            T::String => {
                let cmp = match op {
                    B::LessThan => "< 0",
                    B::LessThanOrEqual => "<= 0",
                    B::GreaterThan => "> 0",
                    B::GreaterThanOrEqual => ">= 0",
                    _ => return Err("telora-js: unsupported String operator".into()),
                };
                self.push(format!("const {out} = (__cmpStr({left}, {right}) {cmp});"));
            }
            T::Int => {
                let loc_id = self.intern_node_loc(node);
                let expr = match op {
                    B::Add => format!("__int({left} + {right}, {loc_id})"),
                    B::Subtract => format!("__int({left} - {right}, {loc_id})"),
                    B::Multiply => format!("__int({left} * {right}, {loc_id})"),
                    B::Divide => format!("__idiv({left}, {right}, {loc_id})"),
                    B::Remainder => format!("__irem({left}, {right}, {loc_id})"),
                    B::BitAnd => format!("Number(BigInt({left}) & BigInt({right}))"),
                    B::BitOr => format!("Number(BigInt({left}) | BigInt({right}))"),
                    B::BitXor => format!("Number(BigInt({left}) ^ BigInt({right}))"),
                    B::LessThan => format!("({left} < {right})"),
                    B::LessThanOrEqual => format!("({left} <= {right})"),
                    B::GreaterThan => format!("({left} > {right})"),
                    B::GreaterThanOrEqual => format!("({left} >= {right})"),
                    _ => return Err("telora-js: unsupported Int operator".into()),
                };
                self.push(format!("const {out} = {expr};"));
            }
            T::Float => {
                let loc_id = self.intern_node_loc(node);
                let expr = match op {
                    B::Add => format!("__float({left} + {right}, {loc_id})"),
                    B::Subtract => format!("__float({left} - {right}, {loc_id})"),
                    B::Multiply => format!("__float({left} * {right}, {loc_id})"),
                    B::Divide => format!("__float({left} / {right}, {loc_id})"),
                    B::Remainder => format!("__float({left} % {right}, {loc_id})"),
                    B::LessThan => format!("({left} < {right})"),
                    B::LessThanOrEqual => format!("({left} <= {right})"),
                    B::GreaterThan => format!("({left} > {right})"),
                    B::GreaterThanOrEqual => format!("({left} >= {right})"),
                    _ => return Err("telora-js: unsupported Float operator".into()),
                };
                self.push(format!("const {out} = {expr};"));
            }
            _ => return Err("telora-js: unsupported binary operand type".into()),
        }
        Ok(out)
    }

    fn emit_field(&mut self, node: HirId) -> Result<String, String> {
        if let Some(
            MemberSelection::InherentMethod { symbol } | MemberSelection::InherentAssoc { symbol },
        ) = self.mir.member_selections[node.index()]
        {
            if let Some(inst) = self.key.reference(self.mir, node) {
                return self.read_instance_val(inst);
            }
            let k = *self
                .plan
                .globals
                .get(&symbol)
                .ok_or("telora-js: missing sealed inherent member global")?;
            let demand = self.demand_name(k, &format!("g{}", symbol.index()))?;
            let out = self.fresh("im");
            self.push(format!("const {out} = {demand}();"));
            return Ok(out);
        }
        if let Some(
            MemberSelection::TraitMember { implementation, .. }
            | MemberSelection::TraitMethod { implementation, .. },
        ) = self.mir.member_selections[node.index()]
        {
            let inst_key = self
                .key
                .implementation(self.mir, node)
                .and_then(|inst| self.plan.instances.get(&inst))
                .or_else(|| implementation.and_then(|sym| self.plan.globals.get(&sym)))
                .copied()
                .ok_or("telora-js: trait member has no sealed implementation")?;
            let demand = self.demand_name(inst_key, "impl")?;
            let name_node = child(self.mir, node, Role::Name)?;
            let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                return Err("telora-js: trait member name missing".into());
            };
            let nlit = serde_json::to_string(name).unwrap();
            let out = self.fresh("tm");
            self.push(format!("const {out} = ({demand}())[{nlit}];"));
            return Ok(out);
        }

        if let Some(inst) = self.key.reference(self.mir, node) {
            return self.read_instance_val(inst);
        }

        if let Some(slot) = self.mir.hir[node.index()].resolution
            && let telora_core::mir::ResolveState::Bound(sym) = self.mir.resolve_slots[slot.index()]
            && let Some(&k) = self.plan.globals.get(&sym)
        {
            let demand = self.demand_name(k, &format!("g{}", sym.index()))?;
            let out = self.fresh("mf");
            self.push(format!("const {out} = {demand}();"));
            return Ok(out);
        }

        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv_ty = self.effective_ty(recv_node)?;
        let name_node = child(self.mir, node, Role::Name)?;
        let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
            return Err("telora-js: missing field name".into());
        };
        if self.mir.types[recv_ty.index()].constructor != T::Dict
            && matches!(self.mir.hir[recv_node.index()].kind, HirKind::Variable(_))
            && self.key.reference(self.mir, recv_node).is_none()
            && let Ok(sym) = symbol(self.mir, recv_node)
            && !self.bindings.contains_key(&sym)
            && let Some(sp) = self.tco_ctx.as_ref().and_then(|c| c.sroa_params.get(&sym))
            && sp.kind == JsSroaKind::Record
            && let Some((_, fvar)) = sp.fields.iter().find(|(fnm, _)| fnm == name)
        {
            return Ok(fvar.clone());
        }
        let recv = self.emit_expr(recv_node)?;
        let nlit = serde_json::to_string(name).unwrap();
        let out = self.fresh("fld");
        if self.mir.types[recv_ty.index()].constructor == T::Dict {
            let loc_id = self.intern_node_loc(node);
            self.push(format!("const {out} = __dictLookup({recv}, {nlit}, {loc_id});"));
        } else {
            self.push(format!("const {out} = {recv}[{nlit}];"));
        }
        Ok(out)
    }

    fn emit_tuple_projection(&mut self, node: HirId, idx: usize) -> Result<String, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv_ty = self.effective_ty(recv_node)?;
        if matches!(self.mir.hir[recv_node.index()].kind, HirKind::Variable(_))
            && self.key.reference(self.mir, recv_node).is_none()
            && let Ok(sym) = symbol(self.mir, recv_node)
            && !self.bindings.contains_key(&sym)
            && let Some(sp) = self.tco_ctx.as_ref().and_then(|c| c.sroa_params.get(&sym))
            && sp.kind == JsSroaKind::Tuple
            && let Some((_, fvar)) = sp.fields.get(idx)
        {
            return Ok(fvar.clone());
        }
        let recv = self.emit_expr(recv_node)?;
        if self.layout.info(recv_ty).kind == JsTypeKind::Newtype {
            return Ok(recv);
        }
        let out = self.fresh("tp");
        self.push(format!("const {out} = {recv}[{idx}];"));
        Ok(out)
    }

    fn emit_index(&mut self, node: HirId) -> Result<String, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv_ty = self.effective_ty(recv_node)?;
        let recv = self.emit_expr(recv_node)?;
        let idx = self.emit_expr(child(self.mir, node, Role::Index)?)?;
        let out = self.fresh("ix");
        let loc_id = self.intern_node_loc(node);
        match self.layout.info(recv_ty).kind {
            JsTypeKind::Dict => {
                self.push(format!("const {out} = __dictLookup({recv}, {idx}, {loc_id});"));
            }
            JsTypeKind::Map => {
                self.needs_map = true;
                self.push(format!("const {out} = __mapLookup({recv}, {idx}, {loc_id});"));
            }
            JsTypeKind::Array => {
                self.push(format!("const {out} = __idx({recv}, {idx}, {loc_id});"));
            }
            _ => return Err("telora-js: index receiver must be Array, Dict, or Map".into()),
        }
        Ok(out)
    }

    fn selected_local_instances(&self, sym: SymbolId) -> Vec<GenericInstanceId> {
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
                    && self.mir.generic_instances[id.index()].symbol == sym
            })
            .collect()
    }

    fn emit_block(&mut self, node: HirId) -> Result<String, String> {
        let saved_bindings = self.bindings.clone();
        let mut predeclared_syms = BTreeSet::new();
        let binding_nodes = children_with_role(self.mir, node, Role::Binding);

        for &bnode in &binding_nodes {
            let Some(sym) = self.mir.hir_symbols[bnode.index()] else {
                continue;
            };
            if !self.mir.symbol_generics[sym.index()].is_empty() {
                for id in self.selected_local_instances(sym) {
                    if !self.local_instances.contains_key(&id) {
                        let var = self.fresh(&format!("i{}", id.index()));
                        self.push(format!("let {var} = () => __fail(\"uninitialized function\");"));
                        self.local_instances.insert(id, var);
                    }
                }
            } else if matches!(
                self.mir.hir[bnode.index()].kind,
                HirKind::Binding { kind: BindingKind::Decl, .. }
            ) || (matches!(
                self.mir.hir[bnode.index()].kind,
                HirKind::Binding { kind: BindingKind::Def, .. }
            ) && child(self.mir, bnode, Role::Value)
                .is_ok_and(|rhs| matches!(self.mir.hir[rhs.index()].kind, HirKind::Closure)))
            {
                let var = self.fresh(&format!("s{}", sym.index()));
                self.push(format!("let {var} = () => __fail(\"uninitialized function\");"));
                self.bindings.insert(sym, var);
                predeclared_syms.insert(sym);
            }
        }

        for &bnode in &binding_nodes {
            if matches!(
                self.mir.hir[bnode.index()].kind,
                HirKind::Binding {
                    kind: BindingKind::Type | BindingKind::Trait,
                    ..
                }
            ) {
                continue;
            }
            if let Some(sym) = self.mir.hir_symbols[bnode.index()]
                && !self.mir.symbol_generics[sym.index()].is_empty()
            {
                if matches!(
                    self.mir.hir[bnode.index()].kind,
                    HirKind::Binding { kind: BindingKind::Decl, .. }
                ) {
                    continue;
                }
                let body = child(self.mir, bnode, Role::Value)?;
                let mut is_closure_rhs = body;
                while matches!(self.mir.hir[is_closure_rhs.index()].kind, HirKind::TypeAscription) {
                    is_closure_rhs = child(self.mir, is_closure_rhs, Role::Value)?;
                }
                let is_closure = matches!(self.mir.hir[is_closure_rhs.index()].kind, HirKind::Closure);
                for inst in self.selected_local_instances(sym) {
                    let prev_key = self.key;
                    let saved_fn_name = self.pending_fn_name.take();
                    let saved_fn_target = self.pending_fn_target.take();
                    if is_closure {
                        self.pending_fn_name = Some(self.mir.symbols[sym.index()].name.clone());
                        self.pending_fn_target = Some(SelfTailTarget {
                            sym: self.canonical_symbol(sym),
                            inst: Some(inst),
                        });
                    }
                    self.key.instance = Some(inst);
                    let val_res = self.emit_expr(body);
                    self.key = prev_key;
                    self.pending_fn_name = saved_fn_name;
                    self.pending_fn_target = saved_fn_target;
                    let val = val_res?;
                    let target = self.local_instances[&inst].clone();
                    self.push(format!("{target} = {val};"));
                }
                continue;
            }
            self.emit_binding_with_predeclared(bnode, &predeclared_syms)?;
        }

        let res = self.emit_expr(child(self.mir, node, Role::Result)?)?;
        self.bindings = saved_bindings;
        Ok(res)
    }

    fn emit_binding(&mut self, node: HirId, _kind: BindingKind) -> Result<String, String> {
        self.emit_binding_with_predeclared(node, &BTreeSet::new())
    }

    fn emit_binding_with_predeclared(
        &mut self,
        node: HirId,
        predeclared: &BTreeSet<SymbolId>,
    ) -> Result<String, String> {
        let HirKind::Binding { kind, .. } = self.mir.hir[node.index()].kind else {
            return Err("telora-js: expected Binding".into());
        };
        if kind == BindingKind::Decl {
            if self.mir.modules[self.mir.hir[node.index()].module.index()].kind == ModuleKind::Data {
                let out = self.fresh("data_fail");
                self.push(format!("__fail(\"unavailable data binding\"); const {out} = undefined;"));
                return Ok(out);
            }
            let sym = self.mir.hir_symbols[node.index()].ok_or("telora-js: decl missing symbol")?;
            return self
                .bindings
                .get(&sym)
                .cloned()
                .ok_or_else(|| format!("telora-js: decl {sym:?} missing reserved binding"));
        }
        if !matches!(kind, BindingKind::Let | BindingKind::Def | BindingKind::Impl) {
            return Err(format!("telora-js: unsupported binding {kind:?}"));
        }
        let val_node = child(self.mir, node, Role::Value)?;
        let mut is_closure_rhs = val_node;
        while matches!(self.mir.hir[is_closure_rhs.index()].kind, HirKind::TypeAscription) {
            is_closure_rhs = child(self.mir, is_closure_rhs, Role::Value)?;
        }
        let saved_fn_name = self.pending_fn_name.take();
        let saved_fn_target = self.pending_fn_target.take();
        if matches!(self.mir.hir[is_closure_rhs.index()].kind, HirKind::Closure)
            && let Some(sym) = self.mir.hir_symbols[node.index()]
        {
            self.pending_fn_name = Some(self.mir.symbols[sym.index()].name.clone());
            self.pending_fn_target = Some(SelfTailTarget {
                sym: self.canonical_symbol(sym),
                inst: self.key.instance,
            });
        }
        let val_res = self.emit_expr(val_node);
        self.pending_fn_name = saved_fn_name;
        self.pending_fn_target = saved_fn_target;
        let val = val_res?;
        if let Some(sym) = self.mir.hir_symbols[node.index()] {
            if predeclared.contains(&sym) {
                let target = self.bindings[&sym].clone();
                self.push(format!("{target} = {val};"));
                return Ok(target);
            }
            let var = self.fresh(&format!("s{}", sym.index()));
            self.push(format!("const {var} = {val};"));
            self.bindings.insert(sym, var.clone());
            return Ok(var);
        }
        Ok(val)
    }

    fn read_instance_val(&mut self, inst: GenericInstanceId) -> Result<String, String> {
        if let Some(v) = self.local_instances.get(&inst) {
            return Ok(v.clone());
        }
        if self.plan.local_instances.contains(&inst) {
            return Err(format!("telora-js: local instance {inst:?} unavailable"));
        }
        let key = *self
            .plan
            .instances
            .get(&inst)
            .ok_or("telora-js: missing sealed instance")?;
        let demand = self.demand_name(key, &format!("inst{}", inst.index()))?;
        let out = self.fresh("iv");
        self.push(format!("const {out} = {demand}();"));
        Ok(out)
    }

    fn emit_variable_or_type_apply(&mut self, node: HirId) -> Result<String, String> {
        if let Some(instance) = self.key.reference(self.mir, node) {
            return self.read_instance_val(instance);
        }
        if matches!(self.mir.hir[node.index()].kind, HirKind::TypeApply) {
            return self.emit_expr(child(self.mir, node, Role::Callee)?);
        }
        let sym = symbol(self.mir, node)?;
        if let Some(local) = self.bindings.get(&sym) {
            return Ok(local.clone());
        }
        if let Some(sp) = self
            .tco_ctx
            .as_ref()
            .and_then(|c| c.sroa_params.get(&sym).cloned())
        {
            return Ok(self.emit_materialize_sroa(&sp));
        }
        let key = *self.plan.globals.get(&sym).ok_or_else(|| {
            format!(
                "telora-js: capture {} ({sym:?}) missing",
                self.mir.symbols[sym.index()].name
            )
        })?;
        let demand = self.demand_name(key, &format!("g{}", sym.index()))?;
        let out = self.fresh("gv");
        self.push(format!("const {out} = {demand}();"));
        Ok(out)
    }

    fn collect_self_tail_calls(
        &self,
        body: HirId,
        target: SelfTailTarget,
        arity: usize,
        output: TypeId,
    ) -> Result<BTreeSet<HirId>, String> {
        let mut calls = BTreeSet::new();
        let mut roots = vec![body];
        let mut walk = vec![body];
        while let Some(n) = walk.pop() {
            if matches!(self.mir.hir[n.index()].kind, HirKind::Closure) {
                continue;
            }
            if matches!(self.mir.hir[n.index()].kind, HirKind::Return) {
                roots.push(child(self.mir, n, Role::Value)?);
            }
            walk.extend(self.mir.hir[n.index()].children.iter().map(|e| e.node));
        }

        let mut pending = roots;
        while let Some(n) = pending.pop() {
            if matches!(self.mir.hir[n.index()].kind, HirKind::Return) {
                pending.push(child(self.mir, n, Role::Value)?);
                continue;
            }
            if self.mir.value_adjustments[n.index()].is_some() || self.ty(n)? != output {
                continue;
            }
            let roles: &[Role] = match self.mir.hir[n.index()].kind {
                HirKind::Call => {
                    if !self.mir.staged_calls.contains_key(&n) {
                        let callee = child(self.mir, n, Role::Callee)?;
                        let mut raw_callee = callee;
                        while matches!(self.mir.hir[raw_callee.index()].kind, HirKind::TypeApply) {
                            raw_callee = child(self.mir, raw_callee, Role::Callee)?;
                        }
                        if self.mir.member_selections[raw_callee.index()].is_none()
                            && children_with_role(self.mir, n, Role::Argument).len() == arity
                        {
                            let is_self = if let Some(ref_inst) = self.key.reference(self.mir, raw_callee) {
                                target.inst == Some(ref_inst)
                            } else if matches!(self.mir.hir[raw_callee.index()].kind, HirKind::Variable(_)) {
                                target.inst.is_none()
                                    && symbol(self.mir, raw_callee)
                                        .ok()
                                        .map(|s| self.canonical_symbol(s))
                                        == Some(target.sym)
                            } else {
                                false
                            };
                            if is_self {
                                calls.insert(n);
                            }
                        }
                    }
                    continue;
                }
                HirKind::Block => &[Role::Result],
                HirKind::If | HirKind::IfLet => &[Role::Then, Role::Else],
                HirKind::LetElse => &[Role::Body, Role::Else],
                HirKind::TypeAscription => &[Role::Value],
                HirKind::Match => {
                    let bodies = self.mir.hir[n.index()]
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
                pending.push(child(self.mir, n, *role)?);
            }
        }
        Ok(calls)
    }

    fn match_array_native_call(&self, node: HirId) -> Option<(&'a str, Vec<HirId>)> {
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Call) {
            return None;
        }
        let callee = child(self.mir, node, Role::Callee).ok()?;
        let (_, decl) = self.resolve_js_module_def(callee)?;
        let (5, name) = crate::plan::native_identity(self.mir, decl)? else {
            return None;
        };
        let args = children_with_role(self.mir, node, Role::Argument);
        Some((name, args))
    }

    fn var_is_sym(&self, node: HirId, sym: SymbolId) -> bool {
        matches!(self.mir.hir[node.index()].kind, HirKind::Variable(_))
            && self.key.reference(self.mir, node).is_none()
            && symbol(self.mir, node).ok() == Some(sym)
    }

    fn match_array_call_any(&self, node: HirId) -> Option<(&'a str, Vec<HirId>)> {
        if let Some((name, args)) = self.match_array_native_call(node) {
            return Some((name, args));
        }
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Call) {
            return None;
        }
        let mut target = child(self.mir, node, Role::Callee).ok()?;
        while matches!(self.mir.hir[target.index()].kind, HirKind::TypeApply) {
            target = child(self.mir, target, Role::Callee).ok()?;
        }
        if let Some(MemberSelection::InherentMethod { symbol: sym }) =
            self.mir.member_selections[target.index()]
        {
            let sdef = &self.mir.symbols[sym.index()];
            let is_std_array = sdef.module.is_some_and(|m| {
                self.mir.modules[m.index()]
                    .native
                    .as_ref()
                    .is_some_and(|n| n.id == 5)
            });
            let receiver = child(self.mir, target, Role::Receiver).ok()?;
            let recv_ty = self.effective_ty(receiver).ok()?;
            if is_std_array && self.mir.types[recv_ty.index()].constructor == T::Array {
                let mut args = vec![receiver];
                args.extend(children_with_role(self.mir, node, Role::Argument));
                return Some((sdef.name.as_str(), args));
            }
        }
        None
    }

    fn js_subtree_has_any_sym(&self, root: HirId, forbidden: &BTreeSet<SymbolId>) -> bool {
        if forbidden.is_empty() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            if matches!(h.kind, HirKind::Variable(_))
                && self.key.reference(self.mir, cur).is_none()
                && symbol(self.mir, cur)
                    .ok()
                    .is_some_and(|s| forbidden.contains(&s))
            {
                return true;
            }
            for e in &h.children {
                stack.push(e.node);
            }
        }
        false
    }

    fn js_subtree_readonly_for_sym(
        &self,
        root: HirId,
        active: SymbolId,
        forbidden: &BTreeSet<SymbolId>,
    ) -> bool {
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Closure => {
                    if self.js_subtree_has_any_sym(cur, forbidden)
                        || self.js_subtree_has_any_sym(cur, &BTreeSet::from([active]))
                    {
                        return false;
                    }
                    continue;
                }
                HirKind::Call => {
                    if let Some((name, args)) = self.match_array_call_any(cur)
                        && matches!(name, "length" | "get")
                        && !args.is_empty()
                        && self.var_is_sym(args[0], active)
                    {
                        for &a in &args[1..] {
                            stack.push(a);
                        }
                        continue;
                    }
                }
                HirKind::Index => {
                    if let Ok(recv) = child(self.mir, cur, Role::Receiver)
                        && self.var_is_sym(recv, active)
                    {
                        if let Ok(idx) = child(self.mir, cur, Role::Index) {
                            stack.push(idx);
                        }
                        continue;
                    }
                }
                HirKind::Variable(_) => {
                    if self.var_is_sym(cur, active) {
                        return false;
                    }
                    if self.key.reference(self.mir, cur).is_none()
                        && symbol(self.mir, cur)
                            .ok()
                            .is_some_and(|s| forbidden.contains(&s))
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

    fn js_extract_some_pat_sym(&self, pat: HirId) -> Option<SymbolId> {
        if !matches!(
            self.mir.member_selections[pat.index()],
            Some(MemberSelection::EnumVariant { index: 1 })
        ) {
            return None;
        }
        let inner = child(self.mir, pat, Role::Pattern).ok()?;
        if !matches!(self.mir.hir[inner.index()].kind, HirKind::PatternName(_)) {
            return None;
        }
        self.mir.hir_symbols[inner.index()]
    }

    fn js_is_none_or_wildcard_pat(&self, pat: HirId) -> bool {
        matches!(self.mir.hir[pat.index()].kind, HirKind::Wildcard)
            || matches!(
                self.mir.member_selections[pat.index()],
                Some(MemberSelection::EnumVariant { index: 0 })
            )
    }

    fn js_match_linear_set_construct(
        &self,
        node: HirId,
        active: SymbolId,
    ) -> Option<(HirId, HirId, HirId, SymbolId, HirId, HirId)> {
        match self.mir.hir[node.index()].kind {
            HirKind::Match => {
                let scrut = child(self.mir, node, Role::Value).ok()?;
                let (nm, args) = self.match_array_call_any(scrut)?;
                if nm != "set" || args.len() != 3 || !self.var_is_sym(args[0], active) {
                    return None;
                }
                let arms = children_with_role(self.mir, node, Role::Arm);
                if arms.len() != 2 {
                    return None;
                }
                let mut some_info = None;
                let mut none_body = None;
                for arm in arms {
                    if child(self.mir, arm, Role::Guard).is_ok() {
                        return None;
                    }
                    let pat = child(self.mir, arm, Role::Pattern).ok()?;
                    let val = child(self.mir, arm, Role::Value).ok()?;
                    if let Some(sym) = self.js_extract_some_pat_sym(pat)
                        && some_info.is_none()
                    {
                        some_info = Some((sym, val));
                    } else if self.js_is_none_or_wildcard_pat(pat) && none_body.is_none() {
                        none_body = Some(val);
                    } else {
                        return None;
                    }
                }
                let (some_sym, some_body) = some_info?;
                Some((scrut, args[1], args[2], some_sym, some_body, none_body?))
            }
            HirKind::IfLet => {
                let scrut = child(self.mir, node, Role::Value).ok()?;
                let (nm, args) = self.match_array_call_any(scrut)?;
                if nm != "set" || args.len() != 3 || !self.var_is_sym(args[0], active) {
                    return None;
                }
                let some_sym =
                    self.js_extract_some_pat_sym(child(self.mir, node, Role::Pattern).ok()?)?;
                let some_body = child(self.mir, node, Role::Then).ok()?;
                let none_body = child(self.mir, node, Role::Else).ok()?;
                Some((scrut, args[1], args[2], some_sym, some_body, none_body))
            }
            HirKind::LetElse => {
                let scrut = child(self.mir, node, Role::Value).ok()?;
                let (nm, args) = self.match_array_call_any(scrut)?;
                if nm != "set" || args.len() != 3 || !self.var_is_sym(args[0], active) {
                    return None;
                }
                let some_sym =
                    self.js_extract_some_pat_sym(child(self.mir, node, Role::Pattern).ok()?)?;
                let some_body = child(self.mir, node, Role::Body).ok()?;
                let none_body = child(self.mir, node, Role::Else).ok()?;
                Some((scrut, args[1], args[2], some_sym, some_body, none_body))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn js_check_linear_tail(
        &self,
        node: HirId,
        active: SymbolId,
        param_idx: usize,
        tco_calls: &BTreeSet<HirId>,
        forbidden: &BTreeSet<SymbolId>,
        tail_pushes: &mut Vec<HirId>,
        linear_sets: &mut Vec<HirId>,
        has_mut: &mut bool,
    ) -> bool {
        if let Some((set_call, idx_e, val_e, some_sym, some_body, none_body)) =
            self.js_match_linear_set_construct(node, active)
        {
            if !self.js_subtree_readonly_for_sym(idx_e, active, forbidden)
                || !self.js_subtree_readonly_for_sym(val_e, active, forbidden)
            {
                return false;
            }
            let mut next_forbidden = forbidden.clone();
            next_forbidden.insert(active);
            if !self.js_check_linear_tail(
                some_body,
                some_sym,
                param_idx,
                tco_calls,
                &next_forbidden,
                tail_pushes,
                linear_sets,
                has_mut,
            ) {
                return false;
            }
            if !self.js_check_linear_tail(
                none_body,
                active,
                param_idx,
                tco_calls,
                forbidden,
                tail_pushes,
                linear_sets,
                has_mut,
            ) {
                return false;
            }
            *has_mut = true;
            linear_sets.push(set_call);
            return true;
        }
        let h = &self.mir.hir[node.index()];
        match h.kind {
            HirKind::Variable(_) => {
                if self.var_is_sym(node, active) {
                    return true;
                }
                self.js_subtree_readonly_for_sym(node, active, forbidden)
            }
            HirKind::Call if tco_calls.contains(&node) => {
                let args = children_with_role(self.mir, node, Role::Argument);
                for (ai, &anode) in args.iter().enumerate() {
                    if ai == param_idx {
                        if self.var_is_sym(anode, active) {
                            continue;
                        }
                        if let Some(("push", pargs)) = self.match_array_call_any(anode)
                            && pargs.len() == 2
                            && self.var_is_sym(pargs[0], active)
                            && self.js_subtree_readonly_for_sym(pargs[1], active, forbidden)
                        {
                            *has_mut = true;
                            continue;
                        }
                        if !self.js_subtree_readonly_for_sym(anode, active, forbidden) {
                            return false;
                        }
                    } else if !self.js_subtree_readonly_for_sym(anode, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            HirKind::Call => {
                if let Some(("push", pargs)) = self.match_array_call_any(node)
                    && pargs.len() == 2
                    && self.var_is_sym(pargs[0], active)
                {
                    if self.js_subtree_readonly_for_sym(pargs[1], active, forbidden) {
                        *has_mut = true;
                        tail_pushes.push(node);
                        return true;
                    }
                    return false;
                }
                self.js_subtree_readonly_for_sym(node, active, forbidden)
            }
            HirKind::Block => {
                for e in &h.children {
                    if e.role == Role::Result {
                        if !self.js_check_linear_tail(
                            e.node, active, param_idx, tco_calls, forbidden, tail_pushes,
                            linear_sets, has_mut,
                        ) {
                            return false;
                        }
                    } else if !self.js_subtree_readonly_for_sym(e.node, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            HirKind::If | HirKind::IfLet => {
                for e in &h.children {
                    if matches!(e.role, Role::Then | Role::Else) {
                        if !self.js_check_linear_tail(
                            e.node, active, param_idx, tco_calls, forbidden, tail_pushes,
                            linear_sets, has_mut,
                        ) {
                            return false;
                        }
                    } else if !self.js_subtree_readonly_for_sym(e.node, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            HirKind::LetElse => {
                for e in &h.children {
                    if matches!(e.role, Role::Body | Role::Else) {
                        if !self.js_check_linear_tail(
                            e.node, active, param_idx, tco_calls, forbidden, tail_pushes,
                            linear_sets, has_mut,
                        ) {
                            return false;
                        }
                    } else if !self.js_subtree_readonly_for_sym(e.node, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            HirKind::TypeAscription => {
                for e in &h.children {
                    if e.role == Role::Value {
                        if !self.js_check_linear_tail(
                            e.node, active, param_idx, tco_calls, forbidden, tail_pushes,
                            linear_sets, has_mut,
                        ) {
                            return false;
                        }
                    } else if !self.js_subtree_readonly_for_sym(e.node, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            HirKind::Match => {
                for e in &h.children {
                    if e.role == Role::Arm {
                        for ae in &self.mir.hir[e.node.index()].children {
                            if ae.role == Role::Value {
                                if !self.js_check_linear_tail(
                                    ae.node, active, param_idx, tco_calls, forbidden,
                                    tail_pushes, linear_sets, has_mut,
                                ) {
                                    return false;
                                }
                            } else if !self.js_subtree_readonly_for_sym(
                                ae.node, active, forbidden,
                            ) {
                                return false;
                            }
                        }
                    } else if !self.js_subtree_readonly_for_sym(e.node, active, forbidden) {
                        return false;
                    }
                }
                true
            }
            _ => self.js_subtree_readonly_for_sym(node, active, forbidden),
        }
    }

    /// Checks if `sym` (an `Array` param of a self-TCO loop) is used linearly so we can
    /// clone it once on entry and mutate via `.push(...)` / in-place `set(...)`.
    /// Returns `Some((tail_push_nodes, linear_set_nodes))` if eligible.
    fn analyze_linear_tco_array_param(
        &self,
        body: HirId,
        sym: SymbolId,
        param_idx: usize,
        tco_calls: &BTreeSet<HirId>,
    ) -> Option<(Vec<HirId>, Vec<HirId>)> {
        let mut tail_pushes = Vec::new();
        let mut linear_sets = Vec::new();
        let mut has_mut = false;
        let forbidden = BTreeSet::new();
        let ok = self.js_check_linear_tail(
            body,
            sym,
            param_idx,
            tco_calls,
            &forbidden,
            &mut tail_pushes,
            &mut linear_sets,
            &mut has_mut,
        );
        (ok && has_mut).then_some((tail_pushes, linear_sets))
    }

    fn analyze_linear_fold_array_acc(
        &self,
        body: HirId,
        acc_sym: SymbolId,
    ) -> Option<Vec<HirId>> {
        // Same linear check as TCO param, with no TCO calls.
        let empty = BTreeSet::new();
        let mut stack = vec![body];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Return => return None,
                HirKind::Closure => continue,
                HirKind::Binding { .. } => {
                    if let Some(s) = self.mir.hir_symbols[cur.index()]
                        && !self.mir.symbol_generics[s.index()].is_empty()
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
        let (tail_pushes, linear_sets) =
            self.analyze_linear_tco_array_param(body, acc_sym, usize::MAX, &empty)?;
        linear_sets.is_empty().then_some(tail_pushes)
    }

    fn js_has_construction_checks(&self, owner: TypeId) -> bool {
        self.plan
            .checks
            .keys()
            .any(|&idx| self.mir.construction_checks[idx].owner == owner)
    }

    fn js_param_captured(&self, body: HirId, sym: SymbolId) -> bool {
        let mut stack = vec![body];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            if matches!(h.kind, HirKind::Closure) {
                let mut inner = vec![cur];
                while let Some(ic) = inner.pop() {
                    if self.var_is_sym(ic, sym) {
                        return true;
                    }
                    for e in &self.mir.hir[ic.index()].children {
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

    fn js_plain_dict_fields(&self, node: HirId) -> Option<Vec<(String, HirId)>> {
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Dict) {
            return None;
        }
        let mut out = Vec::new();
        for e in &self.mir.hir[node.index()].children {
            if e.role != Role::Field {
                continue;
            }
            let name_node = child(self.mir, e.node, Role::Name).ok()?;
            let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                return None;
            };
            let val_node = child(self.mir, e.node, Role::Value).ok()?;
            out.push((name.clone(), val_node));
        }
        Some(out)
    }

    fn js_plain_tuple_items(&self, node: HirId) -> Option<Vec<HirId>> {
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Tuple) {
            return None;
        }
        let mut out = Vec::new();
        for e in &self.mir.hir[node.index()].children {
            if e.role == Role::Item {
                if matches!(self.mir.hir[e.node.index()].kind, HirKind::Spread) {
                    return None;
                }
                out.push(e.node);
            }
        }
        Some(out)
    }

    fn js_param_updated_in_tco(&self, tco_calls: &BTreeSet<HirId>, param_idx: usize) -> bool {
        for &cn in tco_calls {
            let args = children_with_role(self.mir, cn, Role::Argument);
            let Some(&arg) = args.get(param_idx) else {
                continue;
            };
            if matches!(
                self.mir.hir[arg.index()].kind,
                HirKind::Binary(B::StructUpdate) | HirKind::Dict | HirKind::Tuple
            ) {
                return true;
            }
        }
        false
    }

    fn js_sroa_eligible(&self, ty: TypeId) -> Option<(JsSroaKind, Vec<String>)> {
        if self.js_has_construction_checks(ty) {
            return None;
        }
        let info = self.layout.info(ty);
        let n = info.field_types.len();
        if n == 0 || n > 12 {
            return None;
        }
        match info.kind {
            JsTypeKind::Record if info.field_names.len() == n => {
                Some((JsSroaKind::Record, info.field_names.clone()))
            }
            JsTypeKind::Tuple => {
                Some((JsSroaKind::Tuple, (0..n).map(|i| i.to_string()).collect()))
            }
            _ => None,
        }
    }

    fn emit_materialize_sroa(&mut self, sp: &JsSroaParam) -> String {
        let out = self.fresh("sroa");
        match sp.kind {
            JsSroaKind::Tuple => {
                let items: Vec<&str> = sp.fields.iter().map(|(_, v)| v.as_str()).collect();
                self.push(format!("const {out} = [{}];", items.join(", ")));
            }
            JsSroaKind::Record => {
                let has_proto = sp.fields.iter().any(|(k, _)| k == "__proto__");
                if has_proto {
                    self.push(format!("const {out} = {{}};"));
                    for (k, v) in &sp.fields {
                        let lit = serde_json::to_string(k).unwrap();
                        self.push(format!(
                            "Object.defineProperty({out}, {lit}, {{ value: {v}, enumerable: true, configurable: true, writable: true }});"
                        ));
                    }
                } else {
                    let entries: Vec<String> = sp
                        .fields
                        .iter()
                        .map(|(k, v)| format!("{}: {v}", serde_json::to_string(k).unwrap()))
                        .collect();
                    self.push(format!("const {out} = {{ {} }};", entries.join(", ")));
                }
            }
        }
        out
    }

    fn emit_closure(&mut self, node: HirId) -> Result<String, String> {
        let fn_hint = self.pending_fn_name.take();
        let fn_target = self.pending_fn_target.take();
        let params = children_with_role(self.mir, node, Role::Parameter);
        let body = child(self.mir, node, Role::Body)?;

        let tco_calls = if let Some(target) = fn_target
            && let Ok(sig) = self.effective_ty(node)
            && let Some(&output) = self.mir.types[sig.index()].arguments.last()
        {
            self.collect_self_tail_calls(body, target, params.len(), output)?
        } else {
            BTreeSet::new()
        };

        let saved_stmts = std::mem::take(&mut self.stmts);
        let saved_bindings = self.bindings.clone();
        let saved_fn_name = self.pending_fn_name.take();
        let saved_fn_target = self.pending_fn_target.take();
        let saved_tco = self.tco_ctx.take();
        let saved_linear_pushes = std::mem::take(&mut self.linear_push_targets);
        let saved_linear_sets = std::mem::take(&mut self.linear_set_targets);

        let mut pnames = Vec::with_capacity(params.len());
        let mut param_syms = Vec::with_capacity(params.len());
        let mut param_tys = Vec::with_capacity(params.len());
        for &pnode in &params {
            let sym = self.mir.hir_symbols[pnode.index()]
                .ok_or("telora-js: closure parameter missing symbol")?;
            let pty = self.effective_ty(pnode)?;
            let pname = self.fresh("arg");
            param_syms.push(sym);
            param_tys.push(pty);
            pnames.push(pname);
        }

        let use_tco = !tco_calls.is_empty();
        let tco_lbl = if use_tco {
            let mut linear_arrays = BTreeMap::new();
            let mut sroa_params = BTreeMap::new();
            let mut sroa_by_idx = BTreeMap::new();
            for (i, (&sym, &pty)) in param_syms.iter().zip(param_tys.iter()).enumerate() {
                if self.mir.types[pty.index()].constructor == T::Array
                    && let Some((tail_pushes, linear_sets)) =
                        self.analyze_linear_tco_array_param(body, sym, i, &tco_calls)
                {
                    let la = self.fresh("la");
                    self.push(format!("let {la} = {}.slice();", pnames[i]));
                    for pn in tail_pushes {
                        self.linear_push_targets.insert(pn, la.clone());
                    }
                    for sn in linear_sets {
                        self.linear_set_targets.insert(sn);
                    }
                    linear_arrays.insert(i, (sym, la));
                } else if self.mir.value_adjustments[params[i].index()].is_none()
                    && !self.js_param_captured(body, sym)
                    && self.js_param_updated_in_tco(&tco_calls, i)
                    && let Some((kind, names)) = self.js_sroa_eligible(pty)
                {
                    let mut fields = Vec::with_capacity(names.len());
                    for (fi, fname) in names.into_iter().enumerate() {
                        let fvar = self.fresh("sf");
                        match kind {
                            JsSroaKind::Record => {
                                let lit = serde_json::to_string(&fname).unwrap();
                                self.push(format!("let {fvar} = {}[{lit}];", pnames[i]));
                            }
                            JsSroaKind::Tuple => {
                                self.push(format!("let {fvar} = {}[{fi}];", pnames[i]));
                            }
                        }
                        fields.push((fname, fvar));
                    }
                    sroa_params.insert(sym, JsSroaParam { kind, fields });
                    sroa_by_idx.insert(i, sym);
                }
            }
            let lbl = self.fresh("tco");
            self.push(format!("{lbl}: while (true) {{"));
            // Per-iteration immutable snapshot so nested closures capture the iteration's values.
            for (i, (sym, pname)) in param_syms.iter().zip(pnames.iter()).enumerate() {
                if let Some((_, la)) = linear_arrays.get(&i) {
                    self.bindings.insert(*sym, la.clone());
                } else if sroa_by_idx.contains_key(&i) {
                    // Accessed directly via `tco_ctx.sroa_params`.
                } else {
                    let snap = self.fresh("p");
                    self.push(format!("const {snap} = {pname};"));
                    self.bindings.insert(*sym, snap);
                }
            }
            self.tco_ctx = Some(TcoContext {
                label: lbl.clone(),
                param_vars: pnames.clone(),
                calls: tco_calls,
                linear_arrays,
                sroa_params,
                sroa_by_idx,
            });
            Some(lbl)
        } else {
            for (sym, pname) in param_syms.iter().zip(pnames.iter()) {
                self.bindings.insert(*sym, pname.clone());
            }
            None
        };

        let ret = self.emit_expr(body)?;
        self.push(format!("return {ret};"));
        if tco_lbl.is_some() {
            self.push("}".into());
        }
        let body_stmts = std::mem::replace(&mut self.stmts, saved_stmts);
        self.bindings = saved_bindings;
        self.pending_fn_name = saved_fn_name;
        self.pending_fn_target = saved_fn_target;
        self.tco_ctx = saved_tco;
        self.linear_push_targets = saved_linear_pushes;
        self.linear_set_targets = saved_linear_sets;

        let fn_var = self.fresh("fn");
        let params_str = pnames.join(", ");
        let header = match fn_hint.and_then(|n| sanitize_js_ident(&n)) {
            Some(js_name) => format!("const {fn_var} = function {js_name}({params_str}) {{"),
            None => format!("const {fn_var} = ({params_str}) => {{"),
        };
        self.push(header);
        push_indented(&mut self.stmts, body_stmts);
        self.stmts.push(EmittedLine {
            text: "};".into(),
            loc: None,
        });
        Ok(fn_var)
    }

    fn canonical_symbol(&self, mut sym: SymbolId) -> SymbolId {
        for _ in 0..self.mir.symbols.len() {
            match self.mir.symbols[sym.index()].resolution {
                ResolveState::Bound(next) if next != sym => sym = next,
                _ => break,
            }
        }
        sym
    }

    fn resolve_js_module_def(&self, callee: HirId) -> Option<(SymbolId, HirId)> {
        let mut target = callee;
        while matches!(self.mir.hir[target.index()].kind, HirKind::TypeApply) {
            target = child(self.mir, target, Role::Callee).ok()?;
        }
        let raw_sym = if let Some(inst) = self.key.reference(self.mir, target) {
            self.mir.generic_instances[inst.index()].symbol
        } else if matches!(
            self.mir.hir[target.index()].kind,
            HirKind::Variable(_) | HirKind::Field | HirKind::MethodTarget
        ) {
            symbol(self.mir, target).ok()?
        } else {
            return None;
        };
        let sym = self.canonical_symbol(raw_sym);
        let sdef = &self.mir.symbols[sym.index()];
        if sdef.module.is_none() {
            return None;
        }
        let decl = *sdef.declarations.last()?;
        Some((sym, decl))
    }

    fn js_type_allows_direct_json_encode(&self, ty: TypeId, visited: &mut BTreeSet<TypeId>) -> bool {
        if !visited.insert(ty) {
            return true;
        }
        if self.layout.is_value_type(ty) {
            return true;
        }
        if let T::Nominal(sym) = self.mir.types[ty.index()].constructor
            && self
                .mir
                .codec_attrs
                .get(&sym)
                .is_some_and(|a| a.encode_by_display)
        {
            return false;
        }
        let info = self.layout.info(ty);
        match info.kind {
            JsTypeKind::Int | JsTypeKind::Float | JsTypeKind::Bool | JsTypeKind::String => true,
            JsTypeKind::Unit
            | JsTypeKind::Bytes
            | JsTypeKind::Never
            | JsTypeKind::Function
            | JsTypeKind::Meta
            | JsTypeKind::Handle
            | JsTypeKind::CompileTime
            | JsTypeKind::Map => false,
            JsTypeKind::Newtype | JsTypeKind::Tuple | JsTypeKind::Record => info
                .field_types
                .iter()
                .all(|&ft| self.js_type_allows_direct_json_encode(ft, visited)),
            JsTypeKind::Array | JsTypeKind::Dict => info
                .elem
                .is_some_and(|e| self.js_type_allows_direct_json_encode(e, visited)),
            JsTypeKind::Option | JsTypeKind::Enum | JsTypeKind::Result | JsTypeKind::FoldControl => {
                info.variant_payloads
                    .iter()
                    .flatten()
                    .all(|&pt| self.js_type_allows_direct_json_encode(pt, visited))
            }
        }
    }

    fn js_has_custom_encode_impl(&self, ty: TypeId) -> bool {
        self.mir.evidence.iter().any(|ev| {
            if ev.subject != ty {
                return false;
            }
            let bound = &self.mir.types[ev.bound.index()];
            if bound.constructor != T::Meta || bound.arguments.len() != 1 {
                return false;
            }
            let raw = &self.mir.types[bound.arguments[0].index()];
            let T::Nominal(trait_sym) = raw.constructor else {
                return false;
            };
            let tdef = &self.mir.symbols[trait_sym.index()];
            let is_encode_trait = tdef.name == "Encode"
                && tdef.module.is_some_and(|m| {
                    self.mir.modules[m.index()]
                        .native
                        .as_ref()
                        .is_some_and(|n| n.id == 13)
                });
            if !is_encode_trait {
                return false;
            }
            ev.implementation.is_some_and(|imp| {
                !self.mir.symbols[imp.index()].module.is_some_and(|m| {
                    self.mir.modules[m.index()]
                        .native
                        .as_ref()
                        .is_some_and(|n| n.id == 13)
                })
            })
        })
    }

    fn try_emit_direct_json_encode(&mut self, node: HirId) -> Result<Option<String>, String> {
        let Ok(callee) = child(self.mir, node, Role::Callee) else {
            return Ok(None);
        };
        let Some((outer_sym, outer_decl)) = self.resolve_js_module_def(callee) else {
            return Ok(None);
        };
        let outer_def = &self.mir.symbols[outer_sym.index()];
        let outer_mod = outer_def
            .module
            .and_then(|m| self.mir.modules[m.index()].native.as_ref().map(|n| n.id));
        if outer_mod != Some(17) {
            return Ok(None);
        }
        let arg_nodes = children_with_role(self.mir, node, Role::Argument);
        let [arg] = arg_nodes.as_slice() else {
            return Ok(None);
        };

        let (val_arg, src_ty) = if outer_def.name == "encode" {
            let Ok(ty) = self.effective_ty(*arg) else {
                return Ok(None);
            };
            if self.js_has_custom_encode_impl(ty) {
                return Ok(None);
            }
            (*arg, ty)
        } else if crate::plan::native_identity(self.mir, outer_decl) == Some((17, "stringify"))
            && matches!(self.mir.hir[arg.index()].kind, HirKind::Call)
        {
            let Ok(inner_callee) = child(self.mir, *arg, Role::Callee) else {
                return Ok(None);
            };
            let Some((inner_sym, inner_decl)) = self.resolve_js_module_def(inner_callee) else {
                return Ok(None);
            };
            let inner_def = &self.mir.symbols[inner_sym.index()];
            let inner_mod = inner_def
                .module
                .and_then(|m| self.mir.modules[m.index()].native.as_ref().map(|n| n.id));
            if inner_mod != Some(13) {
                return Ok(None);
            }
            let inner_args = children_with_role(self.mir, *arg, Role::Argument);
            if crate::plan::native_identity(self.mir, inner_decl) == Some((13, "encode_with")) {
                let [_, val_arg] = inner_args.as_slice() else {
                    return Ok(None);
                };
                let Ok(ty) = self.effective_ty(*val_arg) else {
                    return Ok(None);
                };
                (*val_arg, ty)
            } else if inner_def.name == "encode" {
                let [val_arg] = inner_args.as_slice() else {
                    return Ok(None);
                };
                let Ok(ty) = self.effective_ty(*val_arg) else {
                    return Ok(None);
                };
                if self.js_has_custom_encode_impl(ty) {
                    return Ok(None);
                }
                (*val_arg, ty)
            } else {
                return Ok(None);
            }
        } else {
            return Ok(None);
        };

        if !self.js_type_allows_direct_json_encode(src_ty, &mut BTreeSet::new()) {
            return Ok(None);
        }
        let val_expr = self.emit_expr(val_arg)?;
        let enc_expr = self.emit_encode_to_json_expr(src_ty, &val_expr)?;
        let out = self.fresh("je");
        self.push(format!("const {out} = JSON.stringify({enc_expr});"));
        Ok(Some(out))
    }

    fn match_array_hof_call(&self, node: HirId) -> Option<(&'a str, Vec<HirId>)> {
        if let Some((name, args)) = self.match_array_native_call(node) {
            return Some((name, args));
        }
        if !matches!(self.mir.hir[node.index()].kind, HirKind::Call) {
            return None;
        }
        let mut target = child(self.mir, node, Role::Callee).ok()?;
        while matches!(self.mir.hir[target.index()].kind, HirKind::TypeApply) {
            target = child(self.mir, target, Role::Callee).ok()?;
        }
        if let Some(MemberSelection::InherentMethod { symbol: sym }) =
            self.mir.member_selections[target.index()]
        {
            let sdef = &self.mir.symbols[sym.index()];
            let is_std_array = sdef.module.is_some_and(|m| {
                self.mir.modules[m.index()]
                    .native
                    .as_ref()
                    .is_some_and(|n| n.id == 5)
            });
            let receiver = child(self.mir, target, Role::Receiver).ok()?;
            let recv_ty = self.effective_ty(receiver).ok()?;
            if is_std_array
                && self.mir.types[recv_ty.index()].constructor == T::Array
                && matches!(
                    sdef.name.as_str(),
                    "map" | "filter" | "fold" | "enumerate" | "any" | "all" | "find"
                )
            {
                let mut args = vec![receiver];
                args.extend(children_with_role(self.mir, node, Role::Argument));
                return Some((sdef.name.as_str(), args));
            }
        }
        None
    }

    fn extract_inlinable_js_closure(
        &self,
        clo_node: HirId,
        expected_params: usize,
    ) -> Option<(Vec<SymbolId>, HirId)> {
        if !matches!(self.mir.hir[clo_node.index()].kind, HirKind::Closure) {
            return None;
        }
        let params = children_with_role(self.mir, clo_node, Role::Parameter);
        if params.len() != expected_params {
            return None;
        }
        let mut syms = Vec::with_capacity(expected_params);
        for p in params {
            syms.push(self.mir.hir_symbols[p.index()]?);
        }
        let body = child(self.mir, clo_node, Role::Body).ok()?;
        let mut stack = vec![body];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Return => return None,
                HirKind::Closure => continue,
                HirKind::Binding { .. } => {
                    if let Some(s) = self.mir.hir_symbols[cur.index()]
                        && !self.mir.symbol_generics[s.index()].is_empty()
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
        Some((syms, body))
    }

    fn try_emit_fused_array_chain(&mut self, node: HirId) -> Result<Option<String>, String> {
        let Some((sink_name, sink_args)) = self.match_array_hof_call(node) else {
            return Ok(None);
        };
        if !matches!(sink_name, "map" | "filter" | "fold" | "any" | "all" | "find") {
            return Ok(None);
        }
        let sink_clo_idx = if sink_name == "fold" { 2 } else { 1 };
        let sink_arity = if sink_name == "fold" { 2 } else { 1 };
        if sink_args.len() != sink_clo_idx + 1 {
            return Ok(None);
        }
        let Some((sink_params, sink_body)) =
            self.extract_inlinable_js_closure(sink_args[sink_clo_idx], sink_arity)
        else {
            return Ok(None);
        };

        enum JsStage {
            Map { sym: SymbolId, body: HirId },
            Filter { sym: SymbolId, body: HirId },
        }
        enum JsSource {
            Init { n_expr: HirId, sym: SymbolId, body: HirId },
            Enumerate { xs_expr: HirId },
            Raw { xs_expr: HirId },
        }

        let mut cur = sink_args[0];
        let mut stages = Vec::new();
        for _ in 0..16 {
            let Some((nm, args)) = self.match_array_hof_call(cur) else {
                break;
            };
            match nm {
                "map" if args.len() == 2 => {
                    let Some((ps, b)) = self.extract_inlinable_js_closure(args[1], 1) else {
                        break;
                    };
                    stages.push(JsStage::Map { sym: ps[0], body: b });
                    cur = args[0];
                }
                "filter" if args.len() == 2 => {
                    let Some((ps, b)) = self.extract_inlinable_js_closure(args[1], 1) else {
                        break;
                    };
                    stages.push(JsStage::Filter { sym: ps[0], body: b });
                    cur = args[0];
                }
                _ => break,
            }
        }
        stages.reverse();

        let source = match self.match_array_hof_call(cur) {
            Some(("init", args)) if args.len() == 2 => {
                if let Some((ps, b)) = self.extract_inlinable_js_closure(args[1], 1) {
                    JsSource::Init {
                        n_expr: args[0],
                        sym: ps[0],
                        body: b,
                    }
                } else {
                    JsSource::Raw { xs_expr: cur }
                }
            }
            Some(("enumerate", args)) if args.len() == 1 => {
                JsSource::Enumerate { xs_expr: args[0] }
            }
            _ => JsSource::Raw { xs_expr: cur },
        };

        let should_fuse = !stages.is_empty()
            || matches!(source, JsSource::Init { .. } | JsSource::Enumerate { .. })
            || matches!(sink_name, "fold" | "any" | "all" | "find");
        if !should_fuse {
            return Ok(None);
        }

        // Emit source length / backing expression before loop.
        let (len_expr, src_arr_var) = match &source {
            JsSource::Init { n_expr, .. } => {
                let n = self.emit_expr(*n_expr)?;
                (n, None)
            }
            JsSource::Enumerate { xs_expr } | JsSource::Raw { xs_expr } => {
                let xs = self.emit_expr(*xs_expr)?;
                (format!("{xs}.length"), Some(xs))
            }
        };

        // Prepare sink output variable before loop.
        let fold_linear_pushes = if sink_name == "fold"
            && matches!(self.mir.hir[sink_args[1].index()].kind, HirKind::Array)
            && self
                .effective_ty(node)
                .ok()
                .is_some_and(|t| self.mir.types[t.index()].constructor == T::Array)
        {
            self.analyze_linear_fold_array_acc(sink_body, sink_params[0])
        } else {
            None
        };

        let out_var = match sink_name {
            "map" | "filter" => {
                let v = self.fresh("fc");
                self.push(format!("const {v} = [];"));
                v
            }
            "fold" => {
                let init = self.emit_expr(sink_args[1])?;
                let v = self.fresh("fa");
                if fold_linear_pushes.is_some() {
                    self.push(format!("const {v} = {init}.slice();"));
                } else {
                    self.push(format!("let {v} = {init};"));
                }
                v
            }
            "any" => {
                let v = self.fresh("fy");
                self.push(format!("let {v} = false;"));
                v
            }
            "all" => {
                let v = self.fresh("fl");
                self.push(format!("let {v} = true;"));
                v
            }
            "find" => {
                let v = self.fresh("ff");
                self.push(format!("let {v} = {{ tag: \"None\" }};"));
                v
            }
            _ => unreachable!(),
        };

        let lbl = self.fresh("fcl");
        let idx_var = self.fresh("fi");
        let saved_stmts = std::mem::take(&mut self.stmts);
        let saved_bindings = self.bindings.clone();

        // Source element inside loop
        let mut cur_val = match &source {
            JsSource::Init { sym, body, .. } => {
                self.bindings.insert(*sym, idx_var.clone());
                let v = self.emit_expr(*body)?;
                v
            }
            JsSource::Enumerate { .. } => {
                let xs = src_arr_var.as_ref().unwrap();
                let pv = self.fresh("fp");
                self.push(format!("const {pv} = [{idx_var}, {xs}[{idx_var}]];"));
                pv
            }
            JsSource::Raw { .. } => {
                let xs = src_arr_var.as_ref().unwrap();
                let ev = self.fresh("fx");
                self.push(format!("const {ev} = {xs}[{idx_var}];"));
                ev
            }
        };

        // Intermediate stages
        for st in &stages {
            match st {
                JsStage::Map { sym, body } => {
                    self.bindings.insert(*sym, cur_val);
                    cur_val = self.emit_expr(*body)?;
                }
                JsStage::Filter { sym, body } => {
                    self.bindings.insert(*sym, cur_val.clone());
                    let keep = self.emit_expr(*body)?;
                    self.push(format!("if (!({keep})) continue {lbl};"));
                }
            }
        }

        // Sink
        match sink_name {
            "map" => {
                self.bindings.insert(sink_params[0], cur_val);
                let mv = self.emit_expr(sink_body)?;
                self.push(format!("{out_var}.push({mv});"));
            }
            "filter" => {
                self.bindings.insert(sink_params[0], cur_val.clone());
                let keep = self.emit_expr(sink_body)?;
                self.push(format!("if ({keep}) {out_var}.push({cur_val});"));
            }
            "fold" => {
                self.bindings.insert(sink_params[0], out_var.clone());
                self.bindings.insert(sink_params[1], cur_val);
                if let Some(ref pushes) = fold_linear_pushes {
                    let mut saved_tp = Vec::with_capacity(pushes.len());
                    for &pn in pushes {
                        saved_tp.push((pn, self.linear_push_targets.insert(pn, out_var.clone())));
                    }
                    let res = self.emit_expr(sink_body);
                    for (pn, prev) in saved_tp {
                        match prev {
                            Some(v) => {
                                self.linear_push_targets.insert(pn, v);
                            }
                            None => {
                                self.linear_push_targets.remove(&pn);
                            }
                        }
                    }
                    let _ = res?;
                } else {
                    let next = self.emit_expr(sink_body)?;
                    self.push(format!("{out_var} = {next};"));
                }
            }
            "any" => {
                self.bindings.insert(sink_params[0], cur_val);
                let pred = self.emit_expr(sink_body)?;
                self.push(format!("if ({pred}) {{ {out_var} = true; break {lbl}; }}"));
            }
            "all" => {
                self.bindings.insert(sink_params[0], cur_val);
                let pred = self.emit_expr(sink_body)?;
                self.push(format!("if (!({pred})) {{ {out_var} = false; break {lbl}; }}"));
            }
            "find" => {
                self.bindings.insert(sink_params[0], cur_val.clone());
                let pred = self.emit_expr(sink_body)?;
                self.push(format!(
                    "if ({pred}) {{ {out_var} = {{ tag: \"Some\", value: {cur_val} }}; break {lbl}; }}"
                ));
            }
            _ => unreachable!(),
        }

        let loop_stmts = std::mem::replace(&mut self.stmts, saved_stmts);
        self.bindings = saved_bindings;
        self.push(format!(
            "{lbl}: for (let {idx_var} = 0; {idx_var} < {len_expr}; {idx_var}++) {{"
        ));
        push_indented(&mut self.stmts, loop_stmts);
        self.push("}".into());
        Ok(Some(out_var))
    }

    fn emit_call(&mut self, node: HirId) -> Result<String, String> {
        // Linear tail `array::push(acc, elem)` inside TCO loop or inline `fold`.
        if let Some(target_arr) = self.linear_push_targets.get(&node).cloned() {
            let Some((_, args)) = self.match_array_call_any(node) else {
                return Err("telora-js: expected linear array::push call".into());
            };
            let elem = self.emit_expr(args[1])?;
            self.push(format!("{target_arr}.push({elem});"));
            return Ok(target_arr);
        }
        // Linear `array::set(xs, i, v)` inside TCO loop (mutates unique cloned backing array).
        if self.linear_set_targets.contains(&node) {
            let Some(("set", args)) = self.match_array_call_any(node) else {
                return Err("telora-js: expected linear array::set call".into());
            };
            let sa = self.emit_expr(args[0])?;
            let si = self.emit_expr(args[1])?;
            let sv = self.emit_expr(args[2])?;
            let out = self.fresh("lset");
            self.push(format!(
                "const {out} = (Number.isSafeInteger({si}) && {si} >= 0 && {si} < {sa}.length) ? (({sa}[{si}] = {sv}), {{ tag: \"Some\", value: {sa} }}) : {{ tag: \"None\" }};"
            ));
            return Ok(out);
        }
        if let Some((label, param_vars, linear_arrays, sroa_params, sroa_by_idx)) = self
            .tco_ctx
            .as_ref()
            .filter(|ctx| ctx.calls.contains(&node))
            .map(|ctx| {
                (
                    ctx.label.clone(),
                    ctx.param_vars.clone(),
                    ctx.linear_arrays.clone(),
                    ctx.sroa_params.clone(),
                    ctx.sroa_by_idx.clone(),
                )
            })
        {
            let arg_nodes = children_with_role(self.mir, node, Role::Argument);
            enum TcoAction {
                Assign(String, String),
                Push(String, String),
                Noop,
            }
            let mut actions = Vec::with_capacity(arg_nodes.len());
            for (i, &anode) in arg_nodes.iter().enumerate() {
                if let Some((sym, la)) = linear_arrays.get(&i) {
                    if self.var_is_sym(anode, *sym) {
                        actions.push(TcoAction::Noop);
                        continue;
                    }
                    if let Some(("push", push_args)) = self.match_array_call_any(anode)
                        && push_args.len() == 2
                        && self.var_is_sym(push_args[0], *sym)
                    {
                        let elem = self.emit_expr(push_args[1])?;
                        let ta = self.fresh("ta");
                        self.push(format!("const {ta} = {elem};"));
                        actions.push(TcoAction::Push(la.clone(), ta));
                        continue;
                    }
                    let val = self.emit_expr(anode)?;
                    let ta = self.fresh("ta");
                    self.push(format!("const {ta} = {val};"));
                    actions.push(TcoAction::Assign(la.clone(), ta));
                } else if let Some(sym) = sroa_by_idx.get(&i)
                    && let Some(sp) = sroa_params.get(sym)
                {
                    if sp.kind == JsSroaKind::Record
                        && matches!(
                            self.mir.hir[anode.index()].kind,
                            HirKind::Binary(B::StructUpdate)
                        )
                        && let (Ok(left), Ok(right)) = (
                            child(self.mir, anode, Role::Left),
                            child(self.mir, anode, Role::Right),
                        )
                        && self.var_is_sym(left, *sym)
                        && self.mir.value_adjustments[anode.index()].is_none()
                        && let Some(patches) = self.js_plain_dict_fields(right)
                    {
                        for (fname, fexpr) in patches {
                            let Some((_, fvar)) = sp.fields.iter().find(|(k, _)| k == &fname)
                            else {
                                return Err("telora-js: SROA patch field missing".into());
                            };
                            let val = self.emit_expr(fexpr)?;
                            let ta = self.fresh("ta");
                            self.push(format!("const {ta} = {val};"));
                            actions.push(TcoAction::Assign(fvar.clone(), ta));
                        }
                        continue;
                    }
                    if sp.kind == JsSroaKind::Record
                        && self.mir.value_adjustments[anode.index()].is_none()
                        && let Some(dict_fields) = self.js_plain_dict_fields(anode)
                        && dict_fields.len() == sp.fields.len()
                    {
                        for (fname, fexpr) in dict_fields {
                            let Some((_, fvar)) = sp.fields.iter().find(|(k, _)| k == &fname)
                            else {
                                return Err("telora-js: SROA literal field missing".into());
                            };
                            let val = self.emit_expr(fexpr)?;
                            let ta = self.fresh("ta");
                            self.push(format!("const {ta} = {val};"));
                            actions.push(TcoAction::Assign(fvar.clone(), ta));
                        }
                        continue;
                    }
                    if sp.kind == JsSroaKind::Tuple
                        && self.mir.value_adjustments[anode.index()].is_none()
                        && let Some(items) = self.js_plain_tuple_items(anode)
                        && items.len() == sp.fields.len()
                    {
                        for ((_, fvar), fexpr) in sp.fields.iter().zip(items) {
                            let val = self.emit_expr(fexpr)?;
                            let ta = self.fresh("ta");
                            self.push(format!("const {ta} = {val};"));
                            actions.push(TcoAction::Assign(fvar.clone(), ta));
                        }
                        continue;
                    }
                    let val = self.emit_expr(anode)?;
                    let ta = self.fresh("ta");
                    self.push(format!("const {ta} = {val};"));
                    for (fi, (fname, fvar)) in sp.fields.iter().enumerate() {
                        let rhs = match sp.kind {
                            JsSroaKind::Record => {
                                format!("{ta}[{}]", serde_json::to_string(fname).unwrap())
                            }
                            JsSroaKind::Tuple => format!("{ta}[{fi}]"),
                        };
                        actions.push(TcoAction::Assign(fvar.clone(), rhs));
                    }
                } else {
                    let val = self.emit_expr(anode)?;
                    let ta = self.fresh("ta");
                    self.push(format!("const {ta} = {val};"));
                    actions.push(TcoAction::Assign(param_vars[i].clone(), ta));
                }
            }
            for act in actions {
                match act {
                    TcoAction::Assign(dst, src) => self.push(format!("{dst} = {src};")),
                    TcoAction::Push(la, elem) => self.push(format!("{la}.push({elem});")),
                    TcoAction::Noop => {}
                }
            }
            self.push(format!("continue {label};"));
            return Ok("undefined".into());
        }
        // Automatic array chain fusion (Deforestation) & inline linear `fold` push.
        if let Some(fused) = self.try_emit_fused_array_chain(node)? {
            return Ok(fused);
        }
        let callee_node = child(self.mir, node, Role::Callee)?;
        let mut target = callee_node;
        while matches!(self.mir.hir[target.index()].kind, HirKind::TypeApply) {
            target = child(self.mir, target, Role::Callee)?;
        }
        if matches!(
            self.mir.member_selections[target.index()],
            Some(MemberSelection::InherentMethod { .. } | MemberSelection::TraitMethod { .. })
        ) {
            let receiver_node = child(self.mir, target, Role::Receiver)?;
            let callee = self.emit_expr(callee_node)?;
            let receiver = self.emit_expr(receiver_node)?;
            let arg_nodes = children_with_role(self.mir, node, Role::Argument);
            let mut args = Vec::with_capacity(arg_nodes.len() + 1);
            args.push(receiver);
            for anode in arg_nodes {
                args.push(self.emit_expr(anode)?);
            }
            let out = self.fresh("res");
            self.push(format!("const {out} = ({callee})({});", args.join(", ")));
            return Ok(out);
        }
        if let Some(fused) = self.try_emit_direct_json_encode(node)? {
            return Ok(fused);
        }
        let callee = self.emit_expr(callee_node)?;
        let arg_nodes = children_with_role(self.mir, node, Role::Argument);
        let mut args = Vec::with_capacity(arg_nodes.len());
        for anode in arg_nodes {
            args.push(self.emit_expr(anode)?);
        }
        let out = self.fresh("res");
        self.push(format!("const {out} = ({callee})({});", args.join(", ")));
        Ok(out)
    }

    fn emit_abi_import_fn(&mut self, node: HirId) -> Result<String, String> {
        let spec = crate::plan::abi_import_spec(self.mir, node)
            .ok_or("telora-js: missing abi_import spec")?;
        let op_lit = serde_json::to_string(&spec.op_name).unwrap();
        let fn_ty = self.ty(node)?;
        let (ret_ty, param_tys) = {
            let (&r, ps) = self.mir.types[fn_ty.index()]
                .arguments
                .split_last()
                .ok_or("telora-js: abi_import binding lacks Function type")?;
            (r, ps.to_vec())
        };
        let params: Vec<String> = (0..param_tys.len()).map(|i| format!("_p{i}")).collect();
        let saved = std::mem::take(&mut self.stmts);
        let mut encoded_args = Vec::with_capacity(param_tys.len());
        for (i, &param_ty) in param_tys.iter().enumerate() {
            if self.layout.info(param_ty).kind == JsTypeKind::Unit {
                encoded_args.push("[]".to_owned());
            } else {
                encoded_args.push(self.emit_encode_to_json_expr(param_ty, &params[i])?);
            }
        }
        let raw = self.fresh("raw");
        self.push(format!(
            "const {raw} = __sdkCall({op_lit}, null, [{}]);",
            encoded_args.join(", ")
        ));
        if self.layout.is_value_type(ret_ty) {
            self.push(format!("return __jsonToValue({raw});"));
        } else {
            let dec = self.emit_decode_from_json_expr(ret_ty, &raw, "\"$\"")?;
            let dr = self.fresh("dr");
            self.push(format!(
                "const {dr} = {dec}; if (!{dr}.ok) __fail({dr}.error); return {dr}.value;"
            ));
        }
        let body_stmts = std::mem::replace(&mut self.stmts, saved);
        let body = body_stmts
            .into_iter()
            .map(|l| format!("  {}", l.text))
            .collect::<Vec<_>>()
            .join("\n");
        let fn_var = self.fresh("abi");
        self.push(format!(
            "const {fn_var} = ({}) => {{\n{body}\n}};",
            params.join(", ")
        ));
        Ok(fn_var)
    }

    fn emit_staged_call(&mut self, node: HirId) -> Result<String, String> {
        let record = self
            .mir
            .staged_calls
            .get(&node)
            .ok_or("telora-js: missing staged call record")?
            .clone();
        let arg_nodes = children_with_role(self.mir, node, Role::Argument);
        if arg_nodes.len() != record.arg_types.len() {
            return Err("telora-js: staged call argument count mismatch".into());
        }

        let plan_lit = serde_json::to_string(&record.plan)
            .map_err(|e| format!("telora-js: staged plan serialize: {e}"))?;
        let out = self.fresh("staged");

        match &record.runtime_target {
            StagedRuntimeTarget::External(op_name) => {
                let mut encoded_args = Vec::with_capacity(arg_nodes.len());
                for (i, &anode) in arg_nodes.iter().enumerate() {
                    if record.arg_is_type[i] {
                        encoded_args.push("null".into());
                    } else {
                        let v = self.emit_expr(anode)?;
                        encoded_args.push(self.emit_encode_to_json_expr(record.arg_types[i], &v)?);
                    }
                }
                let op_lit = serde_json::to_string(op_name).unwrap();
                let raw = self.fresh("raw");
                self.push(format!(
                    "const {raw} = __sdkCall({op_lit}, {plan_lit}, [{}]);",
                    encoded_args.join(", ")
                ));
                if self.layout.is_value_type(record.result_type) {
                    self.push(format!("const {out} = __jsonToValue({raw});"));
                } else {
                    let dec = self.emit_decode_from_json_expr(record.result_type, &raw, "\"$\"")?;
                    let dr = self.fresh("dr");
                    self.push(format!(
                        "const {dr} = {dec}; if (!{dr}.ok) __fail({dr}.error); const {out} = {dr}.value;"
                    ));
                }
            }
            StagedRuntimeTarget::Local(rt_sym) => {
                let mut val_args = Vec::with_capacity(arg_nodes.len());
                for (i, &anode) in arg_nodes.iter().enumerate() {
                    if record.arg_is_type[i] {
                        val_args.push("{ tag: \"None\" }".into());
                    } else {
                        let v = self.emit_expr(anode)?;
                        if record.arg_types[i] == record.value_type {
                            val_args.push(v);
                        } else {
                            let j = self.emit_encode_to_json_expr(record.arg_types[i], &v)?;
                            val_args.push(format!("__jsonToValue({j})"));
                        }
                    }
                }
                let rt_key = *self
                    .plan
                    .globals
                    .get(rt_sym)
                    .ok_or("telora-js: staged_fn runtime function not in sealed plan")?;
                let rt_demand = self.demand_name(rt_key, &format!("rt{}", rt_sym.index()))?;
                let raw_val = self.fresh("rv");
                self.push(format!(
                    "const {raw_val} = ({rt_demand}())(__jsonToValue({plan_lit}), [{}]);",
                    val_args.join(", ")
                ));
                if record.result_type == record.value_type {
                    self.push(format!("const {out} = {raw_val};"));
                } else {
                    let dec = self.emit_decode_from_json_expr(
                        record.result_type,
                        &format!("__valueToJson({raw_val})"),
                        "\"$\"",
                    )?;
                    let dr = self.fresh("dr");
                    self.push(format!(
                        "const {dr} = {dec}; if (!{dr}.ok) __fail({dr}.error); const {out} = {dr}.value;"
                    ));
                }
            }
        }
        Ok(out)
    }

    fn emit_if(&mut self, node: HirId) -> Result<String, String> {
        let cond = self.emit_expr(child(self.mir, node, Role::Condition)?)?;
        let out = self.fresh("if");
        self.push(format!("let {out}; if ({cond}) {{"));
        let then_v = self.emit_expr(child(self.mir, node, Role::Then)?)?;
        self.push(format!("{out} = {then_v}; }} else {{"));
        let else_v = self.emit_expr(child(self.mir, node, Role::Else)?)?;
        self.push(format!("{out} = {else_v}; }}"));
        Ok(out)
    }

    fn emit_raise(&mut self, node: HirId, action: BlameAction) -> Result<String, String> {
        let msg_node = child(self.mir, node, Role::Value)?;
        let msg_ty = self.ty(msg_node)?;
        let is_blame_obj = self.mir.types[msg_ty.index()].constructor
            == T::Native(telora_core::mir::NativeTypeId::BLAME_ERROR);
        let msg = self.emit_expr(msg_node)?;
        let site_loc = self.intern_node_loc(node);
        let subj_nodes = children_with_role(self.mir, node, Role::Subject);
        let mut subj_exprs = Vec::with_capacity(subj_nodes.len());
        for s_node in subj_nodes {
            let sv = self.emit_expr(s_node)?;
            let sl = self.intern_node_loc(s_node);
            subj_exprs.push(format!("__subjLoc({sv}, {sl})"));
        }
        let extra = format!("[{}]", subj_exprs.join(", "));
        let out = self.fresh("blame");
        match action {
            BlameAction::Build => {
                self.push(format!("const {out} = __blame({msg}, {site_loc}, {extra});"));
            }
            BlameAction::Warn => {
                if is_blame_obj {
                    self.push(format!("const {out} = __warnBlame({msg}, {site_loc});"));
                } else {
                    self.push(format!("const {out} = __warn({msg}, {site_loc}, {extra});"));
                }
            }
            BlameAction::Fail | BlameAction::Raise => {
                if is_blame_obj {
                    self.push(format!(
                        "__failBlame({msg}, {site_loc});\nconst {out} = undefined;"
                    ));
                } else {
                    self.push(format!(
                        "__fail({msg}, {site_loc}, {extra});\nconst {out} = undefined;"
                    ));
                }
            }
        }
        Ok(out)
    }
}
