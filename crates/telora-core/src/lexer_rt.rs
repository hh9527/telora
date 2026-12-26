//! Zero-`fs` Rust consumer for Telora `"TLX2"` binary stateful DFA jump tables.
//! Zero callbacks, zero host bridge: fixed 8-byte `(mode, param)` stack frames + finite actions.
//! Matches the exact semantics of `telora-wasm-gc/src/emit_lexer.rs` and `telora-js`.

pub const TLX2_MAGIC: &[u8; 4] = b"TLX2";
pub const TLX2_HEADER_LEN: usize = 40;
pub const TLX2_BYTE_CLASS_LEN: usize = 256;
pub const TLX2_OFF_MODE_STARTS: usize = TLX2_HEADER_LEN + TLX2_BYTE_CLASS_LEN; // 296
pub const RULE_ACTION_STRIDE: usize = 8;
pub const TLX2_FLAG_ROW_DEDUP_U16: u32 = 1;

pub const RULE_FLAG_PRIMARY_DYNAMIC: u8 = 1;
pub const RULE_FLAG_ALT_DYNAMIC: u8 = 2;
pub const RULE_FLAG_SKIP: u8 = 4;
pub const RULE_FLAG_KEEP_SPAN: u8 = 8;

pub const OP_STAY: u8 = 0;
pub const OP_SWITCH: u8 = 1;
pub const OP_PUSH: u8 = 2;
pub const OP_POP: u8 = 3;
pub const OP_INC_PARAM: u8 = 4;
pub const OP_DEC_OR_POP: u8 = 5;
pub const OP_PUSH_WITH_LEN: u8 = 6;
pub const OP_POP_IF_LEN_GE: u8 = 7;
pub const OP_POP_REPLAY: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleAction {
    pub kind_id: u16,
    pub alt_kind_id: u16,
    pub flags: u8,
    pub op: u8,
    pub arg_mode: u8,
    pub arg_param: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DfaTable {
    pub mode_count: usize,
    pub num_classes: usize,
    pub num_states: usize,
    pub rule_count: usize,
    pub byte_class: [u8; 256],
    pub mode_starts: Vec<u32>,
    pub trans: Vec<u32>,
    pub accept: Vec<u16>,
    pub rule_actions: Vec<RuleAction>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "TLX2: offset overflow".to_string())?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| format!("TLX2: truncated u16 at {off}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "TLX2: offset overflow".to_string())?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| format!("TLX2: truncated u32 at {off}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

impl DfaTable {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < TLX2_OFF_MODE_STARTS {
            return Err(format!(
                "TLX2: buffer too short ({} < {TLX2_OFF_MODE_STARTS})",
                bytes.len()
            ));
        }
        if &bytes[0..4] != TLX2_MAGIC {
            return Err("TLX2: invalid magic header".into());
        }
        let mode_count = read_u32_le(bytes, 4)? as usize;
        let num_classes = read_u32_le(bytes, 8)? as usize;
        let num_states = read_u32_le(bytes, 12)? as usize;
        let rule_count = read_u32_le(bytes, 16)? as usize;
        let off_mode_starts = read_u32_le(bytes, 20)? as usize;
        let off_trans = read_u32_le(bytes, 24)? as usize;
        let off_accept = read_u32_le(bytes, 28)? as usize;
        let off_rule_actions = read_u32_le(bytes, 32)? as usize;
        let flags_and_rows = read_u32_le(bytes, 36)?;
        let row_dedup = (flags_and_rows & TLX2_FLAG_ROW_DEDUP_U16) != 0;

        if mode_count == 0 {
            return Err("TLX2: mode_count must be >= 1".into());
        }
        if num_classes == 0 || num_classes > 256 {
            return Err(format!("TLX2: num_classes out of range ({num_classes})"));
        }
        if num_states < 2 {
            return Err(format!("TLX2: num_states must be >= 2 ({num_states})"));
        }
        if rule_count == 0 {
            return Err("TLX2: rule_count must be >= 1".into());
        }

        let trans_len = num_states
            .checked_mul(num_classes)
            .ok_or_else(|| "TLX2: trans size overflow".to_string())?;
        let exp_mode_starts = TLX2_OFF_MODE_STARTS;
        let exp_trans = exp_mode_starts
            .checked_add(mode_count.checked_mul(4).ok_or("TLX2: offset overflow")?)
            .ok_or("TLX2: offset overflow")?;
        let (num_unique_rows, trans_byte_len) = if row_dedup {
            if num_states > 65535 {
                return Err(format!(
                    "TLX2: row-dedup u16 requires num_states <= 65535 ({num_states})"
                ));
            }
            let uniq = (flags_and_rows >> 8) as usize;
            if uniq == 0 || uniq > num_states {
                return Err(format!(
                    "TLX2: invalid unique row count ({uniq} for {num_states} states)"
                ));
            }
            let map_bytes = num_states.checked_mul(2).ok_or("TLX2: offset overflow")?;
            let row_bytes = uniq
                .checked_mul(num_classes)
                .and_then(|n| n.checked_mul(2))
                .ok_or("TLX2: offset overflow")?;
            (uniq, map_bytes.checked_add(row_bytes).ok_or("TLX2: offset overflow")?)
        } else {
            (0, trans_len.checked_mul(4).ok_or("TLX2: offset overflow")?)
        };
        let exp_accept = exp_trans
            .checked_add(trans_byte_len)
            .ok_or("TLX2: offset overflow")?;
        let exp_rule_actions = exp_accept
            .checked_add(num_states.checked_mul(2).ok_or("TLX2: offset overflow")?)
            .ok_or("TLX2: offset overflow")?;
        let exp_total = exp_rule_actions
            .checked_add(
                rule_count
                    .checked_mul(RULE_ACTION_STRIDE)
                    .ok_or("TLX2: offset overflow")?,
            )
            .ok_or("TLX2: offset overflow")?;

        if off_mode_starts != exp_mode_starts
            || off_trans != exp_trans
            || off_accept != exp_accept
            || off_rule_actions != exp_rule_actions
        {
            return Err("TLX2: header section offsets do not match dimensions".into());
        }
        if bytes.len() < exp_total {
            return Err(format!(
                "TLX2: buffer too short ({} < {exp_total})",
                bytes.len()
            ));
        }

        let mut byte_class = [0u8; 256];
        byte_class.copy_from_slice(&bytes[TLX2_HEADER_LEN..TLX2_OFF_MODE_STARTS]);
        for (b, &cls) in byte_class.iter().enumerate() {
            if (cls as usize) >= num_classes {
                return Err(format!(
                    "TLX2: byte_class[{b}] = {cls} >= num_classes ({num_classes})"
                ));
            }
        }

        let mut mode_starts = Vec::with_capacity(mode_count);
        for i in 0..mode_count {
            let st = read_u32_le(bytes, off_mode_starts + i * 4)?;
            if (st as usize) >= num_states {
                return Err(format!("TLX2: mode_starts[{i}] = {st} >= {num_states}"));
            }
            mode_starts.push(st);
        }

        let mut trans = Vec::with_capacity(trans_len);
        if row_dedup {
            let off_rows = off_trans + num_states * 2;
            let mut row_map = Vec::with_capacity(num_states);
            for st in 0..num_states {
                let rid = read_u16_le(bytes, off_trans + st * 2)? as usize;
                if rid >= num_unique_rows {
                    return Err(format!(
                        "TLX2: row_map[{st}] = {rid} >= {num_unique_rows}"
                    ));
                }
                row_map.push(rid);
            }
            let uniq_len = num_unique_rows * num_classes;
            let mut unique_rows = Vec::with_capacity(uniq_len);
            for i in 0..uniq_len {
                let ns = read_u16_le(bytes, off_rows + i * 2)? as u32;
                if (ns as usize) >= num_states {
                    return Err(format!("TLX2: unique_rows[{i}] = {ns} >= {num_states}"));
                }
                unique_rows.push(ns);
            }
            for &rid in &row_map {
                let base = rid * num_classes;
                trans.extend_from_slice(&unique_rows[base..base + num_classes]);
            }
        } else {
            for i in 0..trans_len {
                let st = read_u32_le(bytes, off_trans + i * 4)?;
                if (st as usize) >= num_states {
                    return Err(format!("TLX2: trans[{i}] = {st} >= {num_states}"));
                }
                trans.push(st);
            }
        }

        let mut accept = Vec::with_capacity(num_states);
        for i in 0..num_states {
            let rule = read_u16_le(bytes, off_accept + i * 2)?;
            if (rule as usize) > rule_count {
                return Err(format!("TLX2: accept[{i}] = {rule} > {rule_count}"));
            }
            accept.push(rule);
        }

        let mut rule_actions = Vec::with_capacity(rule_count);
        for i in 0..rule_count {
            let base = off_rule_actions + i * RULE_ACTION_STRIDE;
            rule_actions.push(RuleAction {
                kind_id: read_u16_le(bytes, base)?,
                alt_kind_id: read_u16_le(bytes, base + 2)?,
                flags: bytes[base + 4],
                op: bytes[base + 5],
                arg_mode: bytes[base + 6],
                arg_param: bytes[base + 7],
            });
        }

        Ok(Self {
            mode_count,
            num_classes,
            num_states,
            rule_count,
            byte_class,
            mode_starts,
            trans,
            accept,
            rule_actions,
        })
    }

    #[inline]
    pub fn step(&self, bytes: &[u8], pos: usize, mode: usize) -> (u16, usize) {
        if pos >= bytes.len() || mode >= self.mode_count {
            return (0, pos);
        }
        let mut state = self.mode_starts[mode] as usize;
        let mut i = pos;
        let mut last_rule: u16 = 0;
        let mut last_end = pos;
        let nc = self.num_classes;
        while i < bytes.len() {
            let cls = self.byte_class[bytes[i] as usize] as usize;
            state = self.trans[state * nc + cls] as usize;
            if state == 0 {
                break;
            }
            i += 1;
            let acc = self.accept[state];
            if acc != 0 {
                last_rule = acc;
                last_end = i;
            }
        }
        (last_rule, last_end)
    }

    pub fn lex_all(
        &self,
        src: &str,
        init_mode: usize,
        error_kind: u16,
    ) -> (Vec<(u16, u32)>, Vec<String>) {
        let bytes = src.as_bytes();
        let mut tokens = Vec::new();
        let mut dynamic_texts = Vec::new();
        let mut cur_mode = init_mode;
        let mut cur_param: u32 = 0;
        let mut stack: Vec<(usize, u32)> = Vec::new();
        let mut span_start: isize = -1;
        let mut pos = 0usize;

        let mut emit_tok = |kind: u16, is_dyn: bool, start: usize, end: usize| {
            tokens.push((kind, (end - start) as u32));
            if is_dyn {
                dynamic_texts.push(src[start..end].to_string());
            }
        };

        while pos < bytes.len() {
            let (rule_id, next_pos) = self.step(bytes, pos, cur_mode);
            if rule_id > 0 && next_pos > pos {
                let act = self.rule_actions[(rule_id - 1) as usize];
                let flags = act.flags;
                match act.op {
                    OP_STAY | OP_SWITCH | OP_PUSH | OP_POP | OP_INC_PARAM => {
                        match act.op {
                            OP_SWITCH => {
                                cur_mode = act.arg_mode as usize;
                                cur_param = 0;
                            }
                            OP_PUSH => {
                                if stack.len() < 256 {
                                    stack.push((cur_mode, cur_param));
                                }
                                cur_mode = act.arg_mode as usize;
                                cur_param = 0;
                            }
                            OP_POP => {
                                if let Some((pm, pp)) = stack.pop() {
                                    cur_mode = pm;
                                    cur_param = pp;
                                }
                            }
                            OP_INC_PARAM => {
                                cur_param = cur_param.saturating_add(1);
                            }
                            _ => {}
                        }
                        if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                            if span_start < 0 {
                                span_start = pos as isize;
                            }
                        } else {
                            let s = if span_start >= 0 {
                                span_start as usize
                            } else {
                                pos
                            };
                            span_start = -1;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                emit_tok(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                );
                            }
                        }
                        pos = next_pos;
                    }
                    OP_DEC_OR_POP => {
                        if cur_param > 0 {
                            cur_param -= 1;
                            if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                                if span_start < 0 {
                                    span_start = pos as isize;
                                }
                            } else {
                                let s = if span_start >= 0 {
                                    span_start as usize
                                } else {
                                    pos
                                };
                                span_start = -1;
                                if (flags & RULE_FLAG_SKIP) == 0 {
                                    emit_tok(
                                        act.alt_kind_id,
                                        (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                        s,
                                        next_pos,
                                    );
                                }
                            }
                        } else {
                            if let Some((pm, pp)) = stack.pop() {
                                cur_mode = pm;
                                cur_param = pp;
                            }
                            let s = if span_start >= 0 {
                                span_start as usize
                            } else {
                                pos
                            };
                            span_start = -1;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                emit_tok(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                );
                            }
                        }
                        pos = next_pos;
                    }
                    OP_PUSH_WITH_LEN => {
                        if span_start >= 0 && (span_start as usize) < pos {
                            emit_tok(
                                act.alt_kind_id,
                                (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                span_start as usize,
                                pos,
                            );
                            span_start = -1;
                        }
                        let cap = (next_pos - pos).saturating_sub(act.arg_param as usize) as u32;
                        if stack.len() < 256 {
                            stack.push((cur_mode, cur_param));
                        }
                        cur_mode = act.arg_mode as usize;
                        cur_param = cap;
                        if (flags & RULE_FLAG_KEEP_SPAN) != 0 {
                            span_start = pos as isize;
                        } else if (flags & RULE_FLAG_SKIP) == 0 {
                            emit_tok(
                                act.kind_id,
                                (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                pos,
                                next_pos,
                            );
                        }
                        pos = next_pos;
                    }
                    OP_POP_IF_LEN_GE => {
                        let cand = (next_pos - pos).saturating_sub(act.arg_param as usize) as u32;
                        if cand >= cur_param {
                            if span_start >= 0 && (span_start as usize) < pos {
                                emit_tok(
                                    act.alt_kind_id,
                                    (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                    span_start as usize,
                                    pos,
                                );
                                span_start = -1;
                            }
                            let emit_end =
                                (pos + act.arg_param as usize + cur_param as usize).min(next_pos);
                            if let Some((pm, pp)) = stack.pop() {
                                cur_mode = pm;
                                cur_param = pp;
                            }
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                emit_tok(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    pos,
                                    emit_end,
                                );
                            }
                            pos = emit_end;
                        } else {
                            if span_start < 0 {
                                span_start = pos as isize;
                            }
                            pos = next_pos;
                        }
                    }
                    OP_POP_REPLAY => {
                        if let Some((pm, pp)) = stack.pop() {
                            cur_mode = pm;
                            cur_param = pp;
                            if span_start >= 0 && (span_start as usize) < pos {
                                emit_tok(
                                    act.alt_kind_id,
                                    (flags & RULE_FLAG_ALT_DYNAMIC) != 0,
                                    span_start as usize,
                                    pos,
                                );
                                span_start = -1;
                            }
                        } else {
                            let s = if span_start >= 0 {
                                span_start as usize
                            } else {
                                pos
                            };
                            span_start = -1;
                            if (flags & RULE_FLAG_SKIP) == 0 {
                                emit_tok(
                                    act.kind_id,
                                    (flags & RULE_FLAG_PRIMARY_DYNAMIC) != 0,
                                    s,
                                    next_pos,
                                );
                            }
                            pos = next_pos;
                        }
                    }
                    _ => {
                        pos = next_pos;
                    }
                }
            } else {
                if span_start >= 0 && (span_start as usize) < pos {
                    emit_tok(error_kind, true, span_start as usize, pos);
                    span_start = -1;
                }
                let b = bytes[pos];
                let raw_step = if b < 0x80 {
                    1
                } else if b < 0xE0 {
                    2
                } else if b < 0xF0 {
                    3
                } else {
                    4
                };
                let step = raw_step.min(bytes.len() - pos);
                emit_tok(error_kind, true, pos, pos + step);
                pos += step;
            }
        }
        if span_start >= 0 && (span_start as usize) < bytes.len() {
            emit_tok(error_kind, true, span_start as usize, bytes.len());
        }
        (tokens, dynamic_texts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_sample_table() -> Vec<u8> {
        // 1 mode, 4 classes: 0=other, 1='a', 2='b', 3=' '
        // rule 1: "ab" (kind 10, fixed)
        // rule 2: "a"  (kind 11, fixed)
        // rule 3: " "+ (kind 12, skip)
        let mode_count = 1u32;
        let num_classes = 4u32;
        let num_states = 5u32;
        let rule_count = 3u32;
        let off_mode_starts = 296u32;
        let off_trans = off_mode_starts + 4 * mode_count;
        let off_accept = off_trans + 4 * num_states * num_classes;
        let off_rule_actions = off_accept + 2 * num_states;

        let mut buf = Vec::new();
        buf.extend_from_slice(TLX2_MAGIC);
        for v in [
            mode_count,
            num_classes,
            num_states,
            rule_count,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_actions,
            0u32,
        ] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        let mut bc = [0u8; 256];
        bc[b'a' as usize] = 1;
        bc[b'b' as usize] = 2;
        bc[b' ' as usize] = 3;
        buf.extend_from_slice(&bc);
        buf.extend_from_slice(&1u32.to_le_bytes()); // mode_starts[0] = 1

        let mut trans = [0u32; 5 * 4];
        trans[1 * 4 + 1] = 2; // start --'a'--> 2
        trans[1 * 4 + 3] = 4; // start --' '--> 4
        trans[2 * 4 + 2] = 3; // 2 --'b'--> 3
        trans[4 * 4 + 3] = 4; // 4 --' '--> 4
        for t in trans {
            buf.extend_from_slice(&t.to_le_bytes());
        }
        for a in [0u16, 0, 2, 1, 3] {
            buf.extend_from_slice(&a.to_le_bytes());
        }
        // rule 1: kind=10, alt=99, flags=0, op=Stay
        buf.extend_from_slice(&10u16.to_le_bytes());
        buf.extend_from_slice(&99u16.to_le_bytes());
        buf.extend_from_slice(&[0u8, OP_STAY, 0, 0]);
        // rule 2: kind=11, alt=99, flags=0, op=Stay
        buf.extend_from_slice(&11u16.to_le_bytes());
        buf.extend_from_slice(&99u16.to_le_bytes());
        buf.extend_from_slice(&[0u8, OP_STAY, 0, 0]);
        // rule 3: kind=12, alt=99, flags=SKIP, op=Stay
        buf.extend_from_slice(&12u16.to_le_bytes());
        buf.extend_from_slice(&99u16.to_le_bytes());
        buf.extend_from_slice(&[RULE_FLAG_SKIP, OP_STAY, 0, 0]);
        buf
    }

    #[test]
    fn parse_step_longest_match_and_utf8_recovery() {
        let raw = build_sample_table();
        let table = DfaTable::parse(&raw).expect("valid TLX2");
        assert_eq!(table.step(b"aba", 0, 0), (1, 2));
        assert_eq!(table.step(b"aa", 0, 0), (2, 1));
        assert_eq!(table.step(b"x", 0, 0), (0, 0));

        let (toks, dyns) = table.lex_all("ab  a中", 0, 99);
        assert_eq!(toks, vec![(10, 2), (11, 1), (99, 3)]);
        assert_eq!(dyns, vec!["中".to_string()]);
    }
}
