//! Operators, equality comparison generation, array/dict literals, and indexing.
use crate::{
    emit::Emitter,
    host_abi::*,
    plan::child,
    types::{TY_BOOL, TY_FLOAT, TY_HANDLE, TY_INT, TY_META, ref_concrete},
};
use telora_core::{
    mir::{HirId, NativeTypeId, Role, TypeConstructor as T, TypeId},
    syntax::kinds::{BinaryOperator as B, UnaryOperator as U},
};
use wasm_encoder::{BlockType, Instruction as I, ValType};

impl Emitter<'_> {
    pub fn unary_value(&mut self, node: HirId, op: U, operand: u32) -> Result<u32, String> {
        let op_node = child(self.mir, node, Role::Operand)?;
        let ty = self.ty(op_node)?;
        match (&self.mir.types[ty.index()].constructor, op) {
            (T::Int, U::Negate) => {
                let x = self.local(ValType::I64);
                self.push_local(operand);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalTee(x),
                    I::I64Const(i64::MIN),
                    I::I64Eq,
                ]);
                self.fail_if_i32(node, ERROR_OVERFLOW)?;
                let out = self.local(ValType::I64);
                self.extend([I::I64Const(0), I::LocalGet(x), I::I64Sub, I::LocalSet(out)]);
                self.scalar_int_from(node, out)
            }
            (T::Int, U::BitNot | U::Not) => {
                let out = self.local(ValType::I64);
                self.push_local(operand);
                self.extend([
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::I64Const(-1),
                    I::I64Xor,
                    I::LocalSet(out),
                ]);
                self.scalar_int_from(node, out)
            }
            (T::Bool, U::LogicalNot | U::Not) => {
                let out = self.local(ValType::I32);
                self.push_local(operand);
                self.extend([
                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                    I::I32Eqz,
                    I::LocalSet(out),
                ]);
                self.scalar_bool_from(node, out)
            }
            (T::Float, U::Negate) => {
                let out = self.local(ValType::F64);
                self.push_local(operand);
                self.extend([
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::F64Neg,
                    I::LocalSet(out),
                ]);
                self.scalar_float_from(node, out)
            }
            _ => Err("WasmGC: unsupported unary type/operator".into()),
        }
    }

    pub fn binary_left(&mut self, node: HirId, op: B, left: u32) -> Result<u32, String> {
        if matches!(op, B::Equal | B::NotEqual) {
            return self.equal_left(node, op == B::NotEqual, left);
        }
        let lhs = child(self.mir, node, Role::Left)?;
        let rhs = child(self.mir, node, Role::Right)?;
        let ty = self.ty(lhs)?;
        if ty != self.ty(rhs)? {
            return Err("WasmGC: binary operands require identical types".into());
        }
        let kind = &self.mir.types[ty.index()].constructor;

        if *kind == T::String {
            let right = self.expression(rhs)?;
            let cmp_op = match op {
                B::LessThan => I::I32LtS,
                B::LessThanOrEqual => I::I32LeS,
                B::GreaterThan => I::I32GtS,
                B::GreaterThanOrEqual => I::I32GeS,
                _ => return Err("WasmGC: unsupported String binary operator".into()),
            };
            let out = self.local(ValType::I32);
            self.push_str_slice(left);
            self.push_str_slice(right);
            self.extend([
                I::Call(self.plan.fn_bytes_cmp),
                I::I32Const(0),
                cmp_op,
                I::LocalSet(out),
            ]);
            return self.scalar_bool_from(node, out);
        }

        if matches!(op, B::And | B::Or) {
            if *kind != T::Bool {
                return Err("WasmGC: logical operands require Bool".into());
            }
            let out = self.local(ValType::I32);
            self.push_local(left);
            self.extend([
                I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                I::LocalTee(out),
            ]);
            if op == B::Or {
                self.emit(I::I32Eqz);
            }
            self.emit(I::If(BlockType::Empty));
            let right = self.expression(rhs)?;
            self.push_local(right);
            self.extend([
                I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                I::LocalSet(out),
                I::End,
            ]);
            return self.scalar_bool_from(node, out);
        }

        let right = self.expression(rhs)?;
        match kind {
            T::Int => self.int_binary(node, op, left, right),
            T::Float => self.float_binary(node, op, left, right),
            _ => Err("WasmGC: unsupported binary operand type".into()),
        }
    }

    fn int_binary(&mut self, node: HirId, op: B, left: u32, right: u32) -> Result<u32, String> {
        let a = self.local(ValType::I64);
        let b = self.local(ValType::I64);
        self.push_local(left);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalSet(a),
        ]);
        self.push_local(right);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalSet(b),
        ]);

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

        let is_cmp = matches!(
            op,
            B::LessThan | B::LessThanOrEqual | B::GreaterThan | B::GreaterThanOrEqual
        );
        let insn = match op {
            B::Add => I::I64Add,
            B::Subtract => I::I64Sub,
            B::Multiply => I::I64Mul,
            B::Divide => I::I64DivS,
            B::Remainder => I::I64RemS,
            B::BitAnd => I::I64And,
            B::BitOr => I::I64Or,
            B::BitXor => I::I64Xor,
            B::LessThan => I::I64LtS,
            B::LessThanOrEqual => I::I64LeS,
            B::GreaterThan => I::I64GtS,
            B::GreaterThanOrEqual => I::I64GeS,
            _ => return Err("WasmGC: unsupported Int operator".into()),
        };

        self.extend([I::LocalGet(a), I::LocalGet(b), insn]);
        if is_cmp {
            let out = self.local(ValType::I32);
            self.emit(I::LocalSet(out));
            return self.scalar_bool_from(node, out);
        }

        let result = self.local(ValType::I64);
        self.emit(I::LocalSet(result));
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
        self.scalar_int_from(node, result)
    }

    fn float_binary(&mut self, node: HirId, op: B, left: u32, right: u32) -> Result<u32, String> {
        let a = self.local(ValType::F64);
        let b = self.local(ValType::F64);
        self.push_local(left);
        self.extend([
            I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
            I::LocalSet(a),
        ]);
        self.push_local(right);
        self.extend([
            I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
            I::LocalSet(b),
        ]);

        let is_cmp = matches!(
            op,
            B::LessThan | B::LessThanOrEqual | B::GreaterThan | B::GreaterThanOrEqual
        );
        let insn = match op {
            B::Add => I::F64Add,
            B::Subtract => I::F64Sub,
            B::Multiply => I::F64Mul,
            B::Divide => I::F64Div,
            B::Remainder => I::Call(IMP_FLOAT_REM),
            B::LessThan => I::F64Lt,
            B::LessThanOrEqual => I::F64Le,
            B::GreaterThan => I::F64Gt,
            B::GreaterThanOrEqual => I::F64Ge,
            _ => return Err("WasmGC: unsupported Float operator".into()),
        };

        self.extend([I::LocalGet(a), I::LocalGet(b), insn]);
        if is_cmp {
            let out = self.local(ValType::I32);
            self.emit(I::LocalSet(out));
            return self.scalar_bool_from(node, out);
        }

        let res = self.local(ValType::F64);
        self.emit(I::LocalSet(res));
        self.extend([
            I::LocalGet(res),
            I::I64ReinterpretF64,
            I::I64Const(0x7ff0_0000_0000_0000),
            I::I64And,
            I::I64Const(0x7ff0_0000_0000_0000),
            I::I64Eq,
            I::If(BlockType::Empty),
        ]);
        let bid = self.local(ValType::I32);
        self.push_node_loc(node)?;
        self.emit_bytes_array(b"NonFiniteFloat");
        self.extend([
            I::I32Const(0),
            I::I32Const("NonFiniteFloat".len() as i32),
            I::Call(IMP_BLAME_NEW),
            I::LocalSet(bid),
            I::LocalGet(bid),
        ]);
        self.push_local(left);
        self.extend([
            I::StructGet { struct_type_index: TY_FLOAT, field_index: 0 },
            I::Call(IMP_BLAME_ADD_SUBJECT),
            I::LocalGet(bid),
        ]);
        self.push_local(right);
        self.emit(I::StructGet { struct_type_index: TY_FLOAT, field_index: 0 });
        self.emit(I::Call(IMP_BLAME_ADD_SUBJECT));
        self.push_node_loc(node)?;
        self.extend([
            I::LocalGet(bid),
            I::Call(IMP_BLAME_RAISE),
        ]);
        self.return_failure()?;
        self.emit(I::End);
        self.scalar_float_from(node, res)
    }

    pub fn compare_call(&mut self, ty: TypeId, left: u32, right: u32) -> Result<(), String> {
        let key = self
            .plan
            .comparisons
            .get(&ty)
            .ok_or_else(|| format!("WasmGC: comparison for {ty:?} not planned"))?;
        self.push_local(left);
        self.push_local(right);
        self.emit(I::Call(self.plan.functions[key]));
        Ok(())
    }

    pub fn equal_left(&mut self, node: HirId, negate: bool, left: u32) -> Result<u32, String> {
        let lhs = child(self.mir, node, Role::Left)?;
        let rhs = child(self.mir, node, Role::Right)?;
        let a = self.effective_ty(lhs)?;
        let b = self.effective_ty(rhs)?;
        if self.mir.types[a.index()].constructor == T::Never {
            self.emit(I::Unreachable);
            return Ok(left);
        }
        let right = self.expression(rhs)?;
        if self.mir.types[b.index()].constructor == T::Never {
            self.emit(I::Unreachable);
            return Ok(right);
        }
        let eq = self.local(ValType::I32);
        if a == b {
            self.compare_call(a, left, right)?;
        } else if [a, b]
            .iter()
            .all(|ty| matches!(self.mir.types[ty.index()].constructor, T::Type | T::TypeOf))
        {
            self.push_local(left);
            self.emit(I::StructGet { struct_type_index: TY_META, field_index: 1 });
            self.push_local(right);
            self.emit(I::StructGet { struct_type_index: TY_META, field_index: 1 });
            self.emit(I::I32Eq);
        } else {
            self.emit(I::I32Const(0));
        }
        if negate {
            self.emit(I::I32Eqz);
        }
        self.emit(I::LocalSet(eq));
        self.scalar_bool_from(node, eq)
    }

    pub fn emit_compare_type(&mut self, ty: TypeId) -> Result<(), String> {
        match &self.mir.types[ty.index()].constructor {
            T::Never => {
                self.emit(I::Unreachable);
                return Ok(());
            }
            T::Tuple if self.mir.types[ty.index()].arguments.is_empty() => {
                self.emit(I::I32Const(1));
                return Ok(());
            }
            T::Int => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                    I::I64Eq,
                ]);
                return Ok(());
            }
            T::Float => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_FLOAT, field_index: 1 },
                    I::F64Eq,
                ]);
                return Ok(());
            }
            T::Bool => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_BOOL, field_index: 1 },
                    I::I32Eq,
                ]);
                return Ok(());
            }
            T::Type | T::TypeOf => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_META, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_META, field_index: 1 },
                    I::I32Eq,
                ]);
                return Ok(());
            }
            T::Function => {
                self.extend([I::LocalGet(0), I::LocalGet(1), I::RefEq]);
                return Ok(());
            }
            T::String => {
                self.push_str_slice(0);
                self.push_str_slice(1);
                self.emit(I::Call(self.plan.fn_bytes_eq));
                return Ok(());
            }
            T::Bytes => {
                self.push_bytes_slice(0);
                self.push_bytes_slice(1);
                self.emit(I::Call(self.plan.fn_bytes_eq));
                return Ok(());
            }
            T::Native(id) if (id.module, id.slot) == (16, 3) => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::Call(IMP_HASH_EQ),
                ]);
                return Ok(());
            }
            T::Native(id) if (id.module, id.slot) == (19, 0) => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::Call(IMP_REGEX_EQ),
                ]);
                return Ok(());
            }
            T::Native(id) if (id.module, id.slot) == (20, 1) => {
                // Fast length check, then pure-WasmGC render & byte compare.
                let sa = self.local(crate::types::ref_concrete(true, crate::types::TY_STR));
                let sb = self.local(crate::types::ref_concrete(true, crate::types::TY_STR));
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: crate::types::TY_FMT, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: crate::types::TY_FMT, field_index: 1 },
                    I::I32Ne,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                    I::LocalGet(0),
                    I::I64Const(0),
                    I::Call(self.plan.fn_fmt_render),
                    I::LocalSet(sa),
                    I::LocalGet(1),
                    I::I64Const(0),
                    I::Call(self.plan.fn_fmt_render),
                    I::LocalSet(sb),
                ]);
                self.push_str_slice(sa);
                self.push_str_slice(sb);
                self.emit(I::Call(self.plan.fn_bytes_eq));
                return Ok(());
            }
            T::Native(NativeTypeId::BLAME_ERROR) => {
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
                    I::I32Eq,
                ]);
                return Ok(());
            }
            T::Native(NativeTypeId { module: 33, slot: 0 }) => {
                self.extend([I::LocalGet(0), I::LocalGet(1), I::RefEq]);
                return Ok(());
            }
            T::Array => {
                let elem = self.mir.types[ty.index()].arguments[0];
                let view_w = self.types.wasm_type(ty).unwrap();
                let arr_w = self.types.layouts[ty.index()].backing_arr.unwrap();
                let sa = self.local(ValType::I32);
                let ea = self.local(ValType::I32);
                let sb = self.local(ValType::I32);
                let eb = self.local(ValType::I32);
                let len = self.local(ValType::I32);
                let ba = self.local(ref_concrete(true, arr_w));
                let bb = self.local(ref_concrete(true, arr_w));
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: view_w, field_index: 2 },
                    I::LocalSet(sa),
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: view_w, field_index: 3 },
                    I::LocalSet(ea),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: view_w, field_index: 2 },
                    I::LocalSet(sb),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: view_w, field_index: 3 },
                    I::LocalSet(eb),
                    I::LocalGet(ea),
                    I::LocalGet(sa),
                    I::I32Sub,
                    I::LocalTee(len),
                    I::LocalGet(eb),
                    I::LocalGet(sb),
                    I::I32Sub,
                    I::I32Ne,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalSet(ba),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: view_w, field_index: 1 },
                    I::LocalSet(bb),
                ]);
                let i = self.local(ValType::I32);
                let lv = self.local_val(elem);
                let rv = self.local_val(elem);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                self.push_local(ba);
                self.extend([
                    I::LocalGet(sa),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(lv),
                ]);
                self.push_local(bb);
                self.extend([
                    I::LocalGet(sb),
                    I::LocalGet(i),
                    I::I32Add,
                    I::ArrayGet(arr_w),
                    I::RefAsNonNull,
                    I::LocalSet(rv),
                ]);
                self.compare_call(elem, lv, rv)?;
                self.extend([
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::I32Const(1),
                ]);
                return Ok(());
            }
            T::Dict => {
                let val_ty = self.mir.types[ty.index()].arguments[0];
                let key_ty = self.mir.types[ty.index()].arguments[1];
                let lay = &self.types.layouts[ty.index()];
                let dict_w = lay.wasm_type.unwrap();
                let k_w = lay.backing_arr.unwrap();
                let v_w = lay.backing_val_arr.unwrap();
                let len = self.local(ValType::I32);
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: dict_w, field_index: 3 },
                    I::LocalTee(len),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: dict_w, field_index: 3 },
                    I::I32Ne,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                ]);
                let ka = self.local(ref_concrete(true, k_w));
                let kb = self.local(ref_concrete(true, k_w));
                let va = self.local(ref_concrete(true, v_w));
                let vb = self.local(ref_concrete(true, v_w));
                self.extend([
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: dict_w, field_index: 1 },
                    I::LocalSet(ka),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: dict_w, field_index: 1 },
                    I::LocalSet(kb),
                    I::LocalGet(0),
                    I::StructGet { struct_type_index: dict_w, field_index: 2 },
                    I::LocalSet(va),
                    I::LocalGet(1),
                    I::StructGet { struct_type_index: dict_w, field_index: 2 },
                    I::LocalSet(vb),
                ]);
                let i = self.local(ValType::I32);
                let lk = self.local_val(key_ty);
                let rk = self.local_val(key_ty);
                let lv = self.local_val(val_ty);
                let rv = self.local_val(val_ty);
                self.extend([
                    I::I32Const(0),
                    I::LocalSet(i),
                    I::Block(BlockType::Empty),
                    I::Loop(BlockType::Empty),
                    I::LocalGet(i),
                    I::LocalGet(len),
                    I::I32GeU,
                    I::BrIf(1),
                ]);
                for (arr, arr_w, dst) in [(ka, k_w, lk), (kb, k_w, rk)] {
                    self.push_local(arr);
                    self.extend([
                        I::LocalGet(i),
                        I::ArrayGet(arr_w),
                        I::RefAsNonNull,
                        I::LocalSet(dst),
                    ]);
                }
                self.compare_call(key_ty, lk, rk)?;
                self.extend([
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                ]);
                for (arr, arr_w, dst) in [(va, v_w, lv), (vb, v_w, rv)] {
                    self.push_local(arr);
                    self.extend([
                        I::LocalGet(i),
                        I::ArrayGet(arr_w),
                        I::RefAsNonNull,
                        I::LocalSet(dst),
                    ]);
                }
                self.compare_call(val_ty, lv, rv)?;
                self.extend([
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                    I::I32Const(0),
                    I::Return,
                    I::End,
                    I::LocalGet(i),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(i),
                    I::Br(0),
                    I::End,
                    I::End,
                    I::I32Const(1),
                ]);
                return Ok(());
            }
            _ => {}
        }

        let lay = self.types.layouts[ty.index()].clone();
        if !lay.variant_types.is_empty() {
            let base_w = lay.wasm_type.unwrap();
            let tag = self.local(ValType::I32);
            self.extend([
                I::LocalGet(0),
                I::StructGet { struct_type_index: base_w, field_index: 1 },
                I::LocalTee(tag),
                I::LocalGet(1),
                I::StructGet { struct_type_index: base_w, field_index: 1 },
                I::I32Ne,
                I::If(BlockType::Empty),
                I::I32Const(0),
                I::Return,
                I::End,
            ]);
            for (v_idx, p_opt) in lay.variant_payloads.iter().enumerate() {
                self.extend([
                    I::LocalGet(tag),
                    I::I32Const(v_idx as i32),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                if let Some(p_ty) = p_opt {
                    let l = self.enum_payload(ty, v_idx as u32, 0)?;
                    let r = self.enum_payload(ty, v_idx as u32, 1)?;
                    self.compare_call(*p_ty, l, r)?;
                } else {
                    self.emit(I::I32Const(1));
                }
                self.extend([I::Return, I::End]);
            }
            self.emit(I::Unreachable);
            return Ok(());
        }

        let w_idx = lay
            .wasm_type
            .ok_or_else(|| format!("WasmGC: equality not implemented for {ty:?}"))?;
        for (f_i, &fty) in lay.field_types.iter().enumerate() {
            let l = self.local_val(fty);
            let r = self.local_val(fty);
            for (src, dst) in [(0u32, l), (1u32, r)] {
                self.extend([
                    I::LocalGet(src),
                    I::StructGet { struct_type_index: w_idx, field_index: f_i as u32 + 1 },
                    I::LocalSet(dst),
                ]);
            }
            self.compare_call(fty, l, r)?;
            self.extend([
                I::I32Eqz,
                I::If(BlockType::Empty),
                I::I32Const(0),
                I::Return,
                I::End,
            ]);
        }
        self.emit(I::I32Const(1));
        Ok(())
    }
}
