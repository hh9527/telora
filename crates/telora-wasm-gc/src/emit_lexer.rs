//! Pure-WasmGC implementations for `std/lexer` (native module 43).
//! Standardized `"TLX1"` binary DFA jump table packer & runner with zero host imports.
use crate::{
    emit::Emitter,
    types::{TY_BYTES, TY_BYTES_VAL, TY_INT, TY_STR, ref_concrete},
};
use wasm_encoder::{BlockType, Instruction as I, ValType};

const TLX1_HEADER_LEN: i32 = 40;
const TLX1_BYTE_CLASS_LEN: i32 = 256;
const TLX1_OFF_MODE_STARTS: i32 = TLX1_HEADER_LEN + TLX1_BYTE_CLASS_LEN; // 296

impl Emitter<'_> {
    pub(crate) fn native_lexer(&mut self, name: &str) -> Result<u32, String> {
        match name {
            "byte_to_ascii_str" => self.lexer_byte_to_ascii_str(),
            "pack_dfa_table" => self.lexer_pack_dfa_table(),
            "dfa_step" => self.lexer_dfa_step(),
            "dfa_lex_all" => self.lexer_dfa_lex_all(),
            other => Err(format!("WasmGC: unknown std/lexer native `{other}`")),
        }
    }

    fn emit_write_u16_le(&mut self, buf: u32, off: u32, val: u32) {
        self.extend([
            I::LocalGet(buf),
            I::LocalGet(off),
            I::LocalGet(val),
            I::I32Const(0xFF),
            I::I32And,
            I::ArraySet(TY_BYTES),
            I::LocalGet(buf),
            I::LocalGet(off),
            I::I32Const(1),
            I::I32Add,
            I::LocalGet(val),
            I::I32Const(8),
            I::I32ShrU,
            I::I32Const(0xFF),
            I::I32And,
            I::ArraySet(TY_BYTES),
        ]);
    }

    fn emit_write_u32_le(&mut self, buf: u32, off: u32, val: u32) {
        for byte_idx in 0..4 {
            self.extend([
                I::LocalGet(buf),
                I::LocalGet(off),
            ]);
            if byte_idx > 0 {
                self.extend([I::I32Const(byte_idx), I::I32Add]);
            }
            self.emit(I::LocalGet(val));
            if byte_idx > 0 {
                self.extend([I::I32Const(byte_idx * 8), I::I32ShrU]);
            }
            self.extend([I::I32Const(0xFF), I::I32And, I::ArraySet(TY_BYTES)]);
        }
    }

    fn emit_read_u16_le(&mut self, buf: u32, off: u32, dst: u32) {
        self.extend([
            I::LocalGet(buf),
            I::LocalGet(off),
            I::ArrayGetU(TY_BYTES),
            I::LocalGet(buf),
            I::LocalGet(off),
            I::I32Const(1),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(8),
            I::I32Shl,
            I::I32Or,
            I::LocalSet(dst),
        ]);
    }

    fn emit_read_u32_le(&mut self, buf: u32, off: u32, dst: u32) {
        self.extend([
            I::LocalGet(buf),
            I::LocalGet(off),
            I::ArrayGetU(TY_BYTES),
            I::LocalGet(buf),
            I::LocalGet(off),
            I::I32Const(1),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(8),
            I::I32Shl,
            I::I32Or,
            I::LocalGet(buf),
            I::LocalGet(off),
            I::I32Const(2),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(16),
            I::I32Shl,
            I::I32Or,
            I::LocalGet(buf),
            I::LocalGet(off),
            I::I32Const(3),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(24),
            I::I32Shl,
            I::I32Or,
            I::LocalSet(dst),
        ]);
    }

    fn lexer_byte_to_ascii_str(&mut self) -> Result<u32, String> {
        let b_val = self.param(0);
        let b_i32 = self.local(ValType::I32);
        let buf = self.local(ref_concrete(true, TY_BYTES));
        let out = self.local(ref_concrete(true, TY_STR));
        self.push_local(b_val);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalTee(b_i32),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(b_i32),
            I::Else,
            I::LocalGet(b_i32),
            I::I32Const(127),
            I::I32GtS,
            I::If(BlockType::Empty),
            I::I32Const(127),
            I::LocalSet(b_i32),
            I::End,
            I::End,
            I::I32Const(1),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalTee(buf),
            I::I32Const(0),
            I::LocalGet(b_i32),
            I::ArraySet(TY_BYTES),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(buf),
            I::RefAsNonNull,
            I::I32Const(0),
            I::I32Const(1),
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn emit_copy_int_array_as_le(
        &mut self,
        src_arr_local: u32,
        arr_ty: telora_core::mir::TypeId,
        dst_buf: u32,
        base_off: u32,
        elem_width: i32,
    ) {
        let (_view_w, arr_w, start, len) = self.array_len_parts(src_arr_local, arr_ty);
        let back = self.local(ref_concrete(true, arr_w));
        let i = self.local(ValType::I32);
        let val = self.local(ValType::I32);
        let off = self.local(ValType::I32);
        self.push_local(src_arr_local);
        self.extend([
            I::StructGet {
                struct_type_index: self.types.wasm_type(arr_ty).unwrap(),
                field_index: 1,
            },
            I::LocalSet(back),
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(back),
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGet(arr_w),
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(val),
            I::LocalGet(base_off),
            I::LocalGet(i),
        ]);
        if elem_width > 1 {
            self.extend([I::I32Const(elem_width), I::I32Mul]);
        }
        self.extend([I::I32Add, I::LocalSet(off)]);
        match elem_width {
            1 => {
                self.extend([
                    I::LocalGet(dst_buf),
                    I::LocalGet(off),
                    I::LocalGet(val),
                    I::I32Const(0xFF),
                    I::I32And,
                    I::ArraySet(TY_BYTES),
                ]);
            }
            2 => self.emit_write_u16_le(dst_buf, off, val),
            4 => self.emit_write_u32_le(dst_buf, off, val),
            _ => unreachable!(),
        }
        self.extend([
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn lexer_pack_dfa_table(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()].arguments.clone();
        // (mode_starts, byte_class, num_classes, num_states, trans, accept, rule_kinds, rule_flags)
        let p_mode_starts = self.param(0);
        let p_byte_class = self.param(1);
        let p_num_classes = self.param(2);
        let p_num_states = self.param(3);
        let p_trans = self.param(4);
        let p_accept = self.param(5);
        let p_rule_kinds = self.param(6);
        let p_rule_flags = self.param(7);

        let (_, _, _, mode_count) = self.array_len_parts(p_mode_starts, args[0]);
        let (_, _, _, rule_count) = self.array_len_parts(p_rule_kinds, args[6]);

        let num_classes = self.local(ValType::I32);
        let num_states = self.local(ValType::I32);
        let off_mode_starts = self.local(ValType::I32);
        let off_trans = self.local(ValType::I32);
        let off_accept = self.local(ValType::I32);
        let off_rule_kinds = self.local(ValType::I32);
        let off_rule_flags = self.local(ValType::I32);
        let total_len = self.local(ValType::I32);
        let buf = self.local(ref_concrete(true, TY_BYTES));
        let tmp_off = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_BYTES_VAL));

        self.push_local(p_num_classes);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(num_classes),
        ]);
        self.push_local(p_num_states);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(num_states),
        ]);

        // Compute section offsets
        self.extend([
            I::I32Const(TLX1_OFF_MODE_STARTS),
            I::LocalTee(off_mode_starts),
            I::LocalGet(mode_count),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_trans),
            I::LocalGet(num_states),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_accept),
            I::LocalGet(num_states),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_rule_kinds),
            I::LocalGet(rule_count),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_rule_flags),
            I::LocalGet(rule_count),
            I::I32Add,
            I::LocalTee(total_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(buf),
        ]);

        // Magic "TLX1"
        for (idx, byte) in b"TLX1".iter().enumerate() {
            self.extend([
                I::LocalGet(buf),
                I::I32Const(idx as i32),
                I::I32Const(*byte as i32),
                I::ArraySet(TY_BYTES),
            ]);
        }
        let header_fields = [
            (4, mode_count),
            (8, num_classes),
            (12, num_states),
            (16, rule_count),
            (20, off_mode_starts),
            (24, off_trans),
            (28, off_accept),
            (32, off_rule_kinds),
            (36, off_rule_flags),
        ];
        for (h_off, val_local) in header_fields {
            self.extend([I::I32Const(h_off), I::LocalSet(tmp_off)]);
            self.emit_write_u32_le(buf, tmp_off, val_local);
        }

        // Body sections
        self.extend([I::I32Const(TLX1_HEADER_LEN), I::LocalSet(tmp_off)]);
        self.emit_copy_int_array_as_le(p_byte_class, args[1], buf, tmp_off, 1);
        self.emit_copy_int_array_as_le(p_mode_starts, args[0], buf, off_mode_starts, 4);
        self.emit_copy_int_array_as_le(p_trans, args[4], buf, off_trans, 4);
        self.emit_copy_int_array_as_le(p_accept, args[5], buf, off_accept, 2);
        self.emit_copy_int_array_as_le(p_rule_kinds, args[6], buf, off_rule_kinds, 2);
        self.emit_copy_int_array_as_le(p_rule_flags, args[7], buf, off_rule_flags, 1);

        self.push_call_loc();
        self.extend([
            I::LocalGet(buf),
            I::RefAsNonNull,
            I::I32Const(0),
            I::LocalGet(total_len),
            I::StructNew(TY_BYTES_VAL),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn emit_dfa_step_core(
        &mut self,
        t_buf: u32,
        t_off: u32,
        mode_count: u32,
        num_classes: u32,
        off_mode_starts: u32,
        off_trans: u32,
        off_accept: u32,
        s_buf: u32,
        s_off: u32,
        s_len: u32,
        start_pos: u32,
        mode: u32,
        out_rule: u32,
        out_end: u32,
    ) {
        let state = self.local(ValType::I32);
        let i = self.local(ValType::I32);
        let cls = self.local(ValType::I32);
        let acc = self.local(ValType::I32);
        let addr = self.local(ValType::I32);

        self.extend([
            I::I32Const(0),
            I::LocalSet(out_rule),
            I::LocalGet(start_pos),
            I::LocalSet(out_end),
            // Guard: start_pos < s_len && mode < mode_count
            I::LocalGet(start_pos),
            I::LocalGet(s_len),
            I::I32LtU,
            I::LocalGet(mode),
            I::LocalGet(mode_count),
            I::I32LtU,
            I::I32And,
            I::If(BlockType::Empty),
            // state = mode_starts[mode]
            I::LocalGet(t_off),
            I::LocalGet(off_mode_starts),
            I::I32Add,
            I::LocalGet(mode),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u32_le(t_buf, addr, state);
        self.extend([
            I::LocalGet(start_pos),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(s_len),
            I::I32GeU,
            I::BrIf(1),
            // cls = byte_class[s_buf[s_off + i]]
            I::LocalGet(t_buf),
            I::LocalGet(t_off),
            I::I32Const(TLX1_HEADER_LEN),
            I::I32Add,
            I::LocalGet(s_buf),
            I::LocalGet(s_off),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(cls),
            // state = trans[state * num_classes + cls]
            I::LocalGet(t_off),
            I::LocalGet(off_trans),
            I::I32Add,
            I::LocalGet(state),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::LocalGet(cls),
            I::I32Add,
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u32_le(t_buf, addr, state);
        self.extend([
            I::LocalGet(state),
            I::I32Eqz,
            I::BrIf(1),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            // acc = accept[state]
            I::LocalGet(t_off),
            I::LocalGet(off_accept),
            I::I32Add,
            I::LocalGet(state),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u16_le(t_buf, addr, acc);
        self.extend([
            I::LocalGet(acc),
            I::If(BlockType::Empty),
            I::LocalGet(acc),
            I::LocalSet(out_rule),
            I::LocalGet(i),
            I::LocalSet(out_end),
            I::End,
            I::Br(0),
            I::End,
            I::End,
            I::End,
        ]);
    }

    fn emit_load_tlx1_header(
        &mut self,
        table_val: u32,
        t_buf: u32,
        t_off: u32,
        mode_count: u32,
        num_classes: u32,
        off_mode_starts: u32,
        off_trans: u32,
        off_accept: u32,
        off_rule_kinds: u32,
        off_rule_flags: u32,
    ) {
        let addr = self.local(ValType::I32);
        self.push_local(table_val);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 1 },
            I::LocalSet(t_buf),
        ]);
        self.push_local(table_val);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 2 },
            I::LocalSet(t_off),
        ]);
        let fields = [
            (4, mode_count),
            (8, num_classes),
            (20, off_mode_starts),
            (24, off_trans),
            (28, off_accept),
            (32, off_rule_kinds),
            (36, off_rule_flags),
        ];
        for (h_off, dst) in fields {
            self.extend([
                I::LocalGet(t_off),
                I::I32Const(h_off),
                I::I32Add,
                I::LocalSet(addr),
            ]);
            self.emit_read_u32_le(t_buf, addr, dst);
        }
    }

    fn lexer_dfa_step(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();

        let p_table = self.param(0);
        let p_src = self.param(1);
        let p_pos = self.param(2);
        let p_mode = self.param(3);

        let t_buf = self.local(ref_concrete(true, TY_BYTES));
        let t_off = self.local(ValType::I32);
        let mode_count = self.local(ValType::I32);
        let num_classes = self.local(ValType::I32);
        let off_mode_starts = self.local(ValType::I32);
        let off_trans = self.local(ValType::I32);
        let off_accept = self.local(ValType::I32);
        let off_rule_kinds = self.local(ValType::I32);
        let off_rule_flags = self.local(ValType::I32);

        self.emit_load_tlx1_header(
            p_table,
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_kinds,
            off_rule_flags,
        );

        let s_buf = self.local(ref_concrete(true, TY_BYTES));
        let s_off = self.local(ValType::I32);
        let s_len = self.local(ValType::I32);
        let pos = self.local(ValType::I32);
        let mode = self.local(ValType::I32);
        let pos64 = self.local(ValType::I64);
        let mode64 = self.local(ValType::I64);
        let out_rule = self.local(ValType::I32);
        let out_end = self.local(ValType::I32);
        let out_rule64 = self.local(ValType::I64);
        let out_end64 = self.local(ValType::I64);

        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 1 },
            I::LocalSet(s_buf),
        ]);
        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 2 },
            I::LocalSet(s_off),
        ]);
        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 3 },
            I::LocalGet(s_off),
            I::I32Sub,
            I::LocalSet(s_len),
        ]);
        self.push_local(p_pos);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalTee(pos64),
            I::I32WrapI64,
            I::LocalSet(pos),
        ]);
        self.push_local(p_mode);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::LocalTee(mode64),
            I::I32WrapI64,
            I::LocalSet(mode),
        ]);

        // Guard negative pos/mode
        self.extend([
            I::LocalGet(pos64),
            I::I64Const(0),
            I::I64LtS,
            I::LocalGet(mode64),
            I::I64Const(0),
            I::I64LtS,
            I::I32Or,
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(out_rule),
            I::LocalGet(pos),
            I::LocalSet(out_end),
            I::Else,
        ]);
        self.emit_dfa_step_core(
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            s_buf,
            s_off,
            s_len,
            pos,
            mode,
            out_rule,
            out_end,
        );
        self.emit(I::End);

        self.extend([
            I::LocalGet(out_rule),
            I::I64ExtendI32U,
            I::LocalSet(out_rule64),
            I::LocalGet(out_end),
            I::I64ExtendI32U,
            I::LocalSet(out_end64),
        ]);
        let r_val = self.scalar_int_from(node, out_rule64)?;
        let p_val = self.scalar_int_from(node, out_end64)?;
        self.build_struct_from_locals(node, output, &[r_val, p_val])
    }

    fn lexer_dfa_lex_all(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let out_fields = self.mir.types[output.index()].arguments.clone();
        let tok_arr_ty = out_fields[0];
        let dyn_arr_ty = out_fields[1];
        let pair_ty = self.mir.types[tok_arr_ty.index()].arguments[0];
        let tok_back_w = self.types.layouts[tok_arr_ty.index()].backing_arr.unwrap();
        let dyn_back_w = self.types.layouts[dyn_arr_ty.index()].backing_arr.unwrap();
        let pair_w = self.types.wasm_type(pair_ty).unwrap();

        let p_table = self.param(0);
        let p_src = self.param(1);
        let p_init_mode = self.param(2);
        let p_err_kind = self.param(3);

        let t_buf = self.local(ref_concrete(true, TY_BYTES));
        let t_off = self.local(ValType::I32);
        let mode_count = self.local(ValType::I32);
        let num_classes = self.local(ValType::I32);
        let off_mode_starts = self.local(ValType::I32);
        let off_trans = self.local(ValType::I32);
        let off_accept = self.local(ValType::I32);
        let off_rule_kinds = self.local(ValType::I32);
        let off_rule_flags = self.local(ValType::I32);

        self.emit_load_tlx1_header(
            p_table,
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_kinds,
            off_rule_flags,
        );

        let s_buf = self.local(ref_concrete(true, TY_BYTES));
        let s_off = self.local(ValType::I32);
        let s_len = self.local(ValType::I32);
        let init_mode = self.local(ValType::I32);
        let err_kind = self.local(ValType::I32);

        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 1 },
            I::LocalSet(s_buf),
        ]);
        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 2 },
            I::LocalSet(s_off),
        ]);
        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 3 },
            I::LocalGet(s_off),
            I::I32Sub,
            I::LocalSet(s_len),
        ]);
        self.push_local(p_init_mode);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(init_mode),
        ]);
        self.push_local(p_err_kind);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(err_kind),
        ]);

        // Dynamic output backing arrays (initial cap 32, doubling via ArrayCopy)
        let tok_back = self.local(ref_concrete(true, tok_back_w));
        let tok_cap = self.local(ValType::I32);
        let tok_cnt = self.local(ValType::I32);
        let dyn_back = self.local(ref_concrete(true, dyn_back_w));
        let dyn_cap = self.local(ValType::I32);
        let dyn_cnt = self.local(ValType::I32);

        let pos = self.local(ValType::I32);
        let rule_id = self.local(ValType::I32);
        let next_pos = self.local(ValType::I32);
        let kind = self.local(ValType::I32);
        let flags = self.local(ValType::I32);
        let step_len = self.local(ValType::I32);
        let lead = self.local(ValType::I32);
        let addr = self.local(ValType::I32);
        let kind_v = self.local(ref_concrete(true, TY_INT));
        let len_v = self.local(ref_concrete(true, TY_INT));
        let pair_v = self.local(ref_concrete(true, pair_w));
        let str_v = self.local(ref_concrete(true, TY_STR));
        let n_tok_back = self.local(ref_concrete(true, tok_back_w));
        let n_dyn_back = self.local(ref_concrete(true, dyn_back_w));
        let new_cap = self.local(ValType::I32);

        self.extend([
            I::I32Const(32),
            I::LocalTee(tok_cap),
            I::ArrayNewDefault(tok_back_w),
            I::LocalSet(tok_back),
            I::I32Const(0),
            I::LocalSet(tok_cnt),
            I::I32Const(32),
            I::LocalTee(dyn_cap),
            I::ArrayNewDefault(dyn_back_w),
            I::LocalSet(dyn_back),
            I::I32Const(0),
            I::LocalSet(dyn_cnt),
            I::I32Const(0),
            I::LocalSet(pos),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalGet(s_len),
            I::I32GeU,
            I::BrIf(1),
        ]);

        self.emit_dfa_step_core(
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            s_buf,
            s_off,
            s_len,
            pos,
            init_mode,
            rule_id,
            next_pos,
        );

        // Matched rule_id > 0 && next_pos > pos?
        self.extend([
            I::LocalGet(rule_id),
            I::I32Const(0),
            I::I32GtU,
            I::LocalGet(next_pos),
            I::LocalGet(pos),
            I::I32GtU,
            I::I32And,
            I::If(BlockType::Empty),
            // kind = rule_kinds[rule_id - 1]
            I::LocalGet(t_off),
            I::LocalGet(off_rule_kinds),
            I::I32Add,
            I::LocalGet(rule_id),
            I::I32Const(1),
            I::I32Sub,
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u16_le(t_buf, addr, kind);
        // flags = rule_flags[rule_id - 1]
        self.extend([
            I::LocalGet(t_buf),
            I::LocalGet(t_off),
            I::LocalGet(off_rule_flags),
            I::I32Add,
            I::LocalGet(rule_id),
            I::I32Const(1),
            I::I32Sub,
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(flags),
            I::LocalGet(next_pos),
            I::LocalGet(pos),
            I::I32Sub,
            I::LocalSet(step_len),
            // If NOT skip ((flags & 2) == 0), append token (+ optional dynamic text)
            I::LocalGet(flags),
            I::I32Const(2),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            // Grow tok_back if needed
            I::LocalGet(tok_cnt),
            I::LocalGet(tok_cap),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(tok_cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalTee(new_cap),
            I::ArrayNewDefault(tok_back_w),
            I::LocalTee(n_tok_back),
            I::I32Const(0),
            I::LocalGet(tok_back),
            I::I32Const(0),
            I::LocalGet(tok_cnt),
            I::ArrayCopy { array_type_index_dst: tok_back_w, array_type_index_src: tok_back_w },
            I::LocalGet(n_tok_back),
            I::LocalSet(tok_back),
            I::LocalGet(new_cap),
            I::LocalSet(tok_cap),
            I::End,
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(kind),
            I::I64ExtendI32U,
            I::StructNew(TY_INT),
            I::LocalSet(kind_v),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(step_len),
            I::I64ExtendI32U,
            I::StructNew(TY_INT),
            I::LocalSet(len_v),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(kind_v),
            I::RefAsNonNull,
            I::LocalGet(len_v),
            I::RefAsNonNull,
            I::StructNew(pair_w),
            I::LocalSet(pair_v),
            I::LocalGet(tok_back),
            I::LocalGet(tok_cnt),
            I::LocalGet(pair_v),
            I::RefAsNonNull,
            I::ArraySet(tok_back_w),
            I::LocalGet(tok_cnt),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(tok_cnt),
            // If IS_DYNAMIC ((flags & 1) != 0), push zero-copy string slice
            I::LocalGet(flags),
            I::I32Const(1),
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(dyn_cnt),
            I::LocalGet(dyn_cap),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(dyn_cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalTee(new_cap),
            I::ArrayNewDefault(dyn_back_w),
            I::LocalTee(n_dyn_back),
            I::I32Const(0),
            I::LocalGet(dyn_back),
            I::I32Const(0),
            I::LocalGet(dyn_cnt),
            I::ArrayCopy { array_type_index_dst: dyn_back_w, array_type_index_src: dyn_back_w },
            I::LocalGet(n_dyn_back),
            I::LocalSet(dyn_back),
            I::LocalGet(new_cap),
            I::LocalSet(dyn_cap),
            I::End,
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(s_buf),
            I::RefAsNonNull,
            I::LocalGet(s_off),
            I::LocalGet(pos),
            I::I32Add,
            I::LocalGet(s_off),
            I::LocalGet(next_pos),
            I::I32Add,
            I::StructNew(TY_STR),
            I::LocalSet(str_v),
            I::LocalGet(dyn_back),
            I::LocalGet(dyn_cnt),
            I::LocalGet(str_v),
            I::RefAsNonNull,
            I::ArraySet(dyn_back_w),
            I::LocalGet(dyn_cnt),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(dyn_cnt),
            I::End,
            I::End, // end if not skip
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::Else,
            // No match: lossless single UTF-8 char Error token
            I::LocalGet(s_buf),
            I::LocalGet(s_off),
            I::LocalGet(pos),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(lead),
            I::I32Const(0x80),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(1),
            I::Else,
            I::LocalGet(lead),
            I::I32Const(0xE0),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(2),
            I::Else,
            I::LocalGet(lead),
            I::I32Const(0xF0),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(3),
            I::Else,
            I::I32Const(4),
            I::End,
            I::End,
            I::End,
            I::LocalSet(step_len),
            // Clamp step_len to remaining bytes
            I::LocalGet(pos),
            I::LocalGet(step_len),
            I::I32Add,
            I::LocalGet(s_len),
            I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(s_len),
            I::LocalGet(pos),
            I::I32Sub,
            I::LocalSet(step_len),
            I::End,
            // Grow tok_back
            I::LocalGet(tok_cnt),
            I::LocalGet(tok_cap),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(tok_cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalTee(new_cap),
            I::ArrayNewDefault(tok_back_w),
            I::LocalTee(n_tok_back),
            I::I32Const(0),
            I::LocalGet(tok_back),
            I::I32Const(0),
            I::LocalGet(tok_cnt),
            I::ArrayCopy { array_type_index_dst: tok_back_w, array_type_index_src: tok_back_w },
            I::LocalGet(n_tok_back),
            I::LocalSet(tok_back),
            I::LocalGet(new_cap),
            I::LocalSet(tok_cap),
            I::End,
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(err_kind),
            I::I64ExtendI32U,
            I::StructNew(TY_INT),
            I::LocalSet(kind_v),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(step_len),
            I::I64ExtendI32U,
            I::StructNew(TY_INT),
            I::LocalSet(len_v),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(kind_v),
            I::RefAsNonNull,
            I::LocalGet(len_v),
            I::RefAsNonNull,
            I::StructNew(pair_w),
            I::LocalSet(pair_v),
            I::LocalGet(tok_back),
            I::LocalGet(tok_cnt),
            I::LocalGet(pair_v),
            I::RefAsNonNull,
            I::ArraySet(tok_back_w),
            I::LocalGet(tok_cnt),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(tok_cnt),
            // Grow dyn_back
            I::LocalGet(dyn_cnt),
            I::LocalGet(dyn_cap),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(dyn_cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalTee(new_cap),
            I::ArrayNewDefault(dyn_back_w),
            I::LocalTee(n_dyn_back),
            I::I32Const(0),
            I::LocalGet(dyn_back),
            I::I32Const(0),
            I::LocalGet(dyn_cnt),
            I::ArrayCopy { array_type_index_dst: dyn_back_w, array_type_index_src: dyn_back_w },
            I::LocalGet(n_dyn_back),
            I::LocalSet(dyn_back),
            I::LocalGet(new_cap),
            I::LocalSet(dyn_cap),
            I::End,
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(s_buf),
            I::RefAsNonNull,
            I::LocalGet(s_off),
            I::LocalGet(pos),
            I::I32Add,
            I::LocalGet(s_off),
            I::LocalGet(pos),
            I::I32Add,
            I::LocalGet(step_len),
            I::I32Add,
            I::StructNew(TY_STR),
            I::LocalSet(str_v),
            I::LocalGet(dyn_back),
            I::LocalGet(dyn_cnt),
            I::LocalGet(str_v),
            I::RefAsNonNull,
            I::ArraySet(dyn_back_w),
            I::LocalGet(dyn_cnt),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(dyn_cnt),
            I::LocalGet(pos),
            I::LocalGet(step_len),
            I::I32Add,
            I::LocalSet(pos),
            I::End, // end match / no-match
            I::Br(0),
            I::End, // end loop
            I::End, // end block
        ]);

        let zero = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(zero)]);
        let tok_view = self.finish_array_view(node, tok_arr_ty, tok_back, zero, tok_cnt)?;
        let dyn_view = self.finish_array_view(node, dyn_arr_ty, dyn_back, zero, dyn_cnt)?;
        self.build_struct_from_locals(node, output, &[tok_view, dyn_view])
    }
}
