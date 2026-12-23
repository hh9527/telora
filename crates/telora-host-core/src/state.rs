//! Pure-Rust state machine & algorithms backing both Wasmtime and wasm32-unknown-unknown Telora hosts.
use crate::{
    error_codes::{ERROR_CYCLE, error_code_message},
    host_util::{
        FmtNode, SourceLines, fmt_nodes_eq, normalize_lexical_path, render_fmt, scan_fmt_template,
        uri_decode, uri_encode,
    },
    json_text::Writer,
    loc,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use telora_data::{
    DataLimits,
    data_plan::Format,
    json::{self, JsonKind, TemporalKind},
    source::{LineIndex, SourceDatabase},
    toml::{self, TomlKind},
    yaml::{self, YamlKind},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostSourceInfo {
    pub id: u32,
    pub name: String,
    #[serde(default)]
    pub lines: Vec<[u32; 2]>,
    #[serde(default)]
    pub module: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostGlobalInfo {
    #[serde(default)]
    pub symbol: u32,
    pub name: String,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default)]
    pub node: u32,
    #[serde(default)]
    pub loc: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostManifestMeta {
    #[serde(default)]
    pub sources: Vec<HostSourceInfo>,
    #[serde(default)]
    pub globals: Vec<HostGlobalInfo>,
}

#[derive(Clone, Debug)]
pub struct DiagRecord {
    pub severity: i32, // 0 = Error, 1 = Warning, 2 = Info
    pub message: String,
    pub locs: Vec<i64>,
    pub init_root: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct BlameRecord {
    pub message: String,
    pub locs: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HostSourcePoint {
    pub line: usize,
    pub column: usize,
    pub offset: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HostSourceLoc {
    pub source: String,
    pub start: HostSourcePoint,
    pub end: HostSourcePoint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDiagnostic {
    pub severity: i32,
    pub message: String,
    pub locs: Vec<HostSourceLoc>,
}

pub struct HostState {
    pub sources: Vec<HostSourceInfo>,
    pub globals: Vec<HostGlobalInfo>,
    pub line_indices: Vec<(u32, SourceLines)>,
    pub regexes: Vec<regex::Regex>,
    pub fmts: Vec<FmtNode>,
    pub blames: Vec<BlameRecord>,
    pub hashes: Vec<telora_sha256::Context>,
    pub diagnostics: Vec<DiagRecord>,
    pub diag_scopes: Vec<usize>,
    pub captured_diags: Vec<DiagRecord>,
    pub last_json_blame: Option<i32>,
    pub current_init_root: i32,
    pub active_globals: Vec<u32>,
    pub service_metadata: BTreeMap<String, String>,
    pub build_information: BTreeMap<String, String>,
}

impl Default for HostState {
    fn default() -> Self {
        Self::new()
    }
}

impl HostState {
    pub fn new() -> Self {
        Self {
            sources: Vec::new(),
            globals: Vec::new(),
            line_indices: Vec::new(),
            regexes: Vec::new(),
            fmts: vec![FmtNode::Empty],
            blames: Vec::new(),
            hashes: Vec::new(),
            diagnostics: Vec::new(),
            diag_scopes: Vec::new(),
            captured_diags: Vec::new(),
            last_json_blame: None,
            current_init_root: -1,
            active_globals: Vec::new(),
            service_metadata: BTreeMap::new(),
            build_information: BTreeMap::new(),
        }
    }

    pub fn load_manifest_metadata(&mut self, meta: HostManifestMeta) {
        self.sources = meta.sources;
        self.globals = meta.globals;
        self.line_indices = self
            .sources
            .iter()
            .map(|s| (s.id, SourceLines::Ranges(s.lines.clone())))
            .collect();
    }

    pub fn register_virtual_source(&mut self, name: &str, bytes: &[u8]) -> u32 {
        let sid = self.sources.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        if let Ok(text) = core::str::from_utf8(bytes) {
            let lines = LineIndex::new(text)
                .map(|idx| idx.ranges().collect())
                .unwrap_or_default();
            if let Ok(lidx) = LineIndex::new(text) {
                self.line_indices.push((sid, SourceLines::Text(lidx)));
            }
            self.sources.push(HostSourceInfo {
                id: sid,
                name: name.to_owned(),
                lines,
                module: None,
            });
        }
        sid
    }

    pub fn register_unpartitioned_source(&mut self, sid: u32, name: &str) {
        self.line_indices.retain(|(id, _)| *id != sid);
        if !self.sources.iter().any(|s| s.id == sid) {
            self.sources.push(HostSourceInfo {
                id: sid,
                name: name.to_owned(),
                lines: Vec::new(),
                module: None,
            });
        }
    }

    pub fn reset_request(&mut self, init_blames_len: usize) {
        self.diagnostics.clear();
        self.blames.truncate(init_blames_len);
        self.diag_scopes.clear();
        self.captured_diags.clear();
        self.last_json_blame = None;
        self.current_init_root = -1;
        self.active_globals.clear();
    }

    pub fn push_diag(&mut self, severity: i32, message: impl Into<String>, locs: Vec<i64>) {
        self.diagnostics.push(DiagRecord {
            severity,
            message: message.into(),
            locs,
            init_root: (self.current_init_root >= 0).then_some(self.current_init_root as u32),
        });
    }

    pub fn push_error(&mut self, message: impl Into<String>, loc_val: i64) {
        self.push_diag(0, message, if loc_val != 0 { vec![loc_val] } else { vec![] });
    }

    pub fn record_json_blame(&mut self, message: String, call_loc: i64, subj_loc: i64) {
        let locs = if subj_loc != 0 && subj_loc != call_loc {
            vec![call_loc, subj_loc]
        } else if call_loc != 0 {
            vec![call_loc]
        } else {
            vec![]
        };
        self.blames.push(BlameRecord { message, locs });
        self.last_json_blame = Some(self.blames.len() as i32);
    }

    pub fn fail_bytes(&mut self, loc_val: i64, bytes: &[u8]) {
        let msg = String::from_utf8_lossy(bytes).into_owned();
        self.push_error(msg, loc_val);
    }

    pub fn fail_code(&mut self, loc_val: i64, code: i32) {
        let msg = if code == ERROR_CYCLE && !self.active_globals.is_empty() {
            let chain: Vec<&str> = self
                .active_globals
                .iter()
                .filter_map(|&idx| self.globals.get(idx as usize).map(|g| g.name.as_str()))
                .collect();
            if chain.is_empty() {
                error_code_message(code).to_owned()
            } else {
                format!("{}: {}", error_code_message(code), chain.join(" -> "))
            }
        } else {
            error_code_message(code).to_owned()
        };
        self.push_error(msg, loc_val);
    }

    pub fn warn_bytes(&mut self, loc_val: i64, bytes: &[u8]) {
        let msg = String::from_utf8_lossy(bytes).into_owned();
        let locs = if loc_val != 0 { vec![loc_val] } else { vec![] };
        self.push_diag(1, msg, locs);
    }

    pub fn blame_new(&mut self, loc_val: i64, bytes: &[u8]) -> i32 {
        let message = String::from_utf8_lossy(bytes).into_owned();
        let locs = if loc_val != 0 { vec![loc_val] } else { vec![] };
        self.blames.push(BlameRecord { message, locs });
        self.blames.len() as i32
    }

    pub fn blame_add_subject(&mut self, id: i32, subj_loc: i64) {
        if subj_loc != 0
            && let Some(idx) = (id as usize).checked_sub(1)
            && let Some(rec) = self.blames.get_mut(idx)
        {
            rec.locs.push(subj_loc);
        }
    }

    pub fn blame_raise(&mut self, call_loc: i64, id: i32, severity: i32) {
        if let Some(idx) = (id as usize).checked_sub(1)
            && let Some(rec) = self.blames.get(idx).cloned()
        {
            let locs = if call_loc != 0 {
                let mut out = vec![call_loc];
                out.extend(rec.locs.into_iter().skip(1));
                out
            } else {
                rec.locs
            };
            self.push_diag(severity, rec.message, locs);
        }
    }

    pub fn blame_message(&self, id: i32) -> &[u8] {
        (id as usize)
            .checked_sub(1)
            .and_then(|idx| self.blames.get(idx))
            .map(|b| b.message.as_bytes())
            .unwrap_or(b"")
    }

    pub fn blame_with_message(&mut self, id: i32, bytes: &[u8]) -> i32 {
        let message = String::from_utf8_lossy(bytes).into_owned();
        let locs = (id as usize)
            .checked_sub(1)
            .and_then(|idx| self.blames.get(idx))
            .map(|b| b.locs.clone())
            .unwrap_or_default();
        self.blames.push(BlameRecord { message, locs });
        self.blames.len() as i32
    }

    pub fn blame_from_last_json(&mut self) -> i32 {
        self.last_json_blame.take().unwrap_or(0)
    }

    pub fn diag_enter(&mut self) {
        let mark = self.diagnostics.len();
        self.diag_scopes.push(mark);
    }

    pub fn diag_leave_count(&mut self) -> i32 {
        let start = self.diag_scopes.pop().unwrap_or(0);
        let drained = self.diagnostics.split_off(start);
        let len = drained.len() as i32;
        self.captured_diags = drained;
        len
    }

    pub fn diag_captured_severity(&self, idx: i32) -> i32 {
        self.captured_diags
            .get(idx as usize)
            .map_or(0, |d| d.severity)
    }

    pub fn diag_captured_msg(&self, idx: i32) -> (&[u8], i64) {
        self.captured_diags
            .get(idx as usize)
            .map(|d| (d.message.as_bytes(), d.locs.first().copied().unwrap_or(0)))
            .unwrap_or((b"", 0))
    }

    pub fn diag_captured_loc_count(&self, idx: i32) -> i32 {
        self.captured_diags
            .get(idx as usize)
            .map_or(0, |d| d.locs.len() as i32)
    }

    pub fn diag_captured_loc(&self, idx: i32, k: i32) -> i64 {
        self.captured_diags
            .get(idx as usize)
            .and_then(|d| d.locs.get(k as usize).copied())
            .unwrap_or(0)
    }

    pub fn source_name(&self, packed_loc: i64) -> &[u8] {
        let (src, _, _) = loc::unpack(packed_loc);
        self.sources
            .iter()
            .find(|s| s.id == src)
            .map(|s| s.name.as_bytes())
            .unwrap_or(b"")
    }

    pub fn source_coords(&self, packed_loc: i64, kind: i32) -> i64 {
        let (src, start, end) = loc::unpack(packed_loc);
        let pt = if kind >= 2 { end } else { start };
        if kind == 1 || kind == 3 {
            return pt as i64;
        }
        self.line_indices
            .iter()
            .find(|(id, _)| *id == src)
            .map_or(0, |(_, idx)| idx.line_col(pt).0 as i64)
    }

    pub fn global_enter(&mut self, idx: i32) {
        if let Ok(u) = u32::try_from(idx) {
            self.active_globals.push(u);
        }
    }

    pub fn global_leave(&mut self) {
        self.active_globals.pop();
    }

    pub fn publish_info(&mut self, kind: i32, name: &str, value: &str) -> i32 {
        if name.is_empty() {
            return 0;
        }
        let map = if kind == 0 {
            &mut self.service_metadata
        } else {
            &mut self.build_information
        };
        if map.contains_key(name) {
            return 0;
        }
        map.insert(name.to_owned(), value.to_owned());
        1
    }

    pub fn str_replace(a: &str, p: &str, t: &str) -> String {
        a.replace(p, t)
    }

    pub fn str_split(a: &str, sep: &str, mode: i32) -> Vec<String> {
        if mode == 1 {
            a.split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
                .collect()
        } else {
            a.split(sep).map(str::to_owned).collect()
        }
    }

    pub fn str_transform(input: &str, op: i32, n: i64, prefix: &str) -> String {
        match op {
            0 => {
                let spaces = " ".repeat(n.max(0).min(1024) as usize);
                let mut out = String::new();
                for line in input.split_inclusive('\n') {
                    if line != "\n" && line != "\r\n" {
                        out.push_str(&spaces);
                    }
                    out.push_str(line);
                }
                out
            }
            1 => {
                let mut out = input.to_owned();
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out
            }
            2 => {
                let mut out = String::new();
                for line in input.split_inclusive('\n') {
                    if let Some(pos) = line.find(prefix)
                        && line[..pos].chars().all(|c| c == ' ' || c == '\t')
                    {
                        out.push_str(&line[pos + prefix.len()..]);
                    } else {
                        out.push_str(line);
                    }
                }
                out
            }
            _ => input.to_owned(),
        }
    }

    pub fn fmt_write_str(&mut self, f: i32, text: String) -> i32 {
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::Str(f as u32, text));
        id
    }

    pub fn fmt_write_int(&mut self, f: i32, v: i64) -> i32 {
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::Int(f as u32, v));
        id
    }

    pub fn fmt_write_float(&mut self, f: i32, v: f64, json_mode: i32) -> i32 {
        if json_mode != 0 && !v.is_finite() {
            self.push_error("JSON cannot represent non-finite float", 0);
            return -1;
        }
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::Float(f as u32, v, json_mode != 0));
        id
    }

    pub fn fmt_encode_json_str(&mut self, f: i32, text: String) -> i32 {
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::JsonStr(f as u32, text));
        id
    }

    pub fn fmt_write_fmt(&mut self, f: i32, other: i32) -> i32 {
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::Concat(f as u32, other as u32));
        id
    }

    pub fn fmt_concat(&mut self, strings: Vec<String>, items: Vec<u32>) -> i32 {
        let id = self.fmts.len() as i32;
        self.fmts.push(FmtNode::Template(strings, items));
        id
    }

    pub fn fmt_render(&self, f: i32) -> String {
        let mut out = String::new();
        render_fmt(&self.fmts, f as u32, &mut out);
        out
    }

    pub fn fmt_eq(&self, a: i32, b: i32) -> i32 {
        i32::from(fmt_nodes_eq(&self.fmts, a as u32, b as u32))
    }

    pub fn fmt_prepare(&mut self, src: &str, loc_val: i64) -> Option<Vec<String>> {
        match scan_fmt_template(src) {
            Ok(parts) => Some(parts),
            Err(msg) => {
                self.push_error(msg, loc_val);
                None
            }
        }
    }

    pub fn regex_compile(&mut self, pattern: &str, loc_val: i64) -> i32 {
        match regex::Regex::new(pattern) {
            Ok(re) => {
                let id = self.regexes.len() as i32;
                self.regexes.push(re);
                id
            }
            Err(err) => {
                self.push_error(format!("invalid regular expression: {err}"), loc_val);
                -1
            }
        }
    }

    pub fn regex_is_match(&self, id: i32, text: &str) -> i32 {
        i32::from(
            self.regexes
                .get(id as usize)
                .is_some_and(|re| re.is_match(text)),
        )
    }

    pub fn regex_group_span(&self, id: i32, text: &str, s: i32, gname: &str) -> i64 {
        let Some(re) = self.regexes.get(id as usize) else {
            return -2;
        };
        let Some(caps) = re.captures(text) else {
            return -2;
        };
        let Some(m) = caps.name(gname) else {
            return -1;
        };
        let ms = s + m.start() as i32;
        let me = s + m.end() as i32;
        ((ms as i64) << 32) | (me as i64 & 0xffff_ffff)
    }

    pub fn regex_eq(&self, a: i32, b: i32) -> i32 {
        i32::from(
            self.regexes
                .get(a as usize)
                .zip(self.regexes.get(b as usize))
                .is_some_and(|(x, y)| x.as_str() == y.as_str()),
        )
    }

    pub fn regex_check_fields(&mut self, loc_val: i64, id: i32, fields: Vec<String>) -> i32 {
        let expected: BTreeSet<String> = fields.into_iter().collect();
        let captured: Option<BTreeSet<String>> = self
            .regexes
            .get(id as usize)
            .map(|re| re.capture_names().flatten().map(str::to_owned).collect());
        if captured.as_ref() == Some(&expected) {
            1
        } else {
            self.push_error("captures must match struct fields", loc_val);
            0
        }
    }

    pub fn hash_sha256(bytes: &[u8]) -> String {
        telora_sha256::hex(bytes)
    }

    pub fn hash_new(&mut self) -> i32 {
        let mut ctx = telora_sha256::Context::default();
        ctx.update(b"telora.hash\0\x01");
        let id = self.hashes.len() as i32;
        self.hashes.push(ctx);
        id
    }

    pub fn hash_update(&mut self, id: i32, kind: i32, data: &[u8], int_val: i64) -> i32 {
        let mut ctx = self.hashes[id as usize].clone();
        match kind {
            0 => {
                ctx.update(&[1]);
                ctx.update(&(data.len() as u64).to_be_bytes());
                ctx.update(data);
            }
            1 => {
                ctx.update(&[2]);
                ctx.update(&(data.len() as u64).to_be_bytes());
                ctx.update(data);
            }
            2 => {
                ctx.update(&[3]);
                ctx.update(&int_val.to_be_bytes());
            }
            _ => {}
        }
        let next_id = self.hashes.len() as i32;
        self.hashes.push(ctx);
        next_id
    }

    pub fn hash_finish(&self, id: i32) -> [u8; 32] {
        self.hashes[id as usize].clone().finish()
    }

    pub fn hash_eq(&self, a: i32, b: i32) -> i32 {
        i32::from(self.hashes.get(a as usize) == self.hashes.get(b as usize))
    }

    pub fn path_op(op: i32, input: &str) -> Option<String> {
        match op {
            0 => Some(normalize_lexical_path(input)),
            1 => {
                let norm = normalize_lexical_path(input);
                match norm.as_str() {
                    "." | "/" => None,
                    v => Some(match v.rfind('/') {
                        Some(0) => "/".into(),
                        Some(idx) => v[..idx].into(),
                        None => ".".into(),
                    }),
                }
            }
            2 => {
                let norm = normalize_lexical_path(input);
                match norm.as_str() {
                    "." | "/" | ".." => None,
                    v => v.rsplit('/').next().map(|s| s.into()),
                }
            }
            3 => Some(uri_encode(input)),
            4 => uri_decode(input),
            _ => None,
        }
    }

    pub fn path_join(parts: &[String]) -> String {
        let mut start = 0;
        for (i, p) in parts.iter().enumerate() {
            if p.starts_with('/') {
                start = i;
            }
        }
        let mut joined = String::new();
        let mut empty = true;
        let mut slash = false;
        for p in &parts[start..] {
            if !empty && !slash {
                joined.push('/');
                slash = true;
            }
            joined.push_str(p);
            if !p.is_empty() {
                empty = false;
                slash = p.ends_with('/');
            }
        }
        normalize_lexical_path(&joined)
    }

    /// Parse JSON using `telora-data` and serialize post-order construction plan into a compact binary stream.
    pub fn json_parse_plan(
        &mut self,
        bytes: &[u8],
        source_name: &str,
        src_id: Option<u32>,
        fallback_loc: i64,
        record_blame_call_loc: Option<i64>,
    ) -> Result<Vec<u8>, String> {
        self.data_parse_plan(
            Format::Json,
            bytes,
            source_name,
            src_id,
            fallback_loc,
            record_blame_call_loc,
        )
    }

    /// Parse JSON, YAML, or TOML using `telora-data` and serialize post-order construction plan into a compact binary stream.
    ///
    /// Binary stream format:
    /// - Header: `node_count: u32 LE`, `root_idx: u32 LE`
    /// - Per node: `node_loc: i64 LE`, `tag: u8`, payload:
    ///   - `0`: Null
    ///   - `1`: Bool(true)
    ///   - `2`: Bool(false)
    ///   - `3`: Int (`i64 LE`)
    ///   - `4`: Float (`f64 bits LE`)
    ///   - `5`: String (`len: u32 LE`, UTF-8 bytes)
    ///   - `6`: Array (`len: u32 LE`, child indices `u32 LE`)
    ///   - `7`: Object (`len: u32 LE`, sorted `(key_loc: i64 LE, klen: u32 LE, kbytes, val_idx: u32 LE)`)
    ///   - `8`: Bytes (`len: u32 LE`, raw bytes)
    ///   - `9..=12`: LocalDate / LocalTime / LocalDateTime / OffsetDateTime (`len: u32 LE`, UTF-8 bytes)
    pub fn data_parse_plan(
        &mut self,
        format: Format,
        bytes: &[u8],
        source_name: &str,
        src_id: Option<u32>,
        fallback_loc: i64,
        record_blame_call_loc: Option<i64>,
    ) -> Result<Vec<u8>, String> {
        let prefix = match format {
            Format::Json => "<json string>",
            Format::Yaml => "<yaml string>",
            Format::Toml => "<toml string>",
        };
        let input = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                if let Some(call_loc) = record_blame_call_loc {
                    self.record_json_blame(format!("{prefix}: {msg}"), call_loc, fallback_loc);
                }
                return Err(msg);
            }
        };
        match encode_data_plan(format, source_name, input, src_id, fallback_loc) {
            Ok(plan) => Ok(plan),
            Err(diags) => {
                let msg = diags
                    .iter()
                    .map(|d| d.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Some(call_loc) = record_blame_call_loc {
                    if let Some(id) = src_id {
                        let mut locs = Vec::new();
                        if call_loc != 0 {
                            locs.push(call_loc);
                        }
                        for d in &diags {
                            for l in &d.locs {
                                if let Ok(packed) = loc::pack(id, l.start, l.end)
                                    && packed != 0
                                    && !locs.contains(&packed)
                                {
                                    locs.push(packed);
                                }
                            }
                        }
                        if locs.is_empty() && fallback_loc != 0 {
                            locs.push(fallback_loc);
                        }
                        self.blames.push(BlameRecord {
                            message: format!("{prefix}: {msg}"),
                            locs,
                        });
                        self.last_json_blame = Some(self.blames.len() as i32);
                    } else {
                        self.record_json_blame(format!("{prefix}: {msg}"), call_loc, fallback_loc);
                    }
                }
                Err(msg)
            }
        }
    }

    /// Register a virtual source with line index, parse JSON/YAML/TOML, and record full multi-loc
    /// diagnostics on failure. Returns `Ok((src_id, plan_bytes))` or `Err((src_id, summary_msg))`.
    pub fn parse_source_data_plan(
        &mut self,
        format: Format,
        source_name: &str,
        bytes: &[u8],
    ) -> Result<(u32, Vec<u8>), (u32, String)> {
        let sid = self.register_virtual_source(source_name, bytes);
        let input = match core::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(err) => {
                let msg = err.to_string();
                let loc0 = loc::pack(sid, 0, 0).unwrap_or(0);
                self.push_diag(0, msg.clone(), if loc0 != 0 { vec![loc0] } else { vec![] });
                return Err((sid, msg));
            }
        };
        match encode_data_plan(format, source_name, input, Some(sid), 0) {
            Ok(plan) => Ok((sid, plan)),
            Err(diags) => {
                let mut messages = Vec::with_capacity(diags.len());
                for d in diags {
                    let packed_locs: Vec<i64> = d
                        .locs
                        .iter()
                        .filter_map(|l| loc::pack(sid, l.start, l.end).ok())
                        .collect();
                    messages.push(d.message.clone());
                    self.push_diag(0, d.message, packed_locs);
                }
                Err((sid, messages.join("\n")))
            }
        }
    }

    pub fn json_stringify_stream(stream: &[u8], indent: i32) -> Result<Vec<u8>, String> {
        let mut cur = 0usize;
        let mut writer = Writer::new((indent >= 0).then_some(indent.min(16) as u32));
        write_stream_node(stream, &mut cur, &mut writer)?;
        if cur != stream.len() {
            return Err("trailing bytes in JSON stringify stream".into());
        }
        Ok(writer.output.into_bytes())
    }

    pub fn decode_diagnostics(&self) -> Vec<HostDiagnostic> {
        self.diagnostics
            .iter()
            .map(|d| {
                let initialization = d
                    .init_root
                    .and_then(|idx| self.globals.get(idx as usize));
                let mut raw_locs = d.locs.clone();
                if d.severity == 0
                    && let Some(g) = initialization
                    && g.loc != 0
                    && d.locs
                        .first()
                        .is_none_or(|&p| loc::unpack(p).0 != loc::unpack(g.loc).0)
                    && !raw_locs.contains(&g.loc)
                {
                    raw_locs.push(g.loc);
                }
                let locs = raw_locs
                    .iter()
                    .map(|&packed| {
                        let (src_id, start_off, end_off) = loc::unpack(packed);
                        let source = self
                            .sources
                            .iter()
                            .find(|s| s.id == src_id)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| format!("source#{src_id}"));
                        let pt = |off: u32| -> HostSourcePoint {
                            if let Some((_, idx)) =
                                self.line_indices.iter().find(|(id, _)| *id == src_id)
                            {
                                let (line, column) = idx.line_col(off);
                                HostSourcePoint {
                                    line: line as usize,
                                    column: column as usize,
                                    offset: off,
                                }
                            } else {
                                HostSourcePoint {
                                    line: 0,
                                    column: 0,
                                    offset: off,
                                }
                            }
                        };
                        HostSourceLoc {
                            source,
                            start: pt(start_off),
                            end: pt(end_off),
                        }
                    })
                    .collect();
                HostDiagnostic {
                    severity: d.severity,
                    message: d.message.clone(),
                    locs,
                }
            })
            .collect()
    }

    pub fn diagnostics_to_json(&self) -> serde_json::Value {
        let arr: Vec<serde_json::Value> = self
            .decode_diagnostics()
            .into_iter()
            .map(|d| {
                let severity = match d.severity {
                    0 => "Error",
                    1 => "Warning",
                    _ => "Info",
                };
                serde_json::json!({
                    "severity": severity,
                    "message": d.message,
                    "locs": d.locs,
                })
            })
            .collect();
        serde_json::Value::Array(arr)
    }
}

fn read_bytes<'a>(buf: &'a [u8], cur: &mut usize, n: usize) -> Result<&'a [u8], String> {
    let end = cur.checked_add(n).ok_or("stream overflow")?;
    if end > buf.len() {
        return Err("unexpected end of JSON stringify stream".into());
    }
    let slice = &buf[*cur..end];
    *cur = end;
    Ok(slice)
}

fn read_u32(buf: &[u8], cur: &mut usize) -> Result<u32, String> {
    let b = read_bytes(buf, cur, 4)?;
    Ok(u32::from_le_bytes(b.try_into().unwrap()))
}

fn read_i64(buf: &[u8], cur: &mut usize) -> Result<i64, String> {
    let b = read_bytes(buf, cur, 8)?;
    Ok(i64::from_le_bytes(b.try_into().unwrap()))
}

fn read_f64(buf: &[u8], cur: &mut usize) -> Result<f64, String> {
    let b = read_bytes(buf, cur, 8)?;
    Ok(f64::from_bits(u64::from_le_bytes(b.try_into().unwrap())))
}

fn read_str<'a>(buf: &'a [u8], cur: &mut usize) -> Result<&'a str, String> {
    let len = read_u32(buf, cur)? as usize;
    let b = read_bytes(buf, cur, len)?;
    core::str::from_utf8(b).map_err(|e| e.to_string())
}

fn write_stream_node(buf: &[u8], cur: &mut usize, writer: &mut Writer) -> Result<(), String> {
    let tag = read_bytes(buf, cur, 1)?[0];
    match tag {
        0 => writer.output.push_str("null"),
        1 => writer.output.push_str("true"),
        2 => writer.output.push_str("false"),
        3 => {
            let n = read_i64(buf, cur)?;
            writer.integer(n);
        }
        4 => {
            let f = read_f64(buf, cur)?;
            if !writer.float(f) {
                return Err("JSON cannot represent non-finite float".into());
            }
        }
        5 => {
            let s = read_str(buf, cur)?;
            writer.quoted(s);
        }
        6 => {
            let len = read_u32(buf, cur)?;
            writer.open(false);
            for i in 0..len {
                writer.item(i);
                write_stream_node(buf, cur, writer)?;
            }
            writer.close(false, len > 0);
        }
        7 => {
            let len = read_u32(buf, cur)?;
            writer.open(true);
            for i in 0..len {
                writer.item(i);
                let k = read_str(buf, cur)?;
                writer.quoted(k);
                writer.colon();
                write_stream_node(buf, cur, writer)?;
            }
            writer.close(true, len > 0);
        }
        8 => return Err("Value.Bytes cannot be emitted as semantic JSON".into()),
        9..=12 => return Err("JSON cannot encode temporal values; use a codec first".into()),
        _ => return Err(format!("invalid Value tag {tag} in JSON stringify stream")),
    }
    Ok(())
}

fn write_plan_header(out: &mut Vec<u8>, node_count: usize, root_idx: usize) {
    out.reserve(node_count * 16 + 8);
    out.extend_from_slice(&(node_count as u32).to_le_bytes());
    out.extend_from_slice(&(root_idx as u32).to_le_bytes());
}

fn write_plan_array(out: &mut Vec<u8>, items: &[telora_data::json::DataNodeId]) {
    out.push(6);
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for id in items {
        out.extend_from_slice(&(id.index() as u32).to_le_bytes());
    }
}

fn write_plan_object(out: &mut Vec<u8>, mut sorted: Vec<(&str, i64, u32)>) {
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    out.push(7);
    out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    for (ktext, key_loc, val_idx) in sorted {
        let kb = ktext.as_bytes();
        out.extend_from_slice(&key_loc.to_le_bytes());
        out.extend_from_slice(&(kb.len() as u32).to_le_bytes());
        out.extend_from_slice(kb);
        out.extend_from_slice(&val_idx.to_le_bytes());
    }
}

fn encode_data_plan(
    format: Format,
    source_name: &str,
    input: &str,
    src_id: Option<u32>,
    fallback_loc: i64,
) -> Result<Vec<u8>, Vec<telora_data::source::Diagnostic>> {
    let mut db = SourceDatabase::default();
    let sid = db.add(source_name, input);
    let pack = |start: u32, end: u32, fallback: i64| -> i64 {
        src_id.map_or(fallback, |id| loc::pack(id, start, end).unwrap_or(fallback))
    };
    let mut out = Vec::new();
    match format {
        Format::Json => {
            let (plan, ctx) = json::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate())?;
            write_plan_header(&mut out, plan.nodes.len(), plan.root.index());
            for node in &plan.nodes {
                let node_loc = pack(node.location.start, node.location.end, fallback_loc);
                out.extend_from_slice(&node_loc.to_le_bytes());
                match &node.kind {
                    JsonKind::Null => out.push(0),
                    JsonKind::Bool(true) => out.push(1),
                    JsonKind::Bool(false) => out.push(2),
                    JsonKind::Int(n) => {
                        out.push(3);
                        out.extend_from_slice(&n.to_le_bytes());
                    }
                    JsonKind::Float(f) => {
                        out.push(4);
                        out.extend_from_slice(&f.to_bits().to_le_bytes());
                    }
                    JsonKind::String(span) => {
                        let s = ctx.text(span).as_bytes();
                        out.push(5);
                        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                        out.extend_from_slice(s);
                    }
                    JsonKind::Array(items) => write_plan_array(&mut out, items),
                    JsonKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, f)| {
                                let kloc = pack(f.key_location.start, f.key_location.end, node_loc);
                                (ctx.text(kspan), kloc, f.value.index() as u32)
                            })
                            .collect();
                        write_plan_object(&mut out, sorted);
                    }
                }
            }
        }
        Format::Yaml => {
            let (plan, ctx) = yaml::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate())?;
            write_plan_header(&mut out, plan.nodes.len(), plan.root.index());
            for node in &plan.nodes {
                let node_loc = pack(node.location.start, node.location.end, fallback_loc);
                out.extend_from_slice(&node_loc.to_le_bytes());
                match &node.kind {
                    YamlKind::Null => out.push(0),
                    YamlKind::Bool(true) => out.push(1),
                    YamlKind::Bool(false) => out.push(2),
                    YamlKind::Int(n) => {
                        out.push(3);
                        out.extend_from_slice(&n.to_le_bytes());
                    }
                    YamlKind::Float(f) => {
                        out.push(4);
                        out.extend_from_slice(&f.to_bits().to_le_bytes());
                    }
                    YamlKind::String(span) => {
                        let s = ctx.text(span).as_bytes();
                        out.push(5);
                        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                        out.extend_from_slice(s);
                    }
                    YamlKind::Bytes(range) => {
                        let b = ctx.bytes(range);
                        out.push(8);
                        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                        out.extend_from_slice(b);
                    }
                    YamlKind::Array(items) => write_plan_array(&mut out, items),
                    YamlKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, f)| {
                                let kloc = pack(f.key_location.start, f.key_location.end, node_loc);
                                (ctx.text(kspan), kloc, f.value.index() as u32)
                            })
                            .collect();
                        write_plan_object(&mut out, sorted);
                    }
                }
            }
        }
        Format::Toml => {
            let (plan, ctx) = toml::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate())?;
            write_plan_header(&mut out, plan.nodes.len(), plan.root.index());
            for node in &plan.nodes {
                let node_loc = pack(node.location.start, node.location.end, fallback_loc);
                out.extend_from_slice(&node_loc.to_le_bytes());
                match &node.kind {
                    TomlKind::Bool(true) => out.push(1),
                    TomlKind::Bool(false) => out.push(2),
                    TomlKind::Int(n) => {
                        out.push(3);
                        out.extend_from_slice(&n.to_le_bytes());
                    }
                    TomlKind::Float(f) => {
                        out.push(4);
                        out.extend_from_slice(&f.to_bits().to_le_bytes());
                    }
                    TomlKind::String(span) => {
                        let s = ctx.text(span).as_bytes();
                        out.push(5);
                        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                        out.extend_from_slice(s);
                    }
                    TomlKind::Temporal { kind, value } => {
                        let tag = match kind {
                            TemporalKind::LocalDate => 9,
                            TemporalKind::LocalTime => 10,
                            TemporalKind::LocalDateTime => 11,
                            TemporalKind::OffsetDateTime => 12,
                        };
                        let s = ctx.text(value).as_bytes();
                        out.push(tag);
                        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                        out.extend_from_slice(s);
                    }
                    TomlKind::Array(items) => write_plan_array(&mut out, items),
                    TomlKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, f)| {
                                let kloc = pack(f.key_location.start, f.key_location.end, node_loc);
                                (ctx.text(kspan), kloc, f.value.index() as u32)
                            })
                            .collect();
                        write_plan_object(&mut out, sorted);
                    }
                }
            }
        }
    }
    Ok(out)
}
