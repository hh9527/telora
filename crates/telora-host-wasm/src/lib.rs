//! Unified wasm32 platform artifact (`telora_host.wasm`) for JS WasmGC hosts.
//! Defaults to `--features compiler-wasm-gc` (runtime host + JS compiler + WasmGC compiler,
//! sharing `alloc`/`dealloc` and isolating compiler JSON output via `compiler_out_ptr`/`compiler_out_len`).
//! Use `--no-default-features --features compiler` for JS-only, or `--no-default-features` for runtime-only.
use std::alloc::{Layout, alloc as std_alloc, dealloc as std_dealloc};
use std::cell::RefCell;
use telora_host_core::{
    loc,
    state::{HostManifestMeta, HostState},
};

struct HostInstance {
    state: HostState,
    out: Vec<u8>,
    out_loc: i64,
}

impl HostInstance {
    fn new() -> Self {
        Self {
            state: HostState::new(),
            out: Vec::new(),
            out_loc: 0,
        }
    }

    fn set_out(&mut self, bytes: &[u8]) -> u32 {
        self.out.clear();
        self.out.extend_from_slice(bytes);
        self.out.len() as u32
    }

    fn set_out_packed_strings(&mut self, items: &[String]) -> u32 {
        self.out.clear();
        self.out
            .extend_from_slice(&(items.len() as u32).to_le_bytes());
        for s in items {
            let b = s.as_bytes();
            self.out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            self.out.extend_from_slice(b);
        }
        self.out.len() as u32
    }
}

thread_local! {
    static HOST: RefCell<HostInstance> = RefCell::new(HostInstance::new());
}

unsafe fn slice_from_raw<'a>(ptr: u32, len: u32) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    unsafe { core::slice::from_raw_parts(ptr as usize as *const u8, len as usize) }
}

fn str_from_raw(ptr: u32, len: u32) -> String {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

fn unpack_strings(bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    if bytes.len() < 4 {
        return Err("truncated packed strings count");
    }
    let count = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let mut cur = 4usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        if cur + 4 > bytes.len() {
            return Err("truncated packed string length");
        }
        let len = u32::from_le_bytes(bytes[cur..cur + 4].try_into().unwrap()) as usize;
        cur += 4;
        if cur + len > bytes.len() {
            return Err("truncated packed string bytes");
        }
        out.push(String::from_utf8_lossy(&bytes[cur..cur + len]).into_owned());
        cur += len;
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: u32) -> u32 {
    let layout = Layout::from_size_align((len as usize).max(1), 8).unwrap();
    let ptr = unsafe { std_alloc(layout) };
    ptr as usize as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn dealloc(ptr: u32, len: u32) {
    if ptr == 0 {
        return;
    }
    let layout = Layout::from_size_align((len as usize).max(1), 8).unwrap();
    unsafe { std_dealloc(ptr as usize as *mut u8, layout) };
}

#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> u32 {
    HOST.with(|h| h.borrow().out.as_ptr() as usize as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> u32 {
    HOST.with(|h| h.borrow().out.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn out_loc() -> i64 {
    HOST.with(|h| h.borrow().out_loc)
}

#[unsafe(no_mangle)]
pub extern "C" fn reset_all() {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        inst.state = HostState::new();
        inst.out.clear();
        inst.out_loc = 0;
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn init_manifest(ptr: u32, len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    match serde_json::from_slice::<HostManifestMeta>(bytes) {
        Ok(meta) => HOST.with(|h| {
            h.borrow_mut().state.load_manifest_metadata(meta);
            1
        }),
        Err(err) => HOST.with(|h| {
            h.borrow_mut().set_out(err.to_string().as_bytes());
            0
        }),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn register_virtual_source(
    name_ptr: u32,
    name_len: u32,
    data_ptr: u32,
    data_len: u32,
) -> u32 {
    let name = str_from_raw(name_ptr, name_len);
    let data = unsafe { slice_from_raw(data_ptr, data_len) };
    HOST.with(|h| h.borrow_mut().state.register_virtual_source(&name, data))
}

#[unsafe(no_mangle)]
pub extern "C" fn register_input_source(id: u32) {
    HOST.with(|h| {
        h.borrow_mut()
            .state
            .register_unpartitioned_source(id, "<input>")
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn reset_request(init_blames_len: u32) {
    HOST.with(|h| h.borrow_mut().state.reset_request(init_blames_len as usize));
}

#[unsafe(no_mangle)]
pub extern "C" fn blames_len() -> u32 {
    HOST.with(|h| h.borrow().state.blames.len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn get_diagnostics_json() -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let val = inst.state.diagnostics_to_json();
        let encoded = serde_json::to_vec(&val).unwrap_or_else(|_| b"[]".to_vec());
        inst.set_out(&encoded)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn get_service_metadata_json() -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let encoded =
            serde_json::to_vec(&inst.state.service_metadata).unwrap_or_else(|_| b"{}".to_vec());
        inst.set_out(&encoded)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fail(loc_val: i64, ptr: u32, len: u32) {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| h.borrow_mut().state.fail_bytes(loc_val, bytes));
}

#[unsafe(no_mangle)]
pub extern "C" fn fail_code(loc_val: i64, code: i32) {
    HOST.with(|h| h.borrow_mut().state.fail_code(loc_val, code));
}

#[unsafe(no_mangle)]
pub extern "C" fn warn(loc_val: i64, ptr: u32, len: u32) {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| h.borrow_mut().state.warn_bytes(loc_val, bytes));
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_new(loc_val: i64, ptr: u32, len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| h.borrow_mut().state.blame_new(loc_val, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_add_subject(id: i32, subj_loc: i64) {
    HOST.with(|h| h.borrow_mut().state.blame_add_subject(id, subj_loc));
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_raise(call_loc: i64, id: i32) {
    HOST.with(|h| h.borrow_mut().state.blame_raise(call_loc, id, 0));
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_warn(call_loc: i64, id: i32) {
    HOST.with(|h| h.borrow_mut().state.blame_raise(call_loc, id, 1));
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_message(id: i32) -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let bytes = inst.state.blame_message(id).to_vec();
        inst.set_out(&bytes)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_with_message(id: i32, ptr: u32, len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| h.borrow_mut().state.blame_with_message(id, bytes))
}

#[unsafe(no_mangle)]
pub extern "C" fn blame_from_last_json() -> i32 {
    HOST.with(|h| h.borrow_mut().state.blame_from_last_json())
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_enter() {
    HOST.with(|h| h.borrow_mut().state.diag_enter());
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_leave_count() -> i32 {
    HOST.with(|h| h.borrow_mut().state.diag_leave_count())
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_captured_severity(idx: i32) -> i32 {
    HOST.with(|h| h.borrow().state.diag_captured_severity(idx))
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_captured_msg(idx: i32) -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let (msg, loc_val) = inst.state.diag_captured_msg(idx);
        let copy = msg.to_vec();
        inst.out_loc = loc_val;
        inst.set_out(&copy)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_captured_loc_count(idx: i32) -> i32 {
    HOST.with(|h| h.borrow().state.diag_captured_loc_count(idx))
}

#[unsafe(no_mangle)]
pub extern "C" fn diag_captured_loc(idx: i32, k: i32) -> i64 {
    HOST.with(|h| h.borrow().state.diag_captured_loc(idx, k))
}

#[unsafe(no_mangle)]
pub extern "C" fn source_name(packed_loc: i64) -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let copy = inst.state.source_name(packed_loc).to_vec();
        inst.set_out(&copy)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn source_coords(packed_loc: i64, kind: i32) -> i64 {
    HOST.with(|h| h.borrow().state.source_coords(packed_loc, kind))
}

#[unsafe(no_mangle)]
pub extern "C" fn set_init_root(idx: i32) {
    HOST.with(|h| h.borrow_mut().state.current_init_root = idx);
}

#[unsafe(no_mangle)]
pub extern "C" fn global_enter(idx: i32) {
    HOST.with(|h| h.borrow_mut().state.global_enter(idx));
}

#[unsafe(no_mangle)]
pub extern "C" fn global_leave() {
    HOST.with(|h| h.borrow_mut().state.global_leave());
}

#[unsafe(no_mangle)]
pub extern "C" fn publish_info(
    kind: i32,
    name_ptr: u32,
    name_len: u32,
    val_ptr: u32,
    val_len: u32,
) -> i32 {
    let name = str_from_raw(name_ptr, name_len);
    let value = str_from_raw(val_ptr, val_len);
    HOST.with(|h| h.borrow_mut().state.publish_info(kind, &name, &value))
}

#[unsafe(no_mangle)]
pub extern "C" fn str_len_chars(ptr: u32, len: u32) -> i64 {
    let s = str_from_raw(ptr, len);
    s.chars().count() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn str_replace(
    a_ptr: u32,
    a_len: u32,
    p_ptr: u32,
    p_len: u32,
    t_ptr: u32,
    t_len: u32,
) -> u32 {
    let a = str_from_raw(a_ptr, a_len);
    let p = str_from_raw(p_ptr, p_len);
    let t = str_from_raw(t_ptr, t_len);
    let out = HostState::str_replace(&a, &p, &t);
    HOST.with(|h| h.borrow_mut().set_out(out.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn str_split(
    a_ptr: u32,
    a_len: u32,
    sep_ptr: u32,
    sep_len: u32,
    mode: i32,
) -> u32 {
    let a = str_from_raw(a_ptr, a_len);
    let sep = str_from_raw(sep_ptr, sep_len);
    let parts = HostState::str_split(&a, &sep, mode);
    HOST.with(|h| h.borrow_mut().set_out_packed_strings(&parts))
}

#[unsafe(no_mangle)]
pub extern "C" fn str_transform(
    a_ptr: u32,
    a_len: u32,
    op: i32,
    n: i64,
    p_ptr: u32,
    p_len: u32,
) -> u32 {
    let a = str_from_raw(a_ptr, a_len);
    let p = str_from_raw(p_ptr, p_len);
    let out = HostState::str_transform(&a, op, n, &p);
    HOST.with(|h| h.borrow_mut().set_out(out.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn int_to_str(val: i64) -> u32 {
    let s = val.to_string();
    HOST.with(|h| h.borrow_mut().set_out(s.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn float_to_str(val: f64) -> u32 {
    let s = format!("{val}");
    HOST.with(|h| h.borrow_mut().set_out(s.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn parse_int(ptr: u32, len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return 0;
    };
    match text.parse::<i64>() {
        Ok(n) => HOST.with(|h| {
            h.borrow_mut().out_loc = n;
            1
        }),
        Err(_) => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn parse_float(ptr: u32, len: u32) -> i32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return 0;
    };
    match text.parse::<f64>().ok().filter(|v| v.is_finite()) {
        Some(f) => HOST.with(|h| {
            h.borrow_mut().out_loc = f.to_bits() as i64;
            1
        }),
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_empty() -> i32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_write_str(f: i32, ptr: u32, len: u32) -> i32 {
    let s = str_from_raw(ptr, len);
    HOST.with(|h| h.borrow_mut().state.fmt_write_str(f, s))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_write_int(f: i32, v: i64) -> i32 {
    HOST.with(|h| h.borrow_mut().state.fmt_write_int(f, v))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_write_float(f: i32, v: f64, json_mode: i32) -> i32 {
    HOST.with(|h| h.borrow_mut().state.fmt_write_float(f, v, json_mode))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_encode_json_str(f: i32, ptr: u32, len: u32) -> i32 {
    let s = str_from_raw(ptr, len);
    HOST.with(|h| h.borrow_mut().state.fmt_encode_json_str(f, s))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_write_fmt(f: i32, other: i32) -> i32 {
    HOST.with(|h| h.borrow_mut().state.fmt_write_fmt(f, other))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_concat_pack(
    s_pack_ptr: u32,
    s_pack_len: u32,
    f_ids_ptr: u32,
    f_count: u32,
) -> i32 {
    let s_bytes = unsafe { slice_from_raw(s_pack_ptr, s_pack_len) };
    let strings = match unpack_strings(s_bytes) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    let id_bytes = unsafe { slice_from_raw(f_ids_ptr, f_count * 4) };
    let mut items = Vec::with_capacity(f_count as usize);
    for chunk in id_bytes.chunks_exact(4) {
        items.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    HOST.with(|h| h.borrow_mut().state.fmt_concat(strings, items))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_render(f: i32) -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let out = inst.state.fmt_render(f);
        inst.set_out(out.as_bytes())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_eq(a: i32, b: i32) -> i32 {
    HOST.with(|h| h.borrow().state.fmt_eq(a, b))
}

#[unsafe(no_mangle)]
pub extern "C" fn fmt_prepare(ptr: u32, len: u32, loc_val: i64) -> i32 {
    let src = str_from_raw(ptr, len);
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        match inst.state.fmt_prepare(&src, loc_val) {
            Some(parts) => inst.set_out_packed_strings(&parts) as i32,
            None => -1,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn regex_compile(ptr: u32, len: u32, loc_val: i64) -> i32 {
    let pattern = str_from_raw(ptr, len);
    HOST.with(|h| h.borrow_mut().state.regex_compile(&pattern, loc_val))
}

#[unsafe(no_mangle)]
pub extern "C" fn regex_is_match(id: i32, ptr: u32, len: u32) -> i32 {
    let text = str_from_raw(ptr, len);
    HOST.with(|h| h.borrow().state.regex_is_match(id, &text))
}

#[unsafe(no_mangle)]
pub extern "C" fn regex_group_span(
    id: i32,
    ptr: u32,
    len: u32,
    s: i32,
    g_ptr: u32,
    g_len: u32,
) -> i64 {
    let text = str_from_raw(ptr, len);
    let gname = str_from_raw(g_ptr, g_len);
    HOST.with(|h| h.borrow().state.regex_group_span(id, &text, s, &gname))
}

#[unsafe(no_mangle)]
pub extern "C" fn regex_eq(a: i32, b: i32) -> i32 {
    HOST.with(|h| h.borrow().state.regex_eq(a, b))
}

#[unsafe(no_mangle)]
pub extern "C" fn regex_check_fields_pack(
    loc_val: i64,
    id: i32,
    pack_ptr: u32,
    pack_len: u32,
) -> i32 {
    let bytes = unsafe { slice_from_raw(pack_ptr, pack_len) };
    let Ok(fields) = unpack_strings(bytes) else {
        return 0;
    };
    HOST.with(|h| h.borrow_mut().state.regex_check_fields(loc_val, id, fields))
}

#[unsafe(no_mangle)]
pub extern "C" fn hash_sha256(ptr: u32, len: u32) -> u32 {
    let bytes = unsafe { slice_from_raw(ptr, len) };
    let hex = HostState::hash_sha256(bytes);
    HOST.with(|h| h.borrow_mut().set_out(hex.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hash_new() -> i32 {
    HOST.with(|h| h.borrow_mut().state.hash_new())
}

#[unsafe(no_mangle)]
pub extern "C" fn hash_update(id: i32, kind: i32, ptr: u32, len: u32, int_val: i64) -> i32 {
    let data = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| h.borrow_mut().state.hash_update(id, kind, data, int_val))
}

#[unsafe(no_mangle)]
pub extern "C" fn hash_finish(id: i32) -> u32 {
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        let digest = inst.state.hash_finish(id);
        inst.set_out(&digest)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hash_eq(a: i32, b: i32) -> i32 {
    HOST.with(|h| h.borrow().state.hash_eq(a, b))
}

#[unsafe(no_mangle)]
pub extern "C" fn path_op(op: i32, ptr: u32, len: u32) -> i32 {
    let input = str_from_raw(ptr, len);
    match HostState::path_op(op, &input) {
        Some(res) => HOST.with(|h| h.borrow_mut().set_out(res.as_bytes()) as i32),
        None => -1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn path_join_pack(pack_ptr: u32, pack_len: u32) -> u32 {
    let bytes = unsafe { slice_from_raw(pack_ptr, pack_len) };
    let parts = unpack_strings(bytes).unwrap_or_default();
    let res = HostState::path_join(&parts);
    HOST.with(|h| h.borrow_mut().set_out(res.as_bytes()))
}

#[unsafe(no_mangle)]
pub extern "C" fn data_parse_plan(
    format: u32,
    ptr: u32,
    len: u32,
    src_id: u32,
    has_src_id: i32,
    fallback_loc: i64,
    call_loc: i64,
    record_blame: i32,
) -> i32 {
    let (fmt, default_name) = match format {
        1 => (telora_host_core::data_format::Format::Json, "<json>"),
        2 => (telora_host_core::data_format::Format::Yaml, "<yaml>"),
        3 => (telora_host_core::data_format::Format::Toml, "<toml>"),
        _ => {
            HOST.with(|h| {
                h.borrow_mut().set_out(b"unknown data format");
            });
            return 0;
        }
    };
    let bytes = unsafe { slice_from_raw(ptr, len) };
    let source_name = if has_src_id != 0 { "<source>" } else { default_name };
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        match inst.state.data_parse_plan(
            fmt,
            bytes,
            source_name,
            (has_src_id != 0).then_some(src_id),
            fallback_loc,
            (record_blame != 0).then_some(call_loc),
        ) {
            Ok(plan) => {
                inst.set_out(&plan);
                1
            }
            Err(msg) => {
                inst.set_out(msg.as_bytes());
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn parse_source_data_plan(
    format: u32,
    name_ptr: u32,
    name_len: u32,
    data_ptr: u32,
    data_len: u32,
) -> i32 {
    let fmt = match format {
        1 => telora_host_core::data_format::Format::Json,
        2 => telora_host_core::data_format::Format::Yaml,
        3 => telora_host_core::data_format::Format::Toml,
        _ => {
            HOST.with(|h| {
                let mut inst = h.borrow_mut();
                inst.out_loc = 0;
                inst.set_out(b"unknown data format");
            });
            return 0;
        }
    };
    let name = str_from_raw(name_ptr, name_len);
    let data = unsafe { slice_from_raw(data_ptr, data_len) };
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        match inst.state.parse_source_data_plan(fmt, &name, data) {
            Ok((sid, plan)) => {
                inst.out_loc = sid as i64;
                inst.set_out(&plan);
                1
            }
            Err((sid, msg)) => {
                inst.out_loc = sid as i64;
                inst.set_out(msg.as_bytes());
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn json_parse_plan(
    ptr: u32,
    len: u32,
    src_id: u32,
    has_src_id: i32,
    fallback_loc: i64,
    call_loc: i64,
    record_blame: i32,
) -> i32 {
    data_parse_plan(1, ptr, len, src_id, has_src_id, fallback_loc, call_loc, record_blame)
}

#[unsafe(no_mangle)]
pub extern "C" fn json_stringify_stream(ptr: u32, len: u32, indent: i32) -> i32 {
    let stream = unsafe { slice_from_raw(ptr, len) };
    HOST.with(|h| {
        let mut inst = h.borrow_mut();
        match HostState::json_stringify_stream(stream, indent) {
            Ok(json) => {
                inst.set_out(&json);
                1
            }
            Err(msg) => {
                inst.set_out(msg.as_bytes());
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn pack_loc(source: u32, start: u32, end: u32) -> i64 {
    loc::pack(source, start, end).unwrap_or(-1)
}

#[cfg(feature = "compiler")]
mod compiler_exports {
    #[unsafe(no_mangle)]
    pub extern "C" fn compiler_out_ptr() -> u32 {
        telora_compiler_wasm::compiler_out_ptr()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn compiler_out_len() -> u32 {
        telora_compiler_wasm::compiler_out_len()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn out_wasm_ptr() -> u32 {
        telora_compiler_wasm::compiler_out_wasm_ptr()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn out_wasm_len() -> u32 {
        telora_compiler_wasm::compiler_out_wasm_len()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn set_stage0_response(ptr: u32, len: u32) {
        telora_compiler_wasm::compiler_set_stage0_response(ptr, len);
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn reset_sdk() {
        telora_compiler_wasm::compiler_reset_sdk();
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn load_sdk(wasm_ptr: u32, wasm_len: u32) -> i32 {
        telora_compiler_wasm::compiler_load_sdk(wasm_ptr, wasm_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn get_sdk_stage0_wasm(entry_ptr: u32, entry_len: u32) -> i32 {
        telora_compiler_wasm::compiler_get_sdk_stage0_wasm(entry_ptr, entry_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn get_sdk_bundled_data(index: u32) -> i32 {
        telora_compiler_wasm::compiler_get_sdk_bundled_data(index)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn get_sdk_manifest_json() -> i32 {
        telora_compiler_wasm::compiler_get_sdk_manifest_json()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn check_telora(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_check_telora(req_ptr, req_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn check_meta_module(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_check_meta_module(req_ptr, req_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn compile_telora_to_js(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_compile_telora_to_js(req_ptr, req_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn compile_telora_to_wasm(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_compile_telora_to_wasm(req_ptr, req_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn compile_meta_module_to_js(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_compile_meta_module_to_js(req_ptr, req_len)
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn compile_meta_module_to_wasm(req_ptr: u32, req_len: u32) -> i32 {
        telora_compiler_wasm::compiler_compile_meta_module_to_wasm(req_ptr, req_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_strings(items: &[&str]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for s in items {
            buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        }
        buf
    }

    #[test]
    fn regex_named_capture_utf8_spans() {
        let mut st = HostState::new();
        let id = st.regex_compile(r"(?P<k>中+)-(?P<v>\d+)", 0);
        assert!(id >= 0);
        let text = "pre:中中-42:end";
        assert_eq!(st.regex_is_match(id, text), 1);
        let span_k = st.regex_group_span(id, text, 10, "k");
        let ms = (span_k >> 32) as i32;
        let me = (span_k & 0xffff_ffff) as i32;
        assert_eq!((ms, me), (14, 20)); // "中中" is 6 UTF-8 bytes starting at byte 4 (+ base 10)
        assert_eq!(
            st.regex_check_fields(0, id, vec!["k".into(), "v".into()]),
            1
        );
        assert_eq!(st.regex_check_fields(0, id, vec!["k".into()]), 0);
    }

    #[test]
    fn fmt_and_json_roundtrip() {
        let mut st = HostState::new();
        let f1 = st.fmt_write_str(0, "n=".into());
        let f2 = st.fmt_write_int(f1, 7);
        let parts = st.fmt_prepare("a={x} b={{}}", 0).unwrap();
        assert_eq!(parts, vec!["a=", "x", " b={}"]);
        let tpl = st.fmt_concat(vec!["x:".into(), ":y".into()], vec![f2 as u32]);
        assert_eq!(st.fmt_render(tpl), "x:n=7:y");

        // Preorder stream for {"a": [1, "中"], "b": true}
        let mut stream = Vec::new();
        stream.push(7);
        stream.extend_from_slice(&2u32.to_le_bytes());
        stream.extend_from_slice(&1u32.to_le_bytes());
        stream.extend_from_slice(b"a");
        stream.push(6);
        stream.extend_from_slice(&2u32.to_le_bytes());
        stream.push(3);
        stream.extend_from_slice(&1i64.to_le_bytes());
        stream.push(5);
        stream.extend_from_slice(&3u32.to_le_bytes());
        stream.extend_from_slice("中".as_bytes());
        stream.extend_from_slice(&1u32.to_le_bytes());
        stream.extend_from_slice(b"b");
        stream.push(1);
        let json = HostState::json_stringify_stream(&stream, -1).unwrap();
        assert_eq!(String::from_utf8(json).unwrap(), "{\"a\":[1,\"中\"],\"b\":true}");

        let plan = st
            .json_parse_plan(br#"{"z":1,"a":"ok"}"#, "<json>", None, 99, None)
            .unwrap();
        assert!(!plan.is_empty());
    }

    #[test]
    fn yaml_and_toml_parse_plans() {
        fn read_plan(plan: &[u8]) -> (Vec<u8>, Vec<i64>) {
            let count = u32::from_le_bytes(plan[0..4].try_into().unwrap()) as usize;
            let mut cur = 8usize;
            let mut tags = Vec::with_capacity(count);
            let mut key_locs = Vec::new();
            for _ in 0..count {
                cur += 8; // node_loc
                let tag = plan[cur];
                cur += 1;
                tags.push(tag);
                match tag {
                    0..=2 => {}
                    3 | 4 => cur += 8,
                    5 | 8..=12 => {
                        let len = u32::from_le_bytes(plan[cur..cur + 4].try_into().unwrap()) as usize;
                        cur += 4 + len;
                    }
                    6 => {
                        let len = u32::from_le_bytes(plan[cur..cur + 4].try_into().unwrap()) as usize;
                        cur += 4 + len * 4;
                    }
                    7 => {
                        let len = u32::from_le_bytes(plan[cur..cur + 4].try_into().unwrap()) as usize;
                        cur += 4;
                        for _ in 0..len {
                            let kloc = i64::from_le_bytes(plan[cur..cur + 8].try_into().unwrap());
                            key_locs.push(kloc);
                            cur += 8;
                            let klen =
                                u32::from_le_bytes(plan[cur..cur + 4].try_into().unwrap()) as usize;
                            cur += 4 + klen + 4;
                        }
                    }
                    other => panic!("unexpected tag {other}"),
                }
            }
            assert_eq!(cur, plan.len());
            (tags, key_locs)
        }

        let mut st = HostState::new();
        let (yaml_sid, yaml_plan) = st
            .parse_source_data_plan(
                telora_host_core::data_format::Format::Yaml,
                "cfg.yaml",
                b"bytes: !!binary SGk=\n",
            )
            .unwrap();
        let (yaml_tags, yaml_key_locs) = read_plan(&yaml_plan);
        assert_eq!(yaml_tags, vec![8, 7]);
        assert_eq!(yaml_key_locs.len(), 1);
        let (k_sid, k_start, k_end) = loc::unpack(yaml_key_locs[0]);
        assert_eq!((k_sid, k_start, k_end), (yaml_sid, 0, 5));

        let (toml_sid, toml_plan) = st
            .parse_source_data_plan(
                telora_host_core::data_format::Format::Toml,
                "cfg.toml",
                b"d = 2024-02-29\nt = 12:34:56\nl = 2024-02-29T12:34:56\no = 2024-02-29T12:34:56+00:00\n",
            )
            .unwrap();
        let (toml_tags, toml_key_locs) = read_plan(&toml_plan);
        assert_eq!(toml_tags, vec![9, 11, 12, 10, 7]);
        assert_eq!(toml_key_locs.len(), 4);
        assert!(toml_key_locs.iter().all(|&kl| loc::unpack(kl).0 == toml_sid));

        // Multi-loc diagnostics for duplicate TOML key
        let mut diag_st = HostState::new();
        let (_err_sid, err_msg) = diag_st
            .parse_source_data_plan(
                telora_host_core::data_format::Format::Toml,
                "dup.toml",
                b"a = 9223372036854775808\n\"\\u0061\" = 1e999\n",
            )
            .unwrap_err();
        assert!(err_msg.contains('\n'), "expected newline-joined diagnostics: {err_msg:?}");
        let diags_json = diag_st.diagnostics_to_json();
        let diags_arr = diags_json.as_array().unwrap();
        let dup = diags_arr
            .iter()
            .find(|d| d["message"].as_str().unwrap().contains("duplicate TOML key"))
            .expect("duplicate key diagnostic");
        let dup_locs = dup["locs"].as_array().unwrap();
        assert_eq!(dup_locs.len(), 2, "expected primary + secondary loc: {dup_locs:?}");
        assert_eq!(dup_locs[0]["source"], "dup.toml");
        assert_eq!(dup_locs[0]["start"]["line"], 1);
        assert_eq!(dup_locs[1]["source"], "dup.toml");
        assert_eq!(dup_locs[1]["start"]["line"], 0);

        // json_stringify_stream rejects Bytes (8) and Temporal (9..=12)
        let bytes_err = HostState::json_stringify_stream(&[8, 0, 0, 0, 0], -1).unwrap_err();
        assert_eq!(bytes_err, "Value.Bytes cannot be emitted as semantic JSON");
        let date_err = HostState::json_stringify_stream(&[9, 0, 0, 0, 0], -1).unwrap_err();
        assert_eq!(date_err, "JSON cannot encode temporal values; use a codec first");
    }

    #[test]
    fn blame_and_diag_scopes_work() {
        let mut st = HostState::new();
        let b = st.blame_new(10, b"bad");
        st.blame_add_subject(b, 20);
        st.diag_enter();
        st.blame_raise(30, b, 0);
        assert_eq!(st.diag_leave_count(), 1);
        assert_eq!(st.diag_captured_severity(0), 0);
        assert_eq!(st.diag_captured_loc_count(0), 2);
        assert_eq!(st.diag_captured_loc(0, 0), 30);
        assert_eq!(st.diag_captured_loc(0, 1), 20);
        assert_eq!(unpack_strings(&pack_strings(&["a", "b"])).unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn path_and_hash_work() {
        assert_eq!(HostState::path_op(0, "/a/b/../c").as_deref(), Some("/a/c"));
        let h0 = HostState::hash_sha256(b"abc");
        assert_eq!(h0.len(), 64);
        let mut st = HostState::new();
        let c1 = st.hash_new();
        let c2 = st.hash_update(c1, 0, b"hello", 0);
        let c3 = st.hash_update(c1, 0, b"hello", 0);
        assert_eq!(st.hash_eq(c2, c3), 1);
        assert_eq!(st.hash_finish(c2), st.hash_finish(c3));
    }
}
