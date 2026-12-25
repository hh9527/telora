//! Zero-`fs` Rust consumer for Telora `"TLX1"` binary DFA jump tables.
//! Matches the exact semantics of `telora-wasm-gc/src/emit_lexer.rs` and `telora-js`.

pub const TLX1_MAGIC: &[u8; 4] = b"TLX1";
pub const TLX1_HEADER_LEN: usize = 40;
pub const TLX1_BYTE_CLASS_LEN: usize = 256;
pub const TLX1_OFF_MODE_STARTS: usize = TLX1_HEADER_LEN + TLX1_BYTE_CLASS_LEN; // 296

pub const RULE_FLAG_DYNAMIC: u8 = 1;
pub const RULE_FLAG_SKIP: u8 = 2;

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
    pub rule_kinds: Vec<u16>,
    pub rule_flags: Vec<u8>,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "TLX1: offset overflow".to_string())?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| format!("TLX1: truncated u16 at {off}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "TLX1: offset overflow".to_string())?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| format!("TLX1: truncated u32 at {off}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

impl DfaTable {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < TLX1_OFF_MODE_STARTS {
            return Err(format!(
                "TLX1: buffer too short ({} < {TLX1_OFF_MODE_STARTS})",
                bytes.len()
            ));
        }
        if &bytes[0..4] != TLX1_MAGIC {
            return Err("TLX1: invalid magic header".into());
        }
        let mode_count = read_u32_le(bytes, 4)? as usize;
        let num_classes = read_u32_le(bytes, 8)? as usize;
        let num_states = read_u32_le(bytes, 12)? as usize;
        let rule_count = read_u32_le(bytes, 16)? as usize;
        let off_mode_starts = read_u32_le(bytes, 20)? as usize;
        let off_trans = read_u32_le(bytes, 24)? as usize;
        let off_accept = read_u32_le(bytes, 28)? as usize;
        let off_rule_kinds = read_u32_le(bytes, 32)? as usize;
        let off_rule_flags = read_u32_le(bytes, 36)? as usize;

        if mode_count == 0 {
            return Err("TLX1: mode_count must be >= 1".into());
        }
        if num_classes == 0 || num_classes > 256 {
            return Err(format!("TLX1: num_classes out of range ({num_classes})"));
        }
        if num_states < 2 {
            return Err(format!("TLX1: num_states must be >= 2 ({num_states})"));
        }
        if rule_count == 0 {
            return Err("TLX1: rule_count must be >= 1".into());
        }

        let trans_len = num_states
            .checked_mul(num_classes)
            .ok_or_else(|| "TLX1: trans size overflow".to_string())?;
        let exp_mode_starts = TLX1_OFF_MODE_STARTS;
        let exp_trans = exp_mode_starts
            .checked_add(mode_count.checked_mul(4).ok_or("TLX1: offset overflow")?)
            .ok_or("TLX1: offset overflow")?;
        let exp_accept = exp_trans
            .checked_add(trans_len.checked_mul(4).ok_or("TLX1: offset overflow")?)
            .ok_or("TLX1: offset overflow")?;
        let exp_rule_kinds = exp_accept
            .checked_add(num_states.checked_mul(2).ok_or("TLX1: offset overflow")?)
            .ok_or("TLX1: offset overflow")?;
        let exp_rule_flags = exp_rule_kinds
            .checked_add(rule_count.checked_mul(2).ok_or("TLX1: offset overflow")?)
            .ok_or("TLX1: offset overflow")?;
        let exp_total = exp_rule_flags
            .checked_add(rule_count)
            .ok_or("TLX1: offset overflow")?;

        if off_mode_starts != exp_mode_starts
            || off_trans != exp_trans
            || off_accept != exp_accept
            || off_rule_kinds != exp_rule_kinds
            || off_rule_flags != exp_rule_flags
        {
            return Err("TLX1: header section offsets do not match dimensions".into());
        }
        if bytes.len() < exp_total {
            return Err(format!(
                "TLX1: buffer too short ({} < {exp_total})",
                bytes.len()
            ));
        }

        let mut byte_class = [0u8; 256];
        byte_class.copy_from_slice(&bytes[TLX1_HEADER_LEN..TLX1_OFF_MODE_STARTS]);
        for (b, &cls) in byte_class.iter().enumerate() {
            if (cls as usize) >= num_classes {
                return Err(format!(
                    "TLX1: byte_class[{b}] = {cls} >= num_classes ({num_classes})"
                ));
            }
        }

        let mut mode_starts = Vec::with_capacity(mode_count);
        for i in 0..mode_count {
            let st = read_u32_le(bytes, off_mode_starts + i * 4)?;
            if (st as usize) >= num_states {
                return Err(format!("TLX1: mode_starts[{i}] = {st} >= {num_states}"));
            }
            mode_starts.push(st);
        }

        let mut trans = Vec::with_capacity(trans_len);
        for i in 0..trans_len {
            let st = read_u32_le(bytes, off_trans + i * 4)?;
            if (st as usize) >= num_states {
                return Err(format!("TLX1: trans[{i}] = {st} >= {num_states}"));
            }
            trans.push(st);
        }

        let mut accept = Vec::with_capacity(num_states);
        for i in 0..num_states {
            let rule = read_u16_le(bytes, off_accept + i * 2)?;
            if (rule as usize) > rule_count {
                return Err(format!("TLX1: accept[{i}] = {rule} > {rule_count}"));
            }
            accept.push(rule);
        }

        let mut rule_kinds = Vec::with_capacity(rule_count);
        for i in 0..rule_count {
            rule_kinds.push(read_u16_le(bytes, off_rule_kinds + i * 2)?);
        }

        let rule_flags = bytes[off_rule_flags..off_rule_flags + rule_count].to_vec();

        Ok(Self {
            mode_count,
            num_classes,
            num_states,
            rule_count,
            byte_class,
            mode_starts,
            trans,
            accept,
            rule_kinds,
            rule_flags,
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
        let mut pos = 0usize;
        while pos < bytes.len() {
            let (rule_id, next_pos) = self.step(bytes, pos, init_mode);
            if rule_id > 0 && next_pos > pos {
                let idx = (rule_id - 1) as usize;
                let kind = self.rule_kinds[idx];
                let flags = self.rule_flags[idx];
                if (flags & RULE_FLAG_SKIP) == 0 {
                    tokens.push((kind, (next_pos - pos) as u32));
                    if (flags & RULE_FLAG_DYNAMIC) != 0 {
                        dynamic_texts.push(src[pos..next_pos].to_string());
                    }
                }
                pos = next_pos;
            } else {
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
                tokens.push((error_kind, step as u32));
                dynamic_texts.push(src[pos..pos + step].to_string());
                pos += step;
            }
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
        // states: 0=dead, 1=start, 2=after 'a' (accept 2), 3=after 'ab' (accept 1), 4=after ' ' (accept 3)
        let mode_count = 1u32;
        let num_classes = 4u32;
        let num_states = 5u32;
        let rule_count = 3u32;
        let off_mode_starts = 296u32;
        let off_trans = off_mode_starts + 4 * mode_count;
        let off_accept = off_trans + 4 * num_states * num_classes;
        let off_rule_kinds = off_accept + 2 * num_states;
        let off_rule_flags = off_rule_kinds + 2 * rule_count;

        let mut buf = Vec::new();
        buf.extend_from_slice(TLX1_MAGIC);
        for v in [
            mode_count,
            num_classes,
            num_states,
            rule_count,
            off_mode_starts,
            off_trans,
            off_accept,
            off_rule_kinds,
            off_rule_flags,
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
        for k in [10u16, 11, 12] {
            buf.extend_from_slice(&k.to_le_bytes());
        }
        buf.extend_from_slice(&[0u8, 0u8, RULE_FLAG_SKIP]);
        buf
    }

    #[test]
    fn parse_step_longest_match_and_utf8_recovery() {
        let raw = build_sample_table();
        let table = DfaTable::parse(&raw).expect("valid TLX1");
        assert_eq!(table.step(b"aba", 0, 0), (1, 2));
        assert_eq!(table.step(b"aa", 0, 0), (2, 1));
        assert_eq!(table.step(b"x", 0, 0), (0, 0));

        let (toks, dyns) = table.lex_all("ab  a中", 0, 99);
        assert_eq!(toks, vec![(10, 2), (11, 1), (99, 3)]);
        assert_eq!(dyns, vec!["中".to_string()]);
    }
}
