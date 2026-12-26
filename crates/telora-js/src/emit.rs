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

#[derive(Clone)]
pub struct TcoContext {
    pub label: String,
    pub param_vars: Vec<String>,
    pub calls: BTreeSet<HirId>,
    pub linear_arrays: BTreeMap<usize, (SymbolId, String)>,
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
    pub fn new(mir: &'a Mir, plan: &'a JsPlan, layout: &'a JsTypeRegistry) -> Self {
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
        }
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
            self.push(format!(
                "const {cr} = ({demand}())({val_expr});\n\
                 if ({cr}.tag === \"Err\") __fail(String({cr}.value?.__blame ?? {cr}.value));"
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
                        self.push(format!(
                            "const {fn_var} = (_p) => {{ {check_body} return {{ tag: {vlit}, value: _p }}; }};"
                        ));
                        return Ok(fn_var);
                    }
                    let eff = self.effective_ty(node)?;
                    let vname = self.layout.info(eff).variant_names[index as usize].clone();
                    let vlit = serde_json::to_string(&vname).unwrap();
                    self.emit_construction_check(eff, PropertySite::Variant(index), "null")?;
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
                let elems: Vec<_> = b.iter().map(|x| x.to_string()).collect();
                Ok(format!("Uint8Array.from([{}])", elems.join(",")))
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
                        let p = format!("__dictNew([{}])", pairs.join(", "));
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
                let p = format!("__dictNew([{}])", pairs.join(", "));
                acc = Some(match acc {
                    Some(prev) => format!("__dictMerge({prev}, {p})"),
                    None => p,
                });
            }
            self.push(format!("const {out} = {};", acc.unwrap()));
            return Ok(out);
        }

        let out = self.fresh("rec");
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
        if self.mir.value_adjustments[node.index()].is_none() {
            self.emit_construction_check(ty, PropertySite::Type, &out)?;
        }
        Ok(out)
    }

    fn emit_struct_update(&mut self, node: HirId) -> Result<String, String> {
        let left = self.emit_expr(child(self.mir, node, Role::Left)?)?;
        let right = self.emit_expr(child(self.mir, node, Role::Right)?)?;
        let out = self.fresh("upd");
        self.push(format!("const {out} = {{ ...{left}, ...{right} }};"));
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
            (T::Int, U::Negate) => self.push(format!("const {out} = __int(-({val}));")),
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
                let expr = match op {
                    B::Add => format!("__int({left} + {right})"),
                    B::Subtract => format!("__int({left} - {right})"),
                    B::Multiply => format!("__int({left} * {right})"),
                    B::Divide => format!("__idiv({left}, {right})"),
                    B::Remainder => format!("__irem({left}, {right})"),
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
                let expr = match op {
                    B::Add => format!("__float({left} + {right})"),
                    B::Subtract => format!("__float({left} - {right})"),
                    B::Multiply => format!("__float({left} * {right})"),
                    B::Divide => format!("__float({left} / {right})"),
                    B::Remainder => format!("__float({left} % {right})"),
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
        let recv = self.emit_expr(recv_node)?;
        let name_node = child(self.mir, node, Role::Name)?;
        let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
            return Err("telora-js: missing field name".into());
        };
        let nlit = serde_json::to_string(name).unwrap();
        let out = self.fresh("fld");
        if self.mir.types[recv_ty.index()].constructor == T::Dict {
            self.push(format!("const {out} = __dictLookup({recv}, {nlit});"));
        } else {
            self.push(format!("const {out} = {recv}[{nlit}];"));
        }
        Ok(out)
    }

    fn emit_tuple_projection(&mut self, node: HirId, idx: usize) -> Result<String, String> {
        let recv_node = child(self.mir, node, Role::Receiver)?;
        let recv_ty = self.effective_ty(recv_node)?;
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
        match self.layout.info(recv_ty).kind {
            JsTypeKind::Dict => self.push(format!("const {out} = __dictLookup({recv}, {idx});")),
            JsTypeKind::Map => {
                self.needs_map = true;
                self.push(format!("const {out} = __mapLookup({recv}, {idx});"));
            }
            JsTypeKind::Array => self.push(format!("const {out} = __idx({recv}, {idx});")),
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

    fn subtree_has_no_non_readonly_use(&self, root: HirId, sym: SymbolId) -> bool {
        let mut stack = vec![root];
        while let Some(cur) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Closure => {
                    let mut inner = vec![cur];
                    while let Some(ic) = inner.pop() {
                        if self.var_is_sym(ic, sym) {
                            return false;
                        }
                        for e in &self.mir.hir[ic.index()].children {
                            inner.push(e.node);
                        }
                    }
                    continue;
                }
                HirKind::Call => {
                    if let Some((name, args)) = self.match_array_native_call(cur)
                        && matches!(name, "length" | "get")
                        && !args.is_empty()
                        && self.var_is_sym(args[0], sym)
                    {
                        for &a in &args[1..] {
                            stack.push(a);
                        }
                        continue;
                    }
                }
                HirKind::Index => {
                    if let Ok(recv) = child(self.mir, cur, Role::Receiver)
                        && self.var_is_sym(recv, sym)
                    {
                        if let Ok(idx) = child(self.mir, cur, Role::Index) {
                            stack.push(idx);
                        }
                        continue;
                    }
                }
                HirKind::Variable(_) => {
                    if self.var_is_sym(cur, sym) {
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

    /// Checks if `sym` (an `Array` param of a self-TCO loop) is used linearly so we can
    /// clone it once on entry and mutate via `.push(...)` in-place.
    /// Returns `Some(tail_push_nodes)` if eligible.
    fn analyze_linear_tco_array_param(
        &self,
        body: HirId,
        sym: SymbolId,
        param_idx: usize,
        tco_calls: &BTreeSet<HirId>,
    ) -> Option<Vec<HirId>> {
        let mut tail_pushes = Vec::new();
        let mut stack: Vec<(HirId, bool)> = vec![(body, true)];
        let mut has_push = false;
        while let Some((cur, is_tail)) = stack.pop() {
            let h = &self.mir.hir[cur.index()];
            match h.kind {
                HirKind::Closure => {
                    let mut inner = vec![cur];
                    while let Some(ic) = inner.pop() {
                        if self.var_is_sym(ic, sym) {
                            return None;
                        }
                        for e in &self.mir.hir[ic.index()].children {
                            inner.push(e.node);
                        }
                    }
                    continue;
                }
                HirKind::Call if tco_calls.contains(&cur) => {
                    let args = children_with_role(self.mir, cur, Role::Argument);
                    for (ai, &anode) in args.iter().enumerate() {
                        if ai == param_idx {
                            if self.var_is_sym(anode, sym) {
                                continue;
                            }
                            if let Some(("push", push_args)) = self.match_array_native_call(anode)
                                && push_args.len() == 2
                                && self.var_is_sym(push_args[0], sym)
                                && self.subtree_has_no_non_readonly_use(push_args[1], sym)
                            {
                                has_push = true;
                                stack.push((push_args[1], false));
                                continue;
                            }
                            if !self.subtree_has_no_non_readonly_use(anode, sym) {
                                return None;
                            }
                        } else if !self.subtree_has_no_non_readonly_use(anode, sym) {
                            return None;
                        }
                    }
                    continue;
                }
                HirKind::Call => {
                    if let Some((name, args)) = self.match_array_native_call(cur) {
                        if matches!(name, "length" | "get")
                            && !args.is_empty()
                            && self.var_is_sym(args[0], sym)
                        {
                            for &a in &args[1..] {
                                stack.push((a, false));
                            }
                            continue;
                        }
                        if is_tail
                            && name == "push"
                            && args.len() == 2
                            && self.var_is_sym(args[0], sym)
                            && self.subtree_has_no_non_readonly_use(args[1], sym)
                        {
                            has_push = true;
                            tail_pushes.push(cur);
                            stack.push((args[1], false));
                            continue;
                        }
                    }
                }
                HirKind::Index => {
                    if let Ok(recv) = child(self.mir, cur, Role::Receiver)
                        && self.var_is_sym(recv, sym)
                    {
                        if let Ok(idx) = child(self.mir, cur, Role::Index) {
                            stack.push((idx, false));
                        }
                        continue;
                    }
                }
                HirKind::Variable(_) => {
                    if self.var_is_sym(cur, sym) {
                        if is_tail {
                            continue;
                        }
                        return None;
                    }
                }
                HirKind::Block if is_tail => {
                    for e in &h.children {
                        stack.push((e.node, e.role == Role::Result));
                    }
                    continue;
                }
                HirKind::If | HirKind::IfLet if is_tail => {
                    for e in &h.children {
                        stack.push((e.node, matches!(e.role, Role::Then | Role::Else)));
                    }
                    continue;
                }
                HirKind::LetElse if is_tail => {
                    for e in &h.children {
                        stack.push((e.node, matches!(e.role, Role::Body | Role::Else)));
                    }
                    continue;
                }
                HirKind::TypeAscription if is_tail => {
                    for e in &h.children {
                        stack.push((e.node, e.role == Role::Value));
                    }
                    continue;
                }
                HirKind::Match if is_tail => {
                    for e in &h.children {
                        if e.role == Role::Arm {
                            if let Ok(val) = child(self.mir, e.node, Role::Value) {
                                stack.push((val, true));
                            }
                            for ae in &self.mir.hir[e.node.index()].children {
                                if ae.role != Role::Value {
                                    stack.push((ae.node, false));
                                }
                            }
                        } else {
                            stack.push((e.node, false));
                        }
                    }
                    continue;
                }
                _ => {}
            }
            for e in &h.children {
                stack.push((e.node, false));
            }
        }
        has_push.then_some(tail_pushes)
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
        self.analyze_linear_tco_array_param(body, acc_sym, usize::MAX, &empty)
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

        let mut pnames = Vec::with_capacity(params.len());
        let mut param_syms = Vec::with_capacity(params.len());
        let mut param_tys = Vec::with_capacity(params.len());
        for pnode in params {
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
            for (i, (&sym, &pty)) in param_syms.iter().zip(param_tys.iter()).enumerate() {
                if self.mir.types[pty.index()].constructor == T::Array
                    && let Some(tail_pushes) =
                        self.analyze_linear_tco_array_param(body, sym, i, &tco_calls)
                {
                    let la = self.fresh("la");
                    self.push(format!("let {la} = {}.slice();", pnames[i]));
                    for pn in tail_pushes {
                        self.linear_push_targets.insert(pn, la.clone());
                    }
                    linear_arrays.insert(i, (sym, la));
                }
            }
            let lbl = self.fresh("tco");
            self.push(format!("{lbl}: while (true) {{"));
            // Per-iteration immutable snapshot so nested closures capture the iteration's values.
            for (i, (sym, pname)) in param_syms.iter().zip(pnames.iter()).enumerate() {
                if let Some((_, la)) = linear_arrays.get(&i) {
                    self.bindings.insert(*sym, la.clone());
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
            let arg_nodes = children_with_role(self.mir, node, Role::Argument);
            let elem = self.emit_expr(arg_nodes[1])?;
            self.push(format!("{target_arr}.push({elem});"));
            return Ok(target_arr);
        }
        if let Some((label, param_vars, linear_arrays)) = self
            .tco_ctx
            .as_ref()
            .filter(|ctx| ctx.calls.contains(&node))
            .map(|ctx| (ctx.label.clone(), ctx.param_vars.clone(), ctx.linear_arrays.clone()))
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
                    if let Some(("push", push_args)) = self.match_array_native_call(anode)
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
        let msg = self.emit_expr(child(self.mir, node, Role::Value)?)?;
        let out = self.fresh("blame");
        match action {
            BlameAction::Build => {
                self.push(format!("const {out} = {{ __blame: {msg} }};"));
            }
            BlameAction::Warn => {
                self.push(format!(
                    "if (ctx && typeof ctx.onWarn === \"function\") ctx.onWarn(String({msg}?.__blame ?? {msg}));\nconst {out} = null;"
                ));
            }
            BlameAction::Fail | BlameAction::Raise => {
                self.push(format!(
                    "__fail(String({msg}?.__blame ?? {msg}));\nconst {out} = undefined;"
                ));
            }
        }
        Ok(out)
    }
}
