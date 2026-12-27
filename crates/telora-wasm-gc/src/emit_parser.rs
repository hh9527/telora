//! Pure-WasmGC implementations for `std/parser` (native module 44).
//! Standardized `"TPX1"` binary CST parser table packer & unified `"TLX2" + "TPX1"`
//! explicit-stack VM with `forward_parent` Pratt, compile-time `FIRST` O(1) dispatch,
//! native `i32` GC arrays, `br_table` dispatch, tail-call `cur_enter`, and lookahead cache.
//! ZERO host imports.
use crate::{
    emit::Emitter,
    runtime_helpers::InternalHelper,
    types::{TY_BYTES, TY_BYTES_VAL, TY_I32_ARR, TY_INT, TY_PAR_LEX, TY_STR, TypeRegistry, ref_concrete},
};
use wasm_encoder::{BlockType, Function, Instruction as I, ValType};

const TLX2_HEADER_LEN: i32 = 40;
const TPX1_HEADER_LEN: i32 = 44;
const TPX1_NODE_STRIDE: i32 = 12;
const LEX_ACTION_STRIDE: i32 = 8;
const MAX_LEX_STACK: i32 = 256;

// Record i32 element strides in growable TY_I32_ARR scratch buffers:
const FRAME_STRIDE: i32 = 7; // tag, f1, f2, f3, f4, f5, f6
const CP_STRIDE: i32 = 5;    // tok_pos, ev_len, err_len, comm, extra
const EV_STRIDE: i32 = 3;    // kind, payload, fwd_parent
const ERR_STRIDE: i32 = 3;   // tok_pos, expected, actual
const TOK_STRIDE: i32 = 3;   // kind_id, len, dyn_idx
const SNAP_STRIDE: i32 = 7;  // byte_start, dyn_start, lex_mode, mode_before, param_before, sp_before, span_before
const DYN_STRIDE: i32 = 2;   // start, end (byte offsets into s_buf relative to s_off)

// TY_PAR_LEX struct field indices (must match types.rs):
const PL_T_BUF: u32 = 0;
const PL_T_OFF: u32 = 1;
const PL_L_MODE_COUNT: u32 = 2;
const PL_L_NUM_CLASSES: u32 = 3;
const PL_L_OFF_MODE_STARTS: u32 = 4;
const PL_L_OFF_TRANS: u32 = 5;
const PL_L_OFF_ACCEPT: u32 = 6;
const PL_L_OFF_RULE_ACTIONS: u32 = 7;
const PL_S_BUF: u32 = 8;
const PL_S_OFF: u32 = 9;
const PL_S_LEN: u32 = 10;
const PL_ERR_KIND: u32 = 11;
const PL_LEX_STACK: u32 = 12;
const PL_P_BUF: u32 = 13;
const PL_P_TOK_COUNT: u32 = 14;
const PL_P_TRIVIA_BASE: u32 = 15;
const PL_BYTE_POS: u32 = 16;
const PL_CUR_MODE: u32 = 17;
const PL_CUR_PARAM: u32 = 18;
const PL_SPAN_START: u32 = 19;
const PL_LEX_SP: u32 = 20;
const PL_TOK_BUF: u32 = 21;
const PL_TOK_CAP: u32 = 22;
const PL_TOK_CNT: u32 = 23;
const PL_SNAP_BUF: u32 = 24;
const PL_SNAP_CAP: u32 = 25;
const PL_DYN_BUF: u32 = 26;
const PL_DYN_CAP: u32 = 27;
const PL_DYN_CNT: u32 = 28;
const PL_PEEK_NT_IDX: u32 = 29;
const PL_L_ROW_DEDUP: u32 = 30;
const PL_L_OFF_ROWS: u32 = 31;

struct ParFnBuilder {
    param_count: u32,
    locals: Vec<ValType>,
    insns: Vec<I<'static>>,
}

impl ParFnBuilder {
    fn new(param_count: u32) -> Self {
        Self {
            param_count,
            locals: Vec::new(),
            insns: Vec::new(),
        }
    }

    fn local(&mut self, vt: ValType) -> u32 {
        let idx = self.param_count + self.locals.len() as u32;
        self.locals.push(vt);
        idx
    }

    fn emit(&mut self, insn: I<'static>) {
        self.insns.push(insn);
    }

    fn extend(&mut self, insns: impl IntoIterator<Item = I<'static>>) {
        self.insns.extend(insns);
    }

    fn finish(self) -> Function {
        let mut decls: Vec<(u32, ValType)> = Vec::new();
        for vt in self.locals {
            if let Some((cnt, last_vt)) = decls.last_mut()
                && *last_vt == vt
            {
                *cnt += 1;
            } else {
                decls.push((1, vt));
            }
        }
        let mut f = Function::new(decls);
        for insn in self.insns {
            f.instruction(&insn);
        }
        f.instruction(&I::End);
        f
    }

    fn read_u16_le(&mut self, buf: u32, off: u32, dst: u32) {
        self.extend([
            I::LocalGet(buf), I::LocalGet(off), I::ArrayGetU(TY_BYTES),
            I::LocalGet(buf), I::LocalGet(off), I::I32Const(1), I::I32Add, I::ArrayGetU(TY_BYTES),
            I::I32Const(8), I::I32Shl, I::I32Or,
            I::LocalSet(dst),
        ]);
    }

    fn read_u32_le(&mut self, buf: u32, off: u32, dst: u32) {
        self.extend([
            I::LocalGet(buf), I::LocalGet(off), I::ArrayGetU(TY_BYTES),
            I::LocalGet(buf), I::LocalGet(off), I::I32Const(1), I::I32Add, I::ArrayGetU(TY_BYTES),
            I::I32Const(8), I::I32Shl, I::I32Or,
            I::LocalGet(buf), I::LocalGet(off), I::I32Const(2), I::I32Add, I::ArrayGetU(TY_BYTES),
            I::I32Const(16), I::I32Shl, I::I32Or,
            I::LocalGet(buf), I::LocalGet(off), I::I32Const(3), I::I32Add, I::ArrayGetU(TY_BYTES),
            I::I32Const(24), I::I32Shl, I::I32Or,
            I::LocalSet(dst),
        ]);
    }

    fn write_u32_le(&mut self, buf: u32, off: u32, val: u32) {
        for byte_idx in 0..4i32 {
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

    fn stack_push(&mut self, stack_buf: u32, sp: u32, cur_mode: u32, cur_param: u32, addr: u32) {
        self.extend([
            I::LocalGet(sp), I::I32Const(MAX_LEX_STACK), I::I32LtU,
            I::If(BlockType::Empty),
            I::LocalGet(sp), I::I32Const(8), I::I32Mul, I::LocalSet(addr),
        ]);
        self.write_u32_le(stack_buf, addr, cur_mode);
        self.extend([I::LocalGet(addr), I::I32Const(4), I::I32Add, I::LocalSet(addr)]);
        self.write_u32_le(stack_buf, addr, cur_param);
        self.extend([I::LocalGet(sp), I::I32Const(1), I::I32Add, I::LocalSet(sp), I::End]);
    }

    fn stack_pop(&mut self, stack_buf: u32, sp: u32, cur_mode: u32, cur_param: u32, addr: u32) {
        self.extend([
            I::LocalGet(sp), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(sp), I::I32Const(1), I::I32Sub, I::LocalTee(sp),
            I::I32Const(8), I::I32Mul, I::LocalSet(addr),
        ]);
        self.read_u32_le(stack_buf, addr, cur_mode);
        self.extend([I::LocalGet(addr), I::I32Const(4), I::I32Add, I::LocalSet(addr)]);
        self.read_u32_le(stack_buf, addr, cur_param);
        self.emit(I::End);
    }

    #[allow(clippy::too_many_arguments)]
    fn dfa_step_core(
        &mut self,
        t_buf: u32, t_off: u32, mode_count: u32, num_classes: u32,
        off_mode_starts: u32, off_trans: u32, off_accept: u32,
        row_dedup: u32, off_rows: u32,
        s_buf: u32, s_off: u32, s_len: u32,
        start_pos: u32, mode: u32, out_rule: u32, out_end: u32,
        state: u32, i: u32, cls: u32, acc: u32, addr: u32,
    ) {
        self.extend([
            I::I32Const(0), I::LocalSet(out_rule),
            I::LocalGet(start_pos), I::LocalSet(out_end),
            I::LocalGet(start_pos), I::LocalGet(s_len), I::I32LtU,
            I::LocalGet(mode), I::LocalGet(mode_count), I::I32LtU,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(t_off), I::LocalGet(off_mode_starts), I::I32Add,
            I::LocalGet(mode), I::I32Const(4), I::I32Mul, I::I32Add,
            I::LocalSet(addr),
        ]);
        self.read_u32_le(t_buf, addr, state);
        self.extend([
            I::LocalGet(start_pos), I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(s_len), I::I32GeU, I::BrIf(1),
            I::LocalGet(t_buf),
            I::LocalGet(t_off), I::I32Const(TLX2_HEADER_LEN), I::I32Add,
            I::LocalGet(s_buf), I::LocalGet(s_off), I::LocalGet(i), I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Add, I::ArrayGetU(TY_BYTES), I::LocalSet(cls),
            I::LocalGet(row_dedup),
            I::If(BlockType::Empty),
            I::LocalGet(t_off), I::LocalGet(off_trans), I::I32Add,
            I::LocalGet(state), I::I32Const(2), I::I32Mul, I::I32Add,
            I::LocalSet(addr),
        ]);
        self.read_u16_le(t_buf, addr, state);
        self.extend([
            I::LocalGet(t_off), I::LocalGet(off_rows), I::I32Add,
            I::LocalGet(state), I::LocalGet(num_classes), I::I32Mul,
            I::LocalGet(cls), I::I32Add, I::I32Const(2), I::I32Mul, I::I32Add,
            I::LocalSet(addr),
        ]);
        self.read_u16_le(t_buf, addr, state);
        self.extend([
            I::Else,
            I::LocalGet(t_off), I::LocalGet(off_trans), I::I32Add,
            I::LocalGet(state), I::LocalGet(num_classes), I::I32Mul,
            I::LocalGet(cls), I::I32Add, I::I32Const(4), I::I32Mul, I::I32Add,
            I::LocalSet(addr),
        ]);
        self.read_u32_le(t_buf, addr, state);
        self.extend([
            I::End,
            I::LocalGet(state), I::I32Eqz, I::BrIf(1),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::LocalGet(t_off), I::LocalGet(off_accept), I::I32Add,
            I::LocalGet(state), I::I32Const(2), I::I32Mul, I::I32Add,
            I::LocalSet(addr),
        ]);
        self.read_u16_le(t_buf, addr, acc);
        self.extend([
            I::LocalGet(acc),
            I::If(BlockType::Empty),
            I::LocalGet(acc), I::LocalSet(out_rule),
            I::LocalGet(i), I::LocalSet(out_end),
            I::End,
            I::Br(0),
            I::End,
            I::End,
            I::End,
        ]);
    }
}

/// Builds the 5 shared internal parser VM helpers in fixed order matching `Plan`:
/// `[grow_i32, lex_token, lex_one, ensure, peek_nt_slow]`.
pub(crate) fn build_parser_helpers(
    types: &mut TypeRegistry,
    fn_grow: u32,
    fn_lex_tok: u32,
    fn_lex_one: u32,
    fn_ensure: u32,
) -> [InternalHelper; 5] {
    [
        build_par_grow_i32(types),
        build_par_lex_token(types, fn_grow),
        build_par_lex_one(types, fn_lex_tok),
        build_par_ensure(types, fn_lex_one),
        build_par_peek_nt_slow(types, fn_ensure),
    ]
}

// (arr: (ref $TY_I32_ARR), new_cap: i32, cnt: i32, stride: i32) -> (ref $TY_I32_ARR)
fn build_par_grow_i32(types: &mut TypeRegistry) -> InternalHelper {
    let arr_ref = ref_concrete(false, TY_I32_ARR);
    let ty_idx = types.alloc_fn_type(
        vec![arr_ref, ValType::I32, ValType::I32, ValType::I32],
        vec![arr_ref],
    );
    let mut b = ParFnBuilder::new(4);
    let nbuf = b.local(arr_ref);
    b.extend([
        I::LocalGet(1), I::LocalGet(3), I::I32Mul,
        I::ArrayNewDefault(TY_I32_ARR),
        I::LocalTee(nbuf),
        I::I32Const(0),
        I::LocalGet(0),
        I::I32Const(0),
        I::LocalGet(2), I::LocalGet(3), I::I32Mul,
        I::ArrayCopy { array_type_index_dst: TY_I32_ARR, array_type_index_src: TY_I32_ARR },
        I::LocalGet(nbuf),
    ]);
    InternalHelper { ty_idx, func: b.finish() }
}

// (st: (ref $TY_PAR_LEX), kind, is_dyn, start, end, sn_bpos, sn_dyn, sn_wmode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef) -> ()
fn build_par_lex_token(types: &mut TypeRegistry, fn_grow: u32) -> InternalHelper {
    let st_ref = ref_concrete(false, TY_PAR_LEX);
    let mut params = Vec::with_capacity(12);
    params.push(st_ref);
    for _ in 0..11 {
        params.push(ValType::I32);
    }
    let ty_idx = types.alloc_fn_type(params, vec![]);
    let (st, kind, is_dyn, start, end, sn_bpos, sn_dyn, sn_wmode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef) =
        (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11);

    let mut b = ParFnBuilder::new(12);
    let arr_ref = ref_concrete(false, TY_I32_ARR);
    let tok_cnt = b.local(ValType::I32);
    let tok_buf = b.local(arr_ref);
    let snap_buf = b.local(arr_ref);
    let dyn_buf = b.local(arr_ref);
    let cap = b.local(ValType::I32);
    let addr = b.local(ValType::I32);
    let tok_dyn = b.local(ValType::I32);
    let dyn_cnt = b.local(ValType::I32);

    // Grow tok_buf if needed
    b.extend([
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT }, I::LocalSet(tok_cnt),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CAP }, I::LocalSet(cap),
        I::LocalGet(tok_cnt), I::LocalGet(cap), I::I32GeU,
        I::If(BlockType::Empty),
        I::LocalGet(cap), I::I32Const(2), I::I32Mul, I::LocalSet(cap),
        I::LocalGet(st),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF },
        I::LocalGet(cap), I::LocalGet(tok_cnt), I::I32Const(TOK_STRIDE),
        I::Call(fn_grow),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF },
        I::LocalGet(st), I::LocalGet(cap),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CAP },
        I::End,
        // Grow snap_buf if needed
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_CAP }, I::LocalSet(cap),
        I::LocalGet(tok_cnt), I::LocalGet(cap), I::I32GeU,
        I::If(BlockType::Empty),
        I::LocalGet(cap), I::I32Const(2), I::I32Mul, I::LocalSet(cap),
        I::LocalGet(st),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_BUF },
        I::LocalGet(cap), I::LocalGet(tok_cnt), I::I32Const(SNAP_STRIDE),
        I::Call(fn_grow),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_BUF },
        I::LocalGet(st), I::LocalGet(cap),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_CAP },
        I::End,
        // Write 7 snapshot fields
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_BUF }, I::LocalSet(snap_buf),
        I::LocalGet(tok_cnt), I::I32Const(SNAP_STRIDE), I::I32Mul, I::LocalSet(addr),
    ]);
    for (field, val) in [
        (0i32, sn_bpos), (1, sn_dyn), (2, sn_wmode), (3, sn_mbef),
        (4, sn_pbef), (5, sn_spbef), (6, sn_spanbef),
    ] {
        b.extend([I::LocalGet(snap_buf), I::LocalGet(addr)]);
        if field > 0 {
            b.extend([I::I32Const(field), I::I32Add]);
        }
        b.extend([I::LocalGet(val), I::ArraySet(TY_I32_ARR)]);
    }
    // Compute tok_dyn and write token record
    b.extend([
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT }, I::LocalSet(dyn_cnt),
        I::LocalGet(is_dyn),
        I::If(BlockType::Result(ValType::I32)),
        I::LocalGet(dyn_cnt),
        I::Else,
        I::I32Const(-1),
        I::End,
        I::LocalSet(tok_dyn),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF }, I::LocalSet(tok_buf),
        I::LocalGet(tok_cnt), I::I32Const(TOK_STRIDE), I::I32Mul, I::LocalSet(addr),
        I::LocalGet(tok_buf), I::LocalGet(addr), I::LocalGet(kind), I::ArraySet(TY_I32_ARR),
        I::LocalGet(tok_buf), I::LocalGet(addr), I::I32Const(1), I::I32Add,
        I::LocalGet(end), I::LocalGet(start), I::I32Sub, I::ArraySet(TY_I32_ARR),
        I::LocalGet(tok_buf), I::LocalGet(addr), I::I32Const(2), I::I32Add,
        I::LocalGet(tok_dyn), I::ArraySet(TY_I32_ARR),
        I::LocalGet(st), I::LocalGet(tok_cnt), I::I32Const(1), I::I32Add,
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT },
        // If is_dyn != 0: append (start, end) to dyn_buf
        I::LocalGet(is_dyn),
        I::If(BlockType::Empty),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CAP }, I::LocalSet(cap),
        I::LocalGet(dyn_cnt), I::LocalGet(cap), I::I32GeU,
        I::If(BlockType::Empty),
        I::LocalGet(cap), I::I32Const(2), I::I32Mul, I::LocalSet(cap),
        I::LocalGet(st),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_BUF },
        I::LocalGet(cap), I::LocalGet(dyn_cnt), I::I32Const(DYN_STRIDE),
        I::Call(fn_grow),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_BUF },
        I::LocalGet(st), I::LocalGet(cap),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CAP },
        I::End,
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_BUF }, I::LocalSet(dyn_buf),
        I::LocalGet(dyn_cnt), I::I32Const(DYN_STRIDE), I::I32Mul, I::LocalSet(addr),
        I::LocalGet(dyn_buf), I::LocalGet(addr), I::LocalGet(start), I::ArraySet(TY_I32_ARR),
        I::LocalGet(dyn_buf), I::LocalGet(addr), I::I32Const(1), I::I32Add, I::LocalGet(end), I::ArraySet(TY_I32_ARR),
        I::LocalGet(st), I::LocalGet(dyn_cnt), I::I32Const(1), I::I32Add,
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT },
        I::End,
    ]);
    InternalHelper { ty_idx, func: b.finish() }
}

// (st: (ref $TY_PAR_LEX), ov_mode: i32) -> i32
fn build_par_lex_one(types: &mut TypeRegistry, fn_lex_tok: u32) -> InternalHelper {
    let st_ref = ref_concrete(false, TY_PAR_LEX);
    let b_ref = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![st_ref, ValType::I32], vec![ValType::I32]);
    let (st, ov_mode) = (0u32, 1u32);

    let mut b = ParFnBuilder::new(2);
    // Immutable table/source refs loaded once
    let t_buf = b.local(b_ref);
    let t_off = b.local(ValType::I32);
    let l_mode_count = b.local(ValType::I32);
    let l_num_classes = b.local(ValType::I32);
    let l_off_mode_starts = b.local(ValType::I32);
    let l_off_trans = b.local(ValType::I32);
    let l_off_accept = b.local(ValType::I32);
    let l_off_rule_actions = b.local(ValType::I32);
    let l_row_dedup = b.local(ValType::I32);
    let l_off_rows = b.local(ValType::I32);
    let s_buf = b.local(b_ref);
    let s_off = b.local(ValType::I32);
    let s_len = b.local(ValType::I32);
    let err_kind = b.local(ValType::I32);
    let lex_stack = b.local(b_ref);
    // Mutable lexer state loaded at entry, written back on exit
    let byte_pos = b.local(ValType::I32);
    let cur_mode = b.local(ValType::I32);
    let cur_param = b.local(ValType::I32);
    let span_start = b.local(ValType::I32);
    let lex_sp = b.local(ValType::I32);
    // Loop scratch locals
    let out_ok = b.local(ValType::I32);
    let pos = b.local(ValType::I32);
    let want_mode = b.local(ValType::I32);
    let sn_dyn = b.local(ValType::I32);
    let sn_mbef = b.local(ValType::I32);
    let sn_pbef = b.local(ValType::I32);
    let sn_spbef = b.local(ValType::I32);
    let sn_spanbef = b.local(ValType::I32);
    let rule_id = b.local(ValType::I32);
    let next_pos = b.local(ValType::I32);
    let act_kind = b.local(ValType::I32);
    let act_alt = b.local(ValType::I32);
    let act_flags = b.local(ValType::I32);
    let act_op = b.local(ValType::I32);
    let act_am = b.local(ValType::I32);
    let act_ap = b.local(ValType::I32);
    let e_start = b.local(ValType::I32);
    let e_end = b.local(ValType::I32);
    let e_dyn = b.local(ValType::I32);
    let flushed = b.local(ValType::I32);
    let cand = b.local(ValType::I32);
    let lead = b.local(ValType::I32);
    let step_l = b.local(ValType::I32);
    let one_l = b.local(ValType::I32);
    let addr = b.local(ValType::I32);
    let dfa_state = b.local(ValType::I32);
    let dfa_i = b.local(ValType::I32);
    let dfa_cls = b.local(ValType::I32);
    let dfa_acc = b.local(ValType::I32);
    let dfa_addr = b.local(ValType::I32);

    // Load fields from st
    for (fld, dst) in [
        (PL_T_BUF, t_buf),
        (PL_T_OFF, t_off),
        (PL_L_MODE_COUNT, l_mode_count),
        (PL_L_NUM_CLASSES, l_num_classes),
        (PL_L_OFF_MODE_STARTS, l_off_mode_starts),
        (PL_L_OFF_TRANS, l_off_trans),
        (PL_L_OFF_ACCEPT, l_off_accept),
        (PL_L_OFF_RULE_ACTIONS, l_off_rule_actions),
        (PL_L_ROW_DEDUP, l_row_dedup),
        (PL_L_OFF_ROWS, l_off_rows),
        (PL_S_BUF, s_buf),
        (PL_S_OFF, s_off),
        (PL_S_LEN, s_len),
        (PL_ERR_KIND, err_kind),
        (PL_LEX_STACK, lex_stack),
        (PL_BYTE_POS, byte_pos),
        (PL_CUR_MODE, cur_mode),
        (PL_CUR_PARAM, cur_param),
        (PL_SPAN_START, span_start),
        (PL_LEX_SP, lex_sp),
    ] {
        b.extend([
            I::LocalGet(st),
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: fld },
            I::LocalSet(dst),
        ]);
    }

    let call_tok = |b: &mut ParFnBuilder,
                    kind: u32, is_dyn: u32, start: u32, end: u32,
                    bpos: u32, sdyn: u32, swmode: u32, smbef: u32, spbef: u32, sspbef: u32, sspanbef: u32| {
        b.extend([
            I::LocalGet(st),
            I::LocalGet(kind), I::LocalGet(is_dyn), I::LocalGet(start), I::LocalGet(end),
            I::LocalGet(bpos), I::LocalGet(sdyn), I::LocalGet(swmode),
            I::LocalGet(smbef), I::LocalGet(spbef), I::LocalGet(sspbef), I::LocalGet(sspanbef),
            I::Call(fn_lex_tok),
        ]);
    };

    b.extend([
        I::I32Const(0), I::LocalSet(out_ok),
        I::I32Const(1), I::LocalSet(one_l),
        I::Block(BlockType::Empty), // break target for return true/false
        I::Block(BlockType::Empty), // break target for EOF flush
        I::Loop(BlockType::Empty),
        I::LocalGet(byte_pos), I::LocalGet(s_len), I::I32GeU, I::BrIf(1),
        I::LocalGet(byte_pos), I::LocalSet(pos),
        I::LocalGet(ov_mode), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(ov_mode), I::Else, I::LocalGet(cur_mode), I::End,
        I::LocalSet(want_mode),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT }, I::LocalSet(sn_dyn),
        I::LocalGet(cur_mode), I::LocalSet(sn_mbef),
        I::LocalGet(cur_param), I::LocalSet(sn_pbef),
        I::LocalGet(lex_sp), I::LocalSet(sn_spbef),
        I::LocalGet(span_start), I::LocalSet(sn_spanbef),
    ]);

    b.dfa_step_core(
        t_buf, t_off, l_mode_count, l_num_classes,
        l_off_mode_starts, l_off_trans, l_off_accept,
        l_row_dedup, l_off_rows,
        s_buf, s_off, s_len,
        pos, want_mode, rule_id, next_pos,
        dfa_state, dfa_i, dfa_cls, dfa_acc, dfa_addr,
    );

    b.extend([
        I::LocalGet(rule_id), I::I32Const(0), I::I32GtU,
        I::LocalGet(next_pos), I::LocalGet(pos), I::I32GtU,
        I::I32And,
        I::If(BlockType::Empty),
        // Load RuleAction
        I::LocalGet(t_off), I::LocalGet(l_off_rule_actions), I::I32Add,
        I::LocalGet(rule_id), I::I32Const(1), I::I32Sub,
        I::I32Const(LEX_ACTION_STRIDE), I::I32Mul, I::I32Add,
        I::LocalSet(addr),
    ]);
    b.read_u16_le(t_buf, addr, act_kind);
    b.extend([I::LocalGet(addr), I::I32Const(2), I::I32Add, I::LocalSet(addr)]);
    b.read_u16_le(t_buf, addr, act_alt);
    b.extend([
        I::LocalGet(addr), I::I32Const(2), I::I32Sub, I::LocalSet(addr),
        I::LocalGet(t_buf), I::LocalGet(addr), I::I32Const(4), I::I32Add, I::ArrayGetU(TY_BYTES), I::LocalSet(act_flags),
        I::LocalGet(t_buf), I::LocalGet(addr), I::I32Const(5), I::I32Add, I::ArrayGetU(TY_BYTES), I::LocalSet(act_op),
        I::LocalGet(t_buf), I::LocalGet(addr), I::I32Const(6), I::I32Add, I::ArrayGetU(TY_BYTES), I::LocalSet(act_am),
        I::LocalGet(t_buf), I::LocalGet(addr), I::I32Const(7), I::I32Add, I::ArrayGetU(TY_BYTES), I::LocalSet(act_ap),
    ]);

    // op <= 4
    b.extend([
        I::LocalGet(act_op), I::I32Const(4), I::I32LeU,
        I::If(BlockType::Empty),
        I::LocalGet(act_op), I::I32Const(1), I::I32Eq,
        I::If(BlockType::Empty),
        I::LocalGet(act_am), I::LocalSet(cur_mode),
        I::I32Const(0), I::LocalSet(cur_param),
        I::Else,
        I::LocalGet(act_op), I::I32Const(2), I::I32Eq,
        I::If(BlockType::Empty),
    ]);
    b.stack_push(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::LocalGet(act_am), I::LocalSet(cur_mode),
        I::I32Const(0), I::LocalSet(cur_param),
        I::Else,
        I::LocalGet(act_op), I::I32Const(3), I::I32Eq,
        I::If(BlockType::Empty),
    ]);
    b.stack_pop(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::Else,
        I::LocalGet(act_op), I::I32Const(4), I::I32Eq,
        I::If(BlockType::Empty),
        I::LocalGet(cur_param), I::I32Const(1), I::I32Add, I::LocalSet(cur_param),
        I::End, I::End, I::End, I::End,
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::LocalGet(act_flags), I::I32Const(8), I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::I32Const(0), I::I32LtS,
        I::If(BlockType::Empty), I::LocalGet(pos), I::LocalSet(span_start), I::End,
        I::Else,
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(span_start), I::Else, I::LocalGet(pos), I::End,
        I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(1), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_kind, e_dyn, e_start, next_pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([I::I32Const(1), I::LocalSet(out_ok), I::Br(6), I::End, I::End, I::Else]);

    // op == 5 (DecOrPop)
    b.extend([
        I::LocalGet(act_op), I::I32Const(5), I::I32Eq,
        I::If(BlockType::Empty),
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::LocalGet(cur_param), I::I32Const(0), I::I32GtU,
        I::If(BlockType::Empty),
        I::LocalGet(cur_param), I::I32Const(1), I::I32Sub, I::LocalSet(cur_param),
        I::LocalGet(act_flags), I::I32Const(8), I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::I32Const(0), I::I32LtS,
        I::If(BlockType::Empty), I::LocalGet(pos), I::LocalSet(span_start), I::End,
        I::Else,
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(span_start), I::Else, I::LocalGet(pos), I::End,
        I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(2), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_alt, e_dyn, e_start, next_pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([I::I32Const(1), I::LocalSet(out_ok), I::Br(8), I::End, I::End, I::Else]);
    b.stack_pop(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(span_start), I::Else, I::LocalGet(pos), I::End,
        I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(1), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_kind, e_dyn, e_start, next_pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([I::I32Const(1), I::LocalSet(out_ok), I::Br(7), I::End, I::End, I::Else]);

    // op == 6 (PushWithLen)
    b.extend([
        I::LocalGet(act_op), I::I32Const(6), I::I32Eq,
        I::If(BlockType::Empty),
        I::I32Const(0), I::LocalSet(flushed),
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::LocalGet(span_start), I::LocalGet(pos), I::I32LtS, I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(2), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_alt, e_dyn, e_start, pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(flushed),
        I::End,
        I::LocalGet(next_pos), I::LocalGet(pos), I::I32Sub, I::LocalGet(act_ap), I::I32Sub,
        I::LocalTee(cand), I::I32Const(0), I::I32LtS,
        I::If(BlockType::Empty), I::I32Const(0), I::LocalSet(cand), I::End,
    ]);
    b.stack_push(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::LocalGet(act_am), I::LocalSet(cur_mode),
        I::LocalGet(cand), I::LocalSet(cur_param),
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::LocalGet(act_flags), I::I32Const(8), I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(pos), I::LocalSet(span_start),
        I::Else,
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(1), I::I32And, I::LocalSet(e_dyn),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT }, I::LocalSet(cand),
    ]);
    call_tok(&mut b, act_kind, e_dyn, pos, next_pos, pos, cand, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(8),
        I::End, I::End,
        I::LocalGet(flushed), I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(out_ok), I::Br(7), I::End,
        I::Else,
    ]);

    // op == 7 (PopIfLenGe)
    b.extend([
        I::LocalGet(act_op), I::I32Const(7), I::I32Eq,
        I::If(BlockType::Empty),
        I::LocalGet(next_pos), I::LocalGet(pos), I::I32Sub, I::LocalGet(act_ap), I::I32Sub,
        I::LocalTee(cand), I::I32Const(0), I::I32LtS,
        I::If(BlockType::Empty), I::I32Const(0), I::LocalSet(cand), I::End,
        I::LocalGet(cand), I::LocalGet(cur_param), I::I32GeU,
        I::If(BlockType::Empty),
        I::I32Const(0), I::LocalSet(flushed),
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::LocalGet(span_start), I::LocalGet(pos), I::I32LtS, I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(2), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_alt, e_dyn, e_start, pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(flushed),
        I::End,
        I::LocalGet(pos), I::LocalGet(act_ap), I::I32Add, I::LocalGet(cur_param), I::I32Add,
        I::LocalTee(e_end), I::LocalGet(next_pos), I::I32GtU,
        I::If(BlockType::Empty), I::LocalGet(next_pos), I::LocalSet(e_end), I::End,
    ]);
    b.stack_pop(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::LocalGet(e_end), I::LocalSet(byte_pos),
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(1), I::I32And, I::LocalSet(e_dyn),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT }, I::LocalSet(cand),
    ]);
    call_tok(&mut b, act_kind, e_dyn, pos, e_end, pos, cand, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(9),
        I::End,
        I::LocalGet(flushed), I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(out_ok), I::Br(9), I::End,
        I::Else,
        I::LocalGet(span_start), I::I32Const(0), I::I32LtS,
        I::If(BlockType::Empty), I::LocalGet(pos), I::LocalSet(span_start), I::End,
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::End,
        I::Else,
        // op == 8 (PopReplay)
        I::LocalGet(act_op), I::I32Const(8), I::I32Eq,
        I::If(BlockType::Empty),
        I::LocalGet(lex_sp), I::I32Const(0), I::I32GtU,
        I::If(BlockType::Empty),
    ]);
    b.stack_pop(lex_stack, lex_sp, cur_mode, cur_param, addr);
    b.extend([
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::LocalGet(span_start), I::LocalGet(pos), I::I32LtS, I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(2), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_alt, e_dyn, e_start, pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(10),
        I::End,
        I::Else,
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(span_start), I::Else, I::LocalGet(pos), I::End,
        I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(act_flags), I::I32Const(4), I::I32And, I::I32Eqz,
        I::If(BlockType::Empty),
        I::LocalGet(act_flags), I::I32Const(1), I::I32And, I::LocalSet(e_dyn),
    ]);
    call_tok(&mut b, act_kind, e_dyn, e_start, next_pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(10),
        I::End,
        I::End,
        I::Else,
        I::LocalGet(next_pos), I::LocalSet(byte_pos),
        I::End, I::End, I::End, I::End, I::End,
        I::Else,
        // No match: flush open span or emit single UTF-8 char Error token
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::LocalGet(span_start), I::LocalGet(pos), I::I32LtS, I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
    ]);
    call_tok(&mut b, err_kind, one_l, e_start, pos, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(4),
        I::End,
        I::LocalGet(s_buf), I::LocalGet(s_off), I::LocalGet(pos), I::I32Add, I::ArrayGetU(TY_BYTES),
        I::LocalTee(lead), I::I32Const(0x80), I::I32LtU,
        I::If(BlockType::Result(ValType::I32)), I::I32Const(1),
        I::Else, I::LocalGet(lead), I::I32Const(0xE0), I::I32LtU,
        I::If(BlockType::Result(ValType::I32)), I::I32Const(2),
        I::Else, I::LocalGet(lead), I::I32Const(0xF0), I::I32LtU,
        I::If(BlockType::Result(ValType::I32)), I::I32Const(3),
        I::Else, I::I32Const(4),
        I::End, I::End, I::End, I::LocalSet(step_l),
        I::LocalGet(pos), I::LocalGet(step_l), I::I32Add, I::LocalGet(s_len), I::I32GtU,
        I::If(BlockType::Empty), I::LocalGet(s_len), I::LocalGet(pos), I::I32Sub, I::LocalSet(step_l), I::End,
        I::LocalGet(pos), I::LocalGet(step_l), I::I32Add, I::LocalTee(e_end), I::LocalSet(byte_pos),
    ]);
    call_tok(&mut b, err_kind, one_l, pos, e_end, pos, sn_dyn, want_mode, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok), I::Br(3),
        I::End,
        I::Br(0),
        I::End, // end Loop
        I::End, // end eof_blk
        // EOF flush
        I::LocalGet(span_start), I::I32Const(0), I::I32GeS,
        I::LocalGet(span_start), I::LocalGet(s_len), I::I32LtS, I::I32And,
        I::If(BlockType::Empty),
        I::LocalGet(span_start), I::LocalSet(e_start),
        I::I32Const(-1), I::LocalSet(span_start),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT }, I::LocalSet(sn_dyn),
        I::LocalGet(cur_mode), I::LocalSet(sn_mbef),
        I::LocalGet(cur_param), I::LocalSet(sn_pbef),
        I::LocalGet(lex_sp), I::LocalSet(sn_spbef),
        I::I32Const(-1), I::LocalSet(sn_spanbef),
    ]);
    call_tok(&mut b, err_kind, one_l, e_start, s_len, e_start, sn_dyn, sn_mbef, sn_mbef, sn_pbef, sn_spbef, sn_spanbef);
    b.extend([
        I::I32Const(1), I::LocalSet(out_ok),
        I::End,
        I::End, // end outer Block
        // Write back mutable lexer state
        I::LocalGet(st), I::LocalGet(byte_pos), I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_BYTE_POS },
        I::LocalGet(st), I::LocalGet(cur_mode), I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_CUR_MODE },
        I::LocalGet(st), I::LocalGet(cur_param), I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_CUR_PARAM },
        I::LocalGet(st), I::LocalGet(span_start), I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_SPAN_START },
        I::LocalGet(st), I::LocalGet(lex_sp), I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_LEX_SP },
        I::LocalGet(out_ok),
    ]);
    InternalHelper { ty_idx, func: b.finish() }
}

// (st: (ref $TY_PAR_LEX), idx: i32, ov_mode: i32) -> i32
fn build_par_ensure(types: &mut TypeRegistry, fn_lex_one: u32) -> InternalHelper {
    let st_ref = ref_concrete(false, TY_PAR_LEX);
    let arr_ref = ref_concrete(false, TY_I32_ARR);
    let ty_idx = types.alloc_fn_type(vec![st_ref, ValType::I32, ValType::I32], vec![ValType::I32]);
    let (st, idx, ov_mode) = (0u32, 1u32, 2u32);

    let mut b = ParFnBuilder::new(3);
    let snap_buf = b.local(arr_ref);
    let base = b.local(ValType::I32);
    let sn_wmode = b.local(ValType::I32);
    let sn_mbef = b.local(ValType::I32);
    let want = b.local(ValType::I32);
    let out_ok = b.local(ValType::I32);

    b.extend([
        I::Block(BlockType::Empty),
        I::LocalGet(idx),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT },
        I::I32LtU,
        I::If(BlockType::Empty),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_SNAP_BUF }, I::LocalSet(snap_buf),
        I::LocalGet(idx), I::I32Const(SNAP_STRIDE), I::I32Mul, I::LocalSet(base),
        I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(2), I::I32Add, I::ArrayGet(TY_I32_ARR), I::LocalSet(sn_wmode),
        I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(3), I::I32Add, I::ArrayGet(TY_I32_ARR), I::LocalSet(sn_mbef),
        I::LocalGet(ov_mode), I::I32Const(0), I::I32GeS,
        I::If(BlockType::Result(ValType::I32)), I::LocalGet(ov_mode), I::Else, I::LocalGet(sn_mbef), I::End,
        I::LocalSet(want),
        I::LocalGet(sn_wmode), I::LocalGet(want), I::I32Eq,
        I::If(BlockType::Empty),
        I::I32Const(1), I::LocalSet(out_ok),
        I::Br(2),
        I::End,
        // Rewind to `idx`
        I::LocalGet(st), I::LocalGet(snap_buf), I::LocalGet(base), I::ArrayGet(TY_I32_ARR),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_BYTE_POS },
        I::LocalGet(st), I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(1), I::I32Add, I::ArrayGet(TY_I32_ARR),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT },
        I::LocalGet(st), I::LocalGet(sn_mbef),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_CUR_MODE },
        I::LocalGet(st), I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(4), I::I32Add, I::ArrayGet(TY_I32_ARR),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_CUR_PARAM },
        I::LocalGet(st), I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(5), I::I32Add, I::ArrayGet(TY_I32_ARR),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_LEX_SP },
        I::LocalGet(st), I::LocalGet(snap_buf), I::LocalGet(base), I::I32Const(6), I::I32Add, I::ArrayGet(TY_I32_ARR),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_SPAN_START },
        I::LocalGet(st), I::LocalGet(idx),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT },
        I::End,
        I::Loop(BlockType::Empty),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT },
        I::LocalGet(idx), I::I32GtU,
        I::If(BlockType::Empty),
        I::I32Const(1), I::LocalSet(out_ok),
        I::Br(2),
        I::End,
        I::LocalGet(st), I::LocalGet(ov_mode), I::Call(fn_lex_one),
        I::BrIf(0),
        I::I32Const(0), I::LocalSet(out_ok),
        I::End, // end Loop
        I::End, // end Block
        I::LocalGet(out_ok),
    ]);
    InternalHelper { ty_idx, func: b.finish() }
}

// (st: (ref $TY_PAR_LEX), start_idx: i32, ov_mode: i32) -> i32 (writes st.peek_nt_idx)
fn build_par_peek_nt_slow(types: &mut TypeRegistry, fn_ensure: u32) -> InternalHelper {
    let st_ref = ref_concrete(false, TY_PAR_LEX);
    let b_ref = ref_concrete(false, TY_BYTES);
    let ty_idx = types.alloc_fn_type(vec![st_ref, ValType::I32, ValType::I32], vec![ValType::I32]);
    let (st, start_idx, ov_mode) = (0u32, 1u32, 2u32);

    let mut b = ParFnBuilder::new(3);
    let idx = b.local(ValType::I32);
    let out_kind = b.local(ValType::I32);
    let k = b.local(ValType::I32);
    let p_buf = b.local(b_ref);
    let p_tok_count = b.local(ValType::I32);
    let p_trivia_base = b.local(ValType::I32);

    b.extend([
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_P_BUF }, I::LocalSet(p_buf),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_P_TOK_COUNT }, I::LocalSet(p_tok_count),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_P_TRIVIA_BASE }, I::LocalSet(p_trivia_base),
        I::LocalGet(start_idx), I::LocalSet(idx),
        I::I32Const(-1), I::LocalSet(out_kind),
        I::Block(BlockType::Empty),
        I::Loop(BlockType::Empty),
        I::LocalGet(st), I::LocalGet(idx), I::LocalGet(ov_mode), I::Call(fn_ensure),
        I::I32Eqz, I::BrIf(1),
        I::LocalGet(st), I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF },
        I::LocalGet(idx), I::I32Const(TOK_STRIDE), I::I32Mul,
        I::ArrayGet(TY_I32_ARR), I::LocalSet(k),
        I::LocalGet(k), I::LocalGet(p_tok_count), I::I32LtU,
        I::If(BlockType::Result(ValType::I32)),
        I::LocalGet(p_buf), I::LocalGet(p_trivia_base), I::LocalGet(k), I::I32Add, I::ArrayGetU(TY_BYTES),
        I::I32Const(0), I::I32Ne,
        I::Else,
        I::I32Const(0),
        I::End,
        I::If(BlockType::Empty),
        I::LocalGet(idx), I::I32Const(1), I::I32Add, I::LocalSet(idx),
        I::Br(1),
        I::End,
        I::LocalGet(k), I::LocalSet(out_kind),
        I::End,
        I::End,
        I::LocalGet(st), I::LocalGet(idx),
        I::StructSet { struct_type_index: TY_PAR_LEX, field_index: PL_PEEK_NT_IDX },
        I::LocalGet(out_kind),
    ]);
    InternalHelper { ty_idx, func: b.finish() }
}

struct ParCtx {
    // Shared pull-lexer & token/snap/dyn buffer state (passed to internal helpers)
    lex_st: u32,
    // TPX1 parser table (pre-unpacked into TY_I32_ARR once per parse)
    p_buf: u32,
    p_root_rule: u32,
    p_err_rule: u32,
    p_tok_count: u32,
    p_trivia_base: u32,
    p_roots_arr: u32,
    p_nodes_arr: u32,
    p_pool_arr: u32,
    // Source refs retained for post-VM dyn string materialization
    s_buf: u32,
    s_off: u32,
    // Post-VM snapshots loaded from `lex_st` right after dispatch loop exits
    tok_buf: u32,
    tok_cnt: u32,
    dyn_buf: u32,
    dyn_cnt: u32,
    // Parser buffers (TY_I32_ARR)
    ev_buf: u32,
    ev_cap: u32,
    ev_cnt: u32,
    err_buf: u32,
    err_cap: u32,
    err_cnt: u32,
    fr_buf: u32,
    fr_cap: u32,
    fr_cnt: u32,
    cp_buf: u32,
    cp_cap: u32,
    cp_cnt: u32,
    // Parser registers
    tok_pos: u32,
    ov_mode: u32,
    res_ok: u32,
    res_comm: u32,
    cur_enter: u32,
    // 4-local lookahead cache for peek_nt
    peek_tok_pos: u32,
    peek_ov_mode: u32,
    peek_kind: u32,
    peek_nt_idx: u32,
    // Shared scratch locals
    addr: u32,
    tmp0: u32,
    tmp1: u32,
    tmp2: u32,
    tmp3: u32,
    tmp4: u32,
    tmp5: u32,
    tmp6: u32,
    tmp7: u32,
    // Non-aliasing reusable locals for inline VM helpers (0 locals allocated per call site)
    grow_cap: u32,
    rn_w0: u32,
    sa_ek: u32,
    tc_pk: u32,
    ft_ok: u32,
    ft_k: u32,
    ft_tr: u32,
    pp_pi: u32,
    pp_base: u32,
    pp_bp: u32,
    pp_pat_n: u32,
    pp_rule: u32,
    pp_cp: u32,
    pi_ii: u32,
    pi_base: u32,
    pi_bp: u32,
    pi_op_tok: u32,
    pi_ra: u32,
    pi_rule: u32,
    pc_op: u32,
    pc_fl: u32,
    pc_a: u32,
    pc_b: u32,
    pc_desc: u32,
    pc_inf_off: u32,
    pc_inf_len: u32,
    pc_post_off: u32,
    pc_post_len: u32,
    pc_inf_lut_off: u32,
    pc_post_lut_off: u32,
    pc_pk: u32,
    pc_pv: u32,
    pc_pi: u32,
    pc_base: u32,
    pc_bp: u32,
    pc_pat_n: u32,
    pc_pf_rule: u32,
    pc_pf_cp: u32,
    pc_ra: u32,
    pc_inf_rule: u32,
    pc_loop_start: u32,
}

impl Emitter<'_> {
    pub(crate) fn native_parser(&mut self, name: &str) -> Result<u32, String> {
        match name {
            "pack_parser_table" => self.parser_pack_table(),
            "parse_source" => self.parser_parse_source(),
            "parse_cst_native" => self.parser_parse_cst(),
            "bytes_to_hex" => self.parser_bytes_to_hex(),
            "bytes_to_telora_lit" => self.parser_bytes_to_telora_lit(),
            other => Err(format!("WasmGC: unknown std/parser native `{other}`")),
        }
    }

    fn parser_bytes_to_hex(&mut self) -> Result<u32, String> {
        let p0 = self.param(0);
        self.emit_bytes_to_hex_val(p0)
    }

    pub(crate) fn emit_bytes_to_hex_val(&mut self, p0: u32) -> Result<u32, String> {
        let src_arr = self.local(ref_concrete(true, TY_BYTES));
        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        let out_len = self.local(ValType::I32);
        let out_arr = self.local(ref_concrete(true, TY_BYTES));
        let i = self.local(ValType::I32);
        let b = self.local(ValType::I32);
        let nib = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_STR));

        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 1 },
            I::LocalSet(src_arr),
        ]);
        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 2 },
            I::LocalSet(start),
        ]);
        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 3 },
            I::LocalGet(start),
            I::I32Sub,
            I::LocalTee(len),
            I::I32Const(1),
            I::I32Shl,
            I::LocalTee(out_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(out_arr),
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(src_arr),
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(b),
            // high nibble
            I::LocalGet(out_arr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Shl,
            I::LocalGet(b),
            I::I32Const(4),
            I::I32ShrU,
            I::LocalTee(nib),
            I::LocalGet(nib),
            I::I32Const(10),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(48),
            I::Else,
            I::I32Const(87),
            I::End,
            I::I32Add,
            I::ArraySet(TY_BYTES),
            // low nibble
            I::LocalGet(out_arr),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Shl,
            I::I32Const(1),
            I::I32Add,
            I::LocalGet(b),
            I::I32Const(15),
            I::I32And,
            I::LocalTee(nib),
            I::LocalGet(nib),
            I::I32Const(10),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(48),
            I::Else,
            I::I32Const(87),
            I::End,
            I::I32Add,
            I::ArraySet(TY_BYTES),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
            I::I64Const(0),
            I::LocalGet(out_arr),
            I::RefAsNonNull,
            I::I32Const(0),
            I::LocalGet(out_len),
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    /// Two-pass exact-size serializer emitting a single-line Telora bytes literal `b"..."`
    /// matching JS byte-for-byte: `\0`, `\n`, `\r`, `\t`, `\"`, `\\`, printable ASCII, or `\xHH`.
    fn parser_bytes_to_telora_lit(&mut self) -> Result<u32, String> {
        let p0 = self.param(0);
        let src_arr = self.local(ref_concrete(true, TY_BYTES));
        let start = self.local(ValType::I32);
        let len = self.local(ValType::I32);
        let out_len = self.local(ValType::I32);
        let out_arr = self.local(ref_concrete(true, TY_BYTES));
        let i = self.local(ValType::I32);
        let pos = self.local(ValType::I32);
        let b = self.local(ValType::I32);
        let nib = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_STR));

        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 1 },
            I::LocalSet(src_arr),
        ]);
        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 2 },
            I::LocalSet(start),
        ]);
        self.push_local(p0);
        self.extend([
            I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 3 },
            I::LocalGet(start),
            I::I32Sub,
            I::LocalSet(len),
            // Pass 1: exact byte length (start at 3 for `b"` + `"`)
            I::I32Const(3),
            I::LocalSet(out_len),
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(src_arr),
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalTee(b),
            I::I32Eqz,
            I::LocalGet(b), I::I32Const(10), I::I32Eq, I::I32Or,
            I::LocalGet(b), I::I32Const(13), I::I32Eq, I::I32Or,
            I::LocalGet(b), I::I32Const(9), I::I32Eq, I::I32Or,
            I::LocalGet(b), I::I32Const(34), I::I32Eq, I::I32Or,
            I::LocalGet(b), I::I32Const(92), I::I32Eq, I::I32Or,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(2),
            I::Else,
            I::LocalGet(b), I::I32Const(32), I::I32GeU,
            I::LocalGet(b), I::I32Const(126), I::I32LeU,
            I::I32And,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(1),
            I::Else,
            I::I32Const(4),
            I::End,
            I::End,
            I::LocalGet(out_len),
            I::I32Add,
            I::LocalSet(out_len),
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
            // Allocate exact output buffer & write prefix `b"`
            I::LocalGet(out_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(out_arr),
            I::LocalGet(out_arr), I::I32Const(0), I::I32Const(98), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::I32Const(1), I::I32Const(34), I::ArraySet(TY_BYTES),
            I::I32Const(2),
            I::LocalSet(pos),
            // Pass 2: encode bytes
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(len),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(src_arr),
            I::LocalGet(start),
            I::LocalGet(i),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::LocalSet(b),
            I::Block(BlockType::Empty),
            I::LocalGet(b), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(48), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(10), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(110), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(13), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(114), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(9), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(116), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(34), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(34), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(92), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(2), I::I32Add, I::LocalSet(pos),
            I::Br(1),
            I::End,
            I::LocalGet(b), I::I32Const(32), I::I32GeU,
            I::LocalGet(b), I::I32Const(126), I::I32LeU,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(out_arr), I::LocalGet(pos), I::LocalGet(b), I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(1), I::I32Add, I::LocalSet(pos),
            I::Else,
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(92), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(1), I::I32Add, I::I32Const(120), I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(2), I::I32Add,
            I::LocalGet(b), I::I32Const(4), I::I32ShrU,
            I::LocalTee(nib),
            I::LocalGet(nib), I::I32Const(10), I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(48),
            I::Else,
            I::I32Const(87),
            I::End,
            I::I32Add,
            I::ArraySet(TY_BYTES),
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(3), I::I32Add,
            I::LocalGet(b), I::I32Const(15), I::I32And,
            I::LocalTee(nib),
            I::LocalGet(nib), I::I32Const(10), I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::I32Const(48),
            I::Else,
            I::I32Const(87),
            I::End,
            I::I32Add,
            I::ArraySet(TY_BYTES),
            I::LocalGet(pos), I::I32Const(4), I::I32Add, I::LocalSet(pos),
            I::End,
            I::End,
            I::LocalGet(i),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
            I::LocalGet(out_arr), I::LocalGet(pos), I::I32Const(34), I::ArraySet(TY_BYTES),
            I::I64Const(0),
            I::LocalGet(out_arr),
            I::RefAsNonNull,
            I::I32Const(0),
            I::LocalGet(out_len),
            I::StructNew(TY_STR),
            I::LocalSet(out),
        ]);
        Ok(out)
    }

    fn parser_pack_table(&mut self) -> Result<u32, String> {
        let args = self.mir.types[self.ty(self.key.node)?.index()].arguments.clone();
        // (root_rule, err_rule, trivia_flags, rule_roots, nodes_flat[5*N], pool)
        let p_root = self.param(0);
        let p_err = self.param(1);
        let p_trivia = self.param(2);
        let p_roots = self.param(3);
        let p_nodes = self.param(4);
        let p_pool = self.param(5);

        let (_, _, _, tok_count) = self.array_len_parts(p_trivia, args[2]);
        let (_, _, _, rule_count) = self.array_len_parts(p_roots, args[3]);
        let (nd_view_w, nd_arr_w, nd_start, nd_len) = self.array_len_parts(p_nodes, args[4]);
        let (_, _, _, pool_len) = self.array_len_parts(p_pool, args[5]);

        let root_rule = self.local(ValType::I32);
        let err_rule = self.local(ValType::I32);
        let node_count = self.local(ValType::I32);
        let off_trivia = self.local(ValType::I32);
        let off_roots = self.local(ValType::I32);
        let off_nodes = self.local(ValType::I32);
        let off_pool = self.local(ValType::I32);
        let total_len = self.local(ValType::I32);
        let buf = self.local(ref_concrete(true, TY_BYTES));
        let tmp_off = self.local(ValType::I32);
        let out = self.local(ref_concrete(true, TY_BYTES_VAL));

        self.push_local(p_root);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(root_rule),
        ]);
        self.push_local(p_err);
        self.extend([
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(err_rule),
        ]);
        self.extend([
            I::LocalGet(nd_len),
            I::I32Const(5),
            I::I32DivU,
            I::LocalSet(node_count),
            I::I32Const(TPX1_HEADER_LEN),
            I::LocalTee(off_trivia),
            I::LocalGet(tok_count),
            I::I32Add,
            I::LocalTee(off_roots),
            I::LocalGet(rule_count),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_nodes),
            I::LocalGet(node_count),
            I::I32Const(TPX1_NODE_STRIDE),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(off_pool),
            I::LocalGet(pool_len),
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalTee(total_len),
            I::ArrayNewDefault(TY_BYTES),
            I::LocalSet(buf),
        ]);

        for (idx, b) in b"TPX1".iter().enumerate() {
            self.extend([
                I::LocalGet(buf),
                I::I32Const(idx as i32),
                I::I32Const(*b as i32),
                I::ArraySet(TY_BYTES),
            ]);
        }
        let hdr = [
            (4, root_rule),
            (8, err_rule),
            (12, rule_count),
            (16, tok_count),
            (20, node_count),
            (24, pool_len),
            (28, off_trivia),
            (32, off_roots),
            (36, off_nodes),
            (40, off_pool),
        ];
        for (h_off, vl) in hdr {
            self.extend([I::I32Const(h_off), I::LocalSet(tmp_off)]);
            self.emit_write_u32_le(buf, tmp_off, vl);
        }

        self.emit_copy_int_array_as_le(p_trivia, args[2], buf, off_trivia, 1);
        self.emit_copy_int_array_as_le(p_roots, args[3], buf, off_roots, 4);
        self.emit_copy_int_array_as_le(p_pool, args[5], buf, off_pool, 4);

        // Pack 5-int nodes into 12-byte records: [op:u8, flags:u8, a:u16, b:u32, c:u32]
        let nd_back = self.local(ref_concrete(true, nd_arr_w));
        let i = self.local(ValType::I32);
        let si = self.local(ValType::I32);
        let di = self.local(ValType::I32);
        let val = self.local(ValType::I32);
        self.push_local(p_nodes);
        self.extend([
            I::StructGet { struct_type_index: nd_view_w, field_index: 1 },
            I::LocalSet(nd_back),
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i),
            I::LocalGet(node_count),
            I::I32GeU,
            I::BrIf(1),
            I::LocalGet(nd_start),
            I::LocalGet(i),
            I::I32Const(5),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(si),
            I::LocalGet(off_nodes),
            I::LocalGet(i),
            I::I32Const(TPX1_NODE_STRIDE),
            I::I32Mul,
            I::I32Add,
            I::LocalSet(di),
        ]);
        for (sd, dd) in [(0i32, 0i32), (1, 1)] {
            self.extend([
                I::LocalGet(buf),
                I::LocalGet(di),
            ]);
            if dd > 0 { self.extend([I::I32Const(dd), I::I32Add]); }
            self.extend([I::LocalGet(nd_back), I::LocalGet(si)]);
            if sd > 0 { self.extend([I::I32Const(sd), I::I32Add]); }
            self.extend([
                I::ArrayGet(nd_arr_w),
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::I32WrapI64,
                I::I32Const(0xFF),
                I::I32And,
                I::ArraySet(TY_BYTES),
            ]);
        }
        // a: u16 at di + 2
        self.extend([
            I::LocalGet(nd_back), I::LocalGet(si), I::I32Const(2), I::I32Add,
            I::ArrayGet(nd_arr_w),
            I::StructGet { struct_type_index: TY_INT, field_index: 1 },
            I::I32WrapI64,
            I::LocalSet(val),
            I::LocalGet(di), I::I32Const(2), I::I32Add, I::LocalSet(tmp_off),
        ]);
        self.emit_write_u16_le(buf, tmp_off, val);
        // b: u32 at di + 4, c: u32 at di + 8
        for (sd, dd) in [(3i32, 4i32), (4, 8)] {
            self.extend([
                I::LocalGet(nd_back), I::LocalGet(si), I::I32Const(sd), I::I32Add,
                I::ArrayGet(nd_arr_w),
                I::StructGet { struct_type_index: TY_INT, field_index: 1 },
                I::I32WrapI64,
                I::LocalSet(val),
                I::LocalGet(di), I::I32Const(dd), I::I32Add, I::LocalSet(tmp_off),
            ]);
            self.emit_write_u32_le(buf, tmp_off, val);
        }
        self.extend([
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);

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

    // --- Growable TY_I32_ARR buffer helpers ---

    fn par_grow_i32(&mut self, c: &ParCtx, buf: u32, cap: u32, cnt: u32, stride: i32) {
        let fn_grow = self.plan.fn_par_grow_i32.expect("missing fn_par_grow_i32");
        self.extend([
            I::LocalGet(cnt),
            I::LocalGet(cap),
            I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(cap),
            I::I32Const(2),
            I::I32Mul,
            I::LocalSet(c.grow_cap),
            I::LocalGet(buf),
            I::RefAsNonNull,
            I::LocalGet(c.grow_cap),
            I::LocalGet(cnt),
            I::I32Const(stride),
            I::Call(fn_grow),
            I::LocalSet(buf),
            I::LocalGet(c.grow_cap),
            I::LocalSet(cap),
            I::End,
        ]);
    }

    fn par_write_rec_i32(&mut self, buf: u32, idx: u32, stride: i32, field: i32, val: u32) {
        self.extend([I::LocalGet(buf), I::LocalGet(idx)]);
        if stride != 1 {
            self.extend([I::I32Const(stride), I::I32Mul]);
        }
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::LocalGet(val), I::ArraySet(TY_I32_ARR)]);
    }

    fn par_write_rec_const(&mut self, buf: u32, idx: u32, stride: i32, field: i32, val: i32) {
        self.extend([I::LocalGet(buf), I::LocalGet(idx)]);
        if stride != 1 {
            self.extend([I::I32Const(stride), I::I32Mul]);
        }
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::I32Const(val), I::ArraySet(TY_I32_ARR)]);
    }

    fn par_read_rec_i32(&mut self, buf: u32, idx: u32, stride: i32, field: i32, dst: u32) {
        self.extend([I::LocalGet(buf), I::LocalGet(idx)]);
        if stride != 1 {
            self.extend([I::I32Const(stride), I::I32Mul]);
        }
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::ArrayGet(TY_I32_ARR), I::LocalSet(dst)]);
    }

    fn par_write_base_i32(&mut self, buf: u32, base: u32, field: i32, val: u32) {
        self.extend([I::LocalGet(buf), I::LocalGet(base)]);
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::LocalGet(val), I::ArraySet(TY_I32_ARR)]);
    }

    fn par_write_base_const(&mut self, buf: u32, base: u32, field: i32, val: i32) {
        self.extend([I::LocalGet(buf), I::LocalGet(base)]);
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::I32Const(val), I::ArraySet(TY_I32_ARR)]);
    }

    fn par_read_base_i32(&mut self, buf: u32, base: u32, field: i32, dst: u32) {
        self.extend([I::LocalGet(buf), I::LocalGet(base)]);
        if field > 0 {
            self.extend([I::I32Const(field), I::I32Add]);
        }
        self.extend([I::ArrayGet(TY_I32_ARR), I::LocalSet(dst)]);
    }

    fn par_push_ev_local(&mut self, c: &ParCtx, kind: i32, payload: u32, fwd: i32) {
        self.par_grow_i32(c, c.ev_buf, c.ev_cap, c.ev_cnt, EV_STRIDE);
        self.extend([
            I::LocalGet(c.ev_cnt), I::I32Const(EV_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_write_base_const(c.ev_buf, c.addr, 0, kind);
        self.par_write_base_i32(c.ev_buf, c.addr, 1, payload);
        self.par_write_base_const(c.ev_buf, c.addr, 2, fwd);
        self.extend([I::LocalGet(c.ev_cnt), I::I32Const(1), I::I32Add, I::LocalSet(c.ev_cnt)]);
    }

    fn par_push_ev_const(&mut self, c: &ParCtx, kind: i32, payload: i32, fwd: i32) {
        self.par_grow_i32(c, c.ev_buf, c.ev_cap, c.ev_cnt, EV_STRIDE);
        self.extend([
            I::LocalGet(c.ev_cnt), I::I32Const(EV_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_write_base_const(c.ev_buf, c.addr, 0, kind);
        self.par_write_base_const(c.ev_buf, c.addr, 1, payload);
        self.par_write_base_const(c.ev_buf, c.addr, 2, fwd);
        self.extend([I::LocalGet(c.ev_cnt), I::I32Const(1), I::I32Add, I::LocalSet(c.ev_cnt)]);
    }

    fn par_push_err(&mut self, c: &ParCtx, tok_pos: u32, exp: u32, act: u32) {
        self.par_grow_i32(c, c.err_buf, c.err_cap, c.err_cnt, ERR_STRIDE);
        self.extend([
            I::LocalGet(c.err_cnt), I::I32Const(ERR_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_write_base_i32(c.err_buf, c.addr, 0, tok_pos);
        self.par_write_base_i32(c.err_buf, c.addr, 1, exp);
        self.par_write_base_i32(c.err_buf, c.addr, 2, act);
        self.extend([I::LocalGet(c.err_cnt), I::I32Const(1), I::I32Add, I::LocalSet(c.err_cnt)]);
    }

    fn par_push_cp(&mut self, c: &ParCtx, extra: u32, dst_idx: u32) {
        self.par_grow_i32(c, c.cp_buf, c.cp_cap, c.cp_cnt, CP_STRIDE);
        self.extend([
            I::LocalGet(c.cp_cnt),
            I::LocalTee(dst_idx),
            I::I32Const(CP_STRIDE),
            I::I32Mul,
            I::LocalSet(c.addr),
        ]);
        self.par_write_base_i32(c.cp_buf, c.addr, 0, c.tok_pos);
        self.par_write_base_i32(c.cp_buf, c.addr, 1, c.ev_cnt);
        self.par_write_base_i32(c.cp_buf, c.addr, 2, c.err_cnt);
        self.par_write_base_const(c.cp_buf, c.addr, 3, 0);
        self.par_write_base_i32(c.cp_buf, c.addr, 4, extra);
        self.extend([I::LocalGet(c.cp_cnt), I::I32Const(1), I::I32Add, I::LocalSet(c.cp_cnt)]);
    }

    fn par_restore_cp(&mut self, c: &ParCtx, cp_idx: u32) {
        self.extend([
            I::LocalGet(cp_idx), I::I32Const(CP_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(c.cp_buf, c.addr, 0, c.tok_pos);
        self.par_read_base_i32(c.cp_buf, c.addr, 1, c.ev_cnt);
        self.par_read_base_i32(c.cp_buf, c.addr, 2, c.err_cnt);
        self.extend([I::I32Const(-1), I::LocalSet(c.peek_tok_pos)]);
    }

    fn par_push_fr(&mut self, c: &ParCtx, tag: i32, vals: &[u32]) {
        self.par_grow_i32(c, c.fr_buf, c.fr_cap, c.fr_cnt, FRAME_STRIDE);
        self.extend([
            I::LocalGet(c.fr_cnt), I::I32Const(FRAME_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_write_base_const(c.fr_buf, c.addr, 0, tag);
        for (i, &v) in vals.iter().enumerate() {
            self.par_write_base_i32(c.fr_buf, c.addr, (i + 1) as i32, v);
        }
        self.extend([I::LocalGet(c.fr_cnt), I::I32Const(1), I::I32Add, I::LocalSet(c.fr_cnt)]);
    }

    fn par_read_pool(&mut self, c: &ParCtx, idx: u32, dst: u32) {
        self.extend([
            I::LocalGet(c.p_pool_arr),
            I::LocalGet(idx),
            I::ArrayGet(TY_I32_ARR),
            I::LocalSet(dst),
        ]);
    }

    fn par_read_rule_root(&mut self, c: &ParCtx, rule_id: u32, dst: u32) {
        self.extend([
            I::LocalGet(c.p_roots_arr),
            I::LocalGet(rule_id),
            I::ArrayGet(TY_I32_ARR),
            I::LocalSet(dst),
        ]);
    }

    fn par_read_node(&mut self, c: &ParCtx, nid: u32, op: u32, flags: u32, a: u32, b: u32, cc: u32) {
        self.extend([
            I::LocalGet(nid),
            I::I32Const(3),
            I::I32Mul,
            I::LocalSet(c.addr),
            I::LocalGet(c.p_nodes_arr),
            I::LocalGet(c.addr),
            I::ArrayGet(TY_I32_ARR),
            I::LocalTee(c.rn_w0),
            I::I32Const(0xFF),
            I::I32And,
            I::LocalSet(op),
            I::LocalGet(c.rn_w0),
            I::I32Const(8),
            I::I32ShrU,
            I::I32Const(0xFF),
            I::I32And,
            I::LocalSet(flags),
            I::LocalGet(c.rn_w0),
            I::I32Const(16),
            I::I32ShrU,
            I::LocalSet(a),
            I::LocalGet(c.p_nodes_arr),
            I::LocalGet(c.addr),
            I::I32Const(1),
            I::I32Add,
            I::ArrayGet(TY_I32_ARR),
            I::LocalSet(b),
            I::LocalGet(c.p_nodes_arr),
            I::LocalGet(c.addr),
            I::I32Const(2),
            I::I32Add,
            I::ArrayGet(TY_I32_ARR),
            I::LocalSet(cc),
        ]);
    }

    fn par_is_trivia(&mut self, c: &ParCtx, kind: u32, dst: u32) {
        self.extend([
            I::LocalGet(kind),
            I::LocalGet(c.p_tok_count),
            I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
            I::LocalGet(c.p_buf),
            I::LocalGet(c.p_trivia_base),
            I::LocalGet(kind),
            I::I32Add,
            I::ArrayGetU(TY_BYTES),
            I::I32Const(0),
            I::I32Ne,
            I::Else,
            I::I32Const(0),
            I::End,
            I::LocalSet(dst),
        ]);
    }

    fn par_emit_ensure(&mut self, c: &ParCtx, idx: u32, out_ok: u32) {
        let fn_ensure = self.plan.fn_par_ensure.expect("missing fn_par_ensure");
        self.extend([
            I::LocalGet(c.lex_st),
            I::RefAsNonNull,
            I::LocalGet(idx),
            I::LocalGet(c.ov_mode),
            I::Call(fn_ensure),
            I::LocalSet(out_ok),
        ]);
    }

    fn par_emit_peek_nt(&mut self, c: &ParCtx, out_kind: u32) {
        let fn_peek = self.plan.fn_par_peek_nt_slow.expect("missing fn_par_peek_nt_slow");
        self.extend([
            I::LocalGet(c.tok_pos), I::LocalGet(c.peek_tok_pos), I::I32Eq,
            I::LocalGet(c.ov_mode), I::LocalGet(c.peek_ov_mode), I::I32Eq,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(c.peek_kind), I::LocalSet(out_kind),
            I::Else,
            I::LocalGet(c.lex_st),
            I::RefAsNonNull,
            I::LocalGet(c.tok_pos),
            I::LocalGet(c.ov_mode),
            I::Call(fn_peek),
            I::LocalTee(out_kind),
            I::LocalSet(c.peek_kind),
            I::LocalGet(c.tok_pos), I::LocalSet(c.peek_tok_pos),
            I::LocalGet(c.ov_mode), I::LocalSet(c.peek_ov_mode),
            I::LocalGet(c.lex_st),
            I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_PEEK_NT_IDX },
            I::LocalSet(c.peek_nt_idx),
            I::End,
        ]);
    }

    fn par_emit_consume_peeked(&mut self, c: &ParCtx) {
        // Precondition: peek_nt just succeeded at current tok_pos with pk >= 0,
        // so tokens tok_pos..=peek_nt_idx are already lexed and trivia precedes peek_nt_idx.
        self.extend([
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(c.tok_pos), I::LocalGet(c.peek_nt_idx), I::I32GtU, I::BrIf(1),
        ]);
        self.par_push_ev_local(c, 2, c.tok_pos, -1);
        self.extend([
            I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos),
            I::Br(0),
            I::End,
            I::End,
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
        ]);
    }

    fn par_emit_flush_trivia(&mut self, c: &ParCtx) {
        self.extend([I::Block(BlockType::Empty), I::Loop(BlockType::Empty)]);
        self.par_emit_ensure(c, c.tok_pos, c.ft_ok);
        self.extend([
            I::LocalGet(c.ft_ok), I::I32Eqz, I::BrIf(1),
            I::LocalGet(c.lex_st),
            I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF },
            I::LocalGet(c.tok_pos), I::I32Const(TOK_STRIDE), I::I32Mul,
            I::ArrayGet(TY_I32_ARR), I::LocalSet(c.ft_k),
        ]);
        self.par_is_trivia(c, c.ft_k, c.ft_tr);
        self.extend([I::LocalGet(c.ft_tr), I::I32Eqz, I::BrIf(1)]);
        self.par_push_ev_local(c, 2, c.tok_pos, -1);
        self.extend([
            I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos),
            I::Br(0),
            I::End,
            I::End,
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
        ]);
    }

    fn par_emit_try_consume(&mut self, c: &ParCtx, expected: u32, out_ok: u32) {
        self.par_emit_peek_nt(c, c.tc_pk);
        self.extend([
            I::LocalGet(c.tc_pk), I::LocalGet(expected), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_consume_peeked(c);
        self.extend([
            I::I32Const(1), I::LocalSet(out_ok),
            I::Else,
            I::I32Const(0), I::LocalSet(out_ok),
            I::End,
        ]);
    }

    fn par_emit_start_at(&mut self, c: &ParCtx, cp_ev: u32, rule_id: u32, out_cp: u32) {
        self.par_read_rec_i32(c.ev_buf, cp_ev, EV_STRIDE, 0, c.sa_ek);
        self.extend([
            I::LocalGet(c.sa_ek), I::I32Const(3), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.par_write_rec_const(c.ev_buf, cp_ev, EV_STRIDE, 0, 0);
        self.par_write_rec_i32(c.ev_buf, cp_ev, EV_STRIDE, 1, rule_id);
        self.par_write_rec_const(c.ev_buf, cp_ev, EV_STRIDE, 2, -1);
        self.extend([I::LocalGet(cp_ev), I::LocalSet(out_cp), I::Else]);
        self.extend([I::LocalGet(c.ev_cnt), I::LocalSet(out_cp)]);
        self.par_push_ev_local(c, 0, rule_id, -1);
        self.par_write_rec_i32(c.ev_buf, cp_ev, EV_STRIDE, 2, out_cp);
        self.emit(I::End);
    }

    fn par_emit_pratt_post_loop(
        &mut self,
        c: &ParCtx,
        nid: u32,
        min_bp: u32,
        cp_idx: u32,
        post_off: u32,
        post_len: u32,
        start_var: u32,
        done_depth_from_here: u32,
    ) {
        let (pi, base, bp, pat_n, pf_rule, pf_cp) =
            (c.pp_pi, c.pp_base, c.pp_bp, c.pp_pat_n, c.pp_rule, c.pp_cp);

        self.extend([
            I::LocalGet(start_var), I::LocalSet(pi),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pi), I::LocalGet(post_len), I::I32GeU, I::BrIf(1),
            I::LocalGet(post_off), I::LocalGet(pi), I::I32Const(3), I::I32Mul, I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, bp);
        self.extend([
            I::LocalGet(bp), I::LocalGet(min_bp), I::I32GeU,
            I::If(BlockType::Empty),
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, pat_n);
        self.extend([I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, pf_rule);
        self.par_push_cp(c, c.tok_pos, pf_cp);
        self.par_push_fr(c, 10, &[nid, min_bp, pi, pf_rule, pf_cp, cp_idx]);
        self.extend([
            I::LocalGet(pat_n), I::LocalSet(c.cur_enter),
            // Inside If -> Loop -> Block (3 nested scopes)
            I::Br(done_depth_from_here + 3),
            I::End,
            I::LocalGet(pi), I::I32Const(1), I::I32Add, I::LocalSet(pi),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn par_emit_pratt_inf_loop(
        &mut self,
        c: &ParCtx,
        nid: u32,
        min_bp: u32,
        cp_idx: u32,
        inf_off: u32,
        inf_len: u32,
        pk: u32,
        done_depth_from_here: u32,
    ) {
        let (ii, base, bp, op_tok, ra, inf_rule) =
            (c.pi_ii, c.pi_base, c.pi_bp, c.pi_op_tok, c.pi_ra, c.pi_rule);

        self.extend([
            I::I32Const(0), I::LocalSet(ii),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(ii), I::LocalGet(inf_len), I::I32GeU, I::BrIf(1),
            I::LocalGet(inf_off), I::LocalGet(ii), I::I32Const(4), I::I32Mul, I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, bp);
        self.extend([I::LocalGet(base), I::I32Const(2), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, op_tok);
        self.extend([
            I::LocalGet(bp), I::LocalGet(min_bp), I::I32GeU,
            I::LocalGet(op_tok), I::LocalGet(pk), I::I32Eq,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(inf_off), I::LocalGet(ii), I::I32Const(4), I::I32Mul, I::I32Add, I::LocalSet(base),
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(c, c.addr, ra);
        self.extend([I::LocalGet(base), I::I32Const(3), I::I32Add, I::LocalSet(c.addr)]);
        self.par_read_pool(c, c.addr, inf_rule);
        self.par_emit_consume_peeked(c);
        self.par_push_fr(c, 11, &[nid, min_bp, inf_rule, cp_idx]);
        self.extend([
            I::LocalGet(ra),
            I::If(BlockType::Result(ValType::I32)), I::LocalGet(bp),
            I::Else, I::LocalGet(bp), I::I32Const(1), I::I32Add,
            I::End,
            I::I32Const(20), I::I32Shl,
            I::LocalGet(nid), I::I32Or, I::LocalSet(c.cur_enter),
            // Inside If -> Loop -> Block (3 nested scopes)
            I::Br(done_depth_from_here + 3),
            I::End,
            I::LocalGet(ii), I::I32Const(1), I::I32Add, I::LocalSet(ii),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn par_emit_pratt_continue(
        &mut self,
        c: &ParCtx,
        nid: u32,
        min_bp: u32,
        cp_idx: u32,
        start_pi: u32,
    ) {
        let (op, fl, a, b, desc) = (c.pc_op, c.pc_fl, c.pc_a, c.pc_b, c.pc_desc);
        let (inf_off, inf_len, post_off, post_len) =
            (c.pc_inf_off, c.pc_inf_len, c.pc_post_off, c.pc_post_len);
        let (inf_lut_off, post_lut_off) = (c.pc_inf_lut_off, c.pc_post_lut_off);
        let (pk, pv, pi, base, bp, pat_n, pf_rule, pf_cp, ra, inf_rule, loop_start) = (
            c.pc_pk, c.pc_pv, c.pc_pi, c.pc_base, c.pc_bp, c.pc_pat_n,
            c.pc_pf_rule, c.pc_pf_cp, c.pc_ra, c.pc_inf_rule, c.pc_loop_start,
        );

        self.par_read_node(c, nid, op, fl, a, b, desc);
        self.extend([I::LocalGet(desc), I::I32Const(2), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, inf_off);
        self.extend([I::LocalGet(desc), I::I32Const(3), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, inf_len);
        self.extend([I::LocalGet(desc), I::I32Const(4), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, post_off);
        self.extend([I::LocalGet(desc), I::I32Const(5), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, post_len);

        // Single peek_nt shared by BOTH postfix AND infix dispatch!
        self.par_emit_peek_nt(c, pk);

        self.extend([I::Block(BlockType::Empty)]); // $done (depth 0 from top level)

        // 1. Postfix dispatch
        self.extend([
            I::LocalGet(post_len), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty), // depth 1
            I::LocalGet(fl), I::I32Const(1), I::I32And,
            I::If(BlockType::Empty), // depth 2
            I::LocalGet(pk), I::I32Const(0), I::I32LtS,
            I::LocalGet(pk), I::LocalGet(c.p_tok_count), I::I32GeS,
            I::I32Or,
            I::If(BlockType::Empty), // depth 3 (EOF/OOB)
            I::LocalGet(fl), I::I32Const(2), I::I32And,
            I::If(BlockType::Empty), // depth 4
        ]);
        self.par_emit_pratt_post_loop(c, nid, min_bp, cp_idx, post_off, post_len, start_pi, 4);
        self.extend([
            I::End, // depth 3
            I::Else, // in-range pk (depth 3)
            I::LocalGet(desc), I::I32Const(8), I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, post_lut_off);
        self.extend([I::LocalGet(post_lut_off), I::LocalGet(pk), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, pv);
        self.extend([
            I::LocalGet(pv), I::I32Const(0), I::I32GtS,
            I::If(BlockType::Empty), // depth 4 (unique postfix pi = pv - 1)
            I::LocalGet(pv), I::I32Const(1), I::I32Sub, I::LocalSet(pi),
            I::LocalGet(pi), I::LocalGet(start_pi), I::I32GeU,
            I::If(BlockType::Empty), // depth 5
            I::LocalGet(post_off), I::LocalGet(pi), I::I32Const(3), I::I32Mul, I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, bp);
        self.extend([
            I::LocalGet(bp), I::LocalGet(min_bp), I::I32GeU,
            I::If(BlockType::Empty), // depth 6
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, pat_n);
        self.extend([I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, pf_rule);
        self.par_push_cp(c, c.tok_pos, pf_cp);
        self.par_push_fr(c, 10, &[nid, min_bp, pi, pf_rule, pf_cp, cp_idx]);
        self.extend([
            I::LocalGet(pat_n), I::LocalSet(c.cur_enter),
            I::Br(6), // -> $done
            I::End, // depth 5
            I::End, // depth 4
            I::Else,
            I::LocalGet(pv), I::I32Const(0), I::I32LtS,
            I::If(BlockType::Empty), // depth 5 (ambiguous postfix, first_pi = pv & 0x7FFF_FFFF)
            I::LocalGet(pv), I::I32Const(0x7FFF_FFFF), I::I32And, I::LocalSet(loop_start),
            I::LocalGet(start_pi), I::LocalGet(loop_start), I::I32GtU,
            I::If(BlockType::Empty), I::LocalGet(start_pi), I::LocalSet(loop_start), I::End,
        ]);
        self.par_emit_pratt_post_loop(c, nid, min_bp, cp_idx, post_off, post_len, loop_start, 5);
        self.extend([
            I::End, // depth 4
            I::End, // depth 3
            I::End, // depth 2 (OOB/in-range)
            I::Else, // fallback linear postfix (depth 2)
        ]);
        self.par_emit_pratt_post_loop(c, nid, min_bp, cp_idx, post_off, post_len, start_pi, 2);
        self.extend([
            I::End, // depth 1 (fl & 1)
            I::End, // depth 0 (post_len > 0)
        ]);

        // 2. Infix dispatch (reusing the SAME `pk`!)
        self.extend([
            I::LocalGet(pk), I::I32Const(0), I::I32GeS,
            I::LocalGet(inf_len), I::I32Const(0), I::I32GtU,
            I::I32And,
            I::If(BlockType::Empty), // depth 1
            I::LocalGet(fl), I::I32Const(1), I::I32And,
            I::LocalGet(pk), I::LocalGet(c.p_tok_count), I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty), // depth 2 (O(1) inf_lut)
            I::LocalGet(desc), I::I32Const(7), I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, inf_lut_off);
        self.extend([I::LocalGet(inf_lut_off), I::LocalGet(pk), I::I32Add, I::LocalSet(base)]);
        self.par_read_pool(c, base, pv);
        self.extend([
            I::LocalGet(pv), I::I32Const(0), I::I32GtS,
            I::If(BlockType::Empty), // depth 3 (unique infix ii = pv - 1)
            I::LocalGet(inf_off), I::LocalGet(pv), I::I32Const(1), I::I32Sub, I::I32Const(4), I::I32Mul, I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(c, base, bp);
        self.extend([
            I::LocalGet(bp), I::LocalGet(min_bp), I::I32GeU,
            I::If(BlockType::Empty), // depth 4
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(c, c.addr, ra);
        self.extend([I::LocalGet(base), I::I32Const(3), I::I32Add, I::LocalSet(c.addr)]);
        self.par_read_pool(c, c.addr, inf_rule);
        self.par_emit_consume_peeked(c);
        self.par_push_fr(c, 11, &[nid, min_bp, inf_rule, cp_idx]);
        self.extend([
            I::LocalGet(ra),
            I::If(BlockType::Result(ValType::I32)), I::LocalGet(bp),
            I::Else, I::LocalGet(bp), I::I32Const(1), I::I32Add,
            I::End,
            I::I32Const(20), I::I32Shl,
            I::LocalGet(nid), I::I32Or, I::LocalSet(c.cur_enter),
            I::Br(4), // -> $done
            I::End, // depth 3
            I::Else,
            I::LocalGet(pv), I::I32Const(0), I::I32LtS,
            I::If(BlockType::Empty), // depth 4 (linear fallback)
        ]);
        self.par_emit_pratt_inf_loop(c, nid, min_bp, cp_idx, inf_off, inf_len, pk, 4);
        self.extend([
            I::End, // depth 3
            I::End, // depth 2
            I::Else, // fallback linear infix (depth 2)
        ]);
        self.par_emit_pratt_inf_loop(c, nid, min_bp, cp_idx, inf_off, inf_len, pk, 2);
        self.extend([
            I::End, // depth 1 (fl & 1)
            I::End, // depth 0 (pk >= 0 && inf_len > 0)
        ]);

        // 3. Finish Pratt
        self.par_read_rec_i32(c.cp_buf, cp_idx, CP_STRIDE, 3, c.res_comm);
        self.extend([
            I::LocalGet(cp_idx), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::End, // $done
        ]);
    }

    fn par_emit_unpack_u32_arr(&mut self, p_buf: u32, start_off: u32, count: u32, dst_arr: u32) {
        let i = self.local(ValType::I32);
        let addr = self.local(ValType::I32);
        let v = self.local(ValType::I32);
        self.extend([
            I::LocalGet(count),
            I::ArrayNewDefault(TY_I32_ARR),
            I::LocalSet(dst_arr),
            I::I32Const(0),
            I::LocalSet(i),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(count), I::I32GeU, I::BrIf(1),
            I::LocalGet(start_off), I::LocalGet(i), I::I32Const(4), I::I32Mul, I::I32Add, I::LocalSet(addr),
        ]);
        self.emit_read_u32_le(p_buf, addr, v);
        self.extend([
            I::LocalGet(dst_arr), I::LocalGet(i), I::LocalGet(v), I::ArraySet(TY_I32_ARR),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0),
            I::End,
            I::End,
        ]);
    }

    fn parser_emit_vm_core(&mut self) -> Result<ParCtx, String> {
        let p_lt = self.param(0);
        let p_pt = self.param(1);
        let p_src = self.param(2);
        let p_init_mode = self.param(3);
        let p_err_kind = self.param(4);

        let c = ParCtx {
            lex_st: self.local(ref_concrete(true, TY_PAR_LEX)),
            p_buf: self.local(ref_concrete(true, TY_BYTES)),
            p_root_rule: self.local(ValType::I32),
            p_err_rule: self.local(ValType::I32),
            p_tok_count: self.local(ValType::I32),
            p_trivia_base: self.local(ValType::I32),
            p_roots_arr: self.local(ref_concrete(true, TY_I32_ARR)),
            p_nodes_arr: self.local(ref_concrete(true, TY_I32_ARR)),
            p_pool_arr: self.local(ref_concrete(true, TY_I32_ARR)),
            s_buf: self.local(ref_concrete(true, TY_BYTES)),
            s_off: self.local(ValType::I32),
            tok_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            tok_cnt: self.local(ValType::I32),
            dyn_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            dyn_cnt: self.local(ValType::I32),
            ev_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            ev_cap: self.local(ValType::I32),
            ev_cnt: self.local(ValType::I32),
            err_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            err_cap: self.local(ValType::I32),
            err_cnt: self.local(ValType::I32),
            fr_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            fr_cap: self.local(ValType::I32),
            fr_cnt: self.local(ValType::I32),
            cp_buf: self.local(ref_concrete(true, TY_I32_ARR)),
            cp_cap: self.local(ValType::I32),
            cp_cnt: self.local(ValType::I32),
            tok_pos: self.local(ValType::I32),
            ov_mode: self.local(ValType::I32),
            res_ok: self.local(ValType::I32),
            res_comm: self.local(ValType::I32),
            cur_enter: self.local(ValType::I32),
            peek_tok_pos: self.local(ValType::I32),
            peek_ov_mode: self.local(ValType::I32),
            peek_kind: self.local(ValType::I32),
            peek_nt_idx: self.local(ValType::I32),
            addr: self.local(ValType::I32),
            tmp0: self.local(ValType::I32),
            tmp1: self.local(ValType::I32),
            tmp2: self.local(ValType::I32),
            tmp3: self.local(ValType::I32),
            tmp4: self.local(ValType::I32),
            tmp5: self.local(ValType::I32),
            tmp6: self.local(ValType::I32),
            tmp7: self.local(ValType::I32),
            grow_cap: self.local(ValType::I32),
            rn_w0: self.local(ValType::I32),
            sa_ek: self.local(ValType::I32),
            tc_pk: self.local(ValType::I32),
            ft_ok: self.local(ValType::I32),
            ft_k: self.local(ValType::I32),
            ft_tr: self.local(ValType::I32),
            pp_pi: self.local(ValType::I32),
            pp_base: self.local(ValType::I32),
            pp_bp: self.local(ValType::I32),
            pp_pat_n: self.local(ValType::I32),
            pp_rule: self.local(ValType::I32),
            pp_cp: self.local(ValType::I32),
            pi_ii: self.local(ValType::I32),
            pi_base: self.local(ValType::I32),
            pi_bp: self.local(ValType::I32),
            pi_op_tok: self.local(ValType::I32),
            pi_ra: self.local(ValType::I32),
            pi_rule: self.local(ValType::I32),
            pc_op: self.local(ValType::I32),
            pc_fl: self.local(ValType::I32),
            pc_a: self.local(ValType::I32),
            pc_b: self.local(ValType::I32),
            pc_desc: self.local(ValType::I32),
            pc_inf_off: self.local(ValType::I32),
            pc_inf_len: self.local(ValType::I32),
            pc_post_off: self.local(ValType::I32),
            pc_post_len: self.local(ValType::I32),
            pc_inf_lut_off: self.local(ValType::I32),
            pc_post_lut_off: self.local(ValType::I32),
            pc_pk: self.local(ValType::I32),
            pc_pv: self.local(ValType::I32),
            pc_pi: self.local(ValType::I32),
            pc_base: self.local(ValType::I32),
            pc_bp: self.local(ValType::I32),
            pc_pat_n: self.local(ValType::I32),
            pc_pf_rule: self.local(ValType::I32),
            pc_pf_cp: self.local(ValType::I32),
            pc_ra: self.local(ValType::I32),
            pc_inf_rule: self.local(ValType::I32),
            pc_loop_start: self.local(ValType::I32),
        };

        // Load TLX2 header into init locals
        let t_buf = self.local(ref_concrete(true, TY_BYTES));
        let t_off = self.local(ValType::I32);
        let l_mode_count = self.local(ValType::I32);
        let l_num_classes = self.local(ValType::I32);
        let l_off_mode_starts = self.local(ValType::I32);
        let l_off_trans = self.local(ValType::I32);
        let l_off_accept = self.local(ValType::I32);
        let l_off_rule_actions = self.local(ValType::I32);
        let l_row_dedup = self.local(ValType::I32);
        let l_off_rows = self.local(ValType::I32);
        self.emit_load_tlx2_header(
            p_lt, t_buf, t_off, l_mode_count, l_num_classes,
            l_off_mode_starts, l_off_trans, l_off_accept, l_off_rule_actions,
            l_row_dedup, l_off_rows,
        );
        // Load & pre-unpack TPX1 header + tables into TY_I32_ARR
        let p_off = self.local(ValType::I32);
        let p_rule_count = self.local(ValType::I32);
        let p_node_count = self.local(ValType::I32);
        let p_pool_len = self.local(ValType::I32);
        let p_off_trivia = self.local(ValType::I32);
        let p_off_roots = self.local(ValType::I32);
        let p_off_nodes = self.local(ValType::I32);
        let p_off_pool = self.local(ValType::I32);
        let sec_start = self.local(ValType::I32);
        let node_words = self.local(ValType::I32);

        self.push_local(p_pt);
        self.extend([I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 1 }, I::LocalSet(c.p_buf)]);
        self.push_local(p_pt);
        self.extend([I::StructGet { struct_type_index: TY_BYTES_VAL, field_index: 2 }, I::LocalSet(p_off)]);
        for (h_off, dst) in [
            (4, c.p_root_rule), (8, c.p_err_rule), (12, p_rule_count), (16, c.p_tok_count),
            (20, p_node_count), (24, p_pool_len), (28, p_off_trivia),
            (32, p_off_roots), (36, p_off_nodes), (40, p_off_pool),
        ] {
            self.extend([I::LocalGet(p_off), I::I32Const(h_off), I::I32Add, I::LocalSet(c.addr)]);
            self.emit_read_u32_le(c.p_buf, c.addr, dst);
        }
        self.extend([
            I::LocalGet(p_off), I::LocalGet(p_off_trivia), I::I32Add, I::LocalSet(c.p_trivia_base),
            I::LocalGet(p_off), I::LocalGet(p_off_roots), I::I32Add, I::LocalSet(sec_start),
        ]);
        self.par_emit_unpack_u32_arr(c.p_buf, sec_start, p_rule_count, c.p_roots_arr);
        self.extend([
            I::LocalGet(p_off), I::LocalGet(p_off_nodes), I::I32Add, I::LocalSet(sec_start),
            I::LocalGet(p_node_count), I::I32Const(3), I::I32Mul, I::LocalSet(node_words),
        ]);
        self.par_emit_unpack_u32_arr(c.p_buf, sec_start, node_words, c.p_nodes_arr);
        self.extend([
            I::LocalGet(p_off), I::LocalGet(p_off_pool), I::I32Add, I::LocalSet(sec_start),
        ]);
        self.par_emit_unpack_u32_arr(c.p_buf, sec_start, p_pool_len, c.p_pool_arr);

        // Load source & init params
        let s_len = self.local(ValType::I32);
        let init_mode = self.local(ValType::I32);
        let err_kind = self.local(ValType::I32);
        self.push_local(p_src);
        self.extend([I::StructGet { struct_type_index: TY_STR, field_index: 1 }, I::LocalSet(c.s_buf)]);
        self.push_local(p_src);
        self.extend([I::StructGet { struct_type_index: TY_STR, field_index: 2 }, I::LocalSet(c.s_off)]);
        self.push_local(p_src);
        self.extend([
            I::StructGet { struct_type_index: TY_STR, field_index: 3 },
            I::LocalGet(c.s_off), I::I32Sub, I::LocalSet(s_len),
        ]);
        self.push_local(p_init_mode);
        self.extend([I::StructGet { struct_type_index: TY_INT, field_index: 1 }, I::I32WrapI64, I::LocalSet(init_mode)]);
        self.push_local(p_err_kind);
        self.extend([I::StructGet { struct_type_index: TY_INT, field_index: 1 }, I::I32WrapI64, I::LocalSet(err_kind)]);

        // Construct TY_PAR_LEX state struct (fields 0..=29)
        self.extend([
            I::LocalGet(t_buf), I::RefAsNonNull,                // 0: t_buf
            I::LocalGet(t_off),                                 // 1: t_off
            I::LocalGet(l_mode_count),                          // 2: l_mode_count
            I::LocalGet(l_num_classes),                         // 3: l_num_classes
            I::LocalGet(l_off_mode_starts),                     // 4: l_off_mode_starts
            I::LocalGet(l_off_trans),                           // 5: l_off_trans
            I::LocalGet(l_off_accept),                          // 6: l_off_accept
            I::LocalGet(l_off_rule_actions),                    // 7: l_off_rule_actions
            I::LocalGet(c.s_buf), I::RefAsNonNull,              // 8: s_buf
            I::LocalGet(c.s_off),                               // 9: s_off
            I::LocalGet(s_len),                                 // 10: s_len
            I::LocalGet(err_kind),                              // 11: err_kind
            I::I32Const(MAX_LEX_STACK * 8), I::ArrayNewDefault(TY_BYTES), // 12: lex_stack
            I::LocalGet(c.p_buf), I::RefAsNonNull,              // 13: p_buf
            I::LocalGet(c.p_tok_count),                         // 14: p_tok_count
            I::LocalGet(c.p_trivia_base),                       // 15: p_trivia_base
            I::I32Const(0),                                     // 16: byte_pos
            I::LocalGet(init_mode),                             // 17: cur_mode
            I::I32Const(0),                                     // 18: cur_param
            I::I32Const(-1),                                    // 19: span_start
            I::I32Const(0),                                     // 20: lex_sp
            I::I32Const(64 * TOK_STRIDE), I::ArrayNewDefault(TY_I32_ARR), // 21: tok_buf
            I::I32Const(64),                                    // 22: tok_cap
            I::I32Const(0),                                     // 23: tok_cnt
            I::I32Const(64 * SNAP_STRIDE), I::ArrayNewDefault(TY_I32_ARR), // 24: snap_buf
            I::I32Const(64),                                    // 25: snap_cap
            I::I32Const(32 * DYN_STRIDE), I::ArrayNewDefault(TY_I32_ARR), // 26: dyn_buf
            I::I32Const(32),                                    // 27: dyn_cap
            I::I32Const(0),                                     // 28: dyn_cnt
            I::I32Const(0),                                     // 29: peek_nt_idx
            I::LocalGet(l_row_dedup),                           // 30: l_row_dedup
            I::LocalGet(l_off_rows),                            // 31: l_off_rows
            I::StructNew(TY_PAR_LEX),
            I::LocalSet(c.lex_st),
            // Allocate parser scratch buffers (native TY_I32_ARR for VM hot path)
            I::I32Const(128), I::LocalTee(c.ev_cap), I::I32Const(EV_STRIDE), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(c.ev_buf),
            I::I32Const(0), I::LocalSet(c.ev_cnt),
            I::I32Const(16), I::LocalTee(c.err_cap), I::I32Const(ERR_STRIDE), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(c.err_buf),
            I::I32Const(0), I::LocalSet(c.err_cnt),
            I::I32Const(64), I::LocalTee(c.fr_cap), I::I32Const(FRAME_STRIDE), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(c.fr_buf),
            I::I32Const(0), I::LocalSet(c.fr_cnt),
            I::I32Const(64), I::LocalTee(c.cp_cap), I::I32Const(CP_STRIDE), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(c.cp_buf),
            I::I32Const(0), I::LocalSet(c.cp_cnt),
            I::I32Const(0), I::LocalSet(c.tok_pos),
            I::I32Const(-1), I::LocalSet(c.ov_mode),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
            I::I32Const(-2), I::LocalSet(c.peek_ov_mode),
            I::I32Const(-1), I::LocalSet(c.peek_kind),
            I::I32Const(0), I::LocalSet(c.peek_nt_idx),
        ]);

        let zero_l = self.local(ValType::I32);
        let root_n = self.local(ValType::I32);
        let rcp = self.local(ValType::I32);
        let tag = self.local(ValType::I32);
        let fr_base = self.local(ValType::I32);
        let f1 = self.local(ValType::I32);
        let f2 = self.local(ValType::I32);
        let f3 = self.local(ValType::I32);
        let f4 = self.local(ValType::I32);
        let f5 = self.local(ValType::I32);
        let f6 = self.local(ValType::I32);
        let neg1 = self.local(ValType::I32);
        let neg2 = self.local(ValType::I32);
        let neg3 = self.local(ValType::I32);
        let enc_cur = self.local(ValType::I32);

        self.extend([
            I::I32Const(0), I::LocalSet(zero_l),
            I::I32Const(-1), I::LocalSet(neg1),
            I::I32Const(-2), I::LocalSet(neg2),
            I::I32Const(-3), I::LocalSet(neg3),
        ]);

        // Start root rule via tail-call `cur_enter` register
        self.par_push_cp(&c, zero_l, rcp);
        self.par_push_ev_local(&c, 0, c.p_root_rule, -1);
        self.par_read_rule_root(&c, c.p_root_rule, root_n);
        self.par_push_fr(&c, 1, &[rcp]);
        self.extend([I::LocalGet(root_n), I::LocalSet(c.cur_enter)]);

        // Main VM dispatch loop: tail-call `cur_enter` fast path + `br_table` on op/tag
        self.extend([
            I::Block(BlockType::Empty), // exit
            I::Loop(BlockType::Empty),  // continue
            I::LocalGet(c.cur_enter), I::I32Const(0), I::I32GeS,
            I::If(BlockType::Empty),
        ]);
        let min_bp = c.tmp0;
        let nid = c.tmp1;
        let nop = c.tmp2;
        let nfl = c.tmp3;
        let na = c.tmp4;
        let nb = c.tmp5;
        let nc = c.tmp6;
        let aux = c.tmp7;
        self.extend([
            I::LocalGet(c.cur_enter), I::LocalSet(enc_cur),
            I::I32Const(-1), I::LocalSet(c.cur_enter),
            I::LocalGet(enc_cur), I::I32Const(20), I::I32ShrU, I::LocalSet(min_bp),
            I::LocalGet(enc_cur), I::I32Const(0xFFFFF), I::I32And, I::LocalSet(nid),
        ]);
        self.par_read_node(&c, nid, nop, nfl, na, nb, nc);

        // br_table over op 0..=16 (17 cases + default)
        let n_ops: u32 = 18;
        for _ in 0..(n_ops + 2) {
            self.emit(I::Block(BlockType::Empty));
        }
        self.emit(I::LocalGet(nop));
        let op_targets: Vec<u32> = (0..n_ops).collect();
        self.emit(I::BrTable(op_targets.into(), n_ops));
        self.emit(I::End); // enter op 0

        // op 0: Tok
        self.par_emit_try_consume(&c, na, c.res_ok);
        self.extend([I::LocalGet(c.res_ok), I::LocalSet(c.res_comm)]);
        self.extend([I::Br(n_ops), I::End]); // exit -> op 1

        // op 1: Expect
        self.par_emit_try_consume(&c, na, aux);
        self.extend([I::LocalGet(aux), I::I32Eqz, I::If(BlockType::Empty)]);
        self.par_emit_peek_nt(&c, aux);
        self.par_push_err(&c, c.tok_pos, na, aux);
        self.extend([
            I::End,
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
        ]);
        self.extend([I::Br(n_ops - 1), I::End]); // exit -> op 2

        // op 2: Ref
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_ev_local(&c, 0, na, -1);
        self.par_read_rule_root(&c, na, nb);
        self.par_push_fr(&c, 1, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 2), I::End]); // exit -> op 3

        // op 3: Node
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_ev_local(&c, 0, na, -1);
        self.par_push_fr(&c, 1, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 3), I::End]); // exit -> op 4

        // op 4: Seq
        self.extend([
            I::LocalGet(nc), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.par_read_pool(&c, nb, na);
        self.extend([I::I32Const(1), I::LocalSet(nfl)]);
        self.par_push_fr(&c, 2, &[nb, nfl, nc, aux]);
        self.extend([I::LocalGet(na), I::LocalSet(c.cur_enter), I::End]);
        self.extend([I::Br(n_ops - 4), I::End]); // exit -> op 5

        // op 5: Choice (with O(1) FIRST dispatch table when flags & 1)
        let ch_pk = self.local(ValType::I32);
        let ch_dv = self.local(ValType::I32);
        let ch_first = self.local(ValType::I32);
        self.extend([
            I::LocalGet(nc), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
            I::LocalGet(nfl), I::I32Const(1), I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, ch_pk);
        self.extend([
            I::LocalGet(ch_pk), I::I32Const(0), I::I32LtS,
            I::LocalGet(ch_pk), I::LocalGet(c.p_tok_count), I::I32GeS,
            I::I32Or,
            I::If(BlockType::Empty), // EOF / OOB
            I::LocalGet(nfl), I::I32Const(2), I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.extend([
            I::LocalGet(na), I::I32Const(1), I::I32Add, I::LocalSet(nfl),
            I::LocalGet(nb), I::LocalGet(na), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(&c, c.addr, ch_first);
        self.par_push_fr(&c, 3, &[nb, nfl, nc, aux]);
        self.extend([
            I::LocalGet(ch_first), I::LocalSet(c.cur_enter),
            I::Else,
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End,
            I::Else, // in-range token lookup
            I::LocalGet(nb), I::LocalGet(nc), I::I32Add, I::LocalGet(ch_pk), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(&c, c.addr, ch_dv);
        self.extend([
            I::LocalGet(ch_dv), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
            I::LocalGet(ch_dv), I::I32Const(0), I::I32GtS,
            I::If(BlockType::Empty),
            // Unique branch: direct tail-jump, ZERO cp/frame!
            I::LocalGet(nb), I::LocalGet(ch_dv), I::I32Const(1), I::I32Sub, I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(&c, c.addr, ch_first);
        self.extend([
            I::LocalGet(ch_first), I::LocalSet(c.cur_enter),
            I::Else,
            // Ambiguous: bit 31 set, first_bi = ch_dv & 0x7FFF_FFFF
            I::LocalGet(ch_dv), I::I32Const(0x7FFF_FFFF), I::I32And, I::LocalSet(na),
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.extend([
            I::LocalGet(na), I::I32Const(1), I::I32Add, I::LocalSet(nfl),
            I::LocalGet(nb), I::LocalGet(na), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(&c, c.addr, ch_first);
        self.par_push_fr(&c, 3, &[nb, nfl, nc, aux]);
        self.extend([
            I::LocalGet(ch_first), I::LocalSet(c.cur_enter),
            I::End,
            I::End,
            I::End,
            I::Else, // legacy linear Choice (flags & 1 == 0)
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.par_read_pool(&c, nb, na);
        self.extend([I::I32Const(1), I::LocalSet(nfl)]);
        self.par_push_fr(&c, 3, &[nb, nfl, nc, aux]);
        self.extend([
            I::LocalGet(na), I::LocalSet(c.cur_enter),
            I::End,
            I::End,
        ]);
        self.extend([I::Br(n_ops - 5), I::End]); // exit -> op 6

        // op 6: Opt (with single-token FIRST guard when flags & 2)
        self.extend([
            I::LocalGet(nfl), I::I32Const(2), I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, aux);
        self.extend([
            I::LocalGet(aux), I::LocalGet(na), I::I32Ne,
            I::If(BlockType::Empty),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_fr(&c, 4, &[aux]);
        self.extend([
            I::LocalGet(nb), I::LocalSet(c.cur_enter),
            I::End,
            I::Else,
        ]);
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_fr(&c, 4, &[aux]);
        self.extend([
            I::LocalGet(nb), I::LocalSet(c.cur_enter),
            I::End,
        ]);
        self.extend([I::Br(n_ops - 6), I::End]); // exit -> op 7

        // op 7: Many (with single-token FIRST guard when flags & 2)
        self.extend([
            I::LocalGet(nfl), I::I32Const(2), I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, aux);
        self.extend([
            I::LocalGet(aux), I::LocalGet(na), I::I32Ne,
            I::If(BlockType::Empty),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_cp(&c, c.tok_pos, aux);
        self.par_push_fr(&c, 5, &[nb, aux, na]);
        self.extend([
            I::LocalGet(nb), I::LocalSet(c.cur_enter),
            I::End,
            I::Else,
        ]);
        self.par_push_cp(&c, c.tok_pos, aux);
        self.par_push_fr(&c, 5, &[nb, aux, neg1]);
        self.extend([
            I::LocalGet(nb), I::LocalSet(c.cur_enter),
            I::End,
        ]);
        self.extend([I::Br(n_ops - 7), I::End]); // exit -> op 8

        // op 8: SepBy
        self.par_push_cp(&c, c.tok_pos, aux);
        self.extend([I::LocalGet(nfl), I::I32Const(1), I::I32And, I::LocalSet(nfl)]);
        self.par_push_fr(&c, 6, &[nb, na, nfl, zero_l, aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 8), I::End]); // exit -> op 9

        // op 9: Delimited
        self.par_emit_try_consume(&c, na, aux);
        self.extend([
            I::LocalGet(aux), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_fr(&c, 7, &[nc]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter), I::End]);
        self.extend([I::Br(n_ops - 9), I::End]); // exit -> op 10

        // op 10: Pratt (with O(1) pre_lut when flags & 1)
        let pre_off = self.local(ValType::I32);
        let pre_len = self.local(ValType::I32);
        let pre_lut_off = self.local(ValType::I32);
        let ph = self.local(ValType::I32);
        let ci = self.local(ValType::I32);
        let pk = self.local(ValType::I32);
        let pi = self.local(ValType::I32);
        let base = self.local(ValType::I32);
        let pr_bp = self.local(ValType::I32);
        let pr_op = self.local(ValType::I32);
        let pr_rule = self.local(ValType::I32);
        let pr_v = self.local(ValType::I32);
        let matched = self.local(ValType::I32);

        self.par_read_pool(&c, nc, pre_off);
        self.extend([I::LocalGet(nc), I::I32Const(1), I::I32Add, I::LocalSet(aux)]);
        self.par_read_pool(&c, aux, pre_len);
        self.extend([I::LocalGet(c.ev_cnt), I::LocalSet(ph)]);
        self.par_push_ev_const(&c, 3, 0, -1); // Tombstone
        self.par_push_cp(&c, ph, ci);
        self.extend([I::I32Const(0), I::LocalSet(matched)]);
        self.extend([
            I::LocalGet(pre_len), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, pk);
        self.extend([
            I::LocalGet(pk), I::I32Const(0), I::I32GeS,
            I::If(BlockType::Empty),
            I::LocalGet(nfl), I::I32Const(1), I::I32And,
            I::LocalGet(pk), I::LocalGet(c.p_tok_count), I::I32LtS,
            I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(nc), I::I32Const(6), I::I32Add, I::LocalSet(aux),
        ]);
        self.par_read_pool(&c, aux, pre_lut_off);
        self.extend([I::LocalGet(pre_lut_off), I::LocalGet(pk), I::I32Add, I::LocalSet(aux)]);
        self.par_read_pool(&c, aux, pr_v);
        self.extend([
            I::LocalGet(pr_v), I::I32Const(0), I::I32GtS,
            I::If(BlockType::Empty),
            I::LocalGet(pre_off), I::LocalGet(pr_v), I::I32Const(1), I::I32Sub, I::I32Const(3), I::I32Mul, I::I32Add, I::LocalSet(base),
        ]);
        self.par_read_pool(&c, base, pr_bp);
        self.extend([I::LocalGet(base), I::I32Const(2), I::I32Add, I::LocalSet(aux)]);
        self.par_read_pool(&c, aux, pr_rule);
        self.extend([
            I::I32Const(1), I::LocalSet(matched),
            I::Else,
            I::LocalGet(pr_v), I::I32Const(0), I::I32LtS,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(pi),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pi), I::LocalGet(pre_len), I::I32GeU, I::BrIf(1),
            I::LocalGet(pre_off), I::LocalGet(pi), I::I32Const(3), I::I32Mul, I::I32Add, I::LocalSet(base),
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(aux),
        ]);
        self.par_read_pool(&c, aux, pr_op);
        self.extend([I::LocalGet(pr_op), I::LocalGet(pk), I::I32Eq, I::If(BlockType::Empty)]);
        self.par_read_pool(&c, base, pr_bp);
        self.extend([I::LocalGet(base), I::I32Const(2), I::I32Add, I::LocalSet(aux)]);
        self.par_read_pool(&c, aux, pr_rule);
        self.extend([I::I32Const(1), I::LocalSet(matched), I::Br(2), I::End]);
        self.extend([I::LocalGet(pi), I::I32Const(1), I::I32Add, I::LocalSet(pi), I::Br(0), I::End, I::End]);
        self.extend([I::End, I::End, I::Else]); // fallback linear prefix
        self.extend([
            I::I32Const(0), I::LocalSet(pi),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(pi), I::LocalGet(pre_len), I::I32GeU, I::BrIf(1),
            I::LocalGet(pre_off), I::LocalGet(pi), I::I32Const(3), I::I32Mul, I::I32Add, I::LocalSet(base),
            I::LocalGet(base), I::I32Const(1), I::I32Add, I::LocalSet(aux),
        ]);
        self.par_read_pool(&c, aux, pr_op);
        self.extend([I::LocalGet(pr_op), I::LocalGet(pk), I::I32Eq, I::If(BlockType::Empty)]);
        self.par_read_pool(&c, base, pr_bp);
        self.extend([I::LocalGet(base), I::I32Const(2), I::I32Add, I::LocalSet(aux)]);
        self.par_read_pool(&c, aux, pr_rule);
        self.extend([I::I32Const(1), I::LocalSet(matched), I::Br(2), I::End]);
        self.extend([I::LocalGet(pi), I::I32Const(1), I::I32Add, I::LocalSet(pi), I::Br(0), I::End, I::End]);
        self.extend([I::End, I::End, I::End]);
        self.extend([I::LocalGet(matched), I::If(BlockType::Empty)]);
        self.par_emit_consume_peeked(&c);
        self.par_push_fr(&c, 8, &[nid, min_bp, pr_rule, ci]);
        self.extend([
            I::LocalGet(pr_bp), I::I32Const(20), I::I32Shl, I::LocalGet(nid), I::I32Or, I::LocalSet(c.cur_enter),
            I::Else,
        ]);
        self.par_push_fr(&c, 9, &[nid, min_bp, ci]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter), I::End]);
        self.extend([I::Br(n_ops - 10), I::End]); // exit -> op 11

        // op 11: RecoverUntil
        self.par_push_fr(&c, 12, &[nc, na]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 11), I::End]); // exit -> op 12

        // op 12: WithMode
        self.par_push_fr(&c, 13, &[c.ov_mode]);
        self.extend([
            I::LocalGet(na), I::LocalSet(c.ov_mode),
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
            I::LocalGet(nb), I::LocalSet(c.cur_enter),
        ]);
        self.extend([I::Br(n_ops - 12), I::End]); // exit -> op 13

        // op 13: Required
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_fr(&c, 14, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 13), I::End]); // exit -> op 14

        // op 14: ManyUntil (na=stop_len, nb=child_node, nc=stop_off)
        let mu_pk = self.local(ValType::I32);
        let mu_stop = self.local(ValType::I32);
        let mu_si = self.local(ValType::I32);
        let mu_ct = self.local(ValType::I32);
        self.par_emit_peek_nt(&c, mu_pk);
        self.extend([
            I::LocalGet(mu_pk), I::I32Const(0), I::I32LtS, I::LocalSet(mu_stop),
            I::LocalGet(mu_stop), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(mu_si),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(mu_si), I::LocalGet(na), I::I32GeU, I::BrIf(1),
            I::LocalGet(nc), I::LocalGet(mu_si), I::I32Add, I::LocalSet(c.addr),
        ]);
        self.par_read_pool(&c, c.addr, mu_ct);
        self.extend([
            I::LocalGet(mu_ct), I::LocalGet(mu_pk), I::I32Eq,
            I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(mu_stop), I::Br(2), I::End,
            I::LocalGet(mu_si), I::I32Const(1), I::I32Add, I::LocalSet(mu_si),
            I::Br(0), I::End, I::End, I::End,
            I::LocalGet(mu_stop),
            I::If(BlockType::Empty),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_cp(&c, c.tok_pos, aux);
        self.par_push_fr(&c, 15, &[nb, nc, na, aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter), I::End]);
        self.extend([I::Br(n_ops - 14), I::End]); // exit -> op 15

        // op 15: Try
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_fr(&c, 16, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 15), I::End]); // exit -> op 16

        // op 16: Peek
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_fr(&c, 17, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 16), I::End]); // exit -> op 17

        // op 17: Field(a=field_id, b=child_node)
        self.par_push_cp(&c, zero_l, aux);
        self.par_push_ev_local(&c, 4, na, -1);
        self.par_push_fr(&c, 18, &[aux]);
        self.extend([I::LocalGet(nb), I::LocalSet(c.cur_enter)]);
        self.extend([I::Br(n_ops - 17), I::End]); // exit -> default

        // default op
        self.extend([
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End, // exit op br_table
            I::Else, // cur_enter < 0: pop frame and dispatch tags 1..=18 via br_table
            I::LocalGet(c.fr_cnt), I::I32Eqz, I::BrIf(2),
            I::LocalGet(c.fr_cnt), I::I32Const(1), I::I32Sub,
            I::LocalTee(c.fr_cnt),
            I::I32Const(FRAME_STRIDE), I::I32Mul, I::LocalSet(fr_base),
        ]);
        self.par_read_base_i32(c.fr_buf, fr_base, 0, tag);

        let n_tags: u32 = 18;
        for _ in 0..(n_tags + 2) {
            self.emit(I::Block(BlockType::Empty));
        }
        self.extend([I::LocalGet(tag), I::I32Const(1), I::I32Sub]);
        let tag_targets: Vec<u32> = (0..n_tags).collect();
        self.emit(I::BrTable(tag_targets.into(), n_tags));
        self.emit(I::End); // enter tag 1 (case 0)

        // tag 1: CloseNode(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(c.res_ok), I::LocalGet(c.res_comm), I::I32Or,
            I::If(BlockType::Empty),
        ]);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.extend([I::Else]);
        self.par_restore_cp(&c, f1);
        self.extend([I::End, I::LocalGet(f1), I::LocalSet(c.cp_cnt)]);
        self.extend([I::Br(n_tags), I::End]); // -> tag 2

        // tag 2: Seq(pool_off=f1, next_idx=f2, count=f3, cp_idx=f4)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 3, c.tmp0);
        self.extend([
            I::LocalGet(c.tmp0), I::LocalGet(c.res_comm), I::I32Or, I::LocalSet(c.tmp0),
            I::LocalGet(c.res_ok),
            I::If(BlockType::Empty),
            I::LocalGet(f2), I::LocalGet(f3), I::I32LtU,
            I::If(BlockType::Empty),
        ]);
        self.par_write_rec_i32(c.cp_buf, f4, CP_STRIDE, 3, c.tmp0);
        self.extend([
            I::LocalGet(f1), I::LocalGet(f2), I::I32Add, I::LocalSet(c.tmp1),
            I::LocalGet(f2), I::I32Const(1), I::I32Add, I::LocalSet(c.tmp2),
        ]);
        self.par_read_pool(&c, c.tmp1, c.tmp3);
        self.par_push_fr(&c, 2, &[f1, c.tmp2, f3, f4]);
        self.extend([
            I::LocalGet(c.tmp3), I::LocalSet(c.cur_enter),
            I::Else,
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::LocalGet(c.tmp0), I::LocalSet(c.res_comm),
            I::End,
            I::Else,
            I::LocalGet(c.tmp0), I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f4);
        self.extend([
            I::End,
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::LocalGet(c.tmp0), I::LocalSet(c.res_comm),
            I::End,
        ]);
        self.extend([I::Br(n_tags - 1), I::End]); // -> tag 3

        // tag 3: Choice(pool_off=f1, next_idx=f2, count=f3, cp_idx=f4)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.extend([
            I::LocalGet(c.res_ok), I::LocalGet(c.res_comm), I::I32Or,
            I::If(BlockType::Empty),
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::Else,
        ]);
        self.par_restore_cp(&c, f4);
        self.extend([I::LocalGet(f2), I::LocalGet(f3), I::I32LtU, I::If(BlockType::Empty)]);
        self.extend([
            I::LocalGet(f1), I::LocalGet(f2), I::I32Add, I::LocalSet(c.tmp1),
            I::LocalGet(f2), I::I32Const(1), I::I32Add, I::LocalSet(c.tmp2),
        ]);
        self.par_read_pool(&c, c.tmp1, c.tmp3);
        self.par_push_fr(&c, 3, &[f1, c.tmp2, f3, f4]);
        self.extend([
            I::LocalGet(c.tmp3), I::LocalSet(c.cur_enter),
            I::Else,
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End,
            I::End,
        ]);
        self.extend([I::Br(n_tags - 2), I::End]); // -> tag 4

        // tag 4: Opt(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(c.res_ok), I::I32Eqz, I::LocalGet(c.res_comm), I::I32Eqz, I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f1);
        self.extend([
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End,
            I::LocalGet(f1), I::LocalSet(c.cp_cnt),
        ]);
        self.extend([I::Br(n_tags - 3), I::End]); // -> tag 5

        // tag 5: Many(child_node=f1, cp_idx=f2, guard_tok=f3)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_rec_i32(c.cp_buf, f2, CP_STRIDE, 4, c.tmp0);
        self.extend([
            I::LocalGet(c.res_ok),
            I::LocalGet(c.tok_pos), I::LocalGet(c.tmp0), I::I32GtU, I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(f3), I::I32Const(0), I::I32GeS,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.extend([
            I::LocalGet(c.tmp1), I::LocalGet(f3), I::I32Ne,
            I::If(BlockType::Empty),
            I::LocalGet(f2), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 0, c.tok_pos);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 1, c.ev_cnt);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 2, c.err_cnt);
        self.par_write_rec_const(c.cp_buf, f2, CP_STRIDE, 3, 1);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 4, c.tok_pos);
        self.par_push_fr(&c, 5, &[f1, f2, f3]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::End,
            I::Else,
        ]);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 0, c.tok_pos);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 1, c.ev_cnt);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 2, c.err_cnt);
        self.par_write_rec_const(c.cp_buf, f2, CP_STRIDE, 3, 1);
        self.par_write_rec_i32(c.cp_buf, f2, CP_STRIDE, 4, c.tok_pos);
        self.par_push_fr(&c, 5, &[f1, f2, f3]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::End,
            I::Else,
            I::LocalGet(c.res_ok), I::I32Eqz, I::LocalGet(c.res_comm), I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(f2), I::LocalSet(c.cp_cnt),
            I::Else,
        ]);
        self.par_read_rec_i32(c.cp_buf, f2, CP_STRIDE, 3, c.res_comm);
        self.par_restore_cp(&c, f2);
        self.extend([
            I::LocalGet(f2), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::End,
            I::End,
        ]);
        self.extend([I::Br(n_tags - 4), I::End]); // -> tag 6

        // tag 6: SepBy(elem=f1, sep=f2, allow_tr=f3, phase=f4, cp_idx=f5)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.par_read_base_i32(c.fr_buf, fr_base, 5, f5);
        self.extend([I::LocalGet(f4), I::I32Eqz, I::If(BlockType::Empty)]);
        // phase 0
        self.par_read_rec_i32(c.cp_buf, f5, CP_STRIDE, 4, c.tmp0);
        self.extend([
            I::LocalGet(c.res_ok),
            I::LocalGet(c.tok_pos), I::LocalGet(c.tmp0), I::I32GtU, I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_write_rec_const(c.cp_buf, f5, CP_STRIDE, 3, 1);
        self.par_emit_try_consume(&c, f2, c.tmp1);
        self.extend([I::LocalGet(c.tmp1), I::If(BlockType::Empty)]);
        self.par_write_rec_i32(c.cp_buf, f5, CP_STRIDE, 4, c.tok_pos);
        self.extend([I::I32Const(1), I::LocalSet(c.tmp2)]);
        self.par_push_fr(&c, 6, &[f1, f2, f3, c.tmp2, f5]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::Else,
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::End,
            I::Else,
            I::LocalGet(c.res_comm), I::If(BlockType::Empty),
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::Else,
        ]);
        self.par_restore_cp(&c, f5);
        self.extend([
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End, I::End, I::Else,
        ]);
        // phase 1
        self.par_read_rec_i32(c.cp_buf, f5, CP_STRIDE, 4, c.tmp0);
        self.extend([
            I::LocalGet(c.res_ok),
            I::LocalGet(c.tok_pos), I::LocalGet(c.tmp0), I::I32GtU, I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_emit_try_consume(&c, f2, c.tmp1);
        self.extend([I::LocalGet(c.tmp1), I::If(BlockType::Empty)]);
        self.par_write_rec_i32(c.cp_buf, f5, CP_STRIDE, 4, c.tok_pos);
        self.extend([I::I32Const(1), I::LocalSet(c.tmp2)]);
        self.par_push_fr(&c, 6, &[f1, f2, f3, c.tmp2, f5]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::Else,
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::End,
            I::Else,
            I::LocalGet(c.res_comm), I::If(BlockType::Empty),
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::I32Const(0), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::Else,
            I::LocalGet(f3), I::I32Eqz, I::If(BlockType::Empty),
        ]);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.par_push_err(&c, c.tok_pos, neg2, c.tmp1);
        self.extend([
            I::End,
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::End, I::End, I::End,
        ]);
        self.extend([I::Br(n_tags - 5), I::End]); // -> tag 7

        // tag 7: DelimClose(close_tok=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_emit_try_consume(&c, f1, c.tmp0);
        self.extend([I::LocalGet(c.tmp0), I::I32Eqz, I::If(BlockType::Empty)]);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.par_push_err(&c, c.tok_pos, f1, c.tmp1);
        self.extend([I::End, I::I32Const(1), I::LocalSet(c.res_ok), I::I32Const(1), I::LocalSet(c.res_comm)]);
        self.extend([I::Br(n_tags - 6), I::End]); // -> tag 8

        // tag 8: PrattAfterPre(nid=f1, min_bp=f2, pre_rule=f3, cp_idx=f4)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.extend([I::LocalGet(c.res_ok), I::I32Eqz, I::If(BlockType::Empty)]);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.par_push_err(&c, c.tok_pos, neg3, c.tmp1);
        self.extend([I::End]);
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 4, c.tmp0);
        self.par_emit_start_at(&c, c.tmp0, f3, c.tmp1);
        self.par_write_rec_i32(c.cp_buf, f4, CP_STRIDE, 4, c.tmp1);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.par_write_rec_const(c.cp_buf, f4, CP_STRIDE, 3, 1);
        self.par_emit_pratt_continue(&c, f1, f2, f4, zero_l);
        self.extend([I::Br(n_tags - 7), I::End]); // -> tag 9

        // tag 9: PrattAfterLhs(nid=f1, min_bp=f2, cp_idx=f3)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.extend([
            I::LocalGet(c.res_ok), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(c.res_comm), I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f3);
        self.extend([
            I::End,
            I::LocalGet(f3), I::LocalSet(c.cp_cnt),
            I::Else,
        ]);
        self.par_write_rec_i32(c.cp_buf, f3, CP_STRIDE, 3, c.res_comm);
        self.par_emit_pratt_continue(&c, f1, f2, f3, zero_l);
        self.extend([I::End]);
        self.extend([I::Br(n_tags - 8), I::End]); // -> tag 10

        // tag 10: PrattPostTry(nid=f1, min_bp=f2, post_idx=f3, pf_rule=f4, pf_cp=f5, cp_idx=f6)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.par_read_base_i32(c.fr_buf, fr_base, 5, f5);
        self.par_read_base_i32(c.fr_buf, fr_base, 6, f6);
        self.par_read_rec_i32(c.cp_buf, f5, CP_STRIDE, 4, c.tmp0);
        self.extend([
            I::LocalGet(c.res_ok), I::LocalGet(c.tok_pos), I::LocalGet(c.tmp0), I::I32GtU, I::I32And,
            I::LocalGet(c.res_ok), I::I32Eqz, I::LocalGet(c.res_comm), I::I32And,
            I::I32Or,
            I::If(BlockType::Empty),
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
        ]);
        self.par_read_rec_i32(c.cp_buf, f6, CP_STRIDE, 4, c.tmp1);
        self.par_emit_start_at(&c, c.tmp1, f4, c.tmp2);
        self.par_write_rec_i32(c.cp_buf, f6, CP_STRIDE, 4, c.tmp2);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.par_write_rec_const(c.cp_buf, f6, CP_STRIDE, 3, 1);
        self.par_emit_pratt_continue(&c, f1, f2, f6, zero_l);
        self.extend([I::Else]);
        self.par_restore_cp(&c, f5);
        self.extend([
            I::LocalGet(f5), I::LocalSet(c.cp_cnt),
            I::LocalGet(f3), I::I32Const(1), I::I32Add, I::LocalSet(c.tmp3),
        ]);
        self.par_emit_pratt_continue(&c, f1, f2, f6, c.tmp3);
        self.extend([I::End]);
        self.extend([I::Br(n_tags - 9), I::End]); // -> tag 11

        // tag 11: PrattAfterInfix(nid=f1, min_bp=f2, inf_rule=f3, cp_idx=f4)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        self.extend([I::LocalGet(c.res_ok), I::I32Eqz, I::If(BlockType::Empty)]);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.par_push_err(&c, c.tok_pos, neg3, c.tmp1);
        self.extend([I::End]);
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 4, c.tmp0);
        self.par_emit_start_at(&c, c.tmp0, f3, c.tmp1);
        self.par_write_rec_i32(c.cp_buf, f4, CP_STRIDE, 4, c.tmp1);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.par_write_rec_const(c.cp_buf, f4, CP_STRIDE, 3, 1);
        self.par_emit_pratt_continue(&c, f1, f2, f4, zero_l);
        self.extend([I::Br(n_tags - 10), I::End]); // -> tag 12

        // tag 12: Recover(sync_off=f1, sync_len=f2)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.extend([
            I::LocalGet(c.res_ok), I::LocalGet(c.res_comm), I::I32Or,
            I::If(BlockType::Empty),
        ]);
        let r_pk = self.local(ValType::I32);
        let r_sync = self.local(ValType::I32);
        let r_si = self.local(ValType::I32);
        let r_skipped = self.local(ValType::I32);
        let r_epos = self.local(ValType::I32);
        let r_ok = self.local(ValType::I32);
        let r_cpk = self.local(ValType::I32);
        let r_sp = self.local(ValType::I32);

        self.par_emit_peek_nt(&c, r_pk);
        self.extend([
            I::LocalGet(r_pk), I::I32Const(0), I::I32LtS, I::LocalSet(r_sync),
            I::LocalGet(r_sync), I::I32Eqz, I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(r_si),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(r_si), I::LocalGet(f2), I::I32GeU, I::BrIf(1),
            I::LocalGet(f1), I::LocalGet(r_si), I::I32Add, I::LocalSet(c.tmp0),
        ]);
        self.par_read_pool(&c, c.tmp0, c.tmp1);
        self.extend([
            I::LocalGet(c.tmp1), I::LocalGet(r_pk), I::I32Eq,
            I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(r_sync), I::Br(2), I::End,
            I::LocalGet(r_si), I::I32Const(1), I::I32Add, I::LocalSet(r_si),
            I::Br(0), I::End, I::End, I::End,
            I::LocalGet(c.res_ok), I::LocalGet(r_sync), I::I32And, I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(c.tok_pos), I::LocalSet(r_epos),
            I::I32Const(0), I::LocalSet(r_skipped),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
        ]);
        self.par_emit_ensure(&c, c.tok_pos, r_ok);
        self.extend([I::LocalGet(r_ok), I::I32Eqz, I::BrIf(1)]);
        self.par_emit_peek_nt(&c, r_cpk);
        self.extend([
            I::LocalGet(r_cpk), I::I32Const(0), I::I32LtS, I::LocalSet(r_sync),
            I::LocalGet(r_sync), I::I32Eqz, I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(r_si),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(r_si), I::LocalGet(f2), I::I32GeU, I::BrIf(1),
            I::LocalGet(f1), I::LocalGet(r_si), I::I32Add, I::LocalSet(c.tmp0),
        ]);
        self.par_read_pool(&c, c.tmp0, c.tmp1);
        self.extend([
            I::LocalGet(c.tmp1), I::LocalGet(r_cpk), I::I32Eq,
            I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(r_sync), I::Br(2), I::End,
            I::LocalGet(r_si), I::I32Const(1), I::I32Add, I::LocalSet(r_si),
            I::Br(0), I::End, I::End, I::End,
            I::LocalGet(r_sync), I::BrIf(1),
            I::LocalGet(r_skipped), I::I32Eqz, I::If(BlockType::Empty),
        ]);
        self.par_push_ev_local(&c, 0, c.p_err_rule, -1);
        self.extend([I::I32Const(1), I::LocalSet(r_skipped), I::End]);
        self.par_emit_flush_trivia(&c);
        self.par_emit_ensure(&c, c.tok_pos, r_sp);
        self.extend([I::LocalGet(r_sp), I::If(BlockType::Empty)]);
        self.par_push_ev_local(&c, 2, c.tok_pos, -1);
        self.extend([
            I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos),
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
            I::End,
            I::Br(0), I::End, I::End,
            I::LocalGet(r_skipped), I::If(BlockType::Empty),
        ]);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.par_push_err(&c, r_epos, neg2, r_pk);
        self.extend([
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::End, I::End, I::End,
        ]);
        self.extend([I::Br(n_tags - 11), I::End]); // -> tag 13

        // tag 13: RestoreMode(prev_mode=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.ov_mode),
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
        ]);
        self.extend([I::Br(n_tags - 12), I::End]); // -> tag 14

        // tag 14: Required(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(c.res_ok), I::I32Eqz,
            I::LocalGet(c.res_comm), I::I32Eqz,
            I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f1);
        self.par_emit_peek_nt(&c, c.tmp1);
        self.par_push_err(&c, c.tok_pos, neg3, c.tmp1);
        self.extend([
            I::End,
            I::LocalGet(f1), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
        ]);
        self.extend([I::Br(n_tags - 13), I::End]); // -> tag 15

        // tag 15: ManyUntil(child_node=f1, stop_off=f2, stop_len=f3, cp_idx=f4)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_read_base_i32(c.fr_buf, fr_base, 2, f2);
        self.par_read_base_i32(c.fr_buf, fr_base, 3, f3);
        self.par_read_base_i32(c.fr_buf, fr_base, 4, f4);
        let mu_prev = self.local(ValType::I32);
        let mu_ok = self.local(ValType::I32);
        let mu_err0 = self.local(ValType::I32);
        let mu_comm0 = self.local(ValType::I32);
        let emit_mu_check = |this: &mut Self, out_pk: u32, out_stop: u32| {
            this.par_emit_peek_nt(&c, out_pk);
            this.extend([
                I::LocalGet(out_pk), I::I32Const(0), I::I32LtS, I::LocalSet(out_stop),
                I::LocalGet(out_stop), I::I32Eqz,
                I::If(BlockType::Empty),
                I::I32Const(0), I::LocalSet(mu_si),
                I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
                I::LocalGet(mu_si), I::LocalGet(f3), I::I32GeU, I::BrIf(1),
                I::LocalGet(f2), I::LocalGet(mu_si), I::I32Add, I::LocalSet(c.addr),
            ]);
            this.par_read_pool(&c, c.addr, mu_ct);
            this.extend([
                I::LocalGet(mu_ct), I::LocalGet(out_pk), I::I32Eq,
                I::If(BlockType::Empty), I::I32Const(1), I::LocalSet(out_stop), I::Br(2), I::End,
                I::LocalGet(mu_si), I::I32Const(1), I::I32Add, I::LocalSet(mu_si),
                I::Br(0), I::End, I::End, I::End,
            ]);
        };
        let emit_mu_update_cp = |this: &mut Self| {
            this.extend([I::LocalGet(f4), I::I32Const(CP_STRIDE), I::I32Mul, I::LocalSet(c.addr)]);
            this.par_write_base_i32(c.cp_buf, c.addr, 0, c.tok_pos);
            this.par_write_base_i32(c.cp_buf, c.addr, 1, c.ev_cnt);
            this.par_write_base_i32(c.cp_buf, c.addr, 2, c.err_cnt);
            this.par_write_base_const(c.cp_buf, c.addr, 3, 1);
            this.par_write_base_i32(c.cp_buf, c.addr, 4, c.tok_pos);
        };
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 4, mu_prev);
        self.extend([
            I::LocalGet(c.tok_pos), I::LocalGet(mu_prev), I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        emit_mu_update_cp(self);
        emit_mu_check(self, mu_pk, mu_stop);
        self.extend([
            I::LocalGet(mu_stop),
            I::If(BlockType::Empty),
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_fr(&c, 15, &[f1, f2, f3, f4]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::End,
            I::Else, // tok_pos <= mu_prev (zero progress)
            I::LocalGet(c.res_ok), I::I32Eqz,
            I::LocalGet(c.res_comm), I::I32Eqz,
            I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f4);
        self.extend([I::End]);
        emit_mu_check(self, mu_pk, mu_stop);
        self.extend([
            I::LocalGet(mu_stop),
            I::If(BlockType::Empty),
        ]);
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 3, mu_comm0);
        self.extend([
            I::LocalGet(mu_comm0), I::LocalGet(c.res_comm), I::I32Or, I::LocalSet(c.res_comm),
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::Else,
        ]);
        self.par_read_rec_i32(c.cp_buf, f4, CP_STRIDE, 2, mu_err0);
        self.extend([
            I::LocalGet(c.err_cnt), I::LocalGet(mu_err0), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.par_push_err(&c, c.tok_pos, neg2, mu_pk);
        self.extend([I::End]);
        self.par_emit_flush_trivia(&c);
        self.par_emit_ensure(&c, c.tok_pos, mu_ok);
        self.extend([I::LocalGet(mu_ok), I::If(BlockType::Empty)]);
        self.par_push_ev_local(&c, 0, c.p_err_rule, -1);
        self.par_push_ev_local(&c, 2, c.tok_pos, -1);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.extend([
            I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos),
            I::I32Const(-1), I::LocalSet(c.peek_tok_pos),
            I::End,
        ]);
        emit_mu_update_cp(self);
        emit_mu_check(self, mu_pk, mu_stop);
        self.extend([
            I::LocalGet(mu_stop),
            I::If(BlockType::Empty),
            I::LocalGet(f4), I::LocalSet(c.cp_cnt),
            I::I32Const(1), I::LocalSet(c.res_ok),
            I::I32Const(1), I::LocalSet(c.res_comm),
            I::Else,
        ]);
        self.par_push_fr(&c, 15, &[f1, f2, f3, f4]);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cur_enter),
            I::End, I::End, I::End,
        ]);
        self.extend([I::Br(n_tags - 14), I::End]); // -> tag 16

        // tag 16: Try(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(c.res_ok), I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.par_restore_cp(&c, f1);
        self.extend([
            I::I32Const(0), I::LocalSet(c.res_comm),
            I::End,
            I::LocalGet(f1), I::LocalSet(c.cp_cnt),
        ]);
        self.extend([I::Br(n_tags - 15), I::End]); // -> tag 17

        // tag 17: Peek(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.par_restore_cp(&c, f1);
        self.extend([
            I::LocalGet(f1), I::LocalSet(c.cp_cnt),
            I::I32Const(0), I::LocalSet(c.res_comm),
        ]);
        self.extend([I::Br(n_tags - 16), I::End]); // -> tag 18

        // tag 18: CloseField(cp_idx=f1)
        self.par_read_base_i32(c.fr_buf, fr_base, 1, f1);
        self.extend([
            I::LocalGet(c.res_ok), I::LocalGet(c.res_comm), I::I32Or,
            I::If(BlockType::Empty),
        ]);
        self.par_push_ev_const(&c, 5, 0, -1);
        self.extend([I::Else]);
        self.par_restore_cp(&c, f1);
        self.extend([I::End, I::LocalGet(f1), I::LocalSet(c.cp_cnt)]);
        self.extend([I::Br(n_tags - 17), I::End]); // -> default

        // default tag (no-op)
        self.extend([
            I::End, // exit tag br_table
            I::End, // end if (cur_enter >= 0) else (pop frame)
            I::Br(0),
            I::End, // end VM loop
            I::End, // end VM block
        ]);

        // Flush trailing tokens
        let tail_pk = self.local(ValType::I32);
        let pop_f = self.local(ValType::I32);
        let t_ok = self.local(ValType::I32);
        self.par_emit_peek_nt(&c, tail_pk);
        self.extend([I::LocalGet(tail_pk), I::I32Const(0), I::I32GeS, I::If(BlockType::Empty)]);
        self.extend([
            I::I32Const(0), I::LocalSet(pop_f),
            I::LocalGet(c.ev_cnt), I::I32Const(0), I::I32GtU, I::If(BlockType::Empty),
            I::LocalGet(c.ev_cnt), I::I32Const(1), I::I32Sub, I::LocalSet(c.tmp0),
        ]);
        self.par_read_rec_i32(c.ev_buf, c.tmp0, EV_STRIDE, 0, c.tmp1);
        self.extend([
            I::LocalGet(c.tmp1), I::I32Const(1), I::I32Eq, I::If(BlockType::Empty),
            I::LocalGet(c.tmp0), I::LocalSet(c.ev_cnt),
            I::I32Const(1), I::LocalSet(pop_f),
            I::End, I::End,
        ]);
        self.par_push_err(&c, c.tok_pos, neg2, tail_pk);
        self.par_push_ev_local(&c, 0, c.p_err_rule, -1);
        self.extend([I::Block(BlockType::Empty), I::Loop(BlockType::Empty)]);
        self.par_emit_ensure(&c, c.tok_pos, t_ok);
        self.extend([I::LocalGet(t_ok), I::I32Eqz, I::BrIf(1)]);
        self.par_push_ev_local(&c, 2, c.tok_pos, -1);
        self.extend([I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos), I::Br(0), I::End, I::End]);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.extend([I::LocalGet(pop_f), I::If(BlockType::Empty)]);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.extend([I::End, I::Else]);
        self.par_emit_ensure(&c, c.tok_pos, t_ok);
        self.extend([
            I::LocalGet(t_ok), I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(pop_f),
            I::LocalGet(c.ev_cnt), I::I32Const(0), I::I32GtU, I::If(BlockType::Empty),
            I::LocalGet(c.ev_cnt), I::I32Const(1), I::I32Sub, I::LocalSet(c.tmp0),
        ]);
        self.par_read_rec_i32(c.ev_buf, c.tmp0, EV_STRIDE, 0, c.tmp1);
        self.extend([
            I::LocalGet(c.tmp1), I::I32Const(1), I::I32Eq, I::If(BlockType::Empty),
            I::LocalGet(c.tmp0), I::LocalSet(c.ev_cnt),
            I::I32Const(1), I::LocalSet(pop_f),
            I::End, I::End,
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
        ]);
        self.par_emit_ensure(&c, c.tok_pos, t_ok);
        self.extend([I::LocalGet(t_ok), I::I32Eqz, I::BrIf(1)]);
        self.par_push_ev_local(&c, 2, c.tok_pos, -1);
        self.extend([I::LocalGet(c.tok_pos), I::I32Const(1), I::I32Add, I::LocalSet(c.tok_pos), I::Br(0), I::End, I::End]);
        self.extend([I::LocalGet(pop_f), I::If(BlockType::Empty)]);
        self.par_push_ev_const(&c, 1, 0, -1);
        self.extend([I::End, I::End, I::End]);
        // Snapshot pull-lexer outputs into ParCtx locals for post-VM loops
        self.extend([
            I::LocalGet(c.lex_st), I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_BUF },
            I::LocalSet(c.tok_buf),
            I::LocalGet(c.lex_st), I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_TOK_CNT },
            I::LocalSet(c.tok_cnt),
            I::LocalGet(c.lex_st), I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_BUF },
            I::LocalSet(c.dyn_buf),
            I::LocalGet(c.lex_st), I::RefAsNonNull,
            I::StructGet { struct_type_index: TY_PAR_LEX, field_index: PL_DYN_CNT },
            I::LocalSet(c.dyn_cnt),
        ]);
        Ok(c)
    }

    fn par_emit_dyn_array(&mut self, c: &ParCtx, dyn_back_w: u32) -> u32 {
        let dyn_back = self.local(ref_concrete(true, dyn_back_w));
        let i = self.local(ValType::I32);
        let st = self.local(ValType::I32);
        let en = self.local(ValType::I32);
        let str_v = self.local(ref_concrete(true, TY_STR));
        self.extend([
            I::LocalGet(c.dyn_cnt), I::ArrayNewDefault(dyn_back_w), I::LocalSet(dyn_back),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.dyn_cnt), I::I32GeU, I::BrIf(1),
            I::LocalGet(i), I::I32Const(DYN_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(c.dyn_buf, c.addr, 0, st);
        self.par_read_base_i32(c.dyn_buf, c.addr, 1, en);
        self.push_call_loc();
        self.extend([
            I::LocalGet(c.s_buf), I::RefAsNonNull,
            I::LocalGet(c.s_off), I::LocalGet(st), I::I32Add,
            I::LocalGet(c.s_off), I::LocalGet(en), I::I32Add,
            I::StructNew(TY_STR), I::LocalSet(str_v),
            I::LocalGet(dyn_back), I::LocalGet(i),
            I::LocalGet(str_v), I::RefAsNonNull, I::ArraySet(dyn_back_w),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);
        dyn_back
    }

    fn par_emit_err_array(
        &mut self,
        c: &ParCtx,
        err_back_w: u32,
        err_triple_w: u32,
    ) -> u32 {
        let err_back = self.local(ref_concrete(true, err_back_w));
        let etrip = self.local(ref_concrete(true, err_triple_w));
        let i = self.local(ValType::I32);
        let kv = self.local(ref_concrete(true, TY_INT));
        let pv = self.local(ref_concrete(true, TY_INT));
        let tv = self.local(ref_concrete(true, TY_INT));

        self.extend([
            I::LocalGet(c.err_cnt), I::ArrayNewDefault(err_back_w), I::LocalSet(err_back),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.err_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.par_read_rec_i32(c.err_buf, i, ERR_STRIDE, 0, c.tmp0);
        self.par_read_rec_i32(c.err_buf, i, ERR_STRIDE, 1, c.tmp1);
        self.par_read_rec_i32(c.err_buf, i, ERR_STRIDE, 2, c.tmp2);
        self.push_call_loc();
        self.extend([I::LocalGet(c.tmp0), I::I64ExtendI32S, I::StructNew(TY_INT), I::LocalSet(kv)]);
        self.push_call_loc();
        self.extend([I::LocalGet(c.tmp1), I::I64ExtendI32S, I::StructNew(TY_INT), I::LocalSet(pv)]);
        self.push_call_loc();
        self.extend([I::LocalGet(c.tmp2), I::I64ExtendI32S, I::StructNew(TY_INT), I::LocalSet(tv)]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(kv), I::RefAsNonNull, I::LocalGet(pv), I::RefAsNonNull, I::LocalGet(tv), I::RefAsNonNull,
            I::StructNew(err_triple_w), I::LocalSet(etrip),
            I::LocalGet(err_back), I::LocalGet(i), I::LocalGet(etrip), I::RefAsNonNull, I::ArraySet(err_back_w),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);
        err_back
    }

    fn par_emit_mark_is_fwd(&mut self, c: &ParCtx) -> u32 {
        let is_fwd = self.local(ref_concrete(true, TY_BYTES));
        let i = self.local(ValType::I32);
        let ek = self.local(ValType::I32);
        let ef = self.local(ValType::I32);
        self.extend([
            I::LocalGet(c.ev_cnt), I::I32Const(1), I::I32Add, I::ArrayNewDefault(TY_BYTES), I::LocalSet(is_fwd),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.ev_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 0, ek);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 2, ef);
        self.extend([
            I::LocalGet(ek), I::I32Eqz,
            I::LocalGet(ef), I::I32Const(0), I::I32GeS, I::I32And,
            I::If(BlockType::Empty),
            I::LocalGet(is_fwd), I::LocalGet(ef), I::I32Const(1), I::ArraySet(TY_BYTES),
            I::End,
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);
        is_fwd
    }

    fn parser_parse_source(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let out_fields = self.mir.types[output.index()].arguments.clone();
        let ev_arr_ty = out_fields[0];
        let tok_arr_ty = out_fields[1];
        let dyn_arr_ty = out_fields[2];
        let err_arr_ty = out_fields[3];

        let ev_pair_ty = self.mir.types[ev_arr_ty.index()].arguments[0];
        let tok_pair_ty = self.mir.types[tok_arr_ty.index()].arguments[0];
        let err_triple_ty = self.mir.types[err_arr_ty.index()].arguments[0];

        let ev_back_w = self.types.layouts[ev_arr_ty.index()].backing_arr.unwrap();
        let tok_back_w = self.types.layouts[tok_arr_ty.index()].backing_arr.unwrap();
        let dyn_back_w = self.types.layouts[dyn_arr_ty.index()].backing_arr.unwrap();
        let err_back_w = self.types.layouts[err_arr_ty.index()].backing_arr.unwrap();
        let ev_pair_w = self.types.wasm_type(ev_pair_ty).unwrap();
        let tok_pair_w = self.types.wasm_type(tok_pair_ty).unwrap();
        let err_triple_w = self.types.wasm_type(err_triple_ty).unwrap();

        let c = self.parser_emit_vm_core()?;
        let zero_l = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(zero_l)]);

        // --- Resolve forward_parent chains & build output Arrays ---
        let is_fwd = self.par_emit_mark_is_fwd(&c);
        let chain_buf = self.local(ref_concrete(true, TY_I32_ARR));
        let chain_cap = self.local(ValType::I32);
        let chain_len = self.local(ValType::I32);
        let i = self.local(ValType::I32);
        let cur = self.local(ValType::I32);
        let ek = self.local(ValType::I32);
        let ep = self.local(ValType::I32);
        let ev_back = self.local(ref_concrete(true, ev_back_w));
        let ev_out_cap = self.local(ValType::I32);
        let ev_out_cnt = self.local(ValType::I32);
        let kv = self.local(ref_concrete(true, TY_INT));
        let pv = self.local(ref_concrete(true, TY_INT));
        let epair = self.local(ref_concrete(true, ev_pair_w));
        let n_ev_back = self.local(ref_concrete(true, ev_back_w));
        let ncap = self.local(ValType::I32);
        let pend_buf = self.local(ref_concrete(true, TY_I32_ARR));
        let pend_cap = self.local(ValType::I32);
        let pend_len = self.local(ValType::I32);
        let open_depth = self.local(ValType::I32);
        let p_idx = self.local(ValType::I32);
        let is_tr = self.local(ValType::I32);
        let tk_k = self.local(ValType::I32);

        self.extend([
            I::I32Const(32), I::LocalTee(chain_cap), I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(chain_buf),
            I::I32Const(32), I::LocalTee(pend_cap), I::I32Const(2), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(pend_buf),
            I::I32Const(0), I::LocalSet(pend_len),
            I::I32Const(0), I::LocalSet(open_depth),
            I::LocalGet(c.ev_cnt), I::I32Const(16), I::I32Add, I::LocalTee(ev_out_cap),
            I::ArrayNewDefault(ev_back_w), I::LocalSet(ev_back),
            I::I32Const(0), I::LocalSet(ev_out_cnt),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.ev_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 0, ek);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 1, ep);
        let emit_ev_pair = |this: &mut Self, k_const_or_local: (bool, u32), p_local: u32| {
            this.extend([
                I::LocalGet(ev_out_cnt), I::LocalGet(ev_out_cap), I::I32GeU,
                I::If(BlockType::Empty),
                I::LocalGet(ev_out_cap), I::I32Const(2), I::I32Mul, I::LocalTee(ncap),
                I::ArrayNewDefault(ev_back_w), I::LocalTee(n_ev_back),
                I::I32Const(0), I::LocalGet(ev_back), I::I32Const(0), I::LocalGet(ev_out_cnt),
                I::ArrayCopy { array_type_index_dst: ev_back_w, array_type_index_src: ev_back_w },
                I::LocalGet(n_ev_back), I::LocalSet(ev_back),
                I::LocalGet(ncap), I::LocalSet(ev_out_cap),
                I::End,
            ]);
            this.push_call_loc();
            if k_const_or_local.0 {
                this.extend([I::I64Const(k_const_or_local.1 as i64)]);
            } else {
                this.extend([I::LocalGet(k_const_or_local.1), I::I64ExtendI32U]);
            }
            this.extend([I::StructNew(TY_INT), I::LocalSet(kv)]);
            this.push_call_loc();
            this.extend([I::LocalGet(p_local), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(pv)]);
            this.push_call_loc();
            this.extend([
                I::LocalGet(kv), I::RefAsNonNull, I::LocalGet(pv), I::RefAsNonNull,
                I::StructNew(ev_pair_w), I::LocalSet(epair),
                I::LocalGet(ev_back), I::LocalGet(ev_out_cnt), I::LocalGet(epair), I::RefAsNonNull,
                I::ArraySet(ev_back_w),
                I::LocalGet(ev_out_cnt), I::I32Const(1), I::I32Add, I::LocalSet(ev_out_cnt),
            ]);
        };
        let emit_flush_pending = |this: &mut Self| {
            this.extend([
                I::LocalGet(pend_len), I::I32Const(0), I::I32GtU,
                I::If(BlockType::Empty),
                I::I32Const(0), I::LocalSet(p_idx),
                I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
                I::LocalGet(p_idx), I::LocalGet(pend_len), I::I32GeU, I::BrIf(1),
            ]);
            this.par_read_rec_i32(pend_buf, p_idx, 2, 0, c.tmp0);
            this.par_read_rec_i32(pend_buf, p_idx, 2, 1, c.tmp1);
            emit_ev_pair(this, (false, c.tmp0), c.tmp1);
            this.extend([
                I::LocalGet(c.tmp0), I::I32Eqz,
                I::If(BlockType::Empty),
                I::LocalGet(open_depth), I::I32Const(1), I::I32Add, I::LocalSet(open_depth),
                I::End,
                I::LocalGet(p_idx), I::I32Const(1), I::I32Add, I::LocalSet(p_idx),
                I::Br(0), I::End, I::End,
                I::I32Const(0), I::LocalSet(pend_len),
                I::End,
            ]);
        };

        self.extend([I::LocalGet(ek), I::I32Eqz, I::If(BlockType::Empty)]);
        self.extend([I::LocalGet(is_fwd), I::LocalGet(i), I::ArrayGetU(TY_BYTES), I::I32Eqz, I::If(BlockType::Empty)]);
        self.extend([
            I::I32Const(0), I::LocalSet(chain_len),
            I::LocalGet(i), I::LocalSet(cur),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(cur), I::I32Const(0), I::I32LtS, I::BrIf(1),
        ]);
        self.par_grow_i32(&c, chain_buf, chain_cap, chain_len, 1);
        self.par_read_rec_i32(c.ev_buf, cur, EV_STRIDE, 1, c.tmp0);
        self.par_write_rec_i32(chain_buf, chain_len, 1, 0, c.tmp0);
        self.par_read_rec_i32(c.ev_buf, cur, EV_STRIDE, 2, cur);
        self.extend([
            I::LocalGet(chain_len), I::I32Const(1), I::I32Add, I::LocalSet(chain_len),
            I::Br(0), I::End, I::End,
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(chain_len), I::I32Eqz, I::BrIf(1),
            I::LocalGet(chain_len), I::I32Const(1), I::I32Sub, I::LocalSet(chain_len),
        ]);
        self.par_read_rec_i32(chain_buf, chain_len, 1, 0, c.tmp0);
        self.extend([
            I::LocalGet(open_depth), I::I32Eqz,
            I::LocalGet(pend_len), I::I32Eqz,
            I::I32And,
            I::If(BlockType::Empty),
        ]);
        emit_ev_pair(self, (true, 0), c.tmp0);
        self.extend([
            I::I32Const(1), I::LocalSet(open_depth),
            I::Else,
        ]);
        self.par_grow_i32(&c, pend_buf, pend_cap, pend_len, 2);
        self.par_write_rec_i32(pend_buf, pend_len, 2, 0, zero_l);
        self.par_write_rec_i32(pend_buf, pend_len, 2, 1, c.tmp0);
        self.extend([
            I::LocalGet(pend_len), I::I32Const(1), I::I32Add, I::LocalSet(pend_len),
            I::End,
            I::Br(0), I::End, I::End, I::End, I::Else,
        ]);
        // ek == 1: EV_FINISH
        self.extend([I::LocalGet(ek), I::I32Const(1), I::I32Eq, I::If(BlockType::Empty)]);
        emit_flush_pending(self);
        emit_ev_pair(self, (true, 1), zero_l);
        self.extend([
            I::LocalGet(open_depth), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(open_depth), I::I32Const(1), I::I32Sub, I::LocalSet(open_depth),
            I::End,
            I::Else, I::LocalGet(ek), I::I32Const(2), I::I32Eq, I::If(BlockType::Empty),
            I::LocalGet(ep), I::LocalGet(c.tok_cnt), I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
        ]);
        self.par_read_rec_i32(c.tok_buf, ep, TOK_STRIDE, 0, tk_k);
        self.par_is_trivia(&c, tk_k, is_tr);
        self.extend([
            I::LocalGet(is_tr),
            I::Else,
            I::I32Const(0),
            I::End,
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        emit_flush_pending(self);
        self.extend([I::End]);
        emit_ev_pair(self, (true, 2), ep);
        // ek == 4: EV_FIELD_ENTER
        self.extend([I::Else, I::LocalGet(ek), I::I32Const(4), I::I32Eq, I::If(BlockType::Empty)]);
        self.par_grow_i32(&c, pend_buf, pend_cap, pend_len, 2);
        self.extend([I::I32Const(4), I::LocalSet(c.tmp0)]);
        self.par_write_rec_i32(pend_buf, pend_len, 2, 0, c.tmp0);
        self.par_write_rec_i32(pend_buf, pend_len, 2, 1, ep);
        self.extend([
            I::LocalGet(pend_len), I::I32Const(1), I::I32Add, I::LocalSet(pend_len),
            I::Else,
        ]);
        // ek == 5: EV_FIELD_EXIT
        self.extend([I::LocalGet(ek), I::I32Const(5), I::I32Eq, I::If(BlockType::Empty)]);
        emit_flush_pending(self);
        emit_ev_pair(self, (true, 5), zero_l);
        self.extend([
            I::End, I::End, I::End, I::End, I::End,
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);
        emit_flush_pending(self);

        // Build output tokens Array((Int, Int))
        let tok_back = self.local(ref_concrete(true, tok_back_w));
        let tpair = self.local(ref_concrete(true, tok_pair_w));
        self.extend([
            I::LocalGet(c.tok_cnt), I::ArrayNewDefault(tok_back_w), I::LocalSet(tok_back),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.tok_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.par_read_rec_i32(c.tok_buf, i, TOK_STRIDE, 0, c.tmp0);
        self.par_read_rec_i32(c.tok_buf, i, TOK_STRIDE, 1, c.tmp1);
        self.push_call_loc();
        self.extend([I::LocalGet(c.tmp0), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(kv)]);
        self.push_call_loc();
        self.extend([I::LocalGet(c.tmp1), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(pv)]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(kv), I::RefAsNonNull, I::LocalGet(pv), I::RefAsNonNull,
            I::StructNew(tok_pair_w), I::LocalSet(tpair),
            I::LocalGet(tok_back), I::LocalGet(i), I::LocalGet(tpair), I::RefAsNonNull, I::ArraySet(tok_back_w),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);

        let err_back = self.par_emit_err_array(&c, err_back_w, err_triple_w);
        let dyn_back = self.par_emit_dyn_array(&c, dyn_back_w);
        let ev_view = self.finish_array_view(node, ev_arr_ty, ev_back, zero_l, ev_out_cnt)?;
        let tok_view = self.finish_array_view(node, tok_arr_ty, tok_back, zero_l, c.tok_cnt)?;
        let dyn_view = self.finish_array_view(node, dyn_arr_ty, dyn_back, zero_l, c.dyn_cnt)?;
        let err_view = self.finish_array_view(node, err_arr_ty, err_back, zero_l, c.err_cnt)?;
        self.build_struct_from_locals(node, output, &[ev_view, tok_view, dyn_view, err_view])
    }

    fn parser_parse_cst(&mut self) -> Result<u32, String> {
        let node = self.key.node;
        let args = self.mir.types[self.ty(node)?.index()].arguments.clone();
        let output = *args.last().unwrap();
        let out_fields = self.mir.types[output.index()].arguments.clone();
        let cst_node_ty = out_fields[0];
        let cst_tok_arr_ty = out_fields[1];
        let dyn_arr_ty = out_fields[2];
        let err_arr_ty = out_fields[3];

        let cst_tok_ty = self.mir.types[cst_tok_arr_ty.index()].arguments[0];
        let err_triple_ty = self.mir.types[err_arr_ty.index()].arguments[0];

        let cst_node_w = self.types.wasm_type(cst_node_ty).unwrap();
        let cst_tok_w = self.types.wasm_type(cst_tok_ty).unwrap();
        let cst_tok_back_w = self.types.layouts[cst_tok_arr_ty.index()].backing_arr.unwrap();
        let dyn_back_w = self.types.layouts[dyn_arr_ty.index()].backing_arr.unwrap();
        let err_back_w = self.types.layouts[err_arr_ty.index()].backing_arr.unwrap();
        let err_triple_w = self.types.wasm_type(err_triple_ty).unwrap();

        let node_lay = self.types.layouts[cst_node_ty.index()].clone();
        let tok_lay = self.types.layouts[cst_tok_ty.index()].clone();
        let children_field_idx = node_lay
            .field_names
            .iter()
            .position(|n| n == "children")
            .ok_or_else(|| "WasmGC: CstNode missing `children` field".to_owned())?;
        let child_arr_ty = node_lay.field_types[children_field_idx];
        let child_back_w = self.types.layouts[child_arr_ty.index()].backing_arr.unwrap();
        let cf_field_idx = node_lay
            .field_names
            .iter()
            .position(|n| n == "child_fields")
            .ok_or_else(|| "WasmGC: CstNode missing `child_fields` field".to_owned())?;
        let cf_arr_ty = node_lay.field_types[cf_field_idx];
        let cf_back_w = self.types.layouts[cf_arr_ty.index()].backing_arr.unwrap();
        let child_ty = self.mir.types[child_arr_ty.index()].arguments[0];
        let child_lay = self.types.layouts[child_ty.index()].clone();
        let ch_node_tag = child_lay
            .variant_names
            .iter()
            .position(|n| n == "Node")
            .ok_or_else(|| "WasmGC: CstChild missing `Node` variant".to_owned())?;
        let ch_tok_tag = child_lay
            .variant_names
            .iter()
            .position(|n| n == "Token")
            .ok_or_else(|| "WasmGC: CstChild missing `Token` variant".to_owned())?;
        let ch_node_var_w = child_lay.variant_types[ch_node_tag];
        let ch_tok_var_w = child_lay.variant_types[ch_tok_tag];

        let c = self.parser_emit_vm_core()?;
        let zero_l = self.local(ValType::I32);
        self.extend([I::I32Const(0), I::LocalSet(zero_l)]);

        // --- Pass 1: Build Array(CstToken) + flat tok_spans [start, end] in O(T) ---
        let cst_tok_back = self.local(ref_concrete(true, cst_tok_back_w));
        let tok_spans = self.local(ref_concrete(true, TY_I32_ARR));
        let i = self.local(ValType::I32);
        let off = self.local(ValType::I32);
        let tk_kind = self.local(ValType::I32);
        let tk_len = self.local(ValType::I32);
        let tk_dyn = self.local(ValType::I32);
        let tk_start = self.local(ValType::I32);
        let tk_end = self.local(ValType::I32);
        let v_kind = self.local(ref_concrete(true, TY_INT));
        let v_start = self.local(ref_concrete(true, TY_INT));
        let v_end = self.local(ref_concrete(true, TY_INT));
        let v_dyn = self.local(ref_concrete(true, TY_INT));
        let tk_obj = self.local(ref_concrete(true, cst_tok_w));

        self.extend([
            I::LocalGet(c.tok_cnt), I::ArrayNewDefault(cst_tok_back_w), I::LocalSet(cst_tok_back),
            I::LocalGet(c.tok_cnt), I::I32Const(2), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(tok_spans),
            I::I32Const(0), I::LocalSet(off),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.tok_cnt), I::I32GeU, I::BrIf(1),
            I::LocalGet(i), I::I32Const(TOK_STRIDE), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(c.tok_buf, c.addr, 0, tk_kind);
        self.par_read_base_i32(c.tok_buf, c.addr, 1, tk_len);
        self.par_read_base_i32(c.tok_buf, c.addr, 2, tk_dyn);
        self.extend([
            I::LocalGet(off), I::LocalTee(tk_start),
            I::LocalGet(tk_len), I::I32Add, I::LocalTee(tk_end),
            I::LocalSet(off),
            I::LocalGet(i), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
        ]);
        self.par_write_base_i32(tok_spans, c.addr, 0, tk_start);
        self.par_write_base_i32(tok_spans, c.addr, 1, tk_end);
        self.push_call_loc();
        self.extend([I::LocalGet(tk_kind), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_kind)]);
        self.push_call_loc();
        self.extend([I::LocalGet(tk_start), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_start)]);
        self.push_call_loc();
        self.extend([I::LocalGet(tk_end), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_end)]);
        self.push_call_loc();
        // CRITICAL: sign-extend dyn_idx so -1i32 becomes -1i64!
        self.extend([I::LocalGet(tk_dyn), I::I64ExtendI32S, I::StructNew(TY_INT), I::LocalSet(v_dyn)]);
        self.push_call_loc();
        for fname in &tok_lay.field_names {
            let vl = match fname.as_str() {
                "kind" => v_kind,
                "start" => v_start,
                "end" => v_end,
                "dyn_idx" => v_dyn,
                other => return Err(format!("WasmGC: unexpected CstToken field `{other}`")),
            };
            self.extend([I::LocalGet(vl), I::RefAsNonNull]);
        }
        self.extend([
            I::StructNew(cst_tok_w), I::LocalSet(tk_obj),
            I::LocalGet(cst_tok_back), I::LocalGet(i), I::LocalGet(tk_obj), I::RefAsNonNull, I::ArraySet(cst_tok_back_w),
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);

        // --- Pass 2: Mark is_fwd + Bottom-Up O(E) CstNode Tree Builder ---
        let is_fwd = self.par_emit_mark_is_fwd(&c);
        let chain_buf = self.local(ref_concrete(true, TY_I32_ARR));
        let chain_cap = self.local(ValType::I32);
        let chain_len = self.local(ValType::I32);
        let nstk = self.local(ref_concrete(true, TY_I32_ARR)); // stride 5: [nk, start_off, ch_base, my_field, has_field]
        let nstk_cap = self.local(ValType::I32);
        let nsp = self.local(ValType::I32);
        let fstk = self.local(ref_concrete(true, TY_I32_ARR)); // stride 2: [depth, field_id]
        let fstk_cap = self.local(ValType::I32);
        let fsp = self.local(ValType::I32);
        let ch_pool = self.local(ref_concrete(true, child_back_w));
        let ch_spans = self.local(ref_concrete(true, TY_I32_ARR)); // stride 2: [start, end]
        let ch_fields = self.local(ref_concrete(true, TY_I32_ARR)); // stride 1: field_id
        let ch_cap = self.local(ValType::I32);
        let ch_top = self.local(ValType::I32);
        let n_ch_pool = self.local(ref_concrete(true, child_back_w));
        let n_i32_buf = self.local(ref_concrete(true, TY_I32_ARR));
        let nd_ch_back = self.local(ref_concrete(true, child_back_w));
        let nd_cf_back = self.local(ref_concrete(true, cf_back_w));
        let ncap = self.local(ValType::I32);
        let root_node = self.local(ref_concrete(true, cst_node_w));
        let has_root = self.local(ValType::I32);
        let cur_off = self.local(ValType::I32);
        let cur = self.local(ValType::I32);
        let ek = self.local(ValType::I32);
        let ep = self.local(ValType::I32);
        let nk = self.local(ValType::I32);
        let start_off = self.local(ValType::I32);
        let ch_base = self.local(ValType::I32);
        let ch_cnt = self.local(ValType::I32);
        let ns = self.local(ValType::I32);
        let ne = self.local(ValType::I32);
        let my_field = self.local(ValType::I32);
        let has_field = self.local(ValType::I32);
        let ch_ref = self.local(ref_concrete(true, child_lay.wasm_type.unwrap()));
        let nd_obj = self.local(ref_concrete(true, cst_node_w));
        let v_nk = self.local(ref_concrete(true, TY_INT));
        let v_ns = self.local(ref_concrete(true, TY_INT));
        let v_ne = self.local(ref_concrete(true, TY_INT));
        let v_tidx = self.local(ref_concrete(true, TY_INT));
        let cst_pend_buf = self.local(ref_concrete(true, TY_I32_ARR)); // stride 2: [ek, payload]
        let cst_pend_cap = self.local(ValType::I32);
        let cst_pend_len = self.local(ValType::I32);
        let cst_p_idx = self.local(ValType::I32);
        let cst_is_tr = self.local(ValType::I32);
        let cst_tk_k = self.local(ValType::I32);
        let emit_active_field = |this: &mut Self, depth_l: u32, out_l: u32| {
            this.extend([
                I::I32Const(0), I::LocalSet(out_l),
                I::LocalGet(fsp),
                I::If(BlockType::Empty),
                I::LocalGet(fsp), I::LocalSet(c.tmp5),
                I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
                I::LocalGet(c.tmp5), I::I32Eqz, I::BrIf(1),
                I::LocalGet(c.tmp5), I::I32Const(1), I::I32Sub, I::LocalTee(c.tmp5),
                I::I32Const(1), I::I32Shl, I::LocalSet(c.tmp6),
            ]);
            this.par_read_base_i32(fstk, c.tmp6, 0, c.tmp7);
            this.extend([
                I::LocalGet(c.tmp7), I::LocalGet(depth_l), I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            this.par_read_base_i32(fstk, c.tmp6, 1, out_l);
            this.extend([I::Br(2), I::End, I::Br(0), I::End, I::End, I::End]);
        };
        let emit_cst_flush_pending = |this: &mut Self| {
            this.extend([
                I::LocalGet(cst_pend_len), I::I32Const(0), I::I32GtU,
                I::If(BlockType::Empty),
                I::I32Const(0), I::LocalSet(cst_p_idx),
                I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
                I::LocalGet(cst_p_idx), I::LocalGet(cst_pend_len), I::I32GeU, I::BrIf(1),
            ]);
            this.par_read_rec_i32(cst_pend_buf, cst_p_idx, 2, 0, c.tmp2);
            this.par_read_rec_i32(cst_pend_buf, cst_p_idx, 2, 1, nk);
            this.extend([
                I::LocalGet(c.tmp2), I::I32Eqz,
                I::If(BlockType::Empty),
            ]);
            emit_active_field(this, nsp, c.tmp4);
            this.par_grow_i32(&c, nstk, nstk_cap, nsp, 5);
            this.extend([I::LocalGet(nsp), I::I32Const(5), I::I32Mul, I::LocalSet(c.addr)]);
            this.par_write_base_i32(nstk, c.addr, 0, nk);
            this.par_write_base_i32(nstk, c.addr, 1, cur_off);
            this.par_write_base_i32(nstk, c.addr, 2, ch_top);
            this.par_write_base_i32(nstk, c.addr, 3, c.tmp4);
            this.par_write_base_i32(nstk, c.addr, 4, zero_l);
            this.extend([
                I::LocalGet(nsp), I::I32Const(1), I::I32Add, I::LocalSet(nsp),
                I::Else,
            ]);
            // EV_FIELD_ENTER queued in pending_starts
            this.par_grow_i32(&c, fstk, fstk_cap, fsp, 2);
            this.extend([I::LocalGet(fsp), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr)]);
            this.par_write_base_i32(fstk, c.addr, 0, nsp);
            this.par_write_base_i32(fstk, c.addr, 1, nk);
            this.extend([
                I::LocalGet(fsp), I::I32Const(1), I::I32Add, I::LocalSet(fsp),
                I::End,
                I::LocalGet(cst_p_idx), I::I32Const(1), I::I32Add, I::LocalSet(cst_p_idx),
                I::Br(0), I::End, I::End,
                I::I32Const(0), I::LocalSet(cst_pend_len),
                I::End,
            ]);
        };

        let emit_push_child = |this: &mut Self, ch_l: u32, s_l: u32, e_l: u32, f_l: u32| {
            this.extend([
                I::LocalGet(ch_top), I::LocalGet(ch_cap), I::I32GeU,
                I::If(BlockType::Empty),
                I::LocalGet(ch_cap), I::I32Const(2), I::I32Mul, I::LocalTee(ncap),
                I::ArrayNewDefault(child_back_w), I::LocalTee(n_ch_pool),
                I::I32Const(0), I::LocalGet(ch_pool), I::I32Const(0), I::LocalGet(ch_top),
                I::ArrayCopy { array_type_index_dst: child_back_w, array_type_index_src: child_back_w },
                I::LocalGet(n_ch_pool), I::LocalSet(ch_pool),
                I::LocalGet(ncap), I::I32Const(1), I::I32Shl, I::ArrayNewDefault(TY_I32_ARR), I::LocalTee(n_i32_buf),
                I::I32Const(0), I::LocalGet(ch_spans), I::I32Const(0), I::LocalGet(ch_top), I::I32Const(1), I::I32Shl,
                I::ArrayCopy { array_type_index_dst: TY_I32_ARR, array_type_index_src: TY_I32_ARR },
                I::LocalGet(n_i32_buf), I::LocalSet(ch_spans),
                I::LocalGet(ncap), I::ArrayNewDefault(TY_I32_ARR), I::LocalTee(n_i32_buf),
                I::I32Const(0), I::LocalGet(ch_fields), I::I32Const(0), I::LocalGet(ch_top),
                I::ArrayCopy { array_type_index_dst: TY_I32_ARR, array_type_index_src: TY_I32_ARR },
                I::LocalGet(n_i32_buf), I::LocalSet(ch_fields),
                I::LocalGet(ncap), I::LocalSet(ch_cap),
                I::End,
                I::LocalGet(ch_pool), I::LocalGet(ch_top), I::LocalGet(ch_l), I::RefAsNonNull,
                I::ArraySet(child_back_w),
                I::LocalGet(ch_fields), I::LocalGet(ch_top), I::LocalGet(f_l),
                I::ArraySet(TY_I32_ARR),
                I::LocalGet(ch_top), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
            ]);
            this.par_write_base_i32(ch_spans, c.addr, 0, s_l);
            this.par_write_base_i32(ch_spans, c.addr, 1, e_l);
            this.extend([
                I::LocalGet(ch_top), I::I32Const(1), I::I32Add, I::LocalSet(ch_top),
                I::LocalGet(f_l), I::I32Const(0), I::I32Ne,
                I::If(BlockType::Empty),
                I::LocalGet(nsp), I::I32Const(1), I::I32Sub, I::I32Const(5), I::I32Mul, I::I32Const(4), I::I32Add, I::LocalSet(c.addr),
                I::LocalGet(nstk), I::LocalGet(c.addr), I::I32Const(1), I::ArraySet(TY_I32_ARR),
                I::End,
            ]);
        };

        // Shared immutable empty Array(Int) view reused by every unlabeled CstNode (0 alloc per node).
        self.extend([I::I32Const(0), I::ArrayNewDefault(cf_back_w), I::LocalSet(nd_cf_back)]);
        let empty_cf_view = self.finish_array_view(node, cf_arr_ty, nd_cf_back, zero_l, zero_l)?;
        let cf_view_w = self.types.wasm_type(cf_arr_ty).unwrap();
        let nd_cf_view = self.local(ref_concrete(true, cf_view_w));

        self.extend([
            I::I32Const(32), I::LocalTee(chain_cap), I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(chain_buf),
            I::I32Const(32), I::LocalTee(cst_pend_cap), I::I32Const(2), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(cst_pend_buf),
            I::I32Const(0), I::LocalSet(cst_pend_len),
            I::I32Const(64), I::LocalTee(nstk_cap), I::I32Const(5), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(nstk),
            I::I32Const(0), I::LocalSet(nsp),
            I::I32Const(32), I::LocalTee(fstk_cap), I::I32Const(2), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(fstk),
            I::I32Const(0), I::LocalSet(fsp),
            I::LocalGet(c.ev_cnt), I::I32Const(16), I::I32Add, I::LocalTee(ch_cap),
            I::ArrayNewDefault(child_back_w), I::LocalSet(ch_pool),
            I::LocalGet(ch_cap), I::I32Const(2), I::I32Mul, I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(ch_spans),
            I::LocalGet(ch_cap), I::ArrayNewDefault(TY_I32_ARR), I::LocalSet(ch_fields),
            I::I32Const(0), I::LocalSet(ch_top),
            I::I32Const(0), I::LocalSet(has_root),
            I::I32Const(0), I::LocalSet(cur_off),
            I::I32Const(0), I::LocalSet(i),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(i), I::LocalGet(c.ev_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 0, ek);
        self.par_read_rec_i32(c.ev_buf, i, EV_STRIDE, 1, ep);

        // ek == 0: Start (follow forward_parent chain in reverse, queue non-root via pending_starts)
        self.extend([
            I::LocalGet(ek), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(is_fwd), I::LocalGet(i), I::ArrayGetU(TY_BYTES), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::LocalSet(chain_len),
            I::LocalGet(i), I::LocalSet(cur),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(cur), I::I32Const(0), I::I32LtS, I::BrIf(1),
        ]);
        self.par_grow_i32(&c, chain_buf, chain_cap, chain_len, 1);
        self.par_read_rec_i32(c.ev_buf, cur, EV_STRIDE, 1, c.tmp0);
        self.par_write_rec_i32(chain_buf, chain_len, 1, 0, c.tmp0);
        self.par_read_rec_i32(c.ev_buf, cur, EV_STRIDE, 2, cur);
        self.extend([
            I::LocalGet(chain_len), I::I32Const(1), I::I32Add, I::LocalSet(chain_len),
            I::Br(0), I::End, I::End,
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(chain_len), I::I32Eqz, I::BrIf(1),
            I::LocalGet(chain_len), I::I32Const(1), I::I32Sub, I::LocalSet(chain_len),
        ]);
        self.par_read_rec_i32(chain_buf, chain_len, 1, 0, nk);
        self.extend([
            I::LocalGet(nsp), I::I32Eqz,
            I::LocalGet(cst_pend_len), I::I32Eqz,
            I::I32And,
            I::If(BlockType::Empty),
        ]);
        self.par_grow_i32(&c, nstk, nstk_cap, nsp, 5);
        self.extend([I::LocalGet(nsp), I::I32Const(5), I::I32Mul, I::LocalSet(c.addr)]);
        self.par_write_base_i32(nstk, c.addr, 0, nk);
        self.par_write_base_i32(nstk, c.addr, 1, cur_off);
        self.par_write_base_i32(nstk, c.addr, 2, ch_top);
        self.par_write_base_i32(nstk, c.addr, 3, zero_l);
        self.par_write_base_i32(nstk, c.addr, 4, zero_l);
        self.extend([
            I::LocalGet(nsp), I::I32Const(1), I::I32Add, I::LocalSet(nsp),
            I::Else,
        ]);
        self.par_grow_i32(&c, cst_pend_buf, cst_pend_cap, cst_pend_len, 2);
        self.par_write_rec_i32(cst_pend_buf, cst_pend_len, 2, 0, zero_l);
        self.par_write_rec_i32(cst_pend_buf, cst_pend_len, 2, 1, nk);
        self.extend([
            I::LocalGet(cst_pend_len), I::I32Const(1), I::I32Add, I::LocalSet(cst_pend_len),
            I::End,
            I::Br(0), I::End, I::End, I::End,
            I::Else,
        ]);

        // ek == 2: Token(tidx = ep) — flush pending_starts before first non-trivia token
        self.extend([
            I::LocalGet(ek), I::I32Const(2), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(ep), I::LocalGet(c.tok_cnt), I::I32LtU,
            I::If(BlockType::Result(ValType::I32)),
        ]);
        self.par_read_rec_i32(c.tok_buf, ep, TOK_STRIDE, 0, cst_tk_k);
        self.par_is_trivia(&c, cst_tk_k, cst_is_tr);
        self.extend([
            I::LocalGet(cst_is_tr),
            I::Else,
            I::I32Const(0),
            I::End,
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        emit_cst_flush_pending(self);
        emit_active_field(self, nsp, my_field);
        self.extend([I::Else, I::I32Const(0), I::LocalSet(my_field), I::End]);
        self.extend([
            I::LocalGet(ep), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(tok_spans, c.addr, 0, tk_start);
        self.par_read_base_i32(tok_spans, c.addr, 1, tk_end);
        self.extend([
            I::LocalGet(tk_end), I::LocalSet(cur_off),
            I::LocalGet(nsp), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
        ]);
        self.push_call_loc();
        self.extend([I::LocalGet(ep), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_tidx)]);
        self.push_call_loc();
        self.extend([
            I::I32Const(ch_tok_tag as i32),
            I::LocalGet(v_tidx), I::RefAsNonNull,
            I::StructNew(ch_tok_var_w),
            I::LocalSet(ch_ref),
        ]);
        emit_push_child(self, ch_ref, tk_start, tk_end, my_field);
        self.extend([I::End, I::Else]);

        // ek == 1: Finish — flush pending_starts before popping (handles empty nodes)
        self.extend([
            I::LocalGet(ek), I::I32Const(1), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        emit_cst_flush_pending(self);
        self.extend([
            I::LocalGet(nsp), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(nsp), I::I32Const(1), I::I32Sub, I::LocalTee(nsp),
            I::I32Const(5), I::I32Mul, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(nstk, c.addr, 0, nk);
        self.par_read_base_i32(nstk, c.addr, 1, start_off);
        self.par_read_base_i32(nstk, c.addr, 2, ch_base);
        self.par_read_base_i32(nstk, c.addr, 3, my_field);
        self.par_read_base_i32(nstk, c.addr, 4, has_field);
        self.extend([
            I::LocalGet(ch_top), I::LocalGet(ch_base), I::I32Sub, I::LocalTee(ch_cnt),
            I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(start_off), I::LocalSet(ns),
            I::LocalGet(cur_off), I::LocalSet(ne),
            I::Else,
            I::LocalGet(ch_base), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(ch_spans, c.addr, 0, ns);
        self.extend([
            I::LocalGet(ch_top), I::I32Const(1), I::I32Sub, I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
        ]);
        self.par_read_base_i32(ch_spans, c.addr, 1, ne);
        self.extend([
            I::End,
            I::LocalGet(ch_cnt), I::ArrayNewDefault(child_back_w), I::LocalSet(nd_ch_back),
            I::LocalGet(ch_cnt), I::I32Const(0), I::I32GtU,
            I::If(BlockType::Empty),
            I::LocalGet(nd_ch_back), I::I32Const(0), I::LocalGet(ch_pool), I::LocalGet(ch_base), I::LocalGet(ch_cnt),
            I::ArrayCopy { array_type_index_dst: child_back_w, array_type_index_src: child_back_w },
            I::End,
            // Reuse shared empty_cf_view when has_field == 0 (0 allocations for unlabeled nodes!)
            I::LocalGet(has_field), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(empty_cf_view), I::LocalSet(nd_cf_view),
            I::Else,
            I::LocalGet(ch_cnt), I::ArrayNewDefault(cf_back_w), I::LocalSet(nd_cf_back),
            I::I32Const(0), I::LocalSet(cur),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(cur), I::LocalGet(ch_cnt), I::I32GeU, I::BrIf(1),
        ]);
        self.push_call_loc();
        self.extend([
            I::LocalGet(ch_fields), I::LocalGet(ch_base), I::LocalGet(cur), I::I32Add, I::ArrayGet(TY_I32_ARR),
            I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_tidx),
            I::LocalGet(nd_cf_back), I::LocalGet(cur), I::LocalGet(v_tidx), I::RefAsNonNull, I::ArraySet(cf_back_w),
            I::LocalGet(cur), I::I32Const(1), I::I32Add, I::LocalSet(cur),
            I::Br(0), I::End, I::End,
        ]);
        let populated_cf_view = self.finish_array_view(node, cf_arr_ty, nd_cf_back, zero_l, ch_cnt)?;
        self.extend([
            I::LocalGet(populated_cf_view), I::LocalSet(nd_cf_view),
            I::End,
            I::LocalGet(ch_base), I::LocalSet(ch_top),
        ]);
        let nd_ch_view = self.finish_array_view(node, child_arr_ty, nd_ch_back, zero_l, ch_cnt)?;
        self.push_call_loc();
        self.extend([I::LocalGet(nk), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_nk)]);
        self.push_call_loc();
        self.extend([I::LocalGet(ns), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_ns)]);
        self.push_call_loc();
        self.extend([I::LocalGet(ne), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_ne)]);
        self.push_call_loc();
        for fname in &node_lay.field_names {
            let vl = match fname.as_str() {
                "kind" => v_nk,
                "start" => v_ns,
                "end" => v_ne,
                "children" => nd_ch_view,
                "child_fields" => nd_cf_view,
                other => return Err(format!("WasmGC: unexpected CstNode field `{other}`")),
            };
            self.extend([I::LocalGet(vl), I::RefAsNonNull]);
        }
        self.extend([
            I::StructNew(cst_node_w), I::LocalSet(nd_obj),
            I::LocalGet(nsp), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(has_root), I::I32Eqz,
            I::If(BlockType::Empty),
            I::LocalGet(nd_obj), I::LocalSet(root_node),
            I::I32Const(1), I::LocalSet(has_root),
            I::End,
            I::Else,
        ]);
        self.push_call_loc();
        self.extend([
            I::I32Const(ch_node_tag as i32),
            I::LocalGet(nd_obj), I::RefAsNonNull,
            I::StructNew(ch_node_var_w),
            I::LocalSet(ch_ref),
        ]);
        emit_push_child(self, ch_ref, ns, ne, my_field);
        self.extend([
            I::End,
            I::End,
            I::Else,
        ]);

        // ek == 4: EV_FIELD_ENTER — queue (4, ep) in pending_starts
        self.extend([
            I::LocalGet(ek), I::I32Const(4), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        self.par_grow_i32(&c, cst_pend_buf, cst_pend_cap, cst_pend_len, 2);
        self.extend([I::I32Const(4), I::LocalSet(c.tmp0)]);
        self.par_write_rec_i32(cst_pend_buf, cst_pend_len, 2, 0, c.tmp0);
        self.par_write_rec_i32(cst_pend_buf, cst_pend_len, 2, 1, ep);
        self.extend([
            I::LocalGet(cst_pend_len), I::I32Const(1), I::I32Add, I::LocalSet(cst_pend_len),
            I::Else,
        ]);

        // ek == 5: EV_FIELD_EXIT — flush pending_starts, remove topmost fstk entry with depth == nsp
        self.extend([
            I::LocalGet(ek), I::I32Const(5), I::I32Eq,
            I::If(BlockType::Empty),
        ]);
        emit_cst_flush_pending(self);
        self.extend([
            I::LocalGet(fsp), I::LocalSet(c.tmp5),
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(c.tmp5), I::I32Eqz, I::BrIf(1),
            I::LocalGet(c.tmp5), I::I32Const(1), I::I32Sub, I::LocalTee(c.tmp5),
            I::I32Const(1), I::I32Shl, I::LocalSet(c.tmp6),
        ]);
        self.par_read_base_i32(fstk, c.tmp6, 0, c.tmp7);
        self.extend([
            I::LocalGet(c.tmp7), I::LocalGet(nsp), I::I32Eq,
            I::If(BlockType::Empty),
            I::LocalGet(fsp), I::I32Const(1), I::I32Sub, I::LocalSet(fsp),
            // Shift down remaining entries above tmp5
            I::Block(BlockType::Empty), I::Loop(BlockType::Empty),
            I::LocalGet(c.tmp5), I::LocalGet(fsp), I::I32GeU, I::BrIf(1),
            I::LocalGet(c.tmp5), I::I32Const(1), I::I32Shl, I::LocalSet(c.addr),
            I::LocalGet(fstk), I::LocalGet(c.addr),
            I::LocalGet(fstk), I::LocalGet(c.addr), I::I32Const(2), I::I32Add, I::ArrayGet(TY_I32_ARR),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(fstk), I::LocalGet(c.addr), I::I32Const(1), I::I32Add,
            I::LocalGet(fstk), I::LocalGet(c.addr), I::I32Const(3), I::I32Add, I::ArrayGet(TY_I32_ARR),
            I::ArraySet(TY_I32_ARR),
            I::LocalGet(c.tmp5), I::I32Const(1), I::I32Add, I::LocalSet(c.tmp5),
            I::Br(0), I::End, I::End,
            I::Br(2), I::End,
            I::Br(0), I::End, I::End,
            I::End,
            I::End,
            I::End,
            I::End,
            I::End,
            I::LocalGet(i), I::I32Const(1), I::I32Add, I::LocalSet(i),
            I::Br(0), I::End, I::End,
        ]);

        // Fallback empty root node if has_root == 0
        self.extend([
            I::LocalGet(has_root), I::I32Eqz,
            I::If(BlockType::Empty),
            I::I32Const(0), I::ArrayNewDefault(child_back_w), I::LocalSet(nd_ch_back),
        ]);
        let empty_ch_view = self.finish_array_view(node, child_arr_ty, nd_ch_back, zero_l, zero_l)?;
        self.push_call_loc();
        self.extend([I::LocalGet(c.p_root_rule), I::I64ExtendI32U, I::StructNew(TY_INT), I::LocalSet(v_nk)]);
        self.push_call_loc();
        self.extend([I::I64Const(0), I::StructNew(TY_INT), I::LocalSet(v_ns)]);
        self.push_call_loc();
        self.extend([I::I64Const(0), I::StructNew(TY_INT), I::LocalSet(v_ne)]);
        self.push_call_loc();
        for fname in &node_lay.field_names {
            let vl = match fname.as_str() {
                "kind" => v_nk,
                "start" => v_ns,
                "end" => v_ne,
                "children" => empty_ch_view,
                "child_fields" => empty_cf_view,
                other => return Err(format!("WasmGC: unexpected CstNode field `{other}`")),
            };
            self.extend([I::LocalGet(vl), I::RefAsNonNull]);
        }
        self.extend([I::StructNew(cst_node_w), I::LocalSet(root_node), I::End]);

        let err_back = self.par_emit_err_array(&c, err_back_w, err_triple_w);
        let dyn_back = self.par_emit_dyn_array(&c, dyn_back_w);
        let tok_view = self.finish_array_view(node, cst_tok_arr_ty, cst_tok_back, zero_l, c.tok_cnt)?;
        let dyn_view = self.finish_array_view(node, dyn_arr_ty, dyn_back, zero_l, c.dyn_cnt)?;
        let err_view = self.finish_array_view(node, err_arr_ty, err_back, zero_l, c.err_cnt)?;
        self.build_struct_from_locals(node, output, &[root_node, tok_view, dyn_view, err_view])
    }
}
