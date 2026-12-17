//! Shared string/path/URI and line-mapping helpers for WasmGC host imports.
use crate::host_abi::*;
use std::fmt::Write;
use telora_data::source::{LineIndex, SourceCoordinates};
use telora_wasm_shared::json_text::quoted;

#[derive(Clone, Debug)]
pub enum FmtNode {
    Empty,
    Str(u32, String),
    Int(u32, i64),
    Float(u32, f64, bool),
    JsonStr(u32, String),
    Concat(u32, u32),
    Template(Vec<String>, Vec<u32>),
}

enum FmtWork<'a> {
    Node(u32),
    Str(&'a str),
}

enum FmtPiece<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64, bool),
    JsonStr(&'a str),
}

pub(crate) fn render_fmt(nodes: &[FmtNode], id: u32, out: &mut String) {
    let mut pieces = Vec::new();
    let mut work = vec![FmtWork::Node(id)];
    while let Some(item) = work.pop() {
        let cur = match item {
            FmtWork::Str(s) => {
                pieces.push(FmtPiece::Str(s));
                continue;
            }
            FmtWork::Node(id) => id,
        };
        match &nodes[cur as usize] {
            FmtNode::Empty => {}
            FmtNode::Str(prev, s) => {
                pieces.push(FmtPiece::Str(s));
                if *prev != 0 {
                    work.push(FmtWork::Node(*prev));
                }
            }
            FmtNode::Int(prev, n) => {
                pieces.push(FmtPiece::Int(*n));
                if *prev != 0 {
                    work.push(FmtWork::Node(*prev));
                }
            }
            FmtNode::Float(prev, f, json_mode) => {
                pieces.push(FmtPiece::Float(*f, *json_mode));
                if *prev != 0 {
                    work.push(FmtWork::Node(*prev));
                }
            }
            FmtNode::JsonStr(prev, s) => {
                pieces.push(FmtPiece::JsonStr(s));
                if *prev != 0 {
                    work.push(FmtWork::Node(*prev));
                }
            }
            FmtNode::Concat(prev, other) => {
                if *prev != 0 {
                    work.push(FmtWork::Node(*prev));
                }
                work.push(FmtWork::Node(*other));
            }
            FmtNode::Template(strings, items) => {
                for (s, &fid) in strings.iter().zip(items.iter()) {
                    work.push(FmtWork::Str(s));
                    work.push(FmtWork::Node(fid));
                }
                if let Some(last) = strings.last() {
                    work.push(FmtWork::Str(last));
                }
            }
        }
    }
    for piece in pieces.into_iter().rev() {
        match piece {
            FmtPiece::Str(s) => out.push_str(s),
            FmtPiece::Int(n) => write!(out, "{n}").unwrap(),
            FmtPiece::Float(f, _json_mode) => write!(out, "{f}").unwrap(),
            FmtPiece::JsonStr(s) => quoted(out, s).unwrap(),
        }
    }
}

pub(crate) fn fmt_nodes_eq(nodes: &[FmtNode], a: u32, b: u32) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        if x == y {
            continue;
        }
        match (nodes.get(x as usize), nodes.get(y as usize)) {
            (Some(FmtNode::Empty), Some(FmtNode::Empty)) => {}
            (Some(FmtNode::Str(px, sx)), Some(FmtNode::Str(py, sy))) if sx == sy => {
                stack.push((*px, *py));
            }
            (Some(FmtNode::Int(px, nx)), Some(FmtNode::Int(py, ny))) if nx == ny => {
                stack.push((*px, *py));
            }
            (Some(FmtNode::Float(px, fx, jx)), Some(FmtNode::Float(py, fy, jy)))
                if jx == jy && fx.to_bits() == fy.to_bits() =>
            {
                stack.push((*px, *py));
            }
            (Some(FmtNode::JsonStr(px, sx)), Some(FmtNode::JsonStr(py, sy))) if sx == sy => {
                stack.push((*px, *py));
            }
            (Some(FmtNode::Concat(px, ox)), Some(FmtNode::Concat(py, oy))) => {
                stack.push((*ox, *oy));
                stack.push((*px, *py));
            }
            (Some(FmtNode::Template(sx, ix)), Some(FmtNode::Template(sy, iy)))
                if sx == sy && ix.len() == iy.len() =>
            {
                for (&ax, &ay) in ix.iter().zip(iy.iter()).rev() {
                    stack.push((ax, ay));
                }
            }
            _ => return false,
        }
    }
    true
}

pub(crate) fn error_code_message(code: i32) -> &'static str {
    match code {
        ERROR_OVERFLOW => "integer overflow",
        ERROR_DIVISION => "division by zero",
        ERROR_CYCLE => "initialization dependency cycle (cyclic demand)",
        ERROR_INDEX => "OutOfRange: array index out of bounds",
        ERROR_KEY => "dictionary key is absent",
        ERROR_MATCH => "no match arm accepted the value",
        ERROR_DATA => "data module has not been injected before initialization",
        ERROR_UNINITIALIZED_CALL => "function called before its declaration was initialized",
        ERROR_UNINITIALIZED_FUNCTION => "cannot copy an uninitialized function",
        ERROR_CALL_DEPTH => "call stack exhausted",
        _ => "runtime error",
    }
}

pub enum SourceLines {
    Text(LineIndex),
    Ranges(Vec<[u32; 2]>),
}

impl SourceLines {
    pub fn line_col(&self, offset: u32) -> (u32, u32) {
        match self {
            SourceLines::Text(idx) => SourceCoordinates::position(idx.point(offset)),
            SourceLines::Ranges(ranges) => {
                if ranges.is_empty() {
                    return (0, offset);
                }
                let idx = ranges
                    .partition_point(|r| r[0] <= offset)
                    .saturating_sub(1)
                    .min(ranges.len() - 1);
                let col = offset.saturating_sub(ranges[idx][0]);
                (idx as u32, col)
            }
        }
    }
}

pub(crate) fn scan_fmt_template(source: &str) -> Result<Vec<String>, &'static str> {
    let mut parts = Vec::new();
    let mut chars = source.char_indices().peekable();
    let mut start = 0;
    let mut cur_lit = String::new();
    while let Some((index, ch)) = chars.next() {
        if !matches!(ch, '{' | '}') {
            continue;
        }
        cur_lit.push_str(&source[start..index]);
        if chars.peek().is_some_and(|&(_, next)| next == ch) {
            chars.next();
            cur_lit.push(ch);
            start = index + 2;
        } else if ch == '{' {
            let end = loop {
                match chars.next() {
                    Some((end, '}')) => break end,
                    Some((_, '{')) | None => return Err("unclosed Display template field"),
                    Some(_) => {}
                }
            };
            let field = &source[index + 1..end];
            if field.is_empty()
                || field.starts_with(|c: char| c.is_ascii_digit())
                || !field.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            {
                return Err("invalid Display template field name");
            }
            parts.push(core::mem::take(&mut cur_lit));
            parts.push(field.into());
            start = end + 1;
        } else {
            return Err("unmatched '}' in Display template");
        }
    }
    cur_lit.push_str(&source[start..]);
    parts.push(cur_lit);
    Ok(parts)
}

pub(crate) fn normalize_lexical_path(input: &str) -> String {
    let mut output = Vec::with_capacity(input.len() + 1);
    let absolute = input.starts_with('/');
    if absolute {
        output.push(b'/');
    }
    for component in input.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component == ".." {
            let start = output
                .iter()
                .rposition(|&b| b == b'/')
                .map_or(0, |i| i + 1);
            if start < output.len() && &output[start..] != b".." {
                let next_len = start.saturating_sub(1).max(usize::from(absolute));
                output.truncate(next_len);
                continue;
            }
            if absolute {
                continue;
            }
        }
        if !output.is_empty() && *output.last().unwrap() != b'/' {
            output.push(b'/');
        }
        output.extend_from_slice(component.as_bytes());
    }
    if output.is_empty() {
        return ".".into();
    }
    String::from_utf8(output).unwrap()
}

pub(crate) fn uri_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

pub(crate) fn uri_decode(input: &str) -> Option<String> {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}
