//! Deterministic Wasmtime + Copying-GC runtime host implementation (RFC 0324).
use crate::{
    host_abi::*,
    host_json::{ValuePres, json_parse_impl, json_stringify_impl},
    loc,
    types::Manifest,
};
use std::{fmt::Write, sync::Arc};
use telora_data::source::LineIndex;
use telora_wasm_shared::json_text::quoted;
use wasmtime::{
    ArrayRef, ArrayRefPre, ArrayType, Caller, Collector, Config, Engine, FieldType, Linker,
    Mutability, Rooted, StorageType, Store, StoreLimits, StoreLimitsBuilder, StructRef,
    StructRefPre, StructType, Trap, Val, ValType,
};

#[derive(Clone, Copy, Debug)]
pub struct GcRuntimeConfig {
    pub fuel_budget: u64,
    pub gc_heap_initial_bytes: u64,
    pub gc_heap_limit_bytes: u64,
    pub linear_memory_limit_bytes: usize,
}

impl Default for GcRuntimeConfig {
    fn default() -> Self {
        Self {
            fuel_budget: 200_000_000,
            gc_heap_initial_bytes: 256 << 10,
            gc_heap_limit_bytes: 64 << 20,
            linear_memory_limit_bytes: 64 << 20,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagRecord {
    pub severity: i32, // 0 = Error, 1 = Warning, 2 = Info
    pub message: String,
    pub locs: Vec<i64>,
}

#[derive(Clone, Debug)]
pub struct BlameRecord {
    pub message: String,
    pub locs: Vec<i64>,
}

#[derive(Clone, Debug)]
pub enum FmtNode {
    Empty,
    Str(u32, String),
    Int(u32, i64),
    Float(u32, f64, bool),
    JsonStr(u32, String),
    Concat(u32, u32),
}

#[derive(Clone)]
pub struct HostPres {
    pub bytes_arr: Arc<ArrayRefPre>,
    pub any_arr: Arc<ArrayRefPre>,
    pub int_struct: Arc<StructRefPre>,
    pub float_struct: Arc<StructRefPre>,
    pub str_struct: Arc<StructRefPre>,
    pub bytes_val_struct: Arc<StructRefPre>,
}

pub struct StoreState {
    pub limits: StoreLimits,
    pub manifest: Manifest,
    pub line_indices: Vec<(u32, LineIndex)>,
    pub host_pres: Option<HostPres>,
    pub value_pres: Option<ValuePres>,
    pub regexes: Vec<regex::Regex>,
    pub fmts: Vec<FmtNode>,
    pub blames: Vec<BlameRecord>,
    pub hashes: Vec<telora_sha256::Context>,
    pub diagnostics: Vec<DiagRecord>,
    pub diag_scopes: Vec<usize>,
    pub captured_diags: Vec<DiagRecord>,
    pub debug_events: Vec<String>,
    pub last_json_blame: Option<i32>,
}

impl StoreState {
    pub fn new(config: &GcRuntimeConfig, manifest: Manifest) -> Self {
        let limits = StoreLimitsBuilder::new()
            .memory_size(config.linear_memory_limit_bytes)
            .trap_on_grow_failure(true)
            .build();
        let line_indices = manifest
            .sources
            .iter()
            .filter_map(|s| LineIndex::new(&s.text).ok().map(|idx| (s.id, idx)))
            .collect();
        Self {
            limits,
            manifest,
            line_indices,
            host_pres: None,
            value_pres: None,
            regexes: Vec::new(),
            fmts: vec![FmtNode::Empty],
            blames: Vec::new(),
            hashes: Vec::new(),
            diagnostics: Vec::new(),
            diag_scopes: Vec::new(),
            captured_diags: Vec::new(),
            debug_events: Vec::new(),
            last_json_blame: None,
        }
    }

    pub fn push_error(&mut self, message: impl Into<String>, loc_val: i64) {
        self.diagnostics.push(DiagRecord {
            severity: 0,
            message: message.into(),
            locs: if loc_val != 0 { vec![loc_val] } else { vec![] },
        });
    }

    pub fn record_json_blame(&mut self, message: String, call_loc: i64, subj_loc: i64) {
        let id = self.blames.len() as i32;
        let locs = if subj_loc != 0 && subj_loc != call_loc {
            vec![call_loc, subj_loc]
        } else if call_loc != 0 {
            vec![call_loc]
        } else {
            vec![]
        };
        self.blames.push(BlameRecord { message, locs });
        self.last_json_blame = Some(id);
    }
}

pub fn build_engine(config: &GcRuntimeConfig) -> wasmtime::Result<Engine> {
    let mut cfg = Config::new();
    cfg.wasm_gc(true)
        .wasm_function_references(true)
        .wasm_tail_call(true)
        .consume_fuel(true)
        .collector(Collector::Copying)
        .gc_heap_initial_size(config.gc_heap_initial_bytes)
        .gc_heap_reservation(config.gc_heap_limit_bytes)
        .gc_heap_reservation_for_growth(0)
        .gc_heap_may_move(false);
    Engine::new(&cfg)
}

pub fn new_store(
    engine: &Engine,
    config: &GcRuntimeConfig,
    manifest: Manifest,
) -> wasmtime::Result<Store<StoreState>> {
    let mut store = Store::new(engine, StoreState::new(config, manifest));
    store.limiter(|state| &mut state.limits);
    store.set_fuel(config.fuel_budget)?;

    let bytes_arr_ty = ArrayType::new(
        engine,
        FieldType::new(Mutability::Var, StorageType::I8),
    );
    let any_arr_ty = ArrayType::new(
        engine,
        FieldType::new(
            Mutability::Var,
            StorageType::ValType(ValType::ANYREF),
        ),
    );
    let int_ty = StructType::new(
        engine,
        [
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
        ],
    )?;
    let float_ty = StructType::new(
        engine,
        [
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::F64)),
        ],
    )?;
    let str_ty = StructType::new(
        engine,
        [
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
            FieldType::new(
                Mutability::Const,
                StorageType::ValType(ValType::Ref(wasmtime::RefType::new(
                    false,
                    wasmtime::HeapType::ConcreteArray(bytes_arr_ty.clone()),
                ))),
            ),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I32)),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I32)),
        ],
    )?;

    let pres = HostPres {
        bytes_arr: Arc::new(ArrayRefPre::new(&mut store, bytes_arr_ty)),
        any_arr: Arc::new(ArrayRefPre::new(&mut store, any_arr_ty)),
        int_struct: Arc::new(StructRefPre::new(&mut store, int_ty)),
        float_struct: Arc::new(StructRefPre::new(&mut store, float_ty)),
        str_struct: Arc::new(StructRefPre::new(&mut store, str_ty.clone())),
        bytes_val_struct: Arc::new(StructRefPre::new(&mut store, str_ty)),
    };
    store.data_mut().host_pres = Some(pres);
    Ok(store)
}

pub fn charge_fuel(caller: &mut Caller<'_, StoreState>, units: u64) -> wasmtime::Result<()> {
    if units == 0 {
        return Ok(());
    }
    let rem = caller.get_fuel()?;
    if rem <= units {
        caller.set_fuel(0)?;
        return Err(wasmtime::Error::from(Trap::OutOfFuel));
    }
    caller.set_fuel(rem - units)
}

pub fn read_bytes_slice(
    caller: &mut Caller<'_, StoreState>,
    arr: &Rooted<ArrayRef>,
    start: i32,
    end: i32,
) -> wasmtime::Result<Vec<u8>> {
    let len = arr.len(&*caller)? as usize;
    let s = usize::try_from(start).unwrap_or(usize::MAX);
    let e = usize::try_from(end).unwrap_or(usize::MAX);
    if s > e || e > len {
        wasmtime::bail!("invalid slice bounds {start}..{end} for byte array len {len}");
    }
    let mut out = Vec::with_capacity(e - s);
    for (idx, val) in arr.elems(&mut *caller)?.enumerate() {
        if idx >= s && idx < e {
            out.push(val.unwrap_i32() as u8);
        }
    }
    Ok(out)
}

pub fn read_str_ref(
    caller: &mut Caller<'_, StoreState>,
    sref: &Rooted<StructRef>,
) -> wasmtime::Result<String> {
    let arr = sref
        .field(&mut *caller, 1)?
        .unwrap_anyref()
        .unwrap()
        .unwrap_array(&*caller)?;
    let start = sref.field(&mut *caller, 2)?.unwrap_i32();
    let end = sref.field(&mut *caller, 3)?.unwrap_i32();
    let bytes = read_bytes_slice(caller, &arr, start, end)?;
    Ok(String::from_utf8(bytes)?)
}

pub fn alloc_byte_array_ref(
    caller: &mut Caller<'_, StoreState>,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<ArrayRef>> {
    let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().bytes_arr);
    let elems: Vec<Val> = bytes.iter().map(|&b| Val::I32(i32::from(b))).collect();
    ArrayRef::new_fixed(caller, &pre, &elems)
}

pub fn alloc_str_ref(
    caller: &mut Caller<'_, StoreState>,
    loc_val: i64,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().str_struct);
    let arr = alloc_byte_array_ref(caller, bytes)?;
    let len = i32::try_from(bytes.len())?;
    StructRef::new(
        caller,
        &pre,
        &[
            Val::I64(loc_val),
            Val::AnyRef(Some(arr.to_anyref())),
            Val::I32(0),
            Val::I32(len),
        ],
    )
}

pub fn alloc_bytes_val_ref(
    caller: &mut Caller<'_, StoreState>,
    loc_val: i64,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().bytes_val_struct);
    let arr = alloc_byte_array_ref(caller, bytes)?;
    let len = i32::try_from(bytes.len())?;
    StructRef::new(
        caller,
        &pre,
        &[
            Val::I64(loc_val),
            Val::AnyRef(Some(arr.to_anyref())),
            Val::I32(0),
            Val::I32(len),
        ],
    )
}

pub fn alloc_int_ref(
    caller: &mut Caller<'_, StoreState>,
    loc_val: i64,
    val: i64,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().int_struct);
    StructRef::new(caller, &pre, &[Val::I64(loc_val), Val::I64(val)])
}

pub fn alloc_float_ref(
    caller: &mut Caller<'_, StoreState>,
    loc_val: i64,
    val: f64,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().float_struct);
    StructRef::new(caller, &pre, &[Val::I64(loc_val), Val::F64(val.to_bits())])
}

fn render_fmt(nodes: &[FmtNode], id: u32, out: &mut String) {
    let mut pieces = Vec::new();
    let mut work = vec![id];
    while let Some(cur) = work.pop() {
        match &nodes[cur as usize] {
            FmtNode::Empty => {}
            FmtNode::Str(prev, s) => {
                pieces.push(FmtPiece::Str(s));
                if *prev != 0 {
                    work.push(*prev);
                }
            }
            FmtNode::Int(prev, n) => {
                pieces.push(FmtPiece::Int(*n));
                if *prev != 0 {
                    work.push(*prev);
                }
            }
            FmtNode::Float(prev, f, json_mode) => {
                pieces.push(FmtPiece::Float(*f, *json_mode));
                if *prev != 0 {
                    work.push(*prev);
                }
            }
            FmtNode::JsonStr(prev, s) => {
                pieces.push(FmtPiece::JsonStr(s));
                if *prev != 0 {
                    work.push(*prev);
                }
            }
            FmtNode::Concat(prev, other) => {
                if *prev != 0 {
                    work.push(*prev);
                }
                work.push(*other);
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

enum FmtPiece<'a> {
    Str(&'a str),
    Int(i64),
    Float(f64, bool),
    JsonStr(&'a str),
}

fn hash_fmt(nodes: &[FmtNode], id: u32) -> [u8; 32] {
    let mut rendered = String::new();
    render_fmt(nodes, id, &mut rendered);
    let mut ctx = telora_sha256::Context::default();
    ctx.update(rendered.as_bytes());
    ctx.finish()
}

fn error_code_message(code: i32) -> &'static str {
    match code {
        ERROR_OVERFLOW => "integer overflow",
        ERROR_DIVISION => "division by zero",
        ERROR_CYCLE => "cyclic global initialization",
        ERROR_INDEX => "index out of bounds",
        ERROR_KEY => "dictionary key is absent",
        ERROR_MATCH => "non-exhaustive match",
        ERROR_DATA => "data module has no value",
        ERROR_UNINITIALIZED_CALL => "called uninitialized function",
        ERROR_UNINITIALIZED_FUNCTION => "referenced uninitialized function",
        _ => "runtime error",
    }
}

pub fn build_linker(engine: &Engine) -> wasmtime::Result<Linker<StoreState>> {
    let mut linker = Linker::new(engine);

    linker.func_wrap(
        "telora_host",
        "fail",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, arr: Rooted<ArrayRef>, s: i32, e: i32| {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let msg = String::from_utf8(bytes)?;
            caller.data_mut().push_error(msg, loc_val);
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fail_code",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, code: i32| {
            caller.data_mut().push_error(error_code_message(code), loc_val);
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "warn",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, arr: Rooted<ArrayRef>, s: i32, e: i32| {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let msg = String::from_utf8(bytes)?;
            caller.data_mut().diagnostics.push(DiagRecord {
                severity: 1,
                message: msg,
                locs: if loc_val != 0 { vec![loc_val] } else { vec![] },
            });
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_new",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let message = String::from_utf8(bytes)?;
            let id = i32::try_from(caller.data().blames.len())?;
            let locs = if loc_val != 0 { vec![loc_val] } else { vec![] };
            caller.data_mut().blames.push(BlameRecord { message, locs });
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_add_subject",
        |mut caller: Caller<'_, StoreState>, id: i32, subj_loc: i64| {
            if subj_loc != 0
                && let Some(rec) = caller.data_mut().blames.get_mut(id as usize)
            {
                rec.locs.push(subj_loc);
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_raise",
        |mut caller: Caller<'_, StoreState>, id: i32| {
            if let Some(rec) = caller.data().blames.get(id as usize).cloned() {
                caller.data_mut().diagnostics.push(DiagRecord {
                    severity: 0,
                    message: rec.message,
                    locs: rec.locs,
                });
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_message",
        |mut caller: Caller<'_, StoreState>, id: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let msg = caller
                .data()
                .blames
                .get(id as usize)
                .map(|b| b.message.clone())
                .unwrap_or_default();
            alloc_str_ref(&mut caller, loc_val, msg.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_with_message",
        |mut caller: Caller<'_, StoreState>, id: i32, arr: Rooted<ArrayRef>, s: i32, e: i32, _loc: i64| -> wasmtime::Result<i32> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let message = String::from_utf8(bytes)?;
            let locs = caller
                .data()
                .blames
                .get(id as usize)
                .map(|b| b.locs.clone())
                .unwrap_or_default();
            let next_id = i32::try_from(caller.data().blames.len())?;
            caller.data_mut().blames.push(BlameRecord { message, locs });
            Ok(next_id)
        },
    )?;

    linker.func_wrap("telora_host", "diag_enter", |mut caller: Caller<'_, StoreState>| {
        let mark = caller.data().diagnostics.len();
        caller.data_mut().diag_scopes.push(mark);
    })?;

    linker.func_wrap(
        "telora_host",
        "diag_leave_count",
        |mut caller: Caller<'_, StoreState>| -> i32 {
            let start = caller.data_mut().diag_scopes.pop().unwrap_or(0);
            let drained = caller.data_mut().diagnostics.split_off(start);
            let len = drained.len() as i32;
            caller.data_mut().captured_diags = drained;
            len
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "diag_captured_severity",
        |caller: Caller<'_, StoreState>, idx: i32| -> i32 {
            caller
                .data()
                .captured_diags
                .get(idx as usize)
                .map_or(0, |d| d.severity)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "diag_captured_msg",
        |mut caller: Caller<'_, StoreState>, idx: i32| -> wasmtime::Result<Rooted<StructRef>> {
            let (msg, loc_val) = caller
                .data()
                .captured_diags
                .get(idx as usize)
                .map(|d| (d.message.clone(), d.locs.first().copied().unwrap_or(0)))
                .unwrap_or_default();
            alloc_str_ref(&mut caller, loc_val, msg.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "diag_captured_loc_count",
        |caller: Caller<'_, StoreState>, idx: i32| -> i32 {
            caller
                .data()
                .captured_diags
                .get(idx as usize)
                .map_or(0, |d| d.locs.len() as i32)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "diag_captured_loc",
        |caller: Caller<'_, StoreState>, idx: i32, k: i32| -> i64 {
            caller
                .data()
                .captured_diags
                .get(idx as usize)
                .and_then(|d| d.locs.get(k as usize).copied())
                .unwrap_or(0)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "debug_emit",
        |mut caller: Caller<'_, StoreState>,
         loc_val: i64,
         msg_arr: Rooted<ArrayRef>,
         ms: i32,
         me: i32,
         expr_arr: Rooted<ArrayRef>,
         es: i32,
         ee: i32,
         val_str: Rooted<StructRef>| -> wasmtime::Result<()> {
            let msg = String::from_utf8(read_bytes_slice(&mut caller, &msg_arr, ms, me)?)?;
            let expr = String::from_utf8(read_bytes_slice(&mut caller, &expr_arr, es, ee)?)?;
            let val = read_str_ref(&mut caller, &val_str)?;
            caller.data_mut().debug_events.push(format!(
                "{}:{}:{}",
                loc_val,
                if msg.is_empty() { expr } else { msg },
                val
            ));
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "bytes_eq",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         b: Rooted<ArrayRef>,
         bs: i32,
         be: i32| -> wasmtime::Result<i32> {
            let len_a = (ae - as_).max(0);
            let len_b = (be - bs).max(0);
            if len_a != len_b {
                return Ok(0);
            }
            let va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            charge_fuel(&mut caller, va.len() as u64 / 16)?;
            Ok(i32::from(va == vb))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "bytes_cmp",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         b: Rooted<ArrayRef>,
         bs: i32,
         be: i32| -> wasmtime::Result<i32> {
            let va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            charge_fuel(&mut caller, va.len().min(vb.len()) as u64 / 16)?;
            Ok(match va.cmp(&vb) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            })
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "bytes_concat",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         b: Rooted<ArrayRef>,
         bs: i32,
         be: i32| -> wasmtime::Result<Rooted<ArrayRef>> {
            let mut va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            va.extend_from_slice(&vb);
            charge_fuel(&mut caller, va.len() as u64 / 8)?;
            alloc_byte_array_ref(&mut caller, &va)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_len_chars",
        |mut caller: Caller<'_, StoreState>, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i64> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let text = core::str::from_utf8(&bytes)?;
            Ok(text.chars().count() as i64)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_starts_with",
        |mut caller: Caller<'_, StoreState>, a: Rooted<ArrayRef>, as_: i32, ae: i32, b: Rooted<ArrayRef>, bs: i32, be: i32| -> wasmtime::Result<i32> {
            let va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            Ok(i32::from(va.starts_with(&vb)))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_ends_with",
        |mut caller: Caller<'_, StoreState>, a: Rooted<ArrayRef>, as_: i32, ae: i32, b: Rooted<ArrayRef>, bs: i32, be: i32| -> wasmtime::Result<i32> {
            let va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            Ok(i32::from(va.ends_with(&vb)))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_contains",
        |mut caller: Caller<'_, StoreState>, a: Rooted<ArrayRef>, as_: i32, ae: i32, b: Rooted<ArrayRef>, bs: i32, be: i32| -> wasmtime::Result<i32> {
            let va = read_bytes_slice(&mut caller, &a, as_, ae)?;
            let vb = read_bytes_slice(&mut caller, &b, bs, be)?;
            let sa = core::str::from_utf8(&va)?;
            let sb = core::str::from_utf8(&vb)?;
            Ok(i32::from(sa.contains(sb)))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_replace",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         p: Rooted<ArrayRef>,
         ps: i32,
         pe: i32,
         t: Rooted<ArrayRef>,
         ts: i32,
         te: i32,
         loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let sa = String::from_utf8(read_bytes_slice(&mut caller, &a, as_, ae)?)?;
            let sp = String::from_utf8(read_bytes_slice(&mut caller, &p, ps, pe)?)?;
            let st = String::from_utf8(read_bytes_slice(&mut caller, &t, ts, te)?)?;
            let out = sa.replace(&sp, &st);
            charge_fuel(&mut caller, out.len() as u64 / 4)?;
            alloc_str_ref(&mut caller, loc_val, out.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_split",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         sep: Rooted<ArrayRef>,
         ss: i32,
         se: i32,
         mode: i32,
         loc_val: i64| -> wasmtime::Result<Rooted<ArrayRef>> {
            let sa = String::from_utf8(read_bytes_slice(&mut caller, &a, as_, ae)?)?;
            let ssep = String::from_utf8(read_bytes_slice(&mut caller, &sep, ss, se)?)?;
            let parts: Vec<&str> = if mode == 1 {
                sa.lines().collect()
            } else {
                sa.split(&ssep).collect()
            };
            let mut vals = Vec::with_capacity(parts.len());
            for part in parts {
                let sref = alloc_str_ref(&mut caller, loc_val, part.as_bytes())?;
                vals.push(Val::AnyRef(Some(sref.to_anyref())));
            }
            let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().any_arr);
            ArrayRef::new_fixed(&mut caller, &pre, &vals)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_join",
        |mut caller: Caller<'_, StoreState>,
         strs: Rooted<ArrayRef>,
         count: i32,
         sep: Rooted<ArrayRef>,
         ss: i32,
         se: i32,
         loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let sep_str = String::from_utf8(read_bytes_slice(&mut caller, &sep, ss, se)?)?;
            let mut out = String::new();
            for i in 0..count.max(0) as u32 {
                if i != 0 {
                    out.push_str(&sep_str);
                }
                let sref = strs
                    .get(&mut caller, i)?
                    .unwrap_anyref()
                    .unwrap()
                    .unwrap_struct(&caller)?;
                out.push_str(&read_str_ref(&mut caller, &sref)?);
            }
            charge_fuel(&mut caller, out.len() as u64 / 4)?;
            alloc_str_ref(&mut caller, loc_val, out.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "str_transform",
        |mut caller: Caller<'_, StoreState>,
         a: Rooted<ArrayRef>,
         as_: i32,
         ae: i32,
         op: i32,
         n: i64,
         p: Rooted<ArrayRef>,
         ps: i32,
         pe: i32,
         loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let input = String::from_utf8(read_bytes_slice(&mut caller, &a, as_, ae)?)?;
            let out = match op {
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
                    let mut out = input;
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out
                }
                2 => {
                    let prefix = String::from_utf8(read_bytes_slice(&mut caller, &p, ps, pe)?)?;
                    let mut out = String::new();
                    for line in input.split_inclusive('\n') {
                        if let Some(pos) = line.find(&prefix)
                            && line[..pos].chars().all(|c| c == ' ' || c == '\t')
                        {
                            out.push_str(&line[pos + prefix.len()..]);
                        } else {
                            out.push_str(line);
                        }
                    }
                    out
                }
                _ => input,
            };
            alloc_str_ref(&mut caller, loc_val, out.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "int_to_str",
        |mut caller: Caller<'_, StoreState>, val: i64, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let s = val.to_string();
            alloc_str_ref(&mut caller, loc_val, s.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "float_to_str",
        |mut caller: Caller<'_, StoreState>, val: f64, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let s = format!("{val}");
            alloc_str_ref(&mut caller, loc_val, s.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "parse_int",
        |mut caller: Caller<'_, StoreState>, arr: Rooted<ArrayRef>, s: i32, e: i32, loc_val: i64| -> wasmtime::Result<Option<Rooted<StructRef>>> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let text = core::str::from_utf8(&bytes)?;
            match text.parse::<i64>() {
                Ok(n) => Ok(Some(alloc_int_ref(&mut caller, loc_val, n)?)),
                Err(_) => Ok(None),
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "parse_float",
        |mut caller: Caller<'_, StoreState>, arr: Rooted<ArrayRef>, s: i32, e: i32, loc_val: i64| -> wasmtime::Result<Option<Rooted<StructRef>>> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let text = core::str::from_utf8(&bytes)?;
            match text.parse::<f64>().ok().filter(|v| v.is_finite()) {
                Some(f) => Ok(Some(alloc_float_ref(&mut caller, loc_val, f)?)),
                None => Ok(None),
            }
        },
    )?;

    linker.func_wrap("telora_host", "float_rem", |a: f64, b: f64| -> f64 { a % b })?;

    linker.func_wrap("telora_host", "fmt_empty", || -> i32 { 0 })?;

    linker.func_wrap(
        "telora_host",
        "fmt_write_str",
        |mut caller: Caller<'_, StoreState>, f: i32, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            let text = String::from_utf8(read_bytes_slice(&mut caller, &arr, s, e)?)?;
            let id = i32::try_from(caller.data().fmts.len())?;
            caller.data_mut().fmts.push(FmtNode::Str(f as u32, text));
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_write_int",
        |mut caller: Caller<'_, StoreState>, f: i32, v: i64| -> wasmtime::Result<i32> {
            let id = i32::try_from(caller.data().fmts.len())?;
            caller.data_mut().fmts.push(FmtNode::Int(f as u32, v));
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_write_float",
        |mut caller: Caller<'_, StoreState>, f: i32, v: f64, json_mode: i32| -> wasmtime::Result<i32> {
            if json_mode != 0 && !v.is_finite() {
                caller
                    .data_mut()
                    .push_error("JSON cannot represent non-finite float", 0);
                return Ok(-1);
            }
            let id = i32::try_from(caller.data().fmts.len())?;
            caller
                .data_mut()
                .fmts
                .push(FmtNode::Float(f as u32, v, json_mode != 0));
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_encode_json_str",
        |mut caller: Caller<'_, StoreState>, f: i32, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            let text = String::from_utf8(read_bytes_slice(&mut caller, &arr, s, e)?)?;
            let id = i32::try_from(caller.data().fmts.len())?;
            caller.data_mut().fmts.push(FmtNode::JsonStr(f as u32, text));
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_write_fmt",
        |mut caller: Caller<'_, StoreState>, f: i32, other: i32| -> wasmtime::Result<i32> {
            let id = i32::try_from(caller.data().fmts.len())?;
            caller
                .data_mut()
                .fmts
                .push(FmtNode::Concat(f as u32, other as u32));
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_render",
        |mut caller: Caller<'_, StoreState>, f: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let mut out = String::new();
            render_fmt(&caller.data().fmts, f as u32, &mut out);
            charge_fuel(&mut caller, out.len() as u64 / 4)?;
            alloc_str_ref(&mut caller, loc_val, out.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_eq",
        |caller: Caller<'_, StoreState>, a: i32, b: i32| -> i32 {
            if a == b {
                return 1;
            }
            i32::from(hash_fmt(&caller.data().fmts, a as u32) == hash_fmt(&caller.data().fmts, b as u32))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "fmt_prepare",
        |mut caller: Caller<'_, StoreState>,
         arr: Rooted<ArrayRef>,
         s: i32,
         e: i32,
         loc_val: i64| -> wasmtime::Result<Option<Rooted<ArrayRef>>> {
            let src = String::from_utf8(read_bytes_slice(&mut caller, &arr, s, e)?)?;
            let Ok(parts) = scan_fmt_template(&src) else {
                caller
                    .data_mut()
                    .push_error("invalid Display template string", loc_val);
                return Ok(None);
            };
            let mut vals = Vec::with_capacity(parts.len());
            for p in parts {
                let sr = alloc_str_ref(&mut caller, loc_val, p.as_bytes())?;
                vals.push(Val::AnyRef(Some(sr.to_anyref())));
            }
            let pre = Arc::clone(&caller.data().host_pres.as_ref().unwrap().any_arr);
            Ok(Some(ArrayRef::new_fixed(&mut caller, &pre, &vals)?))
        },
    )?;

    linker.func_wrap("telora_host", "json_parse", json_parse_impl)?;
    linker.func_wrap("telora_host", "json_stringify", json_stringify_impl)?;

    linker.func_wrap(
        "telora_host",
        "regex_compile",
        |mut caller: Caller<'_, StoreState>, arr: Rooted<ArrayRef>, s: i32, e: i32, loc_val: i64| -> wasmtime::Result<i32> {
            let pattern = String::from_utf8(read_bytes_slice(&mut caller, &arr, s, e)?)?;
            charge_fuel(&mut caller, (pattern.len() as u64).saturating_mul(4))?;
            match regex::Regex::new(&pattern) {
                Ok(re) => {
                    let id = i32::try_from(caller.data().regexes.len())?;
                    caller.data_mut().regexes.push(re);
                    Ok(id)
                }
                Err(err) => {
                    caller.data_mut().push_error(err.to_string(), loc_val);
                    Ok(-1)
                }
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "regex_is_match",
        |mut caller: Caller<'_, StoreState>, id: i32, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            charge_fuel(&mut caller, bytes.len() as u64 / 2)?;
            let text = core::str::from_utf8(&bytes)?;
            Ok(i32::from(
                caller
                    .data()
                    .regexes
                    .get(id as usize)
                    .is_some_and(|re| re.is_match(text)),
            ))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "regex_group_span",
        |mut caller: Caller<'_, StoreState>,
         id: i32,
         arr: Rooted<ArrayRef>,
         s: i32,
         e: i32,
         name_arr: Rooted<ArrayRef>,
         ns: i32,
         ne: i32| -> wasmtime::Result<i64> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let name_bytes = read_bytes_slice(&mut caller, &name_arr, ns, ne)?;
            charge_fuel(&mut caller, bytes.len() as u64 / 2)?;
            let text = core::str::from_utf8(&bytes)?;
            let gname = core::str::from_utf8(&name_bytes)?;
            let Some(re) = caller.data().regexes.get(id as usize) else {
                return Ok(-2);
            };
            let Some(caps) = re.captures(text) else {
                return Ok(-2);
            };
            let Some(m) = caps.name(gname) else {
                return Ok(-1);
            };
            let ms = s + m.start() as i32;
            let me = s + m.end() as i32;
            Ok(((ms as i64) << 32) | (me as i64 & 0xffff_ffff))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "regex_eq",
        |caller: Caller<'_, StoreState>, a: i32, b: i32| -> i32 {
            let r = &caller.data().regexes;
            i32::from(
                r.get(a as usize)
                    .zip(r.get(b as usize))
                    .is_some_and(|(x, y)| x.as_str() == y.as_str()),
            )
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "hash_sha256",
        |mut caller: Caller<'_, StoreState>, arr: Rooted<ArrayRef>, s: i32, e: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            charge_fuel(&mut caller, (bytes.len() as u64).max(8))?;
            let hex = telora_sha256::hex(&bytes);
            alloc_str_ref(&mut caller, loc_val, hex.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "hash_new",
        |mut caller: Caller<'_, StoreState>| -> wasmtime::Result<i32> {
            let mut ctx = telora_sha256::Context::default();
            ctx.update(b"telora.hash\0\x01");
            let id = i32::try_from(caller.data().hashes.len())?;
            caller.data_mut().hashes.push(ctx);
            Ok(id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "hash_update",
        |mut caller: Caller<'_, StoreState>, id: i32, kind: i32, arr: Rooted<ArrayRef>, s: i32, e: i32, int_val: i64| -> wasmtime::Result<i32> {
            let mut ctx = caller.data().hashes[id as usize].clone();
            match kind {
                0 => {
                    let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
                    ctx.update(&[1]);
                    ctx.update(&(bytes.len() as u64).to_be_bytes());
                    ctx.update(&bytes);
                }
                1 => {
                    let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
                    ctx.update(&[2]);
                    ctx.update(&(bytes.len() as u64).to_be_bytes());
                    ctx.update(&bytes);
                }
                2 => {
                    ctx.update(&[3]);
                    ctx.update(&int_val.to_be_bytes());
                }
                _ => {}
            }
            let next_id = i32::try_from(caller.data().hashes.len())?;
            caller.data_mut().hashes.push(ctx);
            Ok(next_id)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "hash_finish",
        |mut caller: Caller<'_, StoreState>, id: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let digest = caller.data().hashes[id as usize].clone().finish();
            alloc_bytes_val_ref(&mut caller, loc_val, &digest)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "hash_eq",
        |caller: Caller<'_, StoreState>, a: i32, b: i32| -> i32 {
            let h = &caller.data().hashes;
            i32::from(h.get(a as usize) == h.get(b as usize))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "sort_string_pairs",
        |mut caller: Caller<'_, StoreState>,
         keys: Rooted<ArrayRef>,
         vals: Rooted<ArrayRef>,
         len: i32| -> wasmtime::Result<i32> {
            let n = len.max(0) as u32;
            charge_fuel(&mut caller, (n as u64) * 4)?;
            let mut entries = Vec::with_capacity(n as usize);
            for i in 0..n {
                let k_val = keys.get(&mut caller, i)?;
                let k_struct = k_val.unwrap_anyref().unwrap().unwrap_struct(&caller)?;
                let k_str = read_str_ref(&mut caller, &k_struct)?;
                let v_val = vals.get(&mut caller, i)?;
                entries.push((k_str, k_val, v_val));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for i in 1..entries.len() {
                if entries[i - 1].0 == entries[i].0 {
                    return Ok(i as i32);
                }
            }
            for (i, (_, k_val, v_val)) in entries.into_iter().enumerate() {
                keys.set(&mut caller, i as u32, k_val)?;
                vals.set(&mut caller, i as u32, v_val)?;
            }
            Ok(-1)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "path_op",
        |mut caller: Caller<'_, StoreState>, op: i32, arr: Rooted<ArrayRef>, s: i32, e: i32, loc_val: i64| -> wasmtime::Result<Option<Rooted<StructRef>>> {
            let input = String::from_utf8(read_bytes_slice(&mut caller, &arr, s, e)?)?;
            let out: Option<String> = match op {
                0 => Some(normalize_lexical_path(&input)),
                1 => {
                    let norm = normalize_lexical_path(&input);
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
                    let norm = normalize_lexical_path(&input);
                    match norm.as_str() {
                        "." | "/" | ".." => None,
                        v => v.rsplit('/').next().map(|s| s.into()),
                    }
                }
                3 => Some(uri_encode(&input)),
                4 => uri_decode(&input),
                _ => None,
            };
            match out {
                Some(res) => Ok(Some(alloc_str_ref(&mut caller, loc_val, res.as_bytes())?)),
                None => Ok(None),
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "path_join",
        |mut caller: Caller<'_, StoreState>, strs: Rooted<ArrayRef>, count: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let mut parts = Vec::with_capacity(count.max(0) as usize);
            for i in 0..count.max(0) as u32 {
                let sref = strs
                    .get(&mut caller, i)?
                    .unwrap_anyref()
                    .unwrap()
                    .unwrap_struct(&caller)?;
                parts.push(read_str_ref(&mut caller, &sref)?);
            }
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
            let norm = normalize_lexical_path(&joined);
            alloc_str_ref(&mut caller, loc_val, norm.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "source_name",
        |mut caller: Caller<'_, StoreState>, packed_loc: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let (src, _, _) = loc::unpack(packed_loc);
            let name = caller
                .data()
                .manifest
                .sources
                .iter()
                .find(|s| s.id == src)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            alloc_str_ref(&mut caller, packed_loc, name.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "source_coords",
        |caller: Caller<'_, StoreState>, packed_loc: i64, is_end: i32| -> i64 {
            let (src, start, end) = loc::unpack(packed_loc);
            let pt = if is_end != 0 { end } else { start };
            if let Some((_, idx)) = caller.data().line_indices.iter().find(|(id, _)| *id == src) {
                let coords = idx.point(pt);
                let line = (coords >> 32) as u32;
                let off = coords as u32;
                (((line as i64) + 1) << 32) | (off as i64 & 0xffff_ffff)
            } else {
                pt as i64
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_from_last_json",
        |mut caller: Caller<'_, StoreState>| -> i32 {
            caller.data_mut().last_json_blame.take().unwrap_or(0)
        },
    )?;

    Ok(linker)
}

fn scan_fmt_template(source: &str) -> Result<Vec<String>, ()> {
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
                    Some((_, '{')) | None => return Err(()),
                    Some(_) => {}
                }
            };
            let field = &source[index + 1..end];
            if field.is_empty()
                || field.starts_with(|c: char| c.is_ascii_digit())
                || !field.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            {
                return Err(());
            }
            parts.push(core::mem::take(&mut cur_lit));
            parts.push(field.into());
            start = end + 1;
        } else {
            return Err(());
        }
    }
    cur_lit.push_str(&source[start..]);
    parts.push(cur_lit);
    Ok(parts)
}

fn normalize_lexical_path(input: &str) -> String {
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

fn uri_encode(input: &str) -> String {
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

fn uri_decode(input: &str) -> Option<String> {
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
