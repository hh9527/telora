//! Pattern matching (`match`, `if let`, `let ... else`, `?`) lowering to WasmGC.
use crate::{
    emit::Emitter,
    host_abi::*,
    plan::child,
    types::{TY_BOOL, TY_FLOAT, TY_INT},
};
use telora_core::mir::{HirId, HirKind, MemberSelection, ResolveState, Role, TypeConstructor as T, TypeId};
use wasm_encoder::{BlockType, Instruction as I};

impl Emitter<'_> {
    /// Runs inside an arm block; failed match branches via `br 0`.
    pub fn pattern(&mut self, node: HirId, value: u32) -> Result<(), String> {
        let syntax = &self.mir.hir[node.index()];
        if matches!(syntax.kind, HirKind::Wildcard) {
            return Ok(());
        }
        if matches!(syntax.kind, HirKind::PatternName(_)) {
            let sym = self.mir.hir_symbols[node.index()].ok_or("WasmGC: pattern binder missing")?;
            if self.mir.symbols[sym.index()].resolution == ResolveState::Bound(sym) {
                self.bindings.insert(sym, value);
                return Ok(());
            }
        }
        if let Some(selected) = self.mir.member_selections[node.index()] {
            match selected {
                MemberSelection::Boolean(b) => {
                    self.push_local(value);
                    self.extend([
                        I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                        I::I32Const(i32::from(b)),
                        I::I32Ne,
                        I::BrIf(0),
                    ]);
                    return Ok(());
                }
                MemberSelection::EnumVariant { index } => {
                    let ty = self.ty(node)?;
                    let base_idx = self
                        .types
                        .wasm_type(ty)
                        .ok_or("WasmGC: enum pattern missing base wasm_type")?;
                    self.push_local(value);
                    self.extend([
                        I::StructGet { struct_type_index: base_idx, field_index: 1 },
                        I::I32Const(index as i32),
                        I::I32Ne,
                        I::BrIf(0),
                    ]);
                    if let Ok(pat) = child(self.mir, node, Role::Pattern) {
                        let payload = self.enum_payload(ty, index, value)?;
                        self.pattern(pat, payload)?;
                    }
                    return Ok(());
                }
                MemberSelection::NewtypePattern => {
                    let ty = self.ty(node)?;
                    let w_idx = self
                        .types
                        .wasm_type(ty)
                        .ok_or("WasmGC: newtype pattern missing wasm_type")?;
                    let inner_ty = self.types.layouts[ty.index()].field_types[0];
                    let payload = self.local_val(inner_ty);
                    self.push_local(value);
                    self.extend([
                        I::StructGet { struct_type_index: w_idx, field_index: 1 },
                        I::LocalSet(payload),
                    ]);
                    return self.pattern(child(self.mir, node, Role::Pattern)?, payload);
                }
                _ => {}
            }
        }

        match &syntax.kind {
            HirKind::Int(n) => {
                self.push_local(value);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::I64Const(*n),
                    I::I64Ne,
                    I::BrIf(0),
                ]);
            }
            HirKind::Float(f) => {
                self.push_local(value);
                self.extend([
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::F64Const((*f).into()),
                    I::F64Ne,
                    I::BrIf(0),
                ]);
            }
            HirKind::String(text) => {
                let expected = self.emit_string_lit(node, text.as_bytes())?;
                self.push_str_slice(value);
                self.push_str_slice(expected);
                self.extend([I::Call(self.plan.fn_bytes_eq), I::I32Eqz, I::BrIf(0)]);
            }
            HirKind::TuplePattern | HirKind::StructPattern => {
                let ty = self.ty(node)?;
                let w_idx = self
                    .types
                    .wasm_type(ty)
                    .ok_or("WasmGC: aggregate pattern missing wasm_type")?;
                let field_names = self.types.layouts[ty.index()].field_names.clone();
                let field_types = self.types.layouts[ty.index()].field_types.clone();

                let mut fields = Vec::new();
                if matches!(syntax.kind, HirKind::TuplePattern) {
                    for (i, edge) in syntax
                        .children
                        .iter()
                        .filter(|e| e.role == Role::Item)
                        .enumerate()
                    {
                        let fty = *field_types
                            .get(i)
                            .ok_or("WasmGC: tuple pattern arity mismatch")?;
                        fields.push((edge.node, i as u32 + 1, fty));
                    }
                } else {
                    for edge in syntax.children.iter().filter(|e| e.role == Role::Field) {
                        let name_node = child(self.mir, edge.node, Role::Name)?;
                        let HirKind::Name(name) = &self.mir.hir[name_node.index()].kind else {
                            return Err("WasmGC: record pattern field name missing".into());
                        };
                        let idx = field_names
                            .iter()
                            .position(|n| n == name)
                            .ok_or("WasmGC: record pattern field not sealed")?;
                        let pat = child(self.mir, edge.node, Role::Pattern)?;
                        fields.push((pat, idx as u32 + 1, field_types[idx]));
                    }
                }

                for (pat, f_idx, fty) in fields {
                    let flocal = self.local_val(fty);
                    self.push_local(value);
                    self.extend([
                        I::StructGet { struct_type_index: w_idx, field_index: f_idx },
                        I::LocalSet(flocal),
                    ]);
                    self.pattern(pat, flocal)?;
                }
            }
            other => {
                return Err(format!("WasmGC: pattern not implemented: {other:?}"));
            }
        }
        Ok(())
    }

    pub fn match_start(&mut self, result_ty: TypeId) -> Result<u32, String> {
        let res = self.local_val(result_ty);
        self.emit(I::Block(BlockType::Empty));
        Ok(res)
    }

    pub fn match_arm_start(&mut self, arm: HirId, input: u32) -> Result<HirId, String> {
        self.emit(I::Block(BlockType::Empty));
        self.pattern(child(self.mir, arm, Role::Pattern)?, input)?;
        if let Ok(guard) = child(self.mir, arm, Role::Guard) {
            let g = self.expression(guard)?;
            self.push_local(g);
            self.extend([
                I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                I::I32Eqz,
                I::BrIf(0),
            ]);
        }
        child(self.mir, arm, Role::Value)
    }

    pub fn match_arm_finish(
        &mut self,
        node: HirId,
        arm: HirId,
        result: u32,
        value: u32,
    ) -> Result<(), String> {
        let body = child(self.mir, arm, Role::Value)?;
        let value = self.adapt(
            body,
            self.effective_ty(body)?,
            self.effective_ty(node)?,
            value,
        )?;
        self.push_local_raw(value);
        self.extend([I::LocalSet(result), I::Br(1), I::End]);
        Ok(())
    }

    pub fn match_finish(&mut self, node: HirId) -> Result<(), String> {
        self.emit_fail_code(node, ERROR_MATCH)?;
        self.emit(I::End);
        Ok(())
    }

    pub fn if_let_start(&mut self, node: HirId) -> Result<u32, String> {
        let res = self.let_start(node)?;
        let body = child(self.mir, node, Role::Then)?;
        let yes = self.expression(body)?;
        self.let_success(node, body, res, yes)?;
        Ok(res)
    }

    pub fn let_start(&mut self, node: HirId) -> Result<u32, String> {
        let val = self.expression(child(self.mir, node, Role::Value)?)?;
        let res = self.local_val(self.effective_ty(node)?);
        self.extend([I::Block(BlockType::Empty), I::Block(BlockType::Empty)]);
        self.pattern(child(self.mir, node, Role::Pattern)?, val)?;
        Ok(res)
    }

    pub fn let_success(
        &mut self,
        node: HirId,
        body: HirId,
        result: u32,
        yes: u32,
    ) -> Result<(), String> {
        let yes = self.adapt(
            body,
            self.effective_ty(body)?,
            self.effective_ty(node)?,
            yes,
        )?;
        self.push_local_raw(yes);
        self.extend([I::LocalSet(result), I::Br(1), I::End]);
        Ok(())
    }

    pub fn if_let_finish(&mut self, node: HirId, result: u32, no: u32) -> Result<u32, String> {
        let body = child(self.mir, node, Role::Else)?;
        let no = self.adapt(
            body,
            self.effective_ty(body)?,
            self.effective_ty(node)?,
            no,
        )?;
        self.push_local_raw(no);
        self.extend([I::LocalSet(result), I::End]);
        Ok(result)
    }

    pub fn propagate_value(&mut self, node: HirId, value: u32) -> Result<u32, String> {
        let operand = child(self.mir, node, Role::Operand)?;
        let input = self.ty(operand)?;
        let fn_ty = self.ty(self.key.node)?;
        let output = *self.mir.types[fn_ty.index()]
            .arguments
            .last()
            .ok_or("WasmGC: propagate missing fn return")?;
        let family = &self.mir.types[input.index()].constructor;
        if !matches!(family, T::Option | T::Result)
            || family != &self.mir.types[output.index()].constructor
        {
            return Err("WasmGC: propagation family mismatch".into());
        }
        let in_base = self
            .types
            .wasm_type(input)
            .ok_or("WasmGC: propagate input lacks base struct")?;
        self.push_local(value);
        self.extend([
            I::StructGet { struct_type_index: in_base, field_index: 1 },
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        let payload = if self.types.layouts[input.index()].variant_payloads[0].is_some() {
            let p = self.enum_payload(input, 0, value)?;
            let in_err = self.types.layouts[input.index()].variant_payloads[0].unwrap();
            let out_err = self.types.layouts[output.index()].variant_payloads[0].unwrap();
            Some(self.adapt(node, in_err, out_err, p)?)
        } else {
            None
        };
        let failure = self.enum_value(node, output, 0, payload)?;
        self.push_local(failure);
        self.extend([I::Return, I::End]);
        self.enum_payload(input, 1, value)
    }
}
