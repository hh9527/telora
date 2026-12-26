//! Pattern matching, `match`, `if let`, `let ... else`, and `?` propagation lowering to JS.
use crate::{
    emit::{Emitter, format_js_float},
    plan::{child, children_with_role},
};
use telora_core::mir::{HirId, HirKind, MemberSelection, ResolveState, Role, TypeConstructor as T};

impl Emitter<'_> {
    pub fn emit_pattern_check(
        &mut self,
        node: HirId,
        val_var: &str,
        ok_var: &str,
        decls: &mut Vec<String>,
    ) -> Result<(), String> {
        let syntax = &self.mir.hir[node.index()];
        if matches!(syntax.kind, HirKind::Wildcard) {
            return Ok(());
        }
        if matches!(syntax.kind, HirKind::PatternName(_))
            && let Some(sym) = self.mir.hir_symbols[node.index()]
            && self.mir.symbols[sym.index()].resolution == ResolveState::Bound(sym)
        {
            let v = self.fresh("p");
            decls.push(v.clone());
            self.push(format!("{v} = {val_var};"));
            self.bindings.insert(sym, v);
            return Ok(());
        }

        if let Some(selected) = self.mir.member_selections[node.index()] {
            match selected {
                MemberSelection::Boolean(b) => {
                    let lit = if b { "true" } else { "false" };
                    self.push(format!("if ({val_var} !== {lit}) {ok_var} = false;"));
                    return Ok(());
                }
                MemberSelection::EnumVariant { index } => {
                    let ty = self.key.ty(self.mir, node)?;
                    let vname = self.layout.info(ty).variant_names[index as usize].clone();
                    let vlit = serde_json::to_string(&vname).unwrap();
                    self.push(format!("if ({val_var}.tag !== {vlit}) {ok_var} = false;"));
                    if let Ok(pat) = child(self.mir, node, Role::Pattern) {
                        let pvar = self.fresh("pv");
                        self.push(format!("else {{ const {pvar} = {val_var}.value;"));
                        self.emit_pattern_check(pat, &pvar, ok_var, decls)?;
                        self.push("}".into());
                    }
                    return Ok(());
                }
                MemberSelection::NewtypePattern => {
                    let pat = child(self.mir, node, Role::Pattern)?;
                    return self.emit_pattern_check(pat, val_var, ok_var, decls);
                }
                _ => {}
            }
        }

        match &syntax.kind {
            HirKind::Int(n) => {
                self.push(format!("if ({val_var} !== {n}) {ok_var} = false;"));
            }
            HirKind::Float(f) => {
                let flit = format_js_float(*f);
                self.push(format!("if ({val_var} !== {flit}) {ok_var} = false;"));
            }
            HirKind::String(text) => {
                let slit = serde_json::to_string(text).unwrap();
                self.push(format!("if ({val_var} !== {slit}) {ok_var} = false;"));
            }
            HirKind::TuplePattern => {
                let items = children_with_role(self.mir, node, Role::Item);
                for (i, pat) in items.into_iter().enumerate() {
                    let ivar = self.fresh("tp");
                    self.push(format!("if ({ok_var}) {{ const {ivar} = {val_var}[{i}];"));
                    self.emit_pattern_check(pat, &ivar, ok_var, decls)?;
                    self.push("}".into());
                }
            }
            HirKind::StructPattern => {
                let fields = children_with_role(self.mir, node, Role::Field);
                for field_edge in fields {
                    let name_node = child(self.mir, field_edge, Role::Name)?;
                    let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                        return Err("telora-js: record pattern field name missing".into());
                    };
                    let nlit = serde_json::to_string(name).unwrap();
                    let pat = child(self.mir, field_edge, Role::Pattern)?;
                    let fvar = self.fresh("fp");
                    self.push(format!("if ({ok_var}) {{ const {fvar} = {val_var}[{nlit}];"));
                    self.emit_pattern_check(pat, &fvar, ok_var, decls)?;
                    self.push("}".into());
                }
            }
            other => {
                return Err(format!("telora-js: pattern not implemented: {other:?}"));
            }
        }
        Ok(())
    }

    fn emit_pattern_block(
        &mut self,
        pat: HirId,
        val: &str,
        ok: &str,
    ) -> Result<(), String> {
        let mut decls = Vec::new();
        let start_idx = self.stmts.len();
        self.emit_pattern_check(pat, val, ok, &mut decls)?;
        if !decls.is_empty() {
            self.stmts.insert(
                start_idx,
                crate::sourcemap::EmittedLine {
                    text: format!("let {};", decls.join(", ")),
                    loc: self.cur_loc,
                },
            );
        }
        Ok(())
    }

    pub fn emit_match(&mut self, node: HirId) -> Result<String, String> {
        let input_node = child(self.mir, node, Role::Value)?;
        let input = self.emit_expr(input_node)?;
        let arms = children_with_role(self.mir, node, Role::Arm);
        let res = self.fresh("mr");
        let lbl = self.fresh("match");
        self.push(format!("let {res}; {lbl}: {{"));

        for arm in arms {
            let saved_bindings = self.bindings.clone();
            let ok = self.fresh("ok");
            self.push(format!("{{ let {ok} = true;"));
            let pat = child(self.mir, arm, Role::Pattern)?;
            self.emit_pattern_block(pat, &input, &ok)?;
            if let Ok(guard) = child(self.mir, arm, Role::Guard) {
                self.push(format!("if ({ok}) {{"));
                let g = self.emit_expr(guard)?;
                self.push(format!("if (!{g}) {ok} = false; }}"));
            }
            self.push(format!("if ({ok}) {{"));
            let body = child(self.mir, arm, Role::Value)?;
            let bval = self.emit_expr(body)?;
            self.push(format!("{res} = {bval}; break {lbl}; }} }}"));
            self.bindings = saved_bindings;
        }
        let match_loc = self.intern_node_loc(node);
        self.push(format!("__fail(\"non-exhaustive match\", {match_loc}); }}"));
        Ok(res)
    }

    pub fn emit_if_let(&mut self, node: HirId) -> Result<String, String> {
        let val = self.emit_expr(child(self.mir, node, Role::Value)?)?;
        let res = self.fresh("ilr");
        let ok = self.fresh("ok");
        self.push(format!("let {res}; {{ let {ok} = true;"));
        let saved_bindings = self.bindings.clone();
        self.emit_pattern_block(child(self.mir, node, Role::Pattern)?, &val, &ok)?;
        self.push(format!("if ({ok}) {{"));
        let yes = self.emit_expr(child(self.mir, node, Role::Then)?)?;
        self.push(format!("{res} = {yes}; }} else {{"));
        self.bindings = saved_bindings;
        let no = self.emit_expr(child(self.mir, node, Role::Else)?)?;
        self.push(format!("{res} = {no}; }} }}"));
        Ok(res)
    }

    pub fn emit_let_else(&mut self, node: HirId) -> Result<String, String> {
        let val = self.emit_expr(child(self.mir, node, Role::Value)?)?;
        let res = self.fresh("ler");
        let ok = self.fresh("ok");
        self.push(format!("let {res}; {{ let {ok} = true;"));
        let saved_bindings = self.bindings.clone();
        self.emit_pattern_block(child(self.mir, node, Role::Pattern)?, &val, &ok)?;
        self.push(format!("if ({ok}) {{"));
        let body = self.emit_expr(child(self.mir, node, Role::Body)?)?;
        self.push(format!("{res} = {body}; }} else {{"));
        self.bindings = saved_bindings;
        let no = self.emit_expr(child(self.mir, node, Role::Else)?)?;
        self.push(format!("{res} = {no}; }} }}"));
        Ok(res)
    }

    pub fn emit_propagate(&mut self, node: HirId) -> Result<String, String> {
        let operand = child(self.mir, node, Role::Operand)?;
        let val = self.emit_expr(operand)?;
        let input_ty = self.key.ty(self.mir, operand)?;
        let out = self.fresh("prop");
        match self.mir.types[input_ty.index()].constructor {
            T::Option => {
                self.push(format!(
                    "if ({val}.tag === \"None\") return {{ tag: \"None\" }};\nconst {out} = {val}.value;"
                ));
                Ok(out)
            }
            T::Result => {
                self.push(format!(
                    "if ({val}.tag === \"Err\") return {{ tag: \"Err\", value: {val}.value }};\nconst {out} = {val}.value;"
                ));
                Ok(out)
            }
            _ => Err("telora-js: propagate requires Option or Result".into()),
        }
    }
}
