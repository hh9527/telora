//! Zero-`fs` `rowan`-style type-safe CST consumer for Telora `"TLX2" + "TPX1"` frontends.
//! Built directly on `crate::lexer_rt::DfaTable` and `crate::parser_rt::ParserTable`:
//! zero callbacks, zero host bridge, zero runtime table compilation, arena-backed nodes.
use crate::lexer_rt::DfaTable;
use crate::parser_rt::{self, EV_FIELD_ENTER, EV_FIELD_EXIT, EV_FINISH, EV_START, ParserTable};
use std::fmt::Write;
use std::marker::PhantomData;

/// Self-describing token representation emitted by `std::parser::emit_rust_bindings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticTokenRepr {
    Fixed(&'static str),
    Repeat(&'static str),
    AffixRepeat(&'static str, &'static str, &'static str),
    Dynamic,
}

impl StaticTokenRepr {
    pub fn is_dynamic(self) -> bool {
        matches!(self, StaticTokenRepr::Dynamic)
    }
}

/// Source-free reconstruction of a single token from its inferred representation, byte length,
/// and optional dynamic slice text.
pub fn reconstruct_token_text(repr: StaticTokenRepr, byte_len: usize, dyn_text: Option<&str>) -> String {
    match repr {
        StaticTokenRepr::Fixed(s) => s.to_owned(),
        StaticTokenRepr::Repeat(unit) => {
            if unit.is_empty() || byte_len == 0 {
                return String::new();
            }
            let count = byte_len / unit.len();
            unit.repeat(count)
        }
        StaticTokenRepr::AffixRepeat(pre, fill, suf) => {
            let mut out = String::with_capacity(byte_len);
            out.push_str(pre);
            let fill_bytes = byte_len.saturating_sub(pre.len() + suf.len());
            if !fill.is_empty() && fill_bytes > 0 {
                for _ in 0..(fill_bytes / fill.len()) {
                    out.push_str(fill);
                }
            }
            out.push_str(suf);
            out
        }
        StaticTokenRepr::Dynamic => dyn_text.unwrap_or("").to_owned(),
    }
}

/// Generated (or hand-written) schema mapping compact `"TLX2"` / `"TPX1"` numeric IDs to strong
/// Rust enum types.
pub trait SyntaxSchema: Copy + 'static {
    type Token: Copy + Eq + std::fmt::Debug + std::hash::Hash + 'static;
    type Node: Copy + Eq + std::fmt::Debug + std::hash::Hash + 'static;
    type Mode: Copy + Eq + std::fmt::Debug + 'static;

    fn token_from_u16(id: u16) -> Option<Self::Token>;
    fn token_to_u16(tok: Self::Token) -> u16;
    fn token_name(tok: Self::Token) -> &'static str;
    fn token_repr(tok: Self::Token) -> StaticTokenRepr;
    fn error_token() -> Self::Token;

    fn node_from_u16(id: u16) -> Option<Self::Node>;
    fn node_to_u16(node: Self::Node) -> u16;
    fn node_name(node: Self::Node) -> &'static str;

    fn mode_to_u8(mode: Self::Mode) -> u8;

    fn error_node() -> Option<Self::Node> {
        None
    }

    fn field_name(_id: u16) -> Option<&'static str> {
        None
    }
}

/// Zero-overhead typed view over a `CstNodeRef`.
pub trait AstNode<'a, S: SyntaxSchema>: Sized {
    fn can_cast(kind: S::Node) -> bool;
    fn cast(node: CstNodeRef<'a, S>) -> Option<Self>;
    fn syntax(&self) -> CstNodeRef<'a, S>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedToken<S: SyntaxSchema> {
    pub kind: S::Token,
    pub len: u32,
    pub dyn_idx: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedLexStream<S: SyntaxSchema> {
    pub tokens: Vec<TypedToken<S>>,
    pub dynamic_texts: Vec<String>,
}

impl<S: SyntaxSchema> TypedLexStream<S> {
    pub fn reconstruct(&self) -> String {
        let mut out = String::new();
        for tok in &self.tokens {
            let repr = S::token_repr(tok.kind);
            let dyn_text = if tok.dyn_idx >= 0 {
                self.dynamic_texts.get(tok.dyn_idx as usize).map(String::as_str)
            } else {
                None
            };
            out.push_str(&reconstruct_token_text(repr, tok.len as usize, dyn_text));
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TokenData<S: SyntaxSchema> {
    kind: S::Token,
    kind_id: u16,
    start: u32,
    end: u32,
    dyn_idx: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElementData {
    Node(u32),
    Token(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NodeData<S: SyntaxSchema> {
    kind: S::Node,
    parent: Option<u32>,
    start: u32,
    end: u32,
    children_start: u32,
    children_end: u32,
    fields_start: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError<S: SyntaxSchema> {
    pub tok_pos: u32,
    pub byte_offset: u32,
    pub expected: Option<S::Token>,
    pub raw_expected: i32,
    pub actual: Option<S::Token>,
    pub raw_actual: i32,
}

/// Arena-backed, lossless, source-free Concrete Syntax Tree parameterized by `S: SyntaxSchema`.
#[derive(Clone, Debug)]
pub struct CstTree<S: SyntaxSchema> {
    root: u32,
    nodes: Vec<NodeData<S>>,
    children: Vec<ElementData>,
    child_fields: Vec<u16>,
    tokens: Vec<TokenData<S>>,
    dynamic_texts: Vec<String>,
    trivia_flags: Vec<u8>,
    errors: Vec<ParseError<S>>,
    _schema: PhantomData<S>,
}

const NO_FIELDS: u32 = u32::MAX;

impl<S: SyntaxSchema> CstTree<S> {
    pub fn from_parse_output(
        out: parser_rt::ParseRunOutput,
        trivia_flags: &[u8],
        root_fallback: u32,
    ) -> Result<Self, String> {
        let mut tokens = Vec::with_capacity(out.tokens.len());
        let mut byte_off = 0u32;
        let mut dyn_i = 0i32;
        for (kid, len) in out.tokens {
            let kind = S::token_from_u16(kid)
                .ok_or_else(|| format!("CST: unknown token kind id {kid}"))?;
            let is_dyn = S::token_repr(kind).is_dynamic();
            let dyn_idx = if is_dyn {
                let cur = dyn_i;
                dyn_i += 1;
                cur
            } else {
                -1
            };
            let end = byte_off.saturating_add(len);
            tokens.push(TokenData {
                kind,
                kind_id: kid,
                start: byte_off,
                end,
                dyn_idx,
            });
            byte_off = end;
        }

        let mut nodes: Vec<NodeData<S>> = Vec::new();
        let mut node_children: Vec<Vec<ElementData>> = Vec::new();
        let mut node_child_fields: Vec<Vec<u16>> = Vec::new();
        let mut node_has_fields: Vec<bool> = Vec::new();
        let mut node_my_field: Vec<u16> = Vec::new();
        let mut stack: Vec<u32> = Vec::new();
        let mut field_stack: Vec<(usize, u16)> = Vec::new();
        let mut cur_off = 0u32;
        let mut root_opt: Option<u32> = None;

        let active_field = |fs: &[(usize, u16)], depth: usize| -> u16 {
            fs.iter()
                .rev()
                .find(|&&(d, _)| d == depth)
                .map_or(0, |&(_, fid)| fid)
        };

        for (ek, payload) in out.events {
            if ek == EV_START {
                let nid_u16 = u16::try_from(payload)
                    .map_err(|_| format!("CST: node kind id overflow {payload}"))?;
                let kind = S::node_from_u16(nid_u16)
                    .ok_or_else(|| format!("CST: unknown node kind id {nid_u16}"))?;
                let parent = stack.last().copied();
                let my_fid = active_field(&field_stack, stack.len());
                let idx = nodes.len() as u32;
                nodes.push(NodeData {
                    kind,
                    parent,
                    start: cur_off,
                    end: cur_off,
                    children_start: 0,
                    children_end: 0,
                    fields_start: NO_FIELDS,
                });
                node_children.push(Vec::new());
                node_child_fields.push(Vec::new());
                node_has_fields.push(false);
                node_my_field.push(my_fid);
                if let Some(p) = parent {
                    node_children[p as usize].push(ElementData::Node(idx));
                    node_child_fields[p as usize].push(my_fid);
                    if my_fid != 0 {
                        node_has_fields[p as usize] = true;
                    }
                } else if root_opt.is_none() {
                    root_opt = Some(idx);
                }
                stack.push(idx);
            } else if ek == EV_FIELD_ENTER {
                let fid_u16 = u16::try_from(payload)
                    .map_err(|_| format!("CST: field id overflow {payload}"))?;
                field_stack.push((stack.len(), fid_u16));
            } else if ek == EV_FIELD_EXIT {
                if let Some(pos) = field_stack.iter().rposition(|&(d, _)| d == stack.len()) {
                    field_stack.remove(pos);
                }
            } else if ek == EV_FINISH {
                if let Some(idx) = stack.pop() {
                    let cs = &node_children[idx as usize];
                    let start = cs
                        .first()
                        .map(|el| match *el {
                            ElementData::Node(ni) => nodes[ni as usize].start,
                            ElementData::Token(ti) => tokens[ti as usize].start,
                        })
                        .unwrap_or(nodes[idx as usize].start);
                    let end = cs
                        .last()
                        .map(|el| match *el {
                            ElementData::Node(ni) => nodes[ni as usize].end,
                            ElementData::Token(ti) => tokens[ti as usize].end,
                        })
                        .unwrap_or(cur_off);
                    nodes[idx as usize].start = start;
                    nodes[idx as usize].end = end;
                }
            } else {
                let tidx = payload;
                let mut is_tr = false;
                if let Some(tk) = tokens.get(tidx as usize) {
                    cur_off = tk.end;
                    is_tr = trivia_flags.get(tk.kind_id as usize).copied().unwrap_or(0) != 0;
                }
                if let Some(&top) = stack.last() {
                    let tfid = if is_tr {
                        0
                    } else {
                        active_field(&field_stack, stack.len())
                    };
                    node_children[top as usize].push(ElementData::Token(tidx));
                    node_child_fields[top as usize].push(tfid);
                    if tfid != 0 {
                        node_has_fields[top as usize] = true;
                    }
                }
            }
        }

        let root = match root_opt {
            Some(r) => r,
            None => {
                let kind = S::node_from_u16(root_fallback as u16)
                    .ok_or_else(|| format!("CST: unknown fallback root node id {root_fallback}"))?;
                nodes.push(NodeData {
                    kind,
                    parent: None,
                    start: 0,
                    end: 0,
                    children_start: 0,
                    children_end: 0,
                    fields_start: NO_FIELDS,
                });
                node_children.push(Vec::new());
                node_child_fields.push(Vec::new());
                node_has_fields.push(false);
                node_my_field.push(0);
                0
            }
        };

        // Flatten per-node children vectors into one contiguous arena slice.
        let total_children: usize = node_children.iter().map(Vec::len).sum();
        let mut children = Vec::with_capacity(total_children);
        let mut child_fields = Vec::new();
        for (idx, list) in node_children.into_iter().enumerate() {
            let start = children.len() as u32;
            children.extend(list);
            let end = children.len() as u32;
            nodes[idx].children_start = start;
            nodes[idx].children_end = end;
            if node_has_fields[idx] {
                nodes[idx].fields_start = child_fields.len() as u32;
                child_fields.extend_from_slice(&node_child_fields[idx]);
            }
        }
        let _ = node_my_field;

        let errors = out
            .errors
            .into_iter()
            .map(|(tok_pos, raw_expected, raw_actual)| {
                let byte_offset = tokens
                    .get(tok_pos as usize)
                    .map(|t| t.start)
                    .unwrap_or(byte_off);
                let expected = if raw_expected >= 0 {
                    S::token_from_u16(raw_expected as u16)
                } else {
                    None
                };
                let actual = if raw_actual >= 0 {
                    S::token_from_u16(raw_actual as u16)
                } else {
                    None
                };
                ParseError {
                    tok_pos,
                    byte_offset,
                    expected,
                    raw_expected,
                    actual,
                    raw_actual,
                }
            })
            .collect();

        Ok(Self {
            root,
            nodes,
            children,
            child_fields,
            tokens,
            dynamic_texts: out.dynamic_texts,
            trivia_flags: trivia_flags.to_vec(),
            errors,
            _schema: PhantomData,
        })
    }

    pub fn root(&self) -> CstNodeRef<'_, S> {
        CstNodeRef {
            tree: self,
            idx: self.root,
        }
    }

    pub fn tokens(&self) -> impl Iterator<Item = CstTokenRef<'_, S>> + '_ {
        (0..self.tokens.len() as u32).map(|idx| CstTokenRef { tree: self, idx })
    }

    pub fn errors(&self) -> &[ParseError<S>] {
        &self.errors
    }

    pub fn token_at_offset(&self, byte_off: u32) -> Option<CstTokenRef<'_, S>> {
        let idx = self.tokens.partition_point(|tk| tk.end <= byte_off);
        let tk = self.tokens.get(idx)?;
        (tk.start <= byte_off && byte_off < tk.end).then_some(CstTokenRef {
            tree: self,
            idx: idx as u32,
        })
    }

    pub fn token_covering_offset(&self, byte_off: u32) -> Option<CstTokenRef<'_, S>> {
        let total_end = self.tokens.last().map_or(0, |t| t.end);
        let ridx = self.tokens.partition_point(|tk| tk.end <= byte_off);
        if let Some(tk) = self.tokens.get(ridx)
            && tk.start < byte_off
            && byte_off < tk.end
        {
            return Some(CstTokenRef {
                tree: self,
                idx: ridx as u32,
            });
        }
        let right_ok = self
            .tokens
            .get(ridx)
            .filter(|tk| tk.start == byte_off && tk.end > byte_off)
            .map(|_| ridx);
        let left_ok = (0..ridx)
            .rev()
            .find(|&i| self.tokens[i].end > self.tokens[i].start)
            .filter(|&i| self.tokens[i].end == byte_off || byte_off >= total_end);
        let is_non_trivia = |i: Option<usize>| {
            i.is_some_and(|idx| !self.is_trivia_id(S::token_to_u16(self.tokens[idx].kind)))
        };
        let chosen = if is_non_trivia(right_ok) {
            right_ok
        } else if is_non_trivia(left_ok) {
            left_ok
        } else {
            right_ok.or(left_ok)
        }?;
        Some(CstTokenRef {
            tree: self,
            idx: chosen as u32,
        })
    }

    fn ancestors_for_span(&self, s: u32, e: u32) -> Vec<CstNodeRef<'_, S>> {
        let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
        let mut out = Vec::new();
        let mut cur = self.root;
        loop {
            out.push(CstNodeRef { tree: self, idx: cur });
            let nd = &self.nodes[cur as usize];
            let next = self.children[nd.children_start as usize..nd.children_end as usize]
                .iter()
                .find_map(|el| match *el {
                    ElementData::Node(sub) => {
                        let sd = &self.nodes[sub as usize];
                        (sd.start <= lo && hi <= sd.end && (lo < hi || sd.start < sd.end))
                            .then_some(sub)
                    }
                    ElementData::Token(_) => None,
                });
            match next {
                Some(sub) => cur = sub,
                None => break,
            }
        }
        out
    }

    pub fn ancestors_at_offset(&self, byte_off: u32) -> Vec<CstNodeRef<'_, S>> {
        let (s, e) = self
            .token_covering_offset(byte_off)
            .map_or((byte_off, byte_off), |t| t.text_range());
        self.ancestors_for_span(s, e)
    }

    pub fn node_at_offset(&self, byte_off: u32) -> CstNodeRef<'_, S> {
        self.ancestors_at_offset(byte_off)
            .pop()
            .unwrap_or_else(|| self.root())
    }

    pub fn covering_node(&self, start_off: u32, end_off: u32) -> CstNodeRef<'_, S> {
        self.ancestors_for_span(start_off, end_off)
            .pop()
            .unwrap_or_else(|| self.root())
    }

    fn describe_token_id(tid: i32) -> String {
        if tid < 0 {
            return "end of file".into();
        }
        let Some(tok) = S::token_from_u16(tid as u16) else {
            return "token".into();
        };
        match S::token_repr(tok) {
            StaticTokenRepr::Fixed(s) => {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('\'');
                for ch in s.chars() {
                    match ch {
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        other => out.push(other),
                    }
                }
                out.push('\'');
                out
            }
            _ => S::token_name(tok).to_owned(),
        }
    }

    pub fn format_diagnostics(&self, filename: &str, src: &str) -> String {
        let li = LineIndex::new(src);
        let mut lines = Vec::with_capacity(self.errors.len());
        for err in &self.errors {
            let act_label = Self::describe_token_id(err.raw_actual);
            let msg = if err.raw_expected >= 0 {
                format!(
                    "expected {}, found {act_label}",
                    Self::describe_token_id(err.raw_expected)
                )
            } else if err.raw_expected == -3 {
                format!("expected expression, found {act_label}")
            } else if err.raw_expected == -2 {
                format!("unexpected {act_label}")
            } else {
                format!("syntax error near {act_label}")
            };
            let (start, end) = if err.raw_actual < 0 {
                (src.len(), src.len())
            } else {
                let mut idx = err.tok_pos as usize;
                while let Some(tk) = self.tokens.get(idx) {
                    if self.is_trivia_id(S::token_to_u16(tk.kind)) {
                        idx += 1;
                    } else {
                        break;
                    }
                }
                self.tokens
                    .get(idx)
                    .map_or((src.len(), src.len()), |tk| (tk.start as usize, tk.end as usize))
            };
            let lc = li.line_col(start);
            let (ls, le) = li.line_span(lc.line - 1);
            let ltext = &src[ls..le];
            let lchars = ltext.chars().count();
            let end_lc = li.line_col(end);
            let raw_len = if end_lc.line == lc.line {
                end_lc.col.saturating_sub(lc.col)
            } else {
                lchars.saturating_sub(lc.col) + 1
            };
            let max_len = lchars.saturating_sub(lc.col) + 1;
            let caret_len = raw_len.max(1).min(max_len);
            let ln_str = lc.line.to_string();
            let pad = " ".repeat(ln_str.len());
            let spaces = " ".repeat(lc.col.saturating_sub(1));
            let carets = "^".repeat(caret_len);
            lines.push(format!(
                "{filename}:{}:{}: error: {msg}\n  {ln_str} | {ltext}\n  {pad} | {spaces}{carets}",
                lc.line, lc.col
            ));
        }
        lines.join("\n")
    }

    pub fn reconstruct(&self) -> String {
        self.root().text()
    }

    pub fn clean_children(&self) -> Vec<CstNodeRef<'_, S>> {
        self.root().children().filter(|n| !n.has_error()).collect()
    }

    fn error_token_start(&self, tok_pos: u32) -> u32 {
        let mut idx = tok_pos as usize;
        while let Some(tk) = self.tokens.get(idx) {
            if self.is_trivia_id(tk.kind_id) {
                idx += 1;
            } else {
                return tk.start;
            }
        }
        self.tokens.last().map_or(0, |tk| tk.end)
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        self.render_node(self.root, 0, &mut out);
        out
    }

    fn is_trivia_id(&self, kind_id: u16) -> bool {
        self.trivia_flags
            .get(kind_id as usize)
            .copied()
            .unwrap_or(0)
            != 0
    }

    fn render_indent(depth: usize, out: &mut String) {
        for _ in 0..depth {
            out.push_str("  ");
        }
    }

    fn render_node(&self, idx: u32, depth: usize, out: &mut String) {
        let nd = &self.nodes[idx as usize];
        Self::render_indent(depth, out);
        let _ = writeln!(out, "{}", S::node_name(nd.kind));
        let slice = &self.children[nd.children_start as usize..nd.children_end as usize];
        for el in slice {
            match *el {
                ElementData::Node(sub) => self.render_node(sub, depth + 1, out),
                ElementData::Token(ti) => {
                    let tk = &self.tokens[ti as usize];
                    Self::render_indent(depth + 1, out);
                    let name = S::token_name(tk.kind);
                    let len = (tk.end - tk.start) as usize;
                    match S::token_repr(tk.kind) {
                        StaticTokenRepr::Fixed(_) => {
                            let _ = writeln!(out, "{name}");
                        }
                        StaticTokenRepr::Repeat(_) | StaticTokenRepr::AffixRepeat(_, _, _) => {
                            let _ = writeln!(out, "{name}({len})");
                        }
                        StaticTokenRepr::Dynamic => {
                            let txt = if tk.dyn_idx >= 0 {
                                self.dynamic_texts
                                    .get(tk.dyn_idx as usize)
                                    .map(String::as_str)
                                    .unwrap_or("")
                            } else {
                                ""
                            };
                            let _ = writeln!(out, "{name}(\"{txt}\")");
                        }
                    }
                }
            }
        }
    }

    fn token_text(&self, idx: u32) -> String {
        let tk = &self.tokens[idx as usize];
        let dyn_text = if tk.dyn_idx >= 0 {
            self.dynamic_texts
                .get(tk.dyn_idx as usize)
                .map(String::as_str)
        } else {
            None
        };
        reconstruct_token_text(S::token_repr(tk.kind), (tk.end - tk.start) as usize, dyn_text)
    }
}

pub struct CstNodeRef<'a, S: SyntaxSchema> {
    tree: &'a CstTree<S>,
    idx: u32,
}

impl<S: SyntaxSchema> Copy for CstNodeRef<'_, S> {}
impl<S: SyntaxSchema> Clone for CstNodeRef<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, S: SyntaxSchema> CstNodeRef<'a, S> {
    fn data(self) -> &'a NodeData<S> {
        &self.tree.nodes[self.idx as usize]
    }

    pub fn kind(self) -> S::Node {
        self.data().kind
    }

    pub fn parent(self) -> Option<CstNodeRef<'a, S>> {
        self.data().parent.map(|idx| CstNodeRef {
            tree: self.tree,
            idx,
        })
    }

    pub fn text_range(self) -> (u32, u32) {
        let d = self.data();
        (d.start, d.end)
    }

    pub fn trimmed_range(self) -> (u32, u32) {
        let mut first: Option<u32> = None;
        let mut last: Option<u32> = None;
        for tk in self.all_tokens() {
            if !tk.is_trivia() {
                let (s, e) = tk.text_range();
                if first.is_none() {
                    first = Some(s);
                }
                last = Some(e);
            }
        }
        match (first, last) {
            (Some(s), Some(e)) => (s, e),
            _ => self.text_range(),
        }
    }

    pub fn text(self) -> String {
        let mut out = String::new();
        for tk in self.all_tokens() {
            out.push_str(&tk.text());
        }
        out
    }

    pub fn non_trivia_text(self) -> String {
        let mut out = String::new();
        for tk in self.all_tokens() {
            if !tk.is_trivia() {
                out.push_str(&tk.text());
            }
        }
        out
    }

    pub fn unwrap_kinds(self, kinds: &[S::Node]) -> CstNodeRef<'a, S> {
        let mut cur = self;
        loop {
            if !kinds.contains(&cur.kind()) {
                return cur;
            }
            let mut kids = cur.children();
            let Some(first) = kids.next() else {
                return cur;
            };
            if kids.next().is_some() {
                return cur;
            }
            cur = first;
        }
    }

    fn has_error_subtree(self) -> bool {
        let err_nd = S::error_node();
        let err_tk = S::error_token();
        if err_nd == Some(self.kind()) {
            return true;
        }
        for el in self.children_with_tokens() {
            match el {
                CstElementRef::Node(sub) => {
                    if sub.has_error_subtree() {
                        return true;
                    }
                }
                CstElementRef::Token(tk) => {
                    if tk.kind() == err_tk {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn has_error(self) -> bool {
        if self.has_error_subtree() {
            return true;
        }
        let (ns, ne) = self.text_range();
        for err in &self.tree.errors {
            let es = self.tree.error_token_start(err.tok_pos);
            if (ns <= es && es < ne) || (ns == ne && es == ns) {
                return true;
            }
        }
        false
    }

    pub fn child_field_id(self, child_idx: usize) -> u16 {
        let d = self.data();
        if d.fields_start == NO_FIELDS {
            return 0;
        }
        let count = (d.children_end - d.children_start) as usize;
        if child_idx >= count {
            return 0;
        }
        self.tree
            .child_fields
            .get(d.fields_start as usize + child_idx)
            .copied()
            .unwrap_or(0)
    }

    pub fn children_by_field(self, field_id: u16) -> Vec<CstNodeRef<'a, S>> {
        let d = self.data();
        if field_id == 0 || d.fields_start == NO_FIELDS {
            return Vec::new();
        }
        let slice = &self.tree.children[d.children_start as usize..d.children_end as usize];
        let mut out = Vec::new();
        for (i, el) in slice.iter().enumerate() {
            if let ElementData::Node(idx) = *el
                && self.child_field_id(i) == field_id
            {
                out.push(CstNodeRef {
                    tree: self.tree,
                    idx,
                });
            }
        }
        out
    }

    pub fn child_by_field(self, field_id: u16) -> Option<CstNodeRef<'a, S>> {
        let d = self.data();
        if field_id == 0 || d.fields_start == NO_FIELDS {
            return None;
        }
        let slice = &self.tree.children[d.children_start as usize..d.children_end as usize];
        for (i, el) in slice.iter().enumerate() {
            if let ElementData::Node(idx) = *el
                && self.child_field_id(i) == field_id
            {
                return Some(CstNodeRef {
                    tree: self.tree,
                    idx,
                });
            }
        }
        None
    }

    pub fn tokens_by_field(self, field_id: u16) -> Vec<CstTokenRef<'a, S>> {
        let d = self.data();
        if field_id == 0 || d.fields_start == NO_FIELDS {
            return Vec::new();
        }
        let slice = &self.tree.children[d.children_start as usize..d.children_end as usize];
        let mut out = Vec::new();
        for (i, el) in slice.iter().enumerate() {
            if let ElementData::Token(idx) = *el
                && self.child_field_id(i) == field_id
            {
                out.push(CstTokenRef {
                    tree: self.tree,
                    idx,
                });
            }
        }
        out
    }

    pub fn token_by_field(self, field_id: u16) -> Option<CstTokenRef<'a, S>> {
        let d = self.data();
        if field_id == 0 || d.fields_start == NO_FIELDS {
            return None;
        }
        let slice = &self.tree.children[d.children_start as usize..d.children_end as usize];
        for (i, el) in slice.iter().enumerate() {
            if let ElementData::Token(idx) = *el
                && self.child_field_id(i) == field_id
            {
                return Some(CstTokenRef {
                    tree: self.tree,
                    idx,
                });
            }
        }
        None
    }

    pub fn children_with_tokens(self) -> impl Iterator<Item = CstElementRef<'a, S>> + 'a {
        let d = self.data();
        let slice = &self.tree.children[d.children_start as usize..d.children_end as usize];
        let tree = self.tree;
        slice.iter().map(move |el| match *el {
            ElementData::Node(idx) => CstElementRef::Node(CstNodeRef { tree, idx }),
            ElementData::Token(idx) => CstElementRef::Token(CstTokenRef { tree, idx }),
        })
    }

    pub fn children(self) -> impl Iterator<Item = CstNodeRef<'a, S>> + 'a {
        self.children_with_tokens().filter_map(|el| match el {
            CstElementRef::Node(n) => Some(n),
            CstElementRef::Token(_) => None,
        })
    }

    pub fn children_of(self, kind: S::Node) -> impl Iterator<Item = CstNodeRef<'a, S>> + 'a {
        self.children().filter(move |n| n.kind() == kind)
    }

    pub fn first_child(self, kind: S::Node) -> Option<CstNodeRef<'a, S>> {
        self.children_of(kind).next()
    }

    pub fn tokens(self) -> impl Iterator<Item = CstTokenRef<'a, S>> + 'a {
        self.children_with_tokens().filter_map(|el| match el {
            CstElementRef::Token(t) if !t.is_trivia() => Some(t),
            _ => None,
        })
    }

    pub fn first_token(self, kind: S::Token) -> Option<CstTokenRef<'a, S>> {
        self.tokens().find(|t| t.kind() == kind)
    }

    pub fn all_tokens(self) -> Vec<CstTokenRef<'a, S>> {
        let mut out = Vec::new();
        self.collect_all_tokens(&mut out);
        out
    }

    fn collect_all_tokens(self, out: &mut Vec<CstTokenRef<'a, S>>) {
        for el in self.children_with_tokens() {
            match el {
                CstElementRef::Token(t) => out.push(t),
                CstElementRef::Node(n) => n.collect_all_tokens(out),
            }
        }
    }

    pub fn cast<A: AstNode<'a, S>>(self) -> Option<A> {
        A::cast(self)
    }

    pub fn children_as<A: AstNode<'a, S> + 'a>(self) -> impl Iterator<Item = A> + 'a {
        self.children().filter_map(A::cast)
    }

    pub fn first_child_as<A: AstNode<'a, S> + 'a>(self) -> Option<A> {
        self.children_as::<A>().next()
    }
}

pub struct CstTokenRef<'a, S: SyntaxSchema> {
    tree: &'a CstTree<S>,
    idx: u32,
}

impl<S: SyntaxSchema> Copy for CstTokenRef<'_, S> {}
impl<S: SyntaxSchema> Clone for CstTokenRef<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, S: SyntaxSchema> CstTokenRef<'a, S> {
    fn data(self) -> &'a TokenData<S> {
        &self.tree.tokens[self.idx as usize]
    }

    pub fn kind(self) -> S::Token {
        self.data().kind
    }

    pub fn is_trivia(self) -> bool {
        self.tree.is_trivia_id(self.data().kind_id)
    }

    pub fn text_range(self) -> (u32, u32) {
        let d = self.data();
        (d.start, d.end)
    }

    pub fn text(self) -> String {
        self.tree.token_text(self.idx)
    }
}

pub enum CstElementRef<'a, S: SyntaxSchema> {
    Node(CstNodeRef<'a, S>),
    Token(CstTokenRef<'a, S>),
}

/// Precompiled zero-runtime-compilation frontend holding parsed `"TLX2"` + `"TPX1"` tables.
#[derive(Clone, Debug)]
pub struct CompiledFrontend<S: SyntaxSchema> {
    lexer: DfaTable,
    parser: ParserTable,
    _schema: PhantomData<S>,
}

impl<S: SyntaxSchema> CompiledFrontend<S> {
    pub fn from_bytes(tlx2: &[u8], tpx1: &[u8]) -> Result<Self, String> {
        let lexer = DfaTable::parse(tlx2)?;
        let parser = ParserTable::parse(tpx1)?;
        Ok(Self {
            lexer,
            parser,
            _schema: PhantomData,
        })
    }

    pub fn lexer_table(&self) -> &DfaTable {
        &self.lexer
    }

    pub fn parser_table(&self) -> &ParserTable {
        &self.parser
    }

    pub fn lex(&self, src: &str, init_mode: S::Mode) -> Result<TypedLexStream<S>, String> {
        let err_kid = S::token_to_u16(S::error_token());
        let (raw_toks, dynamic_texts) =
            self.lexer
                .lex_all(src, S::mode_to_u8(init_mode) as usize, err_kid);
        let mut tokens = Vec::with_capacity(raw_toks.len());
        let mut dyn_i = 0i32;
        for (kid, len) in raw_toks {
            let kind = S::token_from_u16(kid)
                .ok_or_else(|| format!("CST lex: unknown token kind id {kid}"))?;
            let dyn_idx = if S::token_repr(kind).is_dynamic() {
                let cur = dyn_i;
                dyn_i += 1;
                cur
            } else {
                -1
            };
            tokens.push(TypedToken { kind, len, dyn_idx });
        }
        Ok(TypedLexStream {
            tokens,
            dynamic_texts,
        })
    }

    pub fn parse(&self, src: &str, init_mode: S::Mode) -> Result<CstTree<S>, String> {
        let err_kid = S::token_to_u16(S::error_token());
        let out = parser_rt::parse_source(
            &self.lexer,
            &self.parser,
            src,
            S::mode_to_u8(init_mode) as usize,
            err_kid,
        );
        CstTree::from_parse_output(out, &self.parser.trivia_flags, self.parser.root_rule)
    }
}

/// 1-based line and Unicode scalar column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCol {
    pub line: usize,
    pub col: usize,
}

/// 0-based line and UTF-16 code unit character offset (LSP protocol).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LspPos {
    pub line: usize,
    pub character: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LspRange {
    pub start: LspPos,
    pub end: LspPos,
}

/// UTF-8 byte offset <-> `LineCol` / UTF-16 `LspPos` index.
#[derive(Clone, Debug)]
pub struct LineIndex<'a> {
    src: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(src: &'a str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { src, line_starts }
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    pub fn line_span(&self, line_0: usize) -> (usize, usize) {
        let l = line_0.min(self.line_starts.len() - 1);
        let start = self.line_starts[l];
        let mut end = self.line_starts.get(l + 1).copied().unwrap_or(self.src.len());
        let bytes = self.src.as_bytes();
        if end > start && bytes[end - 1] == b'\n' {
            end -= 1;
        }
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
        (start, end)
    }

    pub fn line_text(&self, line_0: usize) -> &'a str {
        let (s, e) = self.line_span(line_0);
        &self.src[s..e]
    }

    fn line_and_counts(&self, byte_off: usize) -> (usize, usize, usize) {
        let off = byte_off.min(self.src.len());
        let l = self.line_starts.partition_point(|&s| s <= off).saturating_sub(1);
        let mut i = self.line_starts[l];
        let bytes = self.src.as_bytes();
        let (mut chars, mut utf16) = (0usize, 0usize);
        while i < off {
            let b = bytes[i];
            if b < 0x80 {
                i += 1;
                chars += 1;
                utf16 += 1;
            } else if b < 0xC0 {
                i += 1;
            } else if b < 0xE0 {
                i = (i + 2).min(off);
                chars += 1;
                utf16 += 1;
            } else if b < 0xF0 {
                i = (i + 3).min(off);
                chars += 1;
                utf16 += 1;
            } else {
                i = (i + 4).min(off);
                chars += 1;
                utf16 += 2;
            }
        }
        (l, chars, utf16)
    }

    pub fn line_col(&self, byte_off: usize) -> LineCol {
        let (l, chars, _) = self.line_and_counts(byte_off);
        LineCol {
            line: l + 1,
            col: chars + 1,
        }
    }

    pub fn lsp_pos(&self, byte_off: usize) -> LspPos {
        let (l, _, utf16) = self.line_and_counts(byte_off);
        LspPos {
            line: l,
            character: utf16,
        }
    }

    pub fn lsp_range(&self, start_off: usize, end_off: usize) -> LspRange {
        let (lo, hi) = if start_off <= end_off {
            (start_off, end_off)
        } else {
            (end_off, start_off)
        };
        LspRange {
            start: self.lsp_pos(lo),
            end: self.lsp_pos(hi),
        }
    }

    pub fn offset_of(&self, pos: LspPos) -> usize {
        if pos.line >= self.line_starts.len() {
            return self.src.len();
        }
        let (mut i, le) = self.line_span(pos.line);
        let bytes = self.src.as_bytes();
        let mut u16_acc = 0usize;
        while i < le && u16_acc < pos.character {
            let b = bytes[i];
            let (step, u16_step) = if b < 0x80 {
                (1, 1)
            } else if b < 0xC0 {
                (1, 0)
            } else if b < 0xE0 {
                (2, 1)
            } else if b < 0xF0 {
                (3, 1)
            } else {
                (4, 2)
            };
            if u16_acc + u16_step > pos.character {
                break;
            }
            i = (i + step).min(le);
            u16_acc += u16_step;
        }
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(u16)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Tok {
        Let = 0,
        Ident = 1,
        Spaces = 2,
        Error = 3,
    }

    #[repr(u16)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Nd {
        Root = 0,
        Binding = 1,
    }

    #[repr(u8)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[allow(dead_code)]
    enum Mode {
        Normal = 0,
    }

    #[derive(Clone, Copy)]
    struct TestSchema;

    impl SyntaxSchema for TestSchema {
        type Token = Tok;
        type Node = Nd;
        type Mode = Mode;

        fn token_from_u16(id: u16) -> Option<Tok> {
            match id {
                0 => Some(Tok::Let),
                1 => Some(Tok::Ident),
                2 => Some(Tok::Spaces),
                3 => Some(Tok::Error),
                _ => None,
            }
        }
        fn token_to_u16(tok: Tok) -> u16 {
            tok as u16
        }
        fn token_name(tok: Tok) -> &'static str {
            match tok {
                Tok::Let => "Let",
                Tok::Ident => "Ident",
                Tok::Spaces => "Spaces",
                Tok::Error => "Error",
            }
        }
        fn token_repr(tok: Tok) -> StaticTokenRepr {
            match tok {
                Tok::Let => StaticTokenRepr::Fixed("let"),
                Tok::Ident => StaticTokenRepr::Dynamic,
                Tok::Spaces => StaticTokenRepr::Repeat(" "),
                Tok::Error => StaticTokenRepr::Dynamic,
            }
        }
        fn error_token() -> Tok {
            Tok::Error
        }
        fn node_from_u16(id: u16) -> Option<Nd> {
            match id {
                0 => Some(Nd::Root),
                1 => Some(Nd::Binding),
                _ => None,
            }
        }
        fn node_to_u16(node: Nd) -> u16 {
            node as u16
        }
        fn node_name(node: Nd) -> &'static str {
            match node {
                Nd::Root => "Root",
                Nd::Binding => "Binding",
            }
        }
        fn mode_to_u8(mode: Mode) -> u8 {
            mode as u8
        }
    }

    struct BindingNode<'a>(CstNodeRef<'a, TestSchema>);
    impl<'a> AstNode<'a, TestSchema> for BindingNode<'a> {
        fn can_cast(kind: Nd) -> bool {
            kind == Nd::Binding
        }
        fn cast(node: CstNodeRef<'a, TestSchema>) -> Option<Self> {
            Self::can_cast(node.kind()).then_some(Self(node))
        }
        fn syntax(&self) -> CstNodeRef<'a, TestSchema> {
            self.0
        }
    }

    #[test]
    fn arena_cst_tree_roundtrip_and_typed_cast() {
        let out = parser_rt::ParseRunOutput {
            events: vec![
                (0, 0), // Start Root
                (2, 0), // "  "
                (0, 1), // Start Binding
                (2, 1), // "let"
                (2, 2), // " "
                (2, 3), // "foo"
                (1, 0), // Finish Binding
                (2, 4), // " "
                (1, 0), // Finish Root
            ],
            tokens: vec![(2, 2), (0, 3), (2, 1), (1, 3), (2, 1)],
            dynamic_texts: vec!["foo".into()],
            errors: vec![],
        };
        let tree = CstTree::<TestSchema>::from_parse_output(out, &[0, 0, 1, 0], 0).unwrap();
        assert_eq!(tree.reconstruct(), "  let foo ");
        assert_eq!(tree.root().text_range(), (0, 10));
        assert_eq!(tree.root().trimmed_range(), (2, 9));
        let b = tree.root().first_child_as::<BindingNode>().unwrap();
        assert_eq!(b.syntax().parent().unwrap().kind(), Nd::Root);
        assert_eq!(b.syntax().first_token(Tok::Ident).unwrap().text(), "foo");
        assert_eq!(
            tree.render(),
            "Root\n  Spaces(2)\n  Binding\n    Let\n    Spaces(1)\n    Ident(\"foo\")\n  Spaces(1)\n"
        );
    }

    #[test]
    fn lsp_line_index_offset_navigation_and_diagnostics() {
        let src = "let a = \"甲😀\";\r\nnext";
        let li = LineIndex::new(src);
        assert_eq!(li.line_count(), 2);
        assert_eq!(li.line_text(0), "let a = \"甲😀\";");
        assert_eq!(li.line_text(1), "next");
        // Byte offset right after emoji (9 + 3 + 4 = 16)
        let after_emoji = src.find("\";").unwrap();
        assert_eq!(after_emoji, 16);
        assert_eq!(li.line_col(after_emoji), LineCol { line: 1, col: 12 });
        assert_eq!(li.lsp_pos(after_emoji), LspPos { line: 0, character: 12 });
        assert_eq!(li.offset_of(LspPos { line: 0, character: 12 }), after_emoji);
        // Mid-surrogate offset clamps to start of emoji (byte 12, utf16 10)
        assert_eq!(li.offset_of(LspPos { line: 0, character: 11 }), 12);
        assert_eq!(li.offset_of(LspPos { line: 1, character: 2 }), src.find("next").unwrap() + 2);

        let out = parser_rt::ParseRunOutput {
            events: vec![
                (0, 0),
                (2, 0),
                (0, 1),
                (2, 1),
                (2, 2),
                (2, 3),
                (1, 0),
                (2, 4),
                (1, 0),
            ],
            tokens: vec![(2, 2), (0, 3), (2, 1), (1, 3), (2, 1)],
            dynamic_texts: vec!["foo".into()],
            errors: vec![(3, 0, 1)],
        };
        let tree = CstTree::<TestSchema>::from_parse_output(out, &[0, 0, 1, 0], 0).unwrap();
        assert_eq!(tree.token_at_offset(6).unwrap().text(), "foo");
        assert_eq!(tree.token_covering_offset(9).unwrap().text(), "foo");
        assert_eq!(tree.node_at_offset(7).kind(), Nd::Binding);
        let anc: Vec<_> = tree.ancestors_at_offset(7).into_iter().map(|n| n.kind()).collect();
        assert_eq!(anc, vec![Nd::Root, Nd::Binding]);
        assert_eq!(tree.covering_node(2, 8).kind(), Nd::Binding);
        assert_eq!(tree.covering_node(1, 9).kind(), Nd::Root);
        let formatted = tree.format_diagnostics("demo.test", "  let foo ");
        assert!(formatted.contains("demo.test:1:7: error: expected 'let', found Ident"), "{formatted}");
        assert!(formatted.contains("^^^"), "{formatted}");
    }

    #[test]
    fn named_fields_and_cst_helpers() {
        use crate::parser_rt::EV_TOKEN;
        let out = parser_rt::ParseRunOutput {
            events: vec![
                (EV_START, 0),       // Root
                (EV_START, 1),       // Binding (good)
                (EV_TOKEN, 0),       // "  " (leading trivia, field 0)
                (EV_FIELD_ENTER, 1), // field 1 = name
                (EV_TOKEN, 1),       // "let"
                (EV_FIELD_EXIT, 0),
                (EV_TOKEN, 2),       // " "
                (EV_FIELD_ENTER, 2), // field 2 = val
                (EV_TOKEN, 3),       // "foo"
                (EV_FIELD_EXIT, 0),
                (EV_FINISH, 0),      // Binding
                (EV_START, 1),       // Binding (with error)
                (EV_TOKEN, 4),       // "let"
                (EV_FINISH, 0),
                (EV_FINISH, 0),      // Root
            ],
            tokens: vec![(2, 2), (0, 3), (2, 1), (1, 3), (0, 3)],
            dynamic_texts: vec!["foo".into()],
            errors: vec![(4, 1, -1)],
        };
        let tree = CstTree::<TestSchema>::from_parse_output(out, &[0, 0, 1, 0], 0).unwrap();
        let bindings: Vec<_> = tree.root().children().collect();
        assert_eq!(bindings.len(), 2);
        let b0 = bindings[0];
        let b1 = bindings[1];
        assert_eq!(b0.child_field_id(0), 0); // leading trivia stayed unlabeled
        assert_eq!(b0.child_field_id(1), 1);
        assert_eq!(b0.child_field_id(3), 2);
        assert_eq!(b0.token_by_field(1).unwrap().text(), "let");
        assert_eq!(b0.token_by_field(2).unwrap().text(), "foo");
        assert!(b0.token_by_field(3).is_none());
        assert_eq!(b0.non_trivia_text(), "letfoo");
        assert_eq!(tree.root().unwrap_kinds(&[Nd::Root]).kind(), Nd::Root);
        assert!(!b0.has_error());
        assert!(b1.has_error());
        assert!(tree.root().has_error());
        assert_eq!(tree.clean_children().len(), 1);
    }
}
