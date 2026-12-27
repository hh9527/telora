//! Pure-WasmGC implementations for `std/lexer` (native module 43).
//! Standardized `"TLX2"` binary stateful DFA jump table packer & zero-callback runner
//! with fixed 8-byte `(mode, param)` stack frames and zero host imports.
use crate::{
    emit::Emitter,
    types::{TY_BYTES, TY_BYTES_VAL, TY_I32_ARR, TY_INT, TY_STR, ref_concrete},
};
use wasm_encoder::{BlockType, Instruction as I, ValType};

const TLX2_HEADER_LEN: i32 = 40;
const TLX2_BYTE_CLASS_LEN: i32 = 256;
const TLX2_OFF_MODE_STARTS: i32 = TLX2_HEADER_LEN + TLX2_BYTE_CLASS_LEN; // 296
const RULE_ACTION_STRIDE: i32 = 8;
const MAX_STACK_FRAMES: i32 = 256;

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

    pub(crate) fn emit_write_u16_le(&mut self, buf: u32, off: u32, val: u32) {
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

    pub(crate) fn emit_write_u32_le(&mut self, buf: u32, off: u32, val: u32) {
        for byte_idx in 0..4 {
            self.extend([I::LocalGet(buf), I::LocalGet(off)]);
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

    pub(crate) fn emit_read_u16_le(&mut self, buf: u32, off: u32, dst: u32) {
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

    pub(crate) fn emit_read_u32_le(&mut self, buf: u32, off: u32, dst: u32) {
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

    pub(crate) fn emit_copy_int_array_as_le(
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

    fn emit_pack_rule_actions(
        &mut self,
        src_arr_local: u32,
        arr_ty: telora_core::mir::TypeId,
        rule_count: u32,
        dst_buf: u32,
        base_off: u32,
    ) {
        let (view_w, arr_w, start, _len) = self.array_len_parts(src_arr_local, arr_ty);
        let back = self.local(ref_concrete(true, arr_w));
        let r = self.local(ValType::I32);
        let src_i = self.local(ValType::I32);
        let dst_off = self.local(ValType::I32);
        let val = self.local(ValType::I32);
        let sub_off = self.local(ValType::I32);

        self.push_local(src_arr_local);
        self.extend([
            I::StructGet { struct_type_index: view_w, field_index: 1 },
            I::LocalSet(back),
            I::I32Const(0),
            I::LocalSet(r),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(r),
            I::LocalGet(rule_count),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(start),
            I::LocalGet(r),
            I::I32Const(6),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(src_i),
            I::LocalGet(base_off),
            I::LocalGet(r),
            I::I32Const(RULE_ACTION_STRIDE),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(dst_off),
        ]);

        // +0..+2: kind_id (u16), +2..+4: alt_kind_id (u16)
        for (src_delta, dst_delta) in [(0i32, 0i32), (1, 2)] {
            self.extend([
                I::LocalGet(back),
                I::LocalGet(src_i),
            ]);
            if src_delta > 0 {
                self.extend([I::I32Const(src_delta), I::I32Add]);
            }
            self.extend([
                I::ArrayGet(arr_w),
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::I32WrapI64,
                I::LocalSet(val),
                I::LocalGet(dst_off),
            ]);
            if dst_delta > 0 {
                self.extend([I::I32Const(dst_delta), I::I32Add]);
            }
            self.emit(I::LocalSet(sub_off));
            self.emit_write_u16_le(dst_buf, sub_off, val);
        }

        // +4: flags (u8), +5: op (u8), +6: arg_mode (u8), +7: arg_param (u8)
        for (src_delta, dst_delta) in [(2i32, 4i32), (3, 5), (4, 6), (5, 7)] {
            self.extend([
                I::LocalGet(dst_buf),
                I::LocalGet(dst_off),
                I::I32Const(dst_delta),
                I::I32Add,
                I::LocalGet(back),
                I::LocalGet(src_i),
                I::I32Const(src_delta),
                I::I32Add,
                I::ArrayGet(arr_w),
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::I32WrapI64,
                I::I32Const(0xFF),
                I::I32And,
                I::ArraySet(TY_BYTES),
            ]);
        }

        self.extend([
            I::LocalGet(r),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(r),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn lexer_pack_dfa_table(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()].arguments.clone();
        // (mode_starts, byte_class, num_classes, num_states, trans, accept, rule_actions[6*rule_count])
        let p_mode_starts = self.param(0);
        let p_byte_class = self.param(1);
        let p_num_classes = self.param(2);
        let p_num_states = self.param(3);
        let p_trans = self.param(4);
        let p_accept = self.param(5);
        let p_rule_actions = self.param(6);

        let (_, _, _, mode_count) = self.array_len_parts(p_mode_starts, args[0]);
        let (_, _, _, ra_len) = self.array_len_parts(p_rule_actions, args[6]);

        let rule_count = self.local(ValType::I32);
        let num_classes = self.local(ValType::I32);
        let num_states = self.local(ValType::I32);
        let off_mode_starts = self.local(ValType::I32);
        let off_trans = self.local(ValType::I32);
        let off_accept = self.local(ValType::I32);
        let off_rule_actions = self.local(ValType::I32);
        let total_len = self.local(ValType::I32);
        let zero = self.local(ValType::I32);
        let buf = self.local(ref_concrete(true, TY_BYTES));
        let tmp_off = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_BYTES_VAL));

        self.extend([
            I::LocalGet(ra_len),
            I::I32Const(6),
            I::I32DivU,
            I::LocalSet(rule_count),
            I::I32Const(0),
            I::LocalSet(zero),
        ]);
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

        // Compute section offsets (row-dedup u16 when num_states <= 65535, else legacy flat u32)
        let use_dedup = self.local(ValType::I32);
        let flags_hdr = self.local(ValType::I32);
        let off_rows = self.local(ValType::I32);
        let trans_len = self.local(ValType::I32);
        let trans_i32 = self.local(ref_concrete(true, TY_I32_ARR));
        let row_map = self.local(ref_concrete(true, TY_I32_ARR));
        let uniq_states = self.local(ref_concrete(true, TY_I32_ARR));
        let num_uniq = self.local(ValType::I32);
        let ht_cap = self.local(ValType::I32);
        let ht_mask = self.local(ValType::I32);
        let htab = self.local(ref_concrete(true, TY_I32_ARR));
        let (t_view_w, t_arr_w, t_start, _) = self.array_len_parts(p_trans, args[4]);
        let t_back = self.local(ref_concrete(true, t_arr_w));
        let st_i = self.local(ValType::I32);
        let cl_i = self.local(ValType::I32);
        let row_base = self.local(ValType::I32);
        let cand_base = self.local(ValType::I32);
        let h = self.local(ValType::I32);
        let slot = self.local(ValType::I32);
        let cand = self.local(ValType::I32);
        let eq_flag = self.local(ValType::I32);
        let rid = self.local(ValType::I32);
        let w_val = self.local(ValType::I32);
        let w_off = self.local(ValType::I32);

        self.extend([
            I::I32Const(TLX2_OFF_MODE_STARTS),
            I::LocalTee(off_mode_starts),
            I::LocalGet(mode_count),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(off_trans),
            I::LocalGet(num_states),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::LocalSet(trans_len),
            I::LocalGet(num_states),
            I::I32Const(65535),
            I::I32LeU,
            I::LocalSet(use_dedup),
            I::I32Const(0),
            I::LocalSet(flags_hdr),
            I::I32Const(0),
            I::LocalSet(off_rows),
            I::I32Const(0),
            I::LocalSet(num_uniq),
            I::LocalGet(use_dedup),
            I::If(BlockType::Empty),
            // 1) Unpack p_trans into flat unboxed TY_I32_ARR
            I::LocalGet(trans_len),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(trans_i32),
        ]);
        self.push_local(p_trans);
        self.extend([
            I::StructGet { struct_type_index: t_view_w, field_index: 1 },
            I::LocalSet(t_back),
            I::I32Const(0),
            I::LocalSet(st_i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(st_i),
            I::LocalGet(trans_len),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(trans_i32),
            I::LocalGet(st_i),
            I::LocalGet(t_back),
            I::LocalGet(t_start),
            I::LocalGet(st_i),
            I::I32Add,
            I::ArrayGet(t_arr_w),
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(st_i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(st_i),
            I::Br(0),
            I::End,
            I::End,
            // 2) Allocate power-of-2 open-addressed hash table filled with -1
            I::I32Const(16),
            I::LocalSet(ht_cap),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(ht_cap),
            I::LocalGet(num_states),
            I::I32Const(2),
            I::I32Mul,
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(ht_cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalSet(ht_cap),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(ht_cap),
            I::I32Const(1),
            I::I32Sub,
            I::LocalSet(ht_mask),
            I::LocalGet(ht_cap),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(htab),
            I::I32Const(0),
            I::LocalSet(st_i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(st_i),
            I::LocalGet(ht_cap),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(htab),
            I::LocalGet(st_i),
            I::I32Const(-1),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(st_i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(st_i),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(num_states),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(row_map),
            I::LocalGet(num_states),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(uniq_states),
            I::I32Const(0),
            I::LocalSet(num_uniq),
            // 3) Deduplicate rows in strictly ascending state order (deterministic parity with JS)
            I::I32Const(0),
            I::LocalSet(st_i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(st_i),
            I::LocalGet(num_states),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(st_i),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::LocalSet(row_base),
            I::I32Const(0),
            I::LocalSet(h),
            I::I32Const(0),
            I::LocalSet(cl_i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(cl_i),
            I::LocalGet(num_classes),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(h),
            I::I32Const(31),
            I::I32Mul,
            I::LocalGet(trans_i32),
            I::LocalGet(row_base),
            I::LocalGet(cl_i),
            I::I32Add,
            I::ArrayGet(TY_I32_ARR),
            I::I32Add,
            I::LocalSet(h),
            I::LocalGet(cl_i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(cl_i),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(h),
            I::LocalGet(ht_mask),
            I::I32And,
            I::LocalSet(slot),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(htab),
            I::LocalGet(slot),
            I::ArrayGet(TY_I32_ARR),
            I::LocalTee(cand),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            // Insert new unique row
            I::LocalGet(htab),
            I::LocalGet(slot),
            I::LocalGet(num_uniq),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(uniq_states),
            I::LocalGet(num_uniq),
            I::LocalGet(st_i),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(row_map),
            I::LocalGet(st_i),
            I::LocalGet(num_uniq),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(num_uniq),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(num_uniq),
            I::Br(2),
            I::End,
            // Compare row `st_i` against `uniq_states[cand]`
            I::LocalGet(uniq_states),
            I::LocalGet(cand),
            I::ArrayGet(TY_I32_ARR),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::LocalSet(cand_base),
            I::I32Const(1),
            I::LocalSet(eq_flag),
            I::I32Const(0),
            I::LocalSet(cl_i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(cl_i),
            I::LocalGet(num_classes),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(trans_i32),
            I::LocalGet(row_base),
            I::LocalGet(cl_i),
            I::I32Add,
            I::ArrayGet(TY_I32_ARR),
            I::LocalGet(trans_i32),
            I::LocalGet(cand_base),
            I::LocalGet(cl_i),
            I::I32Add,
            I::ArrayGet(TY_I32_ARR),
            I::I32Ne,
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(eq_flag),
            I::Br(2),
            I::End,
            I::LocalGet(cl_i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(cl_i),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(eq_flag),
            I::If(BlockType::Empty),
            I::LocalGet(row_map),
            I::LocalGet(st_i),
            I::LocalGet(cand),
            I::ArraySet(TY_I32_ARR),
            I::Br(2),
            I::End,
            I::LocalGet(slot),
            I::I32Const(1),
            I::I32Add,
            I::LocalGet(ht_mask),
            I::I32And,
            I::LocalSet(slot),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(st_i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(st_i),
            I::Br(0),
            I::End,
            I::End,
            // Compute compressed offsets & flags_hdr = 1 | (num_uniq << 8)
            I::I32Const(1),
            I::LocalGet(num_uniq),
            I::I32Const(8),
            I::I32Shl,
            I::I32Or,
            I::LocalSet(flags_hdr),
            I::LocalGet(off_trans),
            I::LocalGet(num_states),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_rows),
            I::LocalGet(num_uniq),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(off_accept),
            I::Else,
            I::LocalGet(off_trans),
            I::LocalGet(trans_len),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(off_accept),
            I::End,
            I::LocalGet(off_accept),
            I::LocalGet(num_states),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_rule_actions),
            I::LocalGet(rule_count),
            I::I32Const(RULE_ACTION_STRIDE),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(total_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(buf),
        ]);

        let _ = zero;

        // Magic "TLX2"
        for (idx, byte) in b"TLX2".iter().enumerate() {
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
            (32, off_rule_actions),
            (36, flags_hdr),
        ];
        for (h_off, val_local) in header_fields {
            self.extend([I::I32Const(h_off), I::LocalSet(tmp_off)]);
            self.emit_write_u32_le(buf, tmp_off, val_local);
        }

        // Body sections
        self.extend([I::I32Const(TLX2_HEADER_LEN), I::LocalSet(tmp_off)]);
        self.emit_copy_int_array_as_le(p_byte_class, args[1], buf, tmp_off, 1);
        self.emit_copy_int_array_as_le(p_mode_starts, args[0], buf, off_mode_starts, 4);

        self.extend([I::LocalGet(use_dedup), I::If(BlockType::Empty)]);
        // Write row_map[0..num_states] as u16 LE at off_trans
        self.extend([
            I::I32Const(0), I::LocalSet(st_i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(st_i), I::LocalGet(num_states), I::I32GeU, I::BrIf(1),
            I::LocalGet(row_map), I::LocalGet(st_i), I::ArrayGet(TY_I32_ARR), I::LocalSet(w_val),
            I::LocalGet(off_trans), I::LocalGet(st_i), I::I32Const(2), I::I32Mul, I::I32Add, I::LocalSet(w_off),
        ]);
        self.emit_write_u16_le(buf, w_off, w_val);
        self.extend([
            I::LocalGet(st_i), I::I32Const(1), I::I32Add, I::LocalSet(st_i),
            I::Br(0), I::End, I::End,
            // Write unique rows[0..num_uniq][0..num_classes] as u16 LE at off_rows
            I::I32Const(0), I::LocalSet(rid),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(rid), I::LocalGet(num_uniq), I::I32GeU, I::BrIf(1),
            I::LocalGet(uniq_states), I::LocalGet(rid), I::ArrayGet(TY_I32_ARR),
            I::LocalGet(num_classes), I::I32Mul, I::LocalSet(row_base),
            I::LocalGet(off_rows), I::LocalGet(rid), I::LocalGet(num_classes), I::I32Mul,
            I::I32Const(2), I::I32Mul, I::I32Add, I::LocalSet(cand_base),
            I::I32Const(0), I::LocalSet(cl_i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(cl_i), I::LocalGet(num_classes), I::I32GeU, I::BrIf(1),
            I::LocalGet(trans_i32), I::LocalGet(row_base), I::LocalGet(cl_i), I::I32Add,
            I::ArrayGet(TY_I32_ARR), I::LocalSet(w_val),
            I::LocalGet(cand_base), I::LocalGet(cl_i), I::I32Const(2), I::I32Mul, I::I32Add, I::LocalSet(w_off),
        ]);
        self.emit_write_u16_le(buf, w_off, w_val);
        self.extend([
            I::LocalGet(cl_i), I::I32Const(1), I::I32Add, I::LocalSet(cl_i),
            I::Br(0), I::End, I::End,
            I::LocalGet(rid), I::I32Const(1), I::I32Add, I::LocalSet(rid),
            I::Br(0), I::End, I::End,
            I::Else,
        ]);
        self.emit_copy_int_array_as_le(p_trans, args[4], buf, off_trans, 4);
        self.emit(I::End);

        self.emit_copy_int_array_as_le(p_accept, args[5], buf, off_accept, 2);
        self.emit_pack_rule_actions(p_rule_actions, args[6], rule_count, buf, off_rule_actions);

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

    pub(crate) fn emit_dfa_step_core(
        &mut self,
        t_buf: u32,
        t_off: u32,
        mode_count: u32,
        num_classes: u32,
        off_mode_starts: u32,
        off_trans: u32,
        off_accept: u32,
        row_dedup: u32,
        off_rows: u32,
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
            I::LocalGet(start_pos),
            I::LocalGet(s_len),
            I::I32LtU,
            I::LocalGet(mode),
            I::LocalGet(mode_count),
            I::I32LtU,
            I::I32And,
            I::If(BlockType::Empty),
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
            I::LocalGet(t_buf),
            I::LocalGet(t_off),
            I::I32Const(TLX2_HEADER_LEN),
            I::I32Add,
            I::LocalGet(s_buf),
            I::LocalGet(s_off),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(cls),
            I::LocalGet(row_dedup),
            I::If(BlockType::Empty),
            I::LocalGet(t_off),
            I::LocalGet(off_trans),
            I::I32Add,
            I::LocalGet(state),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u16_le(t_buf, addr, state);
        self.extend([
            I::LocalGet(t_off),
            I::LocalGet(off_rows),
            I::I32Add,
            I::LocalGet(state),
            I::LocalGet(num_classes),
            I::I32Mul,
            I::LocalGet(cls),
            I::I32Add,
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u16_le(t_buf, addr, state);
        self.extend([
            I::Else,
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
            I::End,
            I::LocalGet(state),
            I::I32Eqz,
            I::BrIf(1),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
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

    pub(crate) fn emit_load_tlx2_header(
        &mut self,
        table_val: u32,
        t_buf: u32,
        t_off: u32,
        mode_count: u32,
        num_classes: u32,
        off_mode_starts: u32,
        off_trans: u32,
        off_accept: u32,
        off_rule_actions: u32,
        row_dedup: u32,
        off_rows: u32,
    ) {
        let addr = self.local(ValType::I32);
        let num_states = self.local(ValType::I32);
        let flags = self.local(ValType::I32);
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
            (12, num_states),
            (20, off_mode_starts),
            (24, off_trans),
            (28, off_accept),
            (32, off_rule_actions),
            (36, flags),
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
        self.extend([
            I::LocalGet(flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(row_dedup),
            I::LocalGet(off_trans),
            I::LocalGet(num_states),
            I::I32Const(2),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(off_rows),
        ]);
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
        let off_rule_actions = self.local(ValType::I32);
        let row_dedup = self.local(ValType::I32);
        let off_rows = self.local(ValType::I32);

        self.emit_load_tlx2_header(
            p_table,
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_actions,
            row_dedup,
            off_rows,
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
            row_dedup,
            off_rows,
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

    #[allow(clippy::too_many_arguments)]
    fn emit_push_tok(
        &mut self,
        tok_back: u32,
        tok_cap: u32,
        tok_cnt: u32,
        tok_back_w: u32,
        pair_w: u32,
        dyn_back: u32,
        dyn_cap: u32,
        dyn_cnt: u32,
        dyn_back_w: u32,
        s_buf: u32,
        s_off: u32,
        kind_l: u32,
        is_dyn_l: u32,
        start_l: u32,
        end_l: u32,
    ) {
        let new_cap = self.local(ValType::I32);
        let n_tok_back = self.local(ref_concrete(true, tok_back_w));
        let n_dyn_back = self.local(ref_concrete(true, dyn_back_w));
        let kind_v = self.local(ref_concrete(true, TY_INT));
        let len_v = self.local(ref_concrete(true, TY_INT));
        let pair_v = self.local(ref_concrete(true, pair_w));
        let str_v = self.local(ref_concrete(true, TY_STR));

        self.extend([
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
            I::LocalGet(kind_l),
            I::I64ExtendI32U,
            I::StructNew(TY_INT),
            I::LocalSet(kind_v),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(end_l),
            I::LocalGet(start_l),
            I::I32Sub,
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
            I::LocalGet(is_dyn_l),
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
            I::LocalGet(start_l),
            I::I32Add,
            I::LocalGet(s_off),
            I::LocalGet(end_l),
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
        ]);
    }

    pub(crate) fn emit_stack_push(&mut self, stack_buf: u32, sp: u32, cur_mode: u32, cur_param: u32) {
        let addr = self.local(ValType::I32);
        self.extend([
            I::LocalGet(sp),
            I::I32Const(MAX_STACK_FRAMES),
            I::I32LtU,
            I::If(BlockType::Empty),
            I::LocalGet(sp),
            I::I32Const(8),
            I::I32Mul,
            I::LocalSet(addr),
        ]);
        self.emit_write_u32_le(stack_buf, addr, cur_mode);
        self.extend([I::LocalGet(addr), I::I32Const(4), I::I32Add, I::LocalSet(addr)]);
        self.emit_write_u32_le(stack_buf, addr, cur_param);
        self.extend([
            I::LocalGet(sp),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(sp),
            I::End,
        ]);
    }

    pub(crate) fn emit_stack_pop(&mut self, stack_buf: u32, sp: u32, cur_mode: u32, cur_param: u32) {
        let addr = self.local(ValType::I32);
        self.extend([
            I::LocalGet(sp),
            I::I32Const(0),
            I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(sp),
            I::I32Const(1),
            I::I32Sub,
            I::LocalTee(sp),
            I::I32Const(8),
            I::I32Mul,
            I::LocalSet(addr),
        ]);
        self.emit_read_u32_le(stack_buf, addr, cur_mode);
        self.extend([I::LocalGet(addr), I::I32Const(4), I::I32Add, I::LocalSet(addr)]);
        self.emit_read_u32_le(stack_buf, addr, cur_param);
        self.emit(I::End);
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
        let off_rule_actions = self.local(ValType::I32);
        let row_dedup = self.local(ValType::I32);
        let off_rows = self.local(ValType::I32);

        self.emit_load_tlx2_header(
            p_table,
            t_buf,
            t_off,
            mode_count,
            num_classes,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_actions,
            row_dedup,
            off_rows,
        );

        let s_buf = self.local(ref_concrete(true, TY_BYTES));
        let s_off = self.local(ValType::I32);
        let s_len = self.local(ValType::I32);
        let cur_mode = self.local(ValType::I32);
        let cur_param = self.local(ValType::I32);
        let err_kind = self.local(ValType::I32);
        let stack_buf = self.local(ref_concrete(true, TY_BYTES));
        let sp = self.local(ValType::I32);
        let span_start = self.local(ValType::I32);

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
            I::LocalSet(cur_mode),
        ]);
        self.push_local(p_err_kind);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(err_kind),
        ]);

        let tok_back = self.local(ref_concrete(true, tok_back_w));
        let tok_cap = self.local(ValType::I32);
        let tok_cnt = self.local(ValType::I32);
        let dyn_back = self.local(ref_concrete(true, dyn_back_w));
        let dyn_cap = self.local(ValType::I32);
        let dyn_cnt = self.local(ValType::I32);

        let pos = self.local(ValType::I32);
        let rule_id = self.local(ValType::I32);
        let next_pos = self.local(ValType::I32);
        let addr = self.local(ValType::I32);
        let act_kind = self.local(ValType::I32);
        let act_alt_kind = self.local(ValType::I32);
        let act_flags = self.local(ValType::I32);
        let act_op = self.local(ValType::I32);
        let act_arg_mode = self.local(ValType::I32);
        let act_arg_param = self.local(ValType::I32);

        let e_kind = self.local(ValType::I32);
        let e_dyn = self.local(ValType::I32);
        let e_start = self.local(ValType::I32);
        let e_end = self.local(ValType::I32);
        let cand = self.local(ValType::I32);
        let step_len = self.local(ValType::I32);
        let lead = self.local(ValType::I32);
        let one_l = self.local(ValType::I32);

        self.extend([
            I::I32Const(1),
            I::LocalSet(one_l),
            I::I32Const(MAX_STACK_FRAMES * 8),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(stack_buf),
            I::I32Const(0),
            I::LocalSet(sp),
            I::I32Const(0),
            I::LocalSet(cur_param),
            I::I32Const(-1),
            I::LocalSet(span_start),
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
            row_dedup,
            off_rows,
            s_buf,
            s_off,
            s_len,
            pos,
            cur_mode,
            rule_id,
            next_pos,
        );

        self.extend([
            I::LocalGet(rule_id),
            I::I32Const(0),
            I::I32GtU,
            I::LocalGet(next_pos),
            I::LocalGet(pos),
            I::I32GtU,
            I::I32And,
            I::If(BlockType::Empty),
            // Load 8-byte RuleAction at t_off + off_rule_actions + (rule_id - 1) * 8
            I::LocalGet(t_off),
            I::LocalGet(off_rule_actions),
            I::I32Add,
            I::LocalGet(rule_id),
            I::I32Const(1),
            I::I32Sub,
            I::I32Const(RULE_ACTION_STRIDE),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(addr),
        ]);
        self.emit_read_u16_le(t_buf, addr, act_kind);
        self.extend([I::LocalGet(addr), I::I32Const(2), I::I32Add, I::LocalSet(addr)]);
        self.emit_read_u16_le(t_buf, addr, act_alt_kind);
        // Back up addr to base of RuleAction
        self.extend([
            I::LocalGet(addr),
            I::I32Const(2),
            I::I32Sub,
            I::LocalSet(addr),
            I::LocalGet(t_buf),
            I::LocalGet(addr),
            I::I32Const(4),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(act_flags),
            I::LocalGet(t_buf),
            I::LocalGet(addr),
            I::I32Const(5),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(act_op),
            I::LocalGet(t_buf),
            I::LocalGet(addr),
            I::I32Const(6),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(act_arg_mode),
            I::LocalGet(t_buf),
            I::LocalGet(addr),
            I::I32Const(7),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(act_arg_param),
        ]);

        // --- Dispatch op 0..=4 ---
        self.extend([
            I::LocalGet(act_op),
            I::I32Const(4),
            I::I32LeU,
            I::If(BlockType::Empty),
            // 1 = Switch
            I::LocalGet(act_op),
            I::I32Const(1),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(act_arg_mode),
            I::LocalSet(cur_mode),
            I::I32Const(0),
            I::LocalSet(cur_param),
            I::Else,
            // 2 = Push
            I::LocalGet(act_op),
            I::I32Const(2),
            I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.emit_stack_push(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::LocalGet(act_arg_mode),
            I::LocalSet(cur_mode),
            I::I32Const(0),
            I::LocalSet(cur_param),
            I::Else,
            // 3 = Pop
            I::LocalGet(act_op),
            I::I32Const(3),
            I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.emit_stack_pop(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::Else,
            // 4 = IncParam
            I::LocalGet(act_op),
            I::I32Const(4),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(cur_param),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(cur_param),
            I::End,
            I::End,
            I::End,
            I::End,
            // Emit or keep_span
            I::LocalGet(act_flags),
            I::I32Const(8),
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalSet(span_start),
            I::End,
            I::Else,
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(span_start),
            I::Else,
            I::LocalGet(pos),
            I::End,
            I::LocalSet(e_start),
            I::I32Const(-1),
            I::LocalSet(span_start),
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::End,
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::Else,
            // --- Dispatch op 5 = DecOrPop ---
            I::LocalGet(act_op),
            I::I32Const(5),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(cur_param),
            I::I32Const(0),
            I::I32GtU,
            I::If(BlockType::Empty),
            // cur_param > 0
            I::LocalGet(cur_param),
            I::I32Const(1),
            I::I32Sub,
            I::LocalSet(cur_param),
            I::LocalGet(act_flags),
            I::I32Const(8),
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalSet(span_start),
            I::End,
            I::Else,
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(span_start),
            I::Else,
            I::LocalGet(pos),
            I::End,
            I::LocalSet(e_start),
            I::I32Const(-1),
            I::LocalSet(span_start),
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_alt_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(2),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::End,
            I::Else,
            // cur_param == 0 -> pop & emit primary
        ]);
        self.emit_stack_pop(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(span_start),
            I::Else,
            I::LocalGet(pos),
            I::End,
            I::LocalSet(e_start),
            I::I32Const(-1),
            I::LocalSet(span_start),
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::End,
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::Else,
            // --- Dispatch op 6 = PushWithLen ---
            I::LocalGet(act_op),
            I::I32Const(6),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::LocalGet(span_start),
            I::LocalGet(pos),
            I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(act_alt_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(2),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(span_start),
            I::LocalSet(e_start),
            I::LocalGet(pos),
            I::LocalSet(e_end),
            I::I32Const(-1),
            I::LocalSet(span_start),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::LocalGet(next_pos),
            I::LocalGet(pos),
            I::I32Sub,
            I::LocalGet(act_arg_param),
            I::I32Sub,
            I::LocalTee(cand),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(cand),
            I::End,
        ]);
        self.emit_stack_push(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::LocalGet(act_arg_mode),
            I::LocalSet(cur_mode),
            I::LocalGet(cand),
            I::LocalSet(cur_param),
            I::LocalGet(act_flags),
            I::I32Const(8),
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalSet(span_start),
            I::Else,
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(pos),
            I::LocalSet(e_start),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::End,
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::Else,
            // --- Dispatch op 7 = PopIfLenGe ---
            I::LocalGet(act_op),
            I::I32Const(7),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(next_pos),
            I::LocalGet(pos),
            I::I32Sub,
            I::LocalGet(act_arg_param),
            I::I32Sub,
            I::LocalTee(cand),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(cand),
            I::End,
            I::LocalGet(cand),
            I::LocalGet(cur_param),
            I::I32GeU,
            I::If(BlockType::Empty),
            // Flush accumulated body span before closing delimiter
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::LocalGet(span_start),
            I::LocalGet(pos),
            I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(act_alt_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(2),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(span_start),
            I::LocalSet(e_start),
            I::LocalGet(pos),
            I::LocalSet(e_end),
            I::I32Const(-1),
            I::LocalSet(span_start),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            // emit_end = min(next_pos, pos + arg_param + cur_param)
            I::LocalGet(pos),
            I::LocalGet(act_arg_param),
            I::I32Add,
            I::LocalGet(cur_param),
            I::I32Add,
            I::LocalTee(e_end),
            I::LocalGet(next_pos),
            I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
            I::End,
        ]);
        self.emit_stack_pop(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(pos),
            I::LocalSet(e_start),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::LocalGet(e_end),
            I::LocalSet(pos),
            I::Else,
            // cand < cur_param: keep accumulating into body span
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(pos),
            I::LocalSet(span_start),
            I::End,
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::End,
            I::Else,
            // --- Dispatch op 8 = PopReplay ---
            I::LocalGet(act_op),
            I::I32Const(8),
            I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(sp),
            I::I32Const(0),
            I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.emit_stack_pop(stack_buf, sp, cur_mode, cur_param);
        self.extend([
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::LocalGet(span_start),
            I::LocalGet(pos),
            I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(act_alt_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(2),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(span_start),
            I::LocalSet(e_start),
            I::LocalGet(pos),
            I::LocalSet(e_end),
            I::I32Const(-1),
            I::LocalSet(span_start),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::Else,
            // Empty stack fallback: consume next_pos and emit primary if not skipped
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(span_start),
            I::Else,
            I::LocalGet(pos),
            I::End,
            I::LocalSet(e_start),
            I::I32Const(-1),
            I::LocalSet(span_start),
            I::LocalGet(act_flags),
            I::I32Const(4),
            I::I32And,
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(act_kind),
            I::LocalSet(e_kind),
            I::LocalGet(act_flags),
            I::I32Const(1),
            I::I32And,
            I::LocalSet(e_dyn),
            I::LocalGet(next_pos),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, e_dyn, e_start, e_end,
        );
        self.extend([
            I::End,
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::End,
            I::Else,
            // unknown op
            I::LocalGet(next_pos),
            I::LocalSet(pos),
            I::End,
            I::End,
            I::End,
            I::End,
            I::End,
            I::Else,
            // --- No match at pos: flush any open span + emit single UTF-8 char Error token ---
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::LocalGet(span_start),
            I::LocalGet(pos),
            I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(err_kind),
            I::LocalSet(e_kind),
            I::LocalGet(span_start),
            I::LocalSet(e_start),
            I::LocalGet(pos),
            I::LocalSet(e_end),
            I::I32Const(-1),
            I::LocalSet(span_start),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, one_l, e_start, e_end,
        );
        self.extend([
            I::End,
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
            I::LocalGet(err_kind),
            I::LocalSet(e_kind),
            I::LocalGet(pos),
            I::LocalSet(e_start),
            I::LocalGet(pos),
            I::LocalGet(step_len),
            I::I32Add,
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, one_l, e_start, e_end,
        );
        self.extend([
            I::LocalGet(e_end),
            I::LocalSet(pos),
            I::End, // end match / no-match
            I::Br(0),
            I::End, // end loop
            I::End, // end block
            // EOF flush of any unclosed accumulated span (e.g. unclosed /* or r##"...)
            I::LocalGet(span_start),
            I::I32Const(0),
            I::I32GeS,
            I::LocalGet(span_start),
            I::LocalGet(s_len),
            I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(err_kind),
            I::LocalSet(e_kind),
            I::LocalGet(span_start),
            I::LocalSet(e_start),
            I::LocalGet(s_len),
            I::LocalSet(e_end),
        ]);
        self.emit_push_tok(
            tok_back, tok_cap, tok_cnt, tok_back_w, pair_w,
            dyn_back, dyn_cap, dyn_cnt, dyn_back_w, s_buf, s_off,
            e_kind, one_l, e_start, e_end,
        );
        self.emit(I::End);

        let zero = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(zero)]);
        let tok_view = self.finish_array_view(node, tok_arr_ty, tok_back, zero, tok_cnt)?;
        let dyn_view = self.finish_array_view(node, dyn_arr_ty, dyn_back, zero, dyn_cnt)?;
        self.build_struct_from_locals(node, output, &[tok_view, dyn_view])
    }
}
