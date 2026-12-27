//! Zero-`fs` Rust consumer for Telora `"TPX1"` binary CST parser tables,
//! unified with `"TLX2"` stateful DFA jump tables (zero callbacks, zero host bridge).
//! Uses an explicit iterative VM stack and O(1) `forward_parent` Pratt wrapping.
use crate::lexer_rt::{
    DfaTable, OP_DEC_OR_POP, OP_INC_PARAM, OP_POP, OP_POP_IF_LEN_GE, OP_POP_REPLAY, OP_PUSH,
    OP_PUSH_WITH_LEN, OP_STAY, OP_SWITCH, RULE_FLAG_ALT_DYNAMIC, RULE_FLAG_KEEP_SPAN,
    RULE_FLAG_PRIMARY_DYNAMIC, RULE_FLAG_SKIP,
};

pub const TPX1_MAGIC: &[u8; 4] = b"TPX1";
pub const TPX1_HEADER_LEN: usize = 44;
pub const TPX1_NODE_STRIDE: usize = 12;

pub const POP_TOK: u8 = 0;
pub const POP_EXPECT: u8 = 1;
pub const POP_REF: u8 = 2;
pub const POP_NODE: u8 = 3;
pub const POP_SEQ: u8 = 4;
pub const POP_CHOICE: u8 = 5;
pub const POP_OPT: u8 = 6;
pub const POP_MANY: u8 = 7;
pub const POP_SEP_BY: u8 = 8;
pub const POP_DELIMITED: u8 = 9;
pub const POP_PRATT: u8 = 10;
pub const POP_RECOVER_UNTIL: u8 = 11;
pub const POP_WITH_MODE: u8 = 12;
pub const POP_REQUIRED: u8 = 13;
pub const POP_MANY_UNTIL: u8 = 14;
pub const POP_TRY: u8 = 15;
pub const POP_PEEK: u8 = 16;
pub const POP_FIELD: u8 = 17;

pub const EV_START: u8 = 0;
pub const EV_FINISH: u8 = 1;
pub const EV_TOKEN: u8 = 2;
const EV_TOMBSTONE: u8 = 3;
pub const EV_FIELD_ENTER: u8 = 4;
pub const EV_FIELD_EXIT: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParserNode {
    pub op: u8,
    pub flags: u8,
    pub a: u16,
    pub b: u32,
    pub c: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParserTable {
    pub root_rule: u32,
    pub error_rule: u32,
    pub rule_count: usize,
    pub tok_count: usize,
    pub trivia_flags: Vec<u8>,
    pub rule_roots: Vec<u32>,
    pub nodes: Vec<ParserNode>,
    pub pool: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseRunOutput {
    pub events: Vec<(u8, u32)>,
    pub tokens: Vec<(u16, u32)>,
    pub dynamic_texts: Vec<String>,
    pub errors: Vec<(u32, i32, i32)>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let end = off.checked_add(2).ok_or("TPX1: offset overflow")?;
    let s = bytes.get(off..end).ok_or("TPX1: truncated u16")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let end = off.checked_add(4).ok_or("TPX1: offset overflow")?;
    let s = bytes.get(off..end).ok_or("TPX1: truncated u32")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

impl ParserTable {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < TPX1_HEADER_LEN {
            return Err(format!(
                "TPX1: buffer too short ({} < {TPX1_HEADER_LEN})",
                bytes.len()
            ));
        }
        if &bytes[0..4] != TPX1_MAGIC {
            return Err("TPX1: invalid magic header".into());
        }
        let root_rule = read_u32_le(bytes, 4)?;
        let error_rule = read_u32_le(bytes, 8)?;
        let rule_count = read_u32_le(bytes, 12)? as usize;
        let tok_count = read_u32_le(bytes, 16)? as usize;
        let node_count = read_u32_le(bytes, 20)? as usize;
        let pool_len = read_u32_le(bytes, 24)? as usize;
        let off_trivia = read_u32_le(bytes, 28)? as usize;
        let off_rule_roots = read_u32_le(bytes, 32)? as usize;
        let off_nodes = read_u32_le(bytes, 36)? as usize;
        let off_pool = read_u32_le(bytes, 40)? as usize;

        let exp_trivia = TPX1_HEADER_LEN;
        let exp_rule_roots = exp_trivia.checked_add(tok_count).ok_or("TPX1: overflow")?;
        let exp_nodes = exp_rule_roots
            .checked_add(rule_count.checked_mul(4).ok_or("TPX1: overflow")?)
            .ok_or("TPX1: overflow")?;
        let exp_pool = exp_nodes
            .checked_add(
                node_count
                    .checked_mul(TPX1_NODE_STRIDE)
                    .ok_or("TPX1: overflow")?,
            )
            .ok_or("TPX1: overflow")?;
        let exp_total = exp_pool
            .checked_add(pool_len.checked_mul(4).ok_or("TPX1: overflow")?)
            .ok_or("TPX1: overflow")?;

        if off_trivia != exp_trivia
            || off_rule_roots != exp_rule_roots
            || off_nodes != exp_nodes
            || off_pool != exp_pool
        {
            return Err("TPX1: header section offsets do not match dimensions".into());
        }
        if bytes.len() < exp_total {
            return Err(format!(
                "TPX1: buffer too short ({} < {exp_total})",
                bytes.len()
            ));
        }

        let trivia_flags = bytes[off_trivia..off_trivia + tok_count].to_vec();
        let mut rule_roots = Vec::with_capacity(rule_count);
        for i in 0..rule_count {
            let nid = read_u32_le(bytes, off_rule_roots + i * 4)?;
            if nid as usize >= node_count && node_count > 0 {
                return Err(format!("TPX1: rule_roots[{i}] = {nid} >= {node_count}"));
            }
            rule_roots.push(nid);
        }
        let mut nodes = Vec::with_capacity(node_count);
        for i in 0..node_count {
            let base = off_nodes + i * TPX1_NODE_STRIDE;
            nodes.push(ParserNode {
                op: bytes[base],
                flags: bytes[base + 1],
                a: read_u16_le(bytes, base + 2)?,
                b: read_u32_le(bytes, base + 4)?,
                c: read_u32_le(bytes, base + 8)?,
            });
        }
        let mut pool = Vec::with_capacity(pool_len);
        for i in 0..pool_len {
            pool.push(read_u32_le(bytes, off_pool + i * 4)?);
        }

        Ok(Self {
            root_rule,
            error_rule,
            rule_count,
            tok_count,
            trivia_flags,
            rule_roots,
            nodes,
            pool,
        })
    }

    #[inline]
    fn is_trivia(&self, kind: u16) -> bool {
        self.trivia_flags
            .get(kind as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }
}

#[derive(Clone, Copy)]
struct TokSnap {
    byte_start: usize,
    dyn_start: usize,
    lex_mode: u16,
    mode_before: usize,
    param_before: u32,
    sp_before: usize,
    span_before: isize,
}

struct PullLexer<'a> {
    table: &'a DfaTable,
    src: &'a str,
    bytes: &'a [u8],
    error_kind: u16,
    tokens: Vec<(u16, u32)>,
    dynamic_texts: Vec<String>,
    snaps: Vec<TokSnap>,
    byte_pos: usize,
    cur_mode: usize,
    cur_param: u32,
    stack: Vec<(usize, u32)>,
    span_start: isize,
}

impl<'a> PullLexer<'a> {
    fn new(table: &'a DfaTable, src: &'a str, init_mode: usize, error_kind: u16) -> Self {
        Self {
            table,
            src,
            bytes: src.as_bytes(),
            error_kind,
            tokens: Vec::new(),
            dynamic_texts: Vec::new(),
            snaps: Vec::new(),
            byte_pos: 0,
            cur_mode: init_mode,
            cur_param: 0,
            stack: Vec::new(),
            span_start: -1,
        }
    }

    fn emit_one(
        &mut self,
        kind: u16,
        is_dyn: bool,
        start: usize,
        end: usize,
        snap: TokSnap,
    ) {
        self.snaps.push(snap);
        self.tokens.push((kind, (end - start) as u32));
        if is_dyn {
            self.dynamic_texts.push(self.src[start..end].to_string());
        }
    }

    fn lex_one(&mut self, override_mode: i32) -> bool {
        while self.byte_pos < self.bytes.len() {
            let pos = self.byte_pos;
            let want_mode = if override_mode >= 0 {
                override_mode as usize
            } else {
                self.cur_mode
            };
            let snap = TokSnap {
                byte_start: pos,
                dyn_start: self.dynamic_texts.len(),
                lex_mode: want_mode as u16,
                mode_before: self.cur_mode,
                param_before: self.cur_param,
                sp_before: self.stack.len(),
                span_before: self.span_start,
            };
            let (rule_id, next_pos) = self.table.step(self.bytes, pos, want_mode);
            if rule_id > 0 && next_pos > pos {
                let act = self.table.rule_actions[(rule_id - 1) as usize];
                let flags = act.flags;
                match act.op {
                    OP_STAY | OP_SWITCH | OP_PUSH | OP_POP | OP_INC_PARAM => {
                        match act.op {
                            OP_SWITCH => {
                                self.cur_mode = act.arg_mode as usize;
                                self.cur_param = 0;
                            }
                            OP_PUSH => {
                                if self.stack.len() < 256 {
                                    self.stack.push((self.cur_mode, self.cur_param));
                                }
                                self.cur_mode = act.arg_mode as usize;
                                self.cur_param = 0;
                            }
                            OP_POP => {
                                if let Some((pm, pp)) = self.stack.pop() {
                                    self.cur_mode = pm;
                                    self.cur_param = pp;
                                }
                            }
                            OP_INC_PARAM => self.cur_param = self.cur_param.saturating_add(1),
                            _ => {}
                        }
                        self.byte_pos = next_pos;
                        if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                            if self.span_start < 0 {
                                self.span_start = pos as isize;
                            }
                        } else {
                            let s = if self.span_start >= 0 {
                                self.span_start as usize
                            } else {
                                pos
                            };
                            self.span_start = -1;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                self.emit_one(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                    snap,
                                );
                                return true;
                            }
                        }
                    }
                    OP_DEC_OR_POP => {
                        self.byte_pos = next_pos;
                        if self.cur_param > 0 {
                            self.cur_param -= 1;
                            if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                                if self.span_start < 0 {
                                    self.span_start = pos as isize;
                                }
                            } else {
                                let s = if self.span_start >= 0 {
                                    self.span_start as usize
                                } else {
                                    pos
                                };
                                self.span_start = -1;
                                if (flags & RULE_FLAG_SKIP) == 0 {
                                    self.emit_one(
                                        act.alt_kind_id,
                                        (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                        s,
                                        next_pos,
                                        snap,
                                    );
                                    return true;
                                }
                            }
                        } else {
                            if let Some((pm, pp)) = self.stack.pop() {
                                self.cur_mode = pm;
                                self.cur_param = pp;
                            }
                            let s = if self.span_start >= 0 {
                                self.span_start as usize
                            } else {
                                pos
                            };
                            self.span_start = -1;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                self.emit_one(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                    snap,
                                );
                                return true;
                            }
                        }
                    }
                    OP_PUSH_WITH_LEN => {
                        let flushed = if self.span_start >= 0 && (self.span_start as usize) < pos {
                            let ss = self.span_start as usize;
                            self.span_start = -1;
                            self.emit_one(
                                act.alt_kind_id,
                                (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                ss,
                                pos,
                                snap,
                            );
                            true
                        } else {
                            false
                        };
                        let cap = (next_pos - pos).saturating_sub(act.arg_param as usize) as u32;
                        if self.stack.len() < 256 {
                            self.stack.push((self.cur_mode, self.cur_param));
                        }
                        self.cur_mode = act.arg_mode as usize;
                        self.cur_param = cap;
                        self.byte_pos = next_pos;
                        if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                            self.span_start = pos as isize;
                        } else if (flags & RULE_FLAG_SKIP) == 0 {
                            let snap2 = TokSnap {
                                dyn_start: self.dynamic_texts.len(),
                                ..snap
                            };
                            self.emit_one(
                                act.kind_id,
                                (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                pos,
                                next_pos,
                                snap2,
                            );
                            return true;
                        }
                        if flushed {
                            return true;
                        }
                    }
                    OP_POP_IF_LEN_GE => {
                        let cand = (next_pos - pos).saturating_sub(act.arg_param as usize) as u32;
                        if cand >= self.cur_param {
                            let flushed =
                                if self.span_start >= 0 && (self.span_start as usize) < pos {
                                    let ss = self.span_start as usize;
                                    self.span_start = -1;
                                    self.emit_one(
                                        act.alt_kind_id,
                                        (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                        ss,
                                        pos,
                                        snap,
                                    );
                                    true
                                } else {
                                    false
                                };
                            let emit_end =
                                (pos + act.arg_param as usize + self.cur_param as usize)
                                    .min(next_pos);
                            if let Some((pm, pp)) = self.stack.pop() {
                                self.cur_mode = pm;
                                self.cur_param = pp;
                            }
                            self.byte_pos = emit_end;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                let snap2 = TokSnap {
                                    dyn_start: self.dynamic_texts.len(),
                                    ..snap
                                };
                                self.emit_one(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    pos,
                                    emit_end,
                                    snap2,
                                );
                                return true;
                            }
                            if flushed {
                                return true;
                            }
                        } else {
                            if self.span_start < 0 {
                                self.span_start = pos as isize;
                            }
                            self.byte_pos = next_pos;
                        }
                    }
                    OP_POP_REPLAY => {
                        if let Some((pm, pp)) = self.stack.pop() {
                            self.cur_mode = pm;
                            self.cur_param = pp;
                            if self.span_start >= 0 && (self.span_start as usize) < pos {
                                let ss = self.span_start as usize;
                                self.span_start = -1;
                                self.emit_one(
                                    act.alt_kind_id,
                                    (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                    ss,
                                    pos,
                                    snap,
                                );
                                return true;
                            }
                        } else {
                            let s = if self.span_start >= 0 {
                                self.span_start as usize
                            } else {
                                pos
                            };
                            self.span_start = -1;
                            self.byte_pos = next_pos;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                self.emit_one(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                    snap,
                                );
                                return true;
                            }
                        }
                    }
                    _ => self.byte_pos = next_pos,
                }
            } else {
                if self.span_start >= 0 && (self.span_start as usize) < pos {
                    let ss = self.span_start as usize;
                    self.span_start = -1;
                    self.emit_one(self.error_kind, true, ss, pos, snap);
                    return true;
                }
                let b = self.bytes[pos];
                let raw_step = if b < 0x80 {
                    1
                } else if b < 0xE0 {
                    2
                } else if b < 0xF0 {
                    3
                } else {
                    4
                };
                let step = raw_step.min(self.bytes.len() - pos);
                self.byte_pos = pos + step;
                self.emit_one(self.error_kind, true, pos, pos + step, snap);
                return true;
            }
        }
        if self.span_start >= 0 && (self.span_start as usize) < self.bytes.len() {
            let ss = self.span_start as usize;
            let end = self.bytes.len();
            self.span_start = -1;
            let snap = TokSnap {
                byte_start: ss,
                dyn_start: self.dynamic_texts.len(),
                lex_mode: self.cur_mode as u16,
                mode_before: self.cur_mode,
                param_before: self.cur_param,
                sp_before: self.stack.len(),
                span_before: -1,
            };
            self.emit_one(self.error_kind, true, ss, end, snap);
            return true;
        }
        false
    }

    fn ensure(&mut self, idx: usize, override_mode: i32) -> bool {
        if idx < self.tokens.len() {
            let want = if override_mode >= 0 {
                override_mode as u16
            } else {
                self.snaps[idx].mode_before as u16
            };
            if self.snaps[idx].lex_mode == want {
                return true;
            }
            // Rewind to `idx` so it is re-lexed under the requested `WithMode` override.
            let snap = self.snaps[idx];
            self.tokens.truncate(idx);
            self.snaps.truncate(idx);
            self.dynamic_texts.truncate(snap.dyn_start);
            self.byte_pos = snap.byte_start;
            self.cur_mode = snap.mode_before;
            self.cur_param = snap.param_before;
            self.stack.truncate(snap.sp_before);
            self.span_start = snap.span_before;
        }
        while self.tokens.len() <= idx {
            if !self.lex_one(override_mode) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
struct RawEvent {
    kind: u8,
    payload: u32,
    fwd_parent: i32,
}

#[derive(Clone, Copy)]
struct Cp {
    tok_pos: usize,
    ev_len: usize,
    err_len: usize,
    committed: bool,
    extra: usize,
}

#[derive(Clone, Copy)]
enum Frame {
    Enter {
        node_id: u32,
    },
    CloseNode {
        cp_idx: usize,
    },
    Seq {
        pool_off: usize,
        next_idx: usize,
        count: usize,
        cp_idx: usize,
    },
    Choice {
        pool_off: usize,
        next_idx: usize,
        count: usize,
        cp_idx: usize,
    },
    Opt {
        cp_idx: usize,
    },
    Many {
        child_node: u32,
        cp_idx: usize,
        guard_tok: i32,
    },
    SepBy {
        elem_node: u32,
        sep_tok: u16,
        allow_trailing: bool,
        phase: u8,
        cp_idx: usize,
    },
    DelimClose {
        close_tok: u16,
    },
    PrattAfterPre {
        node_id: u32,
        min_bp: u32,
        pre_rule: u32,
        cp_idx: usize,
    },
    PrattAfterLhs {
        node_id: u32,
        min_bp: u32,
        cp_idx: usize,
    },
    PrattPostTry {
        node_id: u32,
        min_bp: u32,
        post_idx: usize,
        pf_rule: u32,
        pf_cp_idx: usize,
        cp_idx: usize,
    },
    PrattAfterInfix {
        node_id: u32,
        min_bp: u32,
        inf_rule: u32,
        cp_idx: usize,
    },
    Recover {
        sync_off: usize,
        sync_len: usize,
    },
    RestoreMode {
        prev_mode: i32,
    },
    Required {
        cp_idx: usize,
    },
    ManyUntil {
        child_node: u32,
        stop_off: usize,
        stop_len: usize,
        cp_idx: usize,
    },
    Try {
        cp_idx: usize,
    },
    Peek {
        cp_idx: usize,
    },
    CloseField {
        cp_idx: usize,
    },
}

fn start_at(raw_events: &mut Vec<RawEvent>, cp: usize, rule_id: u32) -> usize {
    match raw_events[cp].kind {
        EV_TOMBSTONE => {
            raw_events[cp] = RawEvent {
                kind: EV_START,
                payload: rule_id,
                fwd_parent: -1,
            };
            cp
        }
        EV_START => {
            let parent_idx = raw_events.len();
            raw_events.push(RawEvent {
                kind: EV_START,
                payload: rule_id,
                fwd_parent: -1,
            });
            raw_events[cp].fwd_parent = parent_idx as i32;
            parent_idx
        }
        other => unreachable!("start_at on event kind {other}"),
    }
}

fn resolve_events(raw_events: &[RawEvent]) -> Vec<(u8, u32)> {
    let mut out = Vec::with_capacity(raw_events.len());
    let mut chain = Vec::new();
    for (i, ev) in raw_events.iter().enumerate() {
        match ev.kind {
            EV_START => {
                // Events that were linked as `fwd_parent` of an earlier Start are emitted there.
                if ev.payload == u32::MAX {
                    continue;
                }
                chain.clear();
                let mut cur = i as i32;
                while cur >= 0 {
                    let e = raw_events[cur as usize];
                    chain.push(e.payload);
                    cur = e.fwd_parent;
                }
                for &rid in chain.iter().rev() {
                    out.push((EV_START, rid));
                }
            }
            EV_FINISH => out.push((EV_FINISH, 0)),
            EV_TOKEN => out.push((EV_TOKEN, ev.payload)),
            EV_TOMBSTONE => {}
            _ => {}
        }
    }
    out
}

pub fn parse_source(
    lexer_table: &DfaTable,
    parser: &ParserTable,
    src: &str,
    init_mode: usize,
    error_kind: u16,
) -> ParseRunOutput {
    let mut lex = PullLexer::new(lexer_table, src, init_mode, error_kind);
    let mut raw_events: Vec<RawEvent> = Vec::new();
    let mut errors: Vec<(u32, i32, i32)> = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut cps: Vec<Cp> = Vec::new();

    let mut tok_pos: usize = 0;
    let mut override_mode: i32 = -1;
    let mut res_ok = false;
    let mut res_committed = false;
    let mut peek_tok_pos: usize = usize::MAX;
    let mut peek_ov_mode: i32 = -2;
    let mut peek_kind: i32 = -1;
    let mut peek_nt_idx: usize = 0;

    // Helper closures implemented as inline macros/blocks for zero borrow fights.
    macro_rules! peek_non_trivia {
        () => {{
            if tok_pos == peek_tok_pos && override_mode == peek_ov_mode {
                (peek_nt_idx, peek_kind)
            } else {
                let mut idx = tok_pos;
                let mut found = -1i32;
                while lex.ensure(idx, override_mode) {
                    let k = lex.tokens[idx].0;
                    if parser.is_trivia(k) {
                        idx += 1;
                    } else {
                        found = k as i32;
                        break;
                    }
                }
                peek_tok_pos = tok_pos;
                peek_ov_mode = override_mode;
                peek_kind = found;
                peek_nt_idx = idx;
                (idx, found)
            }
        }};
    }

    macro_rules! consume_peeked {
        () => {{
            while tok_pos <= peek_nt_idx {
                raw_events.push(RawEvent {
                    kind: EV_TOKEN,
                    payload: tok_pos as u32,
                    fwd_parent: -1,
                });
                tok_pos += 1;
            }
            peek_tok_pos = usize::MAX;
        }};
    }

    macro_rules! flush_trivia {
        () => {{
            while lex.ensure(tok_pos, override_mode) {
                let k = lex.tokens[tok_pos].0;
                if parser.is_trivia(k) {
                    raw_events.push(RawEvent {
                        kind: EV_TOKEN,
                        payload: tok_pos as u32,
                        fwd_parent: -1,
                    });
                    tok_pos += 1;
                } else {
                    break;
                }
            }
            peek_tok_pos = usize::MAX;
        }};
    }

    macro_rules! try_consume {
        ($expected:expr) => {{
            let (_idx, pk) = peek_non_trivia!();
            if pk == ($expected as i32) {
                consume_peeked!();
                true
            } else {
                false
            }
        }};
    }

    macro_rules! pratt_continue {
        ($node_id:expr, $min_bp:expr, $cp_idx:expr, $start_post_idx:expr) => {{
            let node = parser.nodes[$node_id as usize];
            let desc = node.c as usize;
            let inf_off = parser.pool[desc + 2] as usize;
            let inf_len = parser.pool[desc + 3] as usize;
            let post_off = parser.pool[desc + 4] as usize;
            let post_len = parser.pool[desc + 5] as usize;
            let has_lut = (node.flags & 1) != 0;
            let start_post: usize = $start_post_idx;
            let (_idx, pk) = peek_non_trivia!();

            let mut launched_post = false;
            if post_len > 0 {
                let (scan_start, scan_end) = if has_lut {
                    if pk < 0 || (pk as usize) >= parser.tok_count {
                        if (node.flags & 2) != 0 {
                            (start_post, post_len)
                        } else {
                            (post_len, post_len)
                        }
                    } else {
                        let post_lut_off = parser.pool[desc + 8] as usize;
                        let pv = parser.pool[post_lut_off + pk as usize];
                        if pv == 0 {
                            (post_len, post_len)
                        } else if (pv & 0x8000_0000) == 0 {
                            let pi = (pv - 1) as usize;
                            if pi >= start_post {
                                (pi, pi + 1)
                            } else {
                                (post_len, post_len)
                            }
                        } else {
                            let first_pi = (pv & 0x7FFF_FFFF) as usize;
                            (start_post.max(first_pi), post_len)
                        }
                    }
                } else {
                    (start_post, post_len)
                };
                for pi in scan_start..scan_end {
                    let base = post_off + pi * 3;
                    let bp = parser.pool[base];
                    if bp >= $min_bp {
                        let pat_node = parser.pool[base + 1];
                        let pf_rule = parser.pool[base + 2];
                        let pf_cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: tok_pos,
                        });
                        frames.push(Frame::PrattPostTry {
                            node_id: $node_id,
                            min_bp: $min_bp,
                            post_idx: pi,
                            pf_rule,
                            pf_cp_idx,
                            cp_idx: $cp_idx,
                        });
                        frames.push(Frame::Enter { node_id: pat_node });
                        launched_post = true;
                        break;
                    }
                }
            }
            if !launched_post {
                let mut matched_inf: Option<(u32, u32, u32)> = None;
                if pk >= 0 && inf_len > 0 {
                    if has_lut && (pk as usize) < parser.tok_count {
                        let inf_lut_off = parser.pool[desc + 7] as usize;
                        let iv = parser.pool[inf_lut_off + pk as usize];
                        if iv != 0 && (iv & 0x8000_0000) == 0 {
                            let ii = (iv - 1) as usize;
                            let base = inf_off + ii * 4;
                            let bp = parser.pool[base];
                            if bp >= $min_bp {
                                matched_inf =
                                    Some((bp, parser.pool[base + 1], parser.pool[base + 3]));
                            }
                        } else if (iv & 0x8000_0000) != 0 {
                            for ii in 0..inf_len {
                                let base = inf_off + ii * 4;
                                let bp = parser.pool[base];
                                if bp >= $min_bp && parser.pool[base + 2] as i32 == pk {
                                    matched_inf =
                                        Some((bp, parser.pool[base + 1], parser.pool[base + 3]));
                                    break;
                                }
                            }
                        }
                    } else {
                        for ii in 0..inf_len {
                            let base = inf_off + ii * 4;
                            let bp = parser.pool[base];
                            if bp >= $min_bp && parser.pool[base + 2] as i32 == pk {
                                matched_inf =
                                    Some((bp, parser.pool[base + 1], parser.pool[base + 3]));
                                break;
                            }
                        }
                    }
                }
                if let Some((bp, right_assoc, inf_rule)) = matched_inf {
                    consume_peeked!();
                    let next_bp = if right_assoc != 0 { bp } else { bp + 1 };
                    frames.push(Frame::PrattAfterInfix {
                        node_id: $node_id,
                        min_bp: $min_bp,
                        inf_rule,
                        cp_idx: $cp_idx,
                    });
                    // Wait: avoid recursive macro expansion by encoding PrattEnter via stack or inner call
                    frames.push(Frame::Enter {
                        node_id: $node_id | (next_bp << 20),
                    });
                } else {
                    let cp = cps[$cp_idx];
                    cps.truncate($cp_idx);
                    res_ok = true;
                    res_committed = cp.committed;
                }
            }
        }};
    }

    // Track `fwd_parent` targets cleanly in a separate pass:
    // Use `is_fwd_target` when resolving so `resolve_events` never emits a parent twice!
    let root_node = parser.rule_roots[parser.root_rule as usize];
    {
        let cp_idx = cps.len();
        cps.push(Cp {
            tok_pos,
            ev_len: raw_events.len(),
            err_len: errors.len(),
            committed: false,
            extra: 0,
        });
        raw_events.push(RawEvent {
            kind: EV_START,
            payload: parser.root_rule,
            fwd_parent: -1,
        });
        frames.push(Frame::CloseNode { cp_idx });
        frames.push(Frame::Enter { node_id: root_node });
    }

    while let Some(frame) = frames.pop() {
        match frame {
            Frame::Enter { node_id: encoded } => {
                let min_bp = encoded >> 20;
                let node_id = encoded & 0xF_FFFF;
                let node = parser.nodes[node_id as usize];
                match node.op {
                    POP_TOK => {
                        if try_consume!(node.a) {
                            res_ok = true;
                            res_committed = true;
                        } else {
                            res_ok = false;
                            res_committed = false;
                        }
                    }
                    POP_EXPECT => {
                        if !try_consume!(node.a) {
                            let (_idx, pk) = peek_non_trivia!();
                            errors.push((tok_pos as u32, node.a as i32, pk));
                        }
                        res_ok = true;
                        res_committed = true;
                    }
                    POP_REF => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        raw_events.push(RawEvent {
                            kind: EV_START,
                            payload: node.a as u32,
                            fwd_parent: -1,
                        });
                        let child_node = parser.rule_roots[node.a as usize];
                        frames.push(Frame::CloseNode { cp_idx });
                        frames.push(Frame::Enter { node_id: child_node });
                    }
                    POP_NODE => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        raw_events.push(RawEvent {
                            kind: EV_START,
                            payload: node.a as u32,
                            fwd_parent: -1,
                        });
                        frames.push(Frame::CloseNode { cp_idx });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_SEQ => {
                        let count = node.c as usize;
                        if count == 0 {
                            res_ok = true;
                            res_committed = false;
                        } else {
                            let pool_off = node.b as usize;
                            let cp_idx = cps.len();
                            cps.push(Cp {
                                tok_pos,
                                ev_len: raw_events.len(),
                                err_len: errors.len(),
                                committed: false,
                                extra: 0,
                            });
                            frames.push(Frame::Seq {
                                pool_off,
                                next_idx: 1,
                                count,
                                cp_idx,
                            });
                            frames.push(Frame::Enter {
                                node_id: parser.pool[pool_off],
                            });
                        }
                    }
                    POP_CHOICE => {
                        let count = node.c as usize;
                        if count == 0 {
                            res_ok = false;
                            res_committed = false;
                        } else {
                            let pool_off = node.b as usize;
                            if (node.flags & 1) != 0 {
                                let (_idx, pk) = peek_non_trivia!();
                                if pk < 0 || (pk as usize) >= parser.tok_count {
                                    if (node.flags & 2) != 0 {
                                        let first_bi = node.a as usize;
                                        let cp_idx = cps.len();
                                        cps.push(Cp {
                                            tok_pos,
                                            ev_len: raw_events.len(),
                                            err_len: errors.len(),
                                            committed: false,
                                            extra: 0,
                                        });
                                        frames.push(Frame::Choice {
                                            pool_off,
                                            next_idx: first_bi + 1,
                                            count,
                                            cp_idx,
                                        });
                                        frames.push(Frame::Enter {
                                            node_id: parser.pool[pool_off + first_bi],
                                        });
                                    } else {
                                        res_ok = false;
                                        res_committed = false;
                                    }
                                } else {
                                    let dv = parser.pool[pool_off + count + pk as usize];
                                    if dv == 0 {
                                        res_ok = false;
                                        res_committed = false;
                                    } else if (dv & 0x8000_0000) == 0 {
                                        let bi = (dv - 1) as usize;
                                        frames.push(Frame::Enter {
                                            node_id: parser.pool[pool_off + bi],
                                        });
                                    } else {
                                        let first_bi = (dv & 0x7FFF_FFFF) as usize;
                                        let cp_idx = cps.len();
                                        cps.push(Cp {
                                            tok_pos,
                                            ev_len: raw_events.len(),
                                            err_len: errors.len(),
                                            committed: false,
                                            extra: 0,
                                        });
                                        frames.push(Frame::Choice {
                                            pool_off,
                                            next_idx: first_bi + 1,
                                            count,
                                            cp_idx,
                                        });
                                        frames.push(Frame::Enter {
                                            node_id: parser.pool[pool_off + first_bi],
                                        });
                                    }
                                }
                            } else {
                                let cp_idx = cps.len();
                                cps.push(Cp {
                                    tok_pos,
                                    ev_len: raw_events.len(),
                                    err_len: errors.len(),
                                    committed: false,
                                    extra: 0,
                                });
                                frames.push(Frame::Choice {
                                    pool_off,
                                    next_idx: 1,
                                    count,
                                    cp_idx,
                                });
                                frames.push(Frame::Enter {
                                    node_id: parser.pool[pool_off],
                                });
                            }
                        }
                    }
                    POP_OPT => {
                        if (node.flags & 2) != 0 {
                            let (_idx, pk) = peek_non_trivia!();
                            if pk != node.a as i32 {
                                res_ok = true;
                                res_committed = false;
                            } else {
                                let cp_idx = cps.len();
                                cps.push(Cp {
                                    tok_pos,
                                    ev_len: raw_events.len(),
                                    err_len: errors.len(),
                                    committed: false,
                                    extra: 0,
                                });
                                frames.push(Frame::Opt { cp_idx });
                                frames.push(Frame::Enter { node_id: node.b });
                            }
                        } else {
                            let cp_idx = cps.len();
                            cps.push(Cp {
                                tok_pos,
                                ev_len: raw_events.len(),
                                err_len: errors.len(),
                                committed: false,
                                extra: 0,
                            });
                            frames.push(Frame::Opt { cp_idx });
                            frames.push(Frame::Enter { node_id: node.b });
                        }
                    }
                    POP_MANY => {
                        let guard_tok = if (node.flags & 2) != 0 {
                            node.a as i32
                        } else {
                            -1
                        };
                        if guard_tok >= 0 {
                            let (_idx, pk) = peek_non_trivia!();
                            if pk != guard_tok {
                                res_ok = true;
                                res_committed = false;
                            } else {
                                let cp_idx = cps.len();
                                cps.push(Cp {
                                    tok_pos,
                                    ev_len: raw_events.len(),
                                    err_len: errors.len(),
                                    committed: false,
                                    extra: tok_pos,
                                });
                                frames.push(Frame::Many {
                                    child_node: node.b,
                                    cp_idx,
                                    guard_tok,
                                });
                                frames.push(Frame::Enter { node_id: node.b });
                            }
                        } else {
                            let cp_idx = cps.len();
                            cps.push(Cp {
                                tok_pos,
                                ev_len: raw_events.len(),
                                err_len: errors.len(),
                                committed: false,
                                extra: tok_pos,
                            });
                            frames.push(Frame::Many {
                                child_node: node.b,
                                cp_idx,
                                guard_tok: -1,
                            });
                            frames.push(Frame::Enter { node_id: node.b });
                        }
                    }
                    POP_SEP_BY => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: tok_pos,
                        });
                        frames.push(Frame::SepBy {
                            elem_node: node.b,
                            sep_tok: node.a,
                            allow_trailing: (node.flags & 1) != 0,
                            phase: 0,
                            cp_idx,
                        });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_DELIMITED => {
                        if !try_consume!(node.a) {
                            res_ok = false;
                            res_committed = false;
                        } else {
                            frames.push(Frame::DelimClose {
                                close_tok: node.c as u16,
                            });
                            frames.push(Frame::Enter { node_id: node.b });
                        }
                    }
                    POP_PRATT => {
                        let desc = node.c as usize;
                        let pre_off = parser.pool[desc] as usize;
                        let pre_len = parser.pool[desc + 1] as usize;
                        let placeholder = raw_events.len();
                        raw_events.push(RawEvent {
                            kind: EV_TOMBSTONE,
                            payload: 0,
                            fwd_parent: -1,
                        });
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: placeholder,
                        });
                        let mut matched_pre: Option<(u32, u32)> = None;
                        if pre_len > 0 {
                            let (_idx, pk) = peek_non_trivia!();
                            if pk >= 0 {
                                if (node.flags & 1) != 0 && (pk as usize) < parser.tok_count {
                                    let pre_lut_off = parser.pool[desc + 6] as usize;
                                    let pv = parser.pool[pre_lut_off + pk as usize];
                                    if pv != 0 && (pv & 0x8000_0000) == 0 {
                                        let pi = (pv - 1) as usize;
                                        let base = pre_off + pi * 3;
                                        matched_pre =
                                            Some((parser.pool[base], parser.pool[base + 2]));
                                    } else if (pv & 0x8000_0000) != 0 {
                                        for pi in 0..pre_len {
                                            let base = pre_off + pi * 3;
                                            if parser.pool[base + 1] as i32 == pk {
                                                matched_pre =
                                                    Some((parser.pool[base], parser.pool[base + 2]));
                                                break;
                                            }
                                        }
                                    }
                                } else {
                                    for pi in 0..pre_len {
                                        let base = pre_off + pi * 3;
                                        if parser.pool[base + 1] as i32 == pk {
                                            matched_pre =
                                                Some((parser.pool[base], parser.pool[base + 2]));
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if let Some((bp, pre_rule)) = matched_pre {
                            consume_peeked!();
                            frames.push(Frame::PrattAfterPre {
                                node_id,
                                min_bp,
                                pre_rule,
                                cp_idx,
                            });
                            frames.push(Frame::Enter {
                                node_id: node_id | (bp << 20),
                            });
                        } else {
                            frames.push(Frame::PrattAfterLhs {
                                node_id,
                                min_bp,
                                cp_idx,
                            });
                            frames.push(Frame::Enter { node_id: node.b });
                        }
                    }
                    POP_RECOVER_UNTIL => {
                        frames.push(Frame::Recover {
                            sync_off: node.c as usize,
                            sync_len: node.a as usize,
                        });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_WITH_MODE => {
                        frames.push(Frame::RestoreMode {
                            prev_mode: override_mode,
                        });
                        override_mode = node.a as i32;
                        peek_tok_pos = usize::MAX;
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_REQUIRED => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        frames.push(Frame::Required { cp_idx });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_MANY_UNTIL => {
                        let stop_off = node.c as usize;
                        let stop_len = node.a as usize;
                        let (_idx, pk) = peek_non_trivia!();
                        let at_stop = pk < 0
                            || (0..stop_len)
                                .any(|si| parser.pool[stop_off + si] as i32 == pk);
                        if at_stop {
                            res_ok = true;
                            res_committed = false;
                        } else {
                            let cp_idx = cps.len();
                            cps.push(Cp {
                                tok_pos,
                                ev_len: raw_events.len(),
                                err_len: errors.len(),
                                committed: false,
                                extra: tok_pos,
                            });
                            frames.push(Frame::ManyUntil {
                                child_node: node.b,
                                stop_off,
                                stop_len,
                                cp_idx,
                            });
                            frames.push(Frame::Enter { node_id: node.b });
                        }
                    }
                    POP_TRY => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        frames.push(Frame::Try { cp_idx });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_PEEK => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        frames.push(Frame::Peek { cp_idx });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    POP_FIELD => {
                        let cp_idx = cps.len();
                        cps.push(Cp {
                            tok_pos,
                            ev_len: raw_events.len(),
                            err_len: errors.len(),
                            committed: false,
                            extra: 0,
                        });
                        raw_events.push(RawEvent {
                            kind: EV_FIELD_ENTER,
                            payload: node.a as u32,
                            fwd_parent: -1,
                        });
                        frames.push(Frame::CloseField { cp_idx });
                        frames.push(Frame::Enter { node_id: node.b });
                    }
                    _ => {
                        res_ok = false;
                        res_committed = false;
                    }
                }
            }
            Frame::CloseNode { cp_idx } => {
                let cp = cps[cp_idx];
                cps.truncate(cp_idx);
                if res_ok || res_committed {
                    raw_events.push(RawEvent {
                        kind: EV_FINISH,
                        payload: 0,
                        fwd_parent: -1,
                    });
                } else {
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                }
            }
            Frame::Seq {
                pool_off,
                next_idx,
                count,
                cp_idx,
            } => {
                let new_comm = cps[cp_idx].committed || res_committed;
                if res_ok {
                    if next_idx < count {
                        cps[cp_idx].committed = new_comm;
                        frames.push(Frame::Seq {
                            pool_off,
                            next_idx: next_idx + 1,
                            count,
                            cp_idx,
                        });
                        frames.push(Frame::Enter {
                            node_id: parser.pool[pool_off + next_idx],
                        });
                    } else {
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = new_comm;
                    }
                } else {
                    let cp = cps[cp_idx];
                    if !new_comm {
                        tok_pos = cp.tok_pos;
                        raw_events.truncate(cp.ev_len);
                        errors.truncate(cp.err_len);
                        peek_tok_pos = usize::MAX;
                    }
                    cps.truncate(cp_idx);
                    res_ok = false;
                    res_committed = new_comm;
                }
            }
            Frame::Choice {
                pool_off,
                next_idx,
                count,
                cp_idx,
            } => {
                if res_ok || res_committed {
                    cps.truncate(cp_idx);
                } else {
                    let cp = cps[cp_idx];
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                    if next_idx < count {
                        frames.push(Frame::Choice {
                            pool_off,
                            next_idx: next_idx + 1,
                            count,
                            cp_idx,
                        });
                        frames.push(Frame::Enter {
                            node_id: parser.pool[pool_off + next_idx],
                        });
                    } else {
                        cps.truncate(cp_idx);
                        res_ok = false;
                        res_committed = false;
                    }
                }
            }
            Frame::Opt { cp_idx } => {
                let cp = cps[cp_idx];
                if !res_ok && !res_committed {
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                    res_ok = true;
                    res_committed = false;
                }
                cps.truncate(cp_idx);
            }
            Frame::Many {
                child_node,
                cp_idx,
                guard_tok,
            } => {
                if res_ok && tok_pos > cps[cp_idx].extra {
                    let stop = if guard_tok >= 0 {
                        let (_idx, pk) = peek_non_trivia!();
                        pk != guard_tok
                    } else {
                        false
                    };
                    if stop {
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = true;
                    } else {
                        cps[cp_idx].committed = true;
                        cps[cp_idx].extra = tok_pos;
                        cps[cp_idx].tok_pos = tok_pos;
                        cps[cp_idx].ev_len = raw_events.len();
                        cps[cp_idx].err_len = errors.len();
                        frames.push(Frame::Many {
                            child_node,
                            cp_idx,
                            guard_tok,
                        });
                        frames.push(Frame::Enter {
                            node_id: child_node,
                        });
                    }
                } else if !res_ok && res_committed {
                    cps.truncate(cp_idx);
                } else {
                    let cp = cps[cp_idx];
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                    cps.truncate(cp_idx);
                    res_ok = true;
                    res_committed = cp.committed;
                }
            }
            Frame::SepBy {
                elem_node,
                sep_tok,
                allow_trailing,
                phase,
                cp_idx,
            } => {
                if phase == 0 {
                    if res_ok && tok_pos > cps[cp_idx].extra {
                        cps[cp_idx].committed = true;
                        if try_consume!(sep_tok) {
                            cps[cp_idx].extra = tok_pos;
                            frames.push(Frame::SepBy {
                                elem_node,
                                sep_tok,
                                allow_trailing,
                                phase: 1,
                                cp_idx,
                            });
                            frames.push(Frame::Enter { node_id: elem_node });
                        } else {
                            cps.truncate(cp_idx);
                            res_ok = true;
                            res_committed = true;
                        }
                    } else if res_committed {
                        cps.truncate(cp_idx);
                    } else {
                        let cp = cps[cp_idx];
                        tok_pos = cp.tok_pos;
                        raw_events.truncate(cp.ev_len);
                        errors.truncate(cp.err_len);
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = false;
                    }
                } else if res_ok && tok_pos > cps[cp_idx].extra {
                    if try_consume!(sep_tok) {
                        cps[cp_idx].extra = tok_pos;
                        frames.push(Frame::SepBy {
                            elem_node,
                            sep_tok,
                            allow_trailing,
                            phase: 1,
                            cp_idx,
                        });
                        frames.push(Frame::Enter { node_id: elem_node });
                    } else {
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = true;
                    }
                } else if res_committed {
                    cps.truncate(cp_idx);
                    res_ok = false;
                    res_committed = true;
                } else {
                    if !allow_trailing {
                        let (_idx, pk) = peek_non_trivia!();
                        errors.push((tok_pos as u32, -2, pk));
                    }
                    cps.truncate(cp_idx);
                    res_ok = true;
                    res_committed = true;
                }
            }
            Frame::DelimClose { close_tok } => {
                if !try_consume!(close_tok) {
                    let (_idx, pk) = peek_non_trivia!();
                    errors.push((tok_pos as u32, close_tok as i32, pk));
                }
                res_ok = true;
                res_committed = true;
            }
            Frame::PrattAfterPre {
                node_id,
                min_bp,
                pre_rule,
                cp_idx,
            } => {
                if !res_ok {
                    let (_idx, pk) = peek_non_trivia!();
                    errors.push((tok_pos as u32, -3, pk));
                }
                let lhs_cp = cps[cp_idx].extra;
                cps[cp_idx].extra = start_at(&mut raw_events, lhs_cp, pre_rule);
                raw_events.push(RawEvent {
                    kind: EV_FINISH,
                    payload: 0,
                    fwd_parent: -1,
                });
                cps[cp_idx].committed = true;
                pratt_continue!(node_id, min_bp, cp_idx, 0);
            }
            Frame::PrattAfterLhs {
                node_id,
                min_bp,
                cp_idx,
            } => {
                if !res_ok {
                    if !res_committed {
                        let cp = cps[cp_idx];
                        tok_pos = cp.tok_pos;
                        raw_events.truncate(cp.ev_len);
                        errors.truncate(cp.err_len);
                        peek_tok_pos = usize::MAX;
                    }
                    cps.truncate(cp_idx);
                } else {
                    cps[cp_idx].committed = res_committed;
                    pratt_continue!(node_id, min_bp, cp_idx, 0);
                }
            }
            Frame::PrattPostTry {
                node_id,
                min_bp,
                post_idx,
                pf_rule,
                pf_cp_idx,
                cp_idx,
            } => {
                let pf_cp = cps[pf_cp_idx];
                if (res_ok && tok_pos > pf_cp.extra) || (!res_ok && res_committed) {
                    cps.truncate(pf_cp_idx);
                    let lhs_cp = cps[cp_idx].extra;
                    cps[cp_idx].extra = start_at(&mut raw_events, lhs_cp, pf_rule);
                    raw_events.push(RawEvent {
                        kind: EV_FINISH,
                        payload: 0,
                        fwd_parent: -1,
                    });
                    cps[cp_idx].committed = true;
                    pratt_continue!(node_id, min_bp, cp_idx, 0);
                } else {
                    tok_pos = pf_cp.tok_pos;
                    raw_events.truncate(pf_cp.ev_len);
                    errors.truncate(pf_cp.err_len);
                    peek_tok_pos = usize::MAX;
                    cps.truncate(pf_cp_idx);
                    pratt_continue!(node_id, min_bp, cp_idx, post_idx + 1);
                }
            }
            Frame::PrattAfterInfix {
                node_id,
                min_bp,
                inf_rule,
                cp_idx,
            } => {
                if !res_ok {
                    let (_idx, pk) = peek_non_trivia!();
                    errors.push((tok_pos as u32, -3, pk));
                }
                let lhs_cp = cps[cp_idx].extra;
                cps[cp_idx].extra = start_at(&mut raw_events, lhs_cp, inf_rule);
                raw_events.push(RawEvent {
                    kind: EV_FINISH,
                    payload: 0,
                    fwd_parent: -1,
                });
                cps[cp_idx].committed = true;
                pratt_continue!(node_id, min_bp, cp_idx, 0);
            }
            Frame::Recover { sync_off, sync_len } => {
                if !res_ok && !res_committed {
                    continue;
                }
                let (_idx, pk) = peek_non_trivia!();
                let mut at_sync = pk < 0;
                if !at_sync {
                    for si in 0..sync_len {
                        if parser.pool[sync_off + si] as i32 == pk {
                            at_sync = true;
                            break;
                        }
                    }
                }
                if res_ok && at_sync {
                    continue;
                }
                let err_ev_cp = raw_events.len();
                let err_pos = tok_pos;
                let mut skipped_any = false;
                while lex.ensure(tok_pos, override_mode) {
                    let (_, cur_pk) = peek_non_trivia!();
                    let mut hit_sync = cur_pk < 0;
                    if !hit_sync {
                        for si in 0..sync_len {
                            if parser.pool[sync_off + si] as i32 == cur_pk {
                                hit_sync = true;
                                break;
                            }
                        }
                    }
                    if hit_sync {
                        break;
                    }
                    if !skipped_any {
                        raw_events.push(RawEvent {
                            kind: EV_START,
                            payload: parser.error_rule,
                            fwd_parent: -1,
                        });
                        skipped_any = true;
                    }
                    flush_trivia!();
                    if lex.ensure(tok_pos, override_mode) {
                        raw_events.push(RawEvent {
                            kind: EV_TOKEN,
                            payload: tok_pos as u32,
                            fwd_parent: -1,
                        });
                        tok_pos += 1;
                        peek_tok_pos = usize::MAX;
                    }
                }
                if skipped_any {
                    raw_events.push(RawEvent {
                        kind: EV_FINISH,
                        payload: 0,
                        fwd_parent: -1,
                    });
                    errors.push((err_pos as u32, -2, pk));
                    res_ok = true;
                    res_committed = true;
                } else {
                    let _ = err_ev_cp;
                }
            }
            Frame::RestoreMode { prev_mode } => {
                override_mode = prev_mode;
                peek_tok_pos = usize::MAX;
            }
            Frame::Required { cp_idx } => {
                if !res_ok && !res_committed {
                    let cp = cps[cp_idx];
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                    let (_idx, pk) = peek_non_trivia!();
                    errors.push((tok_pos as u32, -3, pk));
                }
                cps.truncate(cp_idx);
                res_ok = true;
                res_committed = true;
            }
            Frame::ManyUntil {
                child_node,
                stop_off,
                stop_len,
                cp_idx,
            } => {
                if tok_pos > cps[cp_idx].extra {
                    cps[cp_idx].committed = true;
                    cps[cp_idx].extra = tok_pos;
                    cps[cp_idx].tok_pos = tok_pos;
                    cps[cp_idx].ev_len = raw_events.len();
                    cps[cp_idx].err_len = errors.len();
                    let (_idx, pk) = peek_non_trivia!();
                    let at_stop = pk < 0
                        || (0..stop_len).any(|si| parser.pool[stop_off + si] as i32 == pk);
                    if at_stop {
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = true;
                    } else {
                        frames.push(Frame::ManyUntil {
                            child_node,
                            stop_off,
                            stop_len,
                            cp_idx,
                        });
                        frames.push(Frame::Enter {
                            node_id: child_node,
                        });
                    }
                } else {
                    if !res_ok && !res_committed {
                        let cp = cps[cp_idx];
                        tok_pos = cp.tok_pos;
                        raw_events.truncate(cp.ev_len);
                        errors.truncate(cp.err_len);
                        peek_tok_pos = usize::MAX;
                    }
                    let (_idx, pk) = peek_non_trivia!();
                    let at_stop = pk < 0
                        || (0..stop_len).any(|si| parser.pool[stop_off + si] as i32 == pk);
                    if at_stop {
                        let comm = cps[cp_idx].committed || res_committed;
                        cps.truncate(cp_idx);
                        res_ok = true;
                        res_committed = comm;
                    } else {
                        if errors.len() == cps[cp_idx].err_len {
                            errors.push((tok_pos as u32, -2, pk));
                        }
                        flush_trivia!();
                        if lex.ensure(tok_pos, override_mode) {
                            raw_events.push(RawEvent {
                                kind: EV_START,
                                payload: parser.error_rule,
                                fwd_parent: -1,
                            });
                            raw_events.push(RawEvent {
                                kind: EV_TOKEN,
                                payload: tok_pos as u32,
                                fwd_parent: -1,
                            });
                            raw_events.push(RawEvent {
                                kind: EV_FINISH,
                                payload: 0,
                                fwd_parent: -1,
                            });
                            tok_pos += 1;
                            peek_tok_pos = usize::MAX;
                        }
                        cps[cp_idx].committed = true;
                        cps[cp_idx].extra = tok_pos;
                        cps[cp_idx].tok_pos = tok_pos;
                        cps[cp_idx].ev_len = raw_events.len();
                        cps[cp_idx].err_len = errors.len();
                        let (_idx, pk2) = peek_non_trivia!();
                        let at_stop2 = pk2 < 0
                            || (0..stop_len)
                                .any(|si| parser.pool[stop_off + si] as i32 == pk2);
                        if at_stop2 {
                            cps.truncate(cp_idx);
                            res_ok = true;
                            res_committed = true;
                        } else {
                            frames.push(Frame::ManyUntil {
                                child_node,
                                stop_off,
                                stop_len,
                                cp_idx,
                            });
                            frames.push(Frame::Enter {
                                node_id: child_node,
                            });
                        }
                    }
                }
            }
            Frame::Try { cp_idx } => {
                if !res_ok {
                    let cp = cps[cp_idx];
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                    res_committed = false;
                }
                cps.truncate(cp_idx);
            }
            Frame::Peek { cp_idx } => {
                let cp = cps[cp_idx];
                tok_pos = cp.tok_pos;
                raw_events.truncate(cp.ev_len);
                errors.truncate(cp.err_len);
                peek_tok_pos = usize::MAX;
                cps.truncate(cp_idx);
                res_committed = false;
            }
            Frame::CloseField { cp_idx } => {
                let cp = cps[cp_idx];
                cps.truncate(cp_idx);
                if res_ok || res_committed {
                    raw_events.push(RawEvent {
                        kind: EV_FIELD_EXIT,
                        payload: 0,
                        fwd_parent: -1,
                    });
                } else {
                    tok_pos = cp.tok_pos;
                    raw_events.truncate(cp.ev_len);
                    errors.truncate(cp.err_len);
                    peek_tok_pos = usize::MAX;
                }
            }
        }
    }

    // Flush any remaining tokens (wrapping trailing non-trivia inside ErrorNode before root Finish).
    let (_idx, tail_pk) = peek_non_trivia!();
    let _ = (peek_tok_pos, peek_ov_mode, peek_kind, peek_nt_idx);
    if tail_pk >= 0 {
        // Insert before root's trailing Finish if present.
        let pop_finish = matches!(raw_events.last().map(|e| e.kind), Some(EV_FINISH));
        if pop_finish {
            raw_events.pop();
        }
        errors.push((tok_pos as u32, -2, tail_pk));
        raw_events.push(RawEvent {
            kind: EV_START,
            payload: parser.error_rule,
            fwd_parent: -1,
        });
        while lex.ensure(tok_pos, override_mode) {
            raw_events.push(RawEvent {
                kind: EV_TOKEN,
                payload: tok_pos as u32,
                fwd_parent: -1,
            });
            tok_pos += 1;
        }
        raw_events.push(RawEvent {
            kind: EV_FINISH,
            payload: 0,
            fwd_parent: -1,
        });
        if pop_finish {
            raw_events.push(RawEvent {
                kind: EV_FINISH,
                payload: 0,
                fwd_parent: -1,
            });
        }
    } else if lex.ensure(tok_pos, override_mode) {
        let pop_finish = matches!(raw_events.last().map(|e| e.kind), Some(EV_FINISH));
        if pop_finish {
            raw_events.pop();
        }
        while lex.ensure(tok_pos, override_mode) {
            raw_events.push(RawEvent {
                kind: EV_TOKEN,
                payload: tok_pos as u32,
                fwd_parent: -1,
            });
            tok_pos += 1;
        }
        if pop_finish {
            raw_events.push(RawEvent {
                kind: EV_FINISH,
                payload: 0,
                fwd_parent: -1,
            });
        }
    }

    // Resolve `fwd_parent` chains with `pending_starts` trivia attachment
    // (leading trivia belongs to the enclosing parent rule, matching `telora-cst`).
    let mut is_fwd_target = vec![false; raw_events.len()];
    for ev in &raw_events {
        if ev.kind == EV_START && ev.fwd_parent >= 0 {
            is_fwd_target[ev.fwd_parent as usize] = true;
        }
    }
    let mut events = Vec::with_capacity(raw_events.len());
    let mut chain = Vec::new();
    let mut pending: Vec<(u8, u32)> = Vec::new();
    let mut open_depth: usize = 0;
    for (i, ev) in raw_events.iter().enumerate() {
        match ev.kind {
            EV_START => {
                if is_fwd_target[i] {
                    continue;
                }
                chain.clear();
                let mut cur = i as i32;
                while cur >= 0 {
                    let e = raw_events[cur as usize];
                    chain.push(e.payload);
                    cur = e.fwd_parent;
                }
                for &rid in chain.iter().rev() {
                    if open_depth == 0 && pending.is_empty() {
                        events.push((EV_START, rid));
                        open_depth = 1;
                    } else {
                        pending.push((EV_START, rid));
                    }
                }
            }
            EV_FIELD_ENTER => {
                pending.push((EV_FIELD_ENTER, ev.payload));
            }
            EV_FIELD_EXIT => {
                if !pending.is_empty() {
                    for (pk, pv) in pending.drain(..) {
                        events.push((pk, pv));
                        if pk == EV_START {
                            open_depth += 1;
                        }
                    }
                }
                events.push((EV_FIELD_EXIT, 0));
            }
            EV_FINISH => {
                if !pending.is_empty() {
                    for (pk, pv) in pending.drain(..) {
                        events.push((pk, pv));
                        if pk == EV_START {
                            open_depth += 1;
                        }
                    }
                }
                events.push((EV_FINISH, 0));
                open_depth = open_depth.saturating_sub(1);
            }
            EV_TOKEN => {
                let tidx = ev.payload as usize;
                let is_tr = lex
                    .tokens
                    .get(tidx)
                    .is_some_and(|&(k, _)| parser.is_trivia(k));
                if !is_tr && !pending.is_empty() {
                    for (pk, pv) in pending.drain(..) {
                        events.push((pk, pv));
                        if pk == EV_START {
                            open_depth += 1;
                        }
                    }
                }
                events.push((EV_TOKEN, ev.payload));
            }
            _ => {}
        }
    }
    for (pk, pv) in pending.drain(..) {
        events.push((pk, pv));
    }

    // Silence unused warning on helper (kept for clarity)
    let _ = resolve_events;

    ParseRunOutput {
        events,
        tokens: lex.tokens,
        dynamic_texts: lex.dynamic_texts,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tpx1_header_roundtrip_validation() {
        let mut buf = Vec::new();
        buf.extend_from_slice(TPX1_MAGIC);
        for v in [0u32, 1, 1, 2, 1, 0, 44, 46, 50, 62] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&[1u8, 0u8]); // trivia flags
        buf.extend_from_slice(&0u32.to_le_bytes()); // rule_roots[0] = 0
        buf.extend_from_slice(&[POP_TOK, 0, 1, 0]);
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        let tbl = ParserTable::parse(&buf).expect("valid TPX1");
        assert_eq!(tbl.root_rule, 0);
        assert_eq!(tbl.error_rule, 1);
        assert!(tbl.is_trivia(0));
        assert!(!tbl.is_trivia(1));
    }
}
