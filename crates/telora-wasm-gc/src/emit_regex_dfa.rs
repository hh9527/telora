//! Pure-WasmGC ASCII byte-DFA fast path for literal `regex::compile(...)` patterns.
//! Packs `(dfa_idx + 1) << 16 | host_id` into `TY_HANDLE` (host unmasks `id & 0xFFFF`).
//! Falls back transparently to `IMP_REGEX_IS_MATCH` on non-ASCII bytes (`>= 128`) or
//! any dynamic/unsupported pattern.
use crate::{
    emit::Emitter,
    host_abi::IMP_REGEX_IS_MATCH,
    runtime_helpers::InternalHelper,
    types::{TY_BYTES, TY_HANDLE, TypeRegistry, ref_concrete},
};
use std::collections::{BTreeMap, VecDeque};
use wasm_encoder::{BlockType, Function, Instruction as I, ValType};

const MAX_PATTERN_LEN: usize = 256;
const MAX_NFA_STATES: usize = 128;
const MAX_DFA_STATES: usize = 48;
const MAX_QUANT_REPEAT: usize = 16;

#[derive(Clone, Debug)]
pub struct CompiledDfa {
    pub pattern: String,
    pub early_accept: bool,
    pub accept_mask: u64,
    /// Compressed contiguous ASCII byte ranges `(lo, hi, next_state)` per DFA state.
    pub ranges: Vec<Vec<(u8, u8, u8)>>,
}

#[derive(Clone, Copy, Debug)]
struct AsciiSet([u64; 2]);

impl AsciiSet {
    fn empty() -> Self {
        Self([0, 0])
    }
    fn all() -> Self {
        Self([u64::MAX, u64::MAX])
    }
    fn single(b: u8) -> Self {
        let mut s = Self::empty();
        s.insert(b);
        s
    }
    fn insert(&mut self, b: u8) {
        if b < 128 {
            self.0[(b / 64) as usize] |= 1u64 << (b % 64);
        }
    }
    fn insert_range(&mut self, lo: u8, hi: u8) {
        if lo <= hi {
            for b in lo..=hi.min(127) {
                self.insert(b);
            }
        }
    }
    fn union(&mut self, other: Self) {
        self.0[0] |= other.0[0];
        self.0[1] |= other.0[1];
    }
    fn invert(&mut self) {
        self.0[0] = !self.0[0];
        self.0[1] = !self.0[1];
    }
    fn contains(&self, b: u8) -> bool {
        b < 128 && (self.0[(b / 64) as usize] & (1u64 << (b % 64))) != 0
    }
    fn shorthand(ch: u8) -> Option<Self> {
        let mut s = Self::empty();
        match ch {
            b'd' | b'D' => {
                s.insert_range(b'0', b'9');
                if ch == b'D' {
                    s.invert();
                }
            }
            b'w' | b'W' => {
                s.insert_range(b'0', b'9');
                s.insert_range(b'A', b'Z');
                s.insert_range(b'a', b'z');
                s.insert(b'_');
                if ch == b'W' {
                    s.invert();
                }
            }
            b's' | b'S' => {
                for &ws in &[b' ', b'\t', b'\n', b'\r', 0x0B, 0x0C] {
                    s.insert(ws);
                }
                if ch == b'S' {
                    s.invert();
                }
            }
            _ => return None,
        }
        Some(s)
    }
    fn escape_char(ch: u8) -> Option<u8> {
        Some(match ch {
            b'.' | b'-' | b'\\' | b'+' | b'*' | b'?' | b'(' | b')' | b'[' | b']' | b'{'
            | b'}' | b'^' | b'$' | b'|' | b'/' => ch,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'f' => 0x0C,
            b'v' => 0x0B,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
enum Ast {
    Empty,
    Class(AsciiSet),
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        inner: Box<Ast>,
        min: usize,
        max: Option<usize>,
    },
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }
    fn parse_alt(&mut self) -> Option<Ast> {
        let mut alts = vec![self.parse_concat()?];
        while self.peek() == Some(b'|') {
            self.bump();
            alts.push(self.parse_concat()?);
        }
        Some(if alts.len() == 1 {
            alts.pop().unwrap()
        } else {
            Ast::Alt(alts)
        })
    }
    fn parse_concat(&mut self) -> Option<Ast> {
        let mut seq = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            let atom = self.parse_atom()?;
            let node = self.parse_quant(atom)?;
            seq.push(node);
        }
        Some(match seq.len() {
            0 => Ast::Empty,
            1 => seq.pop().unwrap(),
            _ => Ast::Concat(seq),
        })
    }
    fn parse_atom(&mut self) -> Option<Ast> {
        let b = self.bump()?;
        match b {
            b'^' | b'$' => None, // anchors only permitted at top-level start/end
            b'.' => {
                let mut s = AsciiSet::all();
                s.0[0] &= !(1u64 << b'\n');
                Some(Ast::Class(s))
            }
            b'(' => {
                if self.peek() == Some(b'?') {
                    self.bump();
                    if self.bump() != Some(b':') {
                        return None; // reject flags / lookarounds
                    }
                }
                let inner = self.parse_alt()?;
                if self.bump() != Some(b')') {
                    return None;
                }
                Some(inner)
            }
            b'[' => self.parse_class(),
            b'\\' => {
                let esc = self.bump()?;
                if let Some(s) = AsciiSet::shorthand(esc) {
                    Some(Ast::Class(s))
                } else {
                    Some(Ast::Class(AsciiSet::single(AsciiSet::escape_char(esc)?)))
                }
            }
            b'*' | b'+' | b'?' | b'{' => None,
            ch if ch < 128 => Some(Ast::Class(AsciiSet::single(ch))),
            _ => None,
        }
    }
    fn parse_class(&mut self) -> Option<Ast> {
        let mut set = AsciiSet::empty();
        let neg = if self.peek() == Some(b'^') {
            self.bump();
            true
        } else {
            false
        };
        let mut first = true;
        while let Some(b) = self.bump() {
            if b == b']' && !first {
                if neg {
                    set.invert();
                }
                return Some(Ast::Class(set));
            }
            first = false;
            if b == b'[' {
                return None; // reject nested classes / POSIX [:...:]
            }
            let start_item = if b == b'\\' {
                let esc = self.bump()?;
                if let Some(s) = AsciiSet::shorthand(esc) {
                    set.union(s);
                    continue;
                }
                AsciiSet::escape_char(esc)?
            } else if b < 128 {
                b
            } else {
                return None;
            };
            if self.peek() == Some(b'-') && self.src.get(self.pos + 1).is_some_and(|&n| n != b']') {
                self.bump(); // consume '-'
                let end_b = self.bump()?;
                let end_ch = if end_b == b'\\' {
                    AsciiSet::escape_char(self.bump()?)?
                } else if end_b < 128 && end_b != b'[' {
                    end_b
                } else {
                    return None;
                };
                if start_item > end_ch {
                    return None;
                }
                set.insert_range(start_item, end_ch);
            } else {
                set.insert(start_item);
            }
        }
        None
    }
    fn parse_usize(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val = 0usize;
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            self.bump();
            val = val.checked_mul(10)?.checked_add((b - b'0') as usize)?;
            if val > MAX_QUANT_REPEAT {
                return None;
            }
        }
        (self.pos > start).then_some(val)
    }
    fn parse_quant(&mut self, inner: Ast) -> Option<Ast> {
        let (min, max) = match self.peek() {
            Some(b'*') => {
                self.bump();
                (0, None)
            }
            Some(b'+') => {
                self.bump();
                (1, None)
            }
            Some(b'?') => {
                self.bump();
                (0, Some(1))
            }
            Some(b'{') => {
                self.bump();
                let m = self.parse_usize()?;
                let mx = match self.bump()? {
                    b'}' => Some(m),
                    b',' => {
                        if self.peek() == Some(b'}') {
                            self.bump();
                            None
                        } else {
                            let n = self.parse_usize()?;
                            if self.bump() != Some(b'}') || n < m {
                                return None;
                            }
                            Some(n)
                        }
                    }
                    _ => return None,
                };
                (m, mx)
            }
            _ => return Some(inner),
        };
        if self.peek() == Some(b'?') {
            self.bump(); // non-greedy modifier does not change `is_match`
        }
        Some(Ast::Repeat {
            inner: Box::new(inner),
            min,
            max,
        })
    }
}

#[derive(Default)]
struct Nfa {
    eps: Vec<Vec<usize>>,
    edges: Vec<Vec<(AsciiSet, usize)>>,
}

impl Nfa {
    fn new_state(&mut self) -> Option<usize> {
        let id = self.eps.len();
        if id >= MAX_NFA_STATES {
            return None;
        }
        self.eps.push(Vec::new());
        self.edges.push(Vec::new());
        Some(id)
    }
    fn build(&mut self, ast: &Ast) -> Option<(usize, usize)> {
        match ast {
            Ast::Empty => {
                let s = self.new_state()?;
                Some((s, s))
            }
            Ast::Class(set) => {
                let s = self.new_state()?;
                let e = self.new_state()?;
                self.edges[s].push((*set, e));
                Some((s, e))
            }
            Ast::Concat(items) => {
                let mut cur = self.build(&items[0])?;
                for item in &items[1..] {
                    let next = self.build(item)?;
                    self.eps[cur.1].push(next.0);
                    cur.1 = next.1;
                }
                Some(cur)
            }
            Ast::Alt(items) => {
                let s = self.new_state()?;
                let e = self.new_state()?;
                for item in items {
                    let (is, ie) = self.build(item)?;
                    self.eps[s].push(is);
                    self.eps[ie].push(e);
                }
                Some((s, e))
            }
            Ast::Repeat { inner, min, max } => {
                let s = self.new_state()?;
                let mut tail = s;
                for _ in 0..*min {
                    let (is, ie) = self.build(inner)?;
                    self.eps[tail].push(is);
                    tail = ie;
                }
                match *max {
                    None => {
                        let e = self.new_state()?;
                        let (is, ie) = self.build(inner)?;
                        self.eps[tail].push(is);
                        self.eps[tail].push(e);
                        self.eps[ie].push(is);
                        self.eps[ie].push(e);
                        Some((s, e))
                    }
                    Some(mx) => {
                        let e = self.new_state()?;
                        for _ in *min..mx {
                            let (is, ie) = self.build(inner)?;
                            self.eps[tail].push(is);
                            self.eps[tail].push(e);
                            tail = ie;
                        }
                        self.eps[tail].push(e);
                        Some((s, e))
                    }
                }
            }
        }
    }
    fn closure(&self, initial: &[usize]) -> [u64; 2] {
        let mut set = [0u64; 2];
        let mut stack = initial.to_vec();
        for &st in initial {
            set[st / 64] |= 1u64 << (st % 64);
        }
        while let Some(u) = stack.pop() {
            for &v in &self.eps[u] {
                let bit = 1u64 << (v % 64);
                if (set[v / 64] & bit) == 0 {
                    set[v / 64] |= bit;
                    stack.push(v);
                }
            }
        }
        set
    }
}

pub(crate) fn compile_dfa(pattern: &str) -> Option<CompiledDfa> {
    if pattern.is_empty() || pattern.len() > MAX_PATTERN_LEN || !pattern.is_ascii() {
        return None;
    }
    if regex::Regex::new(pattern).is_err() {
        return None;
    }
    let bytes = pattern.as_bytes();
    let anchored_start = bytes.first() == Some(&b'^');
    let mut end_idx = bytes.len();
    let anchored_end = if end_idx > usize::from(anchored_start) && bytes[end_idx - 1] == b'$' {
        // Ensure the trailing '$' is not escaped by an odd number of '\'
        let mut bs = 0usize;
        let mut k = end_idx - 1;
        while k > 0 && bytes[k - 1] == b'\\' {
            bs += 1;
            k -= 1;
        }
        if bs % 2 == 0 {
            end_idx -= 1;
            true
        } else {
            false
        }
    } else {
        false
    };
    let mut parser = Parser {
        src: &bytes[usize::from(anchored_start)..end_idx],
        pos: 0,
    };
    let ast = parser.parse_alt()?;
    if parser.pos != parser.src.len() {
        return None;
    }

    let mut nfa = Nfa::default();
    let (body_s, body_e) = nfa.build(&ast)?;
    let start_s = if anchored_start {
        body_s
    } else {
        let prefix = nfa.new_state()?;
        nfa.edges[prefix].push((AsciiSet::all(), prefix));
        nfa.eps[prefix].push(body_s);
        prefix
    };

    let start_set = nfa.closure(&[start_s]);
    let mut states: Vec<[u64; 2]> = vec![start_set];
    let mut seen: BTreeMap<[u64; 2], u8> = BTreeMap::new();
    seen.insert(start_set, 0);
    let mut queue: VecDeque<usize> = VecDeque::new();
    queue.push_back(0);
    let mut accept_mask = 0u64;
    let mut ranges: Vec<Vec<(u8, u8, u8)>> = Vec::new();
    let mut raw_next = Vec::with_capacity(128);

    while let Some(sid) = queue.pop_front() {
        let cur = states[sid];
        if (cur[body_e / 64] & (1u64 << (body_e % 64))) != 0 {
            accept_mask |= 1u64 << sid;
        }
        let mut trans = [None::<u8>; 128];
        for b in 0u8..128 {
            raw_next.clear();
            for st in 0..nfa.eps.len() {
                if (cur[st / 64] & (1u64 << (st % 64))) == 0 {
                    continue;
                }
                for &(set, target) in &nfa.edges[st] {
                    if set.contains(b) {
                        raw_next.push(target);
                    }
                }
            }
            if raw_next.is_empty() {
                continue;
            }
            let next_set = nfa.closure(&raw_next);
            let next_id = if let Some(&id) = seen.get(&next_set) {
                id
            } else {
                if states.len() >= MAX_DFA_STATES {
                    return None;
                }
                let id = states.len() as u8;
                states.push(next_set);
                seen.insert(next_set, id);
                queue.push_back(id as usize);
                id
            };
            trans[b as usize] = Some(next_id);
        }
        let mut state_ranges = Vec::new();
        let mut b = 0usize;
        while b < 128 {
            let Some(target) = trans[b] else {
                b += 1;
                continue;
            };
            let lo = b as u8;
            while b + 1 < 128 && trans[b + 1] == Some(target) {
                b += 1;
            }
            state_ranges.push((lo, b as u8, target));
            b += 1;
        }
        ranges.push(state_ranges);
    }

    Some(CompiledDfa {
        pattern: pattern.to_owned(),
        early_accept: !anchored_end,
        accept_mask,
        ranges,
    })
}

/// Emits `(dfa_idx: i32, arr: (ref null $TY_BYTES), start: i32, end: i32) -> i32`.
/// Returns `1` (match), `0` (no match), or `-1` (non-ASCII byte encountered -> host fallback).
pub(crate) fn build_regex_dfa_helper(
    types: &mut TypeRegistry,
    dfas: &[CompiledDfa],
) -> InternalHelper {
    let b_ref = ref_concrete(true, TY_BYTES);
    let ty_idx = types.alloc_fn_type(
        vec![ValType::I32, b_ref, ValType::I32, ValType::I32],
        vec![ValType::I32],
    );
    // Params: 0 = dfa_idx, 1 = arr, 2 = start, 3 = end
    // Locals: 4 = state, 5 = i, 6 = b
    let mut f = Function::new([(3, ValType::I32)]);
    let (dfa_idx, arr, start, end) = (0, 1, 2, 3);
    let (state, i, b) = (4, 5, 6);

    for (k, dfa) in dfas.iter().enumerate() {
        let s_count = dfa.ranges.len();
        f.instruction(&I::LocalGet(dfa_idx));
        f.instruction(&I::I32Const(k as i32));
        f.instruction(&I::I32Eq);
        f.instruction(&I::If(BlockType::Empty));

        f.instruction(&I::I32Const(0));
        f.instruction(&I::LocalSet(state));
        f.instruction(&I::LocalGet(start));
        f.instruction(&I::LocalSet(i));

        f.instruction(&I::Loop(BlockType::Empty));
        if dfa.early_accept {
            f.instruction(&I::I64Const(dfa.accept_mask as i64));
            f.instruction(&I::LocalGet(state));
            f.instruction(&I::I64ExtendI32U);
            f.instruction(&I::I64ShrU);
            f.instruction(&I::I32WrapI64);
            f.instruction(&I::I32Const(1));
            f.instruction(&I::I32And);
            f.instruction(&I::If(BlockType::Empty));
            f.instruction(&I::I32Const(1));
            f.instruction(&I::Return);
            f.instruction(&I::End);
        }

        f.instruction(&I::LocalGet(i));
        f.instruction(&I::LocalGet(end));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        if dfa.early_accept {
            f.instruction(&I::I32Const(0));
        } else {
            f.instruction(&I::I64Const(dfa.accept_mask as i64));
            f.instruction(&I::LocalGet(state));
            f.instruction(&I::I64ExtendI32U);
            f.instruction(&I::I64ShrU);
            f.instruction(&I::I32WrapI64);
            f.instruction(&I::I32Const(1));
            f.instruction(&I::I32And);
        }
        f.instruction(&I::Return);
        f.instruction(&I::End);

        f.instruction(&I::LocalGet(arr));
        f.instruction(&I::LocalGet(i));
        f.instruction(&I::ArrayGetU(TY_BYTES));
        f.instruction(&I::LocalTee(b));
        f.instruction(&I::I32Const(128));
        f.instruction(&I::I32GeU);
        f.instruction(&I::If(BlockType::Empty));
        f.instruction(&I::I32Const(-1));
        f.instruction(&I::Return);
        f.instruction(&I::End);

        // Outer $matched block + S nested state dispatch blocks
        f.instruction(&I::Block(BlockType::Empty));
        for _ in 0..s_count {
            f.instruction(&I::Block(BlockType::Empty));
        }
        let targets: Vec<u32> = (0..s_count as u32).collect();
        f.instruction(&I::LocalGet(state));
        f.instruction(&I::BrTable(targets.into(), (s_count - 1) as u32));
        f.instruction(&I::End);

        for (s, state_ranges) in dfa.ranges.iter().enumerate() {
            let br_depth = (s_count - s) as u32;
            for &(lo, hi, target) in state_ranges {
                if lo == hi {
                    f.instruction(&I::LocalGet(b));
                    f.instruction(&I::I32Const(lo as i32));
                    f.instruction(&I::I32Eq);
                } else {
                    f.instruction(&I::LocalGet(b));
                    f.instruction(&I::I32Const(lo as i32));
                    f.instruction(&I::I32Sub);
                    f.instruction(&I::I32Const((hi - lo) as i32));
                    f.instruction(&I::I32LeU);
                }
                f.instruction(&I::If(BlockType::Empty));
                f.instruction(&I::I32Const(target as i32));
                f.instruction(&I::LocalSet(state));
                f.instruction(&I::Br(br_depth));
                f.instruction(&I::End);
            }
            // No transition matched => dead state
            f.instruction(&I::I32Const(0));
            f.instruction(&I::Return);
            if s + 1 < s_count {
                f.instruction(&I::End);
            }
        }
        f.instruction(&I::End); // close $matched

        f.instruction(&I::LocalGet(i));
        f.instruction(&I::I32Const(1));
        f.instruction(&I::I32Add);
        f.instruction(&I::LocalSet(i));
        f.instruction(&I::Br(0));
        f.instruction(&I::End); // close Loop

        f.instruction(&I::End); // close If (dfa_idx == k)
    }

    f.instruction(&I::I32Const(-1));
    f.instruction(&I::End);
    InternalHelper { ty_idx, func: f }
}

impl Emitter<'_> {
    /// Packs `((dfa_idx + 1) << 16) | host_id` when `pat_str` matches a compiled DFA
    /// and `host_id < 65536`.
    pub(crate) fn emit_regex_compile_tag(&mut self, pat_str: u32, id_local: u32) {
        if self.plan.regex_dfas.is_empty() {
            return;
        }
        let patterns: Vec<String> = self
            .plan
            .regex_dfas
            .iter()
            .map(|d| d.pattern.clone())
            .collect();
        self.extend([
            I::LocalGet(id_local),
            I::I32Const(65_536),
            I::I32LtU,
            I::If(BlockType::Empty),
        ]);
        for (k, pat) in patterns.iter().enumerate() {
            self.push_str_slice(pat_str);
            self.emit_bytes_array(pat.as_bytes());
            self.extend([
                I::I32Const(0),
                I::I32Const(pat.len() as i32),
                I::Call(self.plan.fn_bytes_eq),
                I::If(BlockType::Empty),
                I::LocalGet(id_local),
                I::I32Const(((k + 1) as i32) << 16),
                I::I32Or,
                I::LocalSet(id_local),
                I::End,
            ]);
        }
        self.emit(I::End);
    }

    /// Dispatches `regex::is_match` to pure-WasmGC DFA matcher when tagged, falling back
    /// to `IMP_REGEX_IS_MATCH` for dynamic handles or non-ASCII text.
    pub(crate) fn emit_regex_is_match_fast(
        &mut self,
        handle_param: u32,
        text_param: u32,
        out_local: u32,
    ) {
        let Some(fn_dfa) = self.plan.fn_regex_dfa_match else {
            self.push_local(handle_param);
            self.emit(I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 });
            self.push_str_slice(text_param);
            self.extend([I::Call(IMP_REGEX_IS_MATCH), I::LocalSet(out_local)]);
            return;
        };
        let raw_id = self.local(ValType::I32);
        let tag = self.local(ValType::I32);
        self.push_local(handle_param);
        self.extend([
            I::StructGet { struct_type_index: TY_HANDLE, field_index: 1 },
            I::LocalTee(raw_id),
            I::I32Const(16),
            I::I32ShrU,
            I::LocalTee(tag),
            I::If(BlockType::Empty),
            I::LocalGet(tag),
            I::I32Const(1),
            I::I32Sub,
        ]);
        self.push_str_slice(text_param);
        self.extend([
            I::Call(fn_dfa),
            I::LocalTee(out_local),
            I::I32Const(0),
            I::I32LtS,
            I::If(BlockType::Empty),
            I::LocalGet(raw_id),
        ]);
        self.push_str_slice(text_param);
        self.extend([
            I::Call(IMP_REGEX_IS_MATCH),
            I::LocalSet(out_local),
            I::End,
            I::Else,
            I::LocalGet(raw_id),
        ]);
        self.push_str_slice(text_param);
        self.extend([
            I::Call(IMP_REGEX_IS_MATCH),
            I::LocalSet(out_local),
            I::End,
        ]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_dfa(dfa: &CompiledDfa, s: &str) -> Option<bool> {
        let mut state = 0usize;
        for &b in s.as_bytes() {
            if dfa.early_accept && (dfa.accept_mask & (1u64 << state)) != 0 {
                return Some(true);
            }
            if b >= 128 {
                return None;
            }
            let next = dfa.ranges[state]
                .iter()
                .find(|&&(lo, hi, _)| b >= lo && b <= hi)
                .map(|&(_, _, t)| t as usize);
            match next {
                Some(t) => state = t,
                None => return Some(false),
            }
        }
        Some((dfa.accept_mask & (1u64 << state)) != 0)
    }

    #[test]
    fn dfa_matches_rust_regex_on_ascii_and_falls_back_on_utf8() {
        let patterns = [
            r"^item-\d+-ok$",
            r"foo|bar",
            r"[a-z]+_[0-9]{1,3}",
            r"^\s*(?:yes|no)\s*$",
            r"a\.b\+c",
            r"item-\d+",
            r"^$",
            r"abc\$$",
            r"\w+@\w+\.\w+",
        ];
        let inputs = [
            "",
            "item-1-ok",
            "item-12345-ok",
            "item--ok",
            "xitem-1-ok",
            "item-1-okx",
            "foo",
            "xxbaryy",
            "baz",
            "abc_42",
            "abc_1234",
            "  yes\t\n",
            "no",
            "maybe",
            "a.b+c",
            "axb+c",
            "prefix item-99 suffix",
            "abc$",
            "abc",
            "alice@example.com",
            "item-١٢٣-ok",
            "你好-item-42-ok",
        ];
        for pat in patterns {
            let re = regex::Regex::new(pat).unwrap();
            let dfa = compile_dfa(pat).unwrap_or_else(|| panic!("failed to compile {pat:?}"));
            for input in inputs {
                let got = eval_dfa(&dfa, input);
                if input.is_ascii() {
                    assert_eq!(got, Some(re.is_match(input)), "pat={pat:?} input={input:?}");
                } else {
                    assert!(
                        got.is_none() || got == Some(re.is_match(input)),
                        "pat={pat:?} input={input:?} got={got:?}"
                    );
                }
            }
        }
        assert!(compile_dfa(r"(?i)abc").is_none());
        assert!(compile_dfa(r"[unclosed").is_none());
        assert!(compile_dfa(r"a|b^c").is_none());
        assert!(compile_dfa("中文").is_none());
    }
}
