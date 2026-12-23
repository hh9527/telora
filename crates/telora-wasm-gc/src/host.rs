//! Deterministic Wasmtime + Copying-GC runtime host implementation (RFC 0324).
use crate::{
    host_abi::*,
    host_json::{ValuePres, data_parse_impl, json_stringify_impl},
    host_util::{
        SourceLines, error_code_message, fmt_nodes_eq, normalize_lexical_path, render_fmt,
        scan_fmt_template, uri_decode, uri_encode,
    },
    loc,
    types::Manifest,
};
use std::{collections::BTreeMap, sync::Arc};
use wasmtime::{
    AnyRef, ArrayRef, ArrayRefPre, ArrayType, AsContextMut, Caller, Collector, Config, Engine,
    FieldType, Linker, Mutability, Rooted, StorageType, Store, StoreLimits, StoreLimitsBuilder,
    StructRef, StructRefPre, StructType, Trap, Val, ValType,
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
    pub init_root: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct BlameRecord {
    pub message: String,
    pub locs: Vec<i64>,
}
pub use crate::host_util::FmtNode;
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct GcDebugEvent {
    pub name: String,
    pub repr: String,
    pub module: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone)]
pub struct HostPres {
    pub bytes_arr: Arc<ArrayRefPre>,
    pub any_arr: Arc<ArrayRefPre>,
    pub int_struct: Arc<StructRefPre>,
    pub float_struct: Arc<StructRefPre>,
    pub bool_struct: Arc<StructRefPre>,
    pub unit_struct: Arc<StructRefPre>,
    pub str_struct: Arc<StructRefPre>,
    pub bytes_val_struct: Arc<StructRefPre>,
}

pub struct StoreState {
    pub limits: StoreLimits,
    pub manifest: Manifest,
    pub line_indices: Vec<(u32, SourceLines)>,
    pub host_pres: Option<HostPres>,
    pub value_pres: Option<Arc<ValuePres>>,
    pub regexes: Vec<regex::Regex>,
    pub fmts: Vec<FmtNode>,
    pub blames: Vec<BlameRecord>,
    pub hashes: Vec<telora_sha256::Context>,
    pub diagnostics: Vec<DiagRecord>,
    pub diag_scopes: Vec<usize>,
    pub captured_diags: Vec<DiagRecord>,
    pub debug_events: Vec<GcDebugEvent>,
    pub last_json_blame: Option<i32>,
    pub current_init_root: i32,
    pub active_globals: Vec<u32>,
    pub service_metadata: BTreeMap<String, String>,
    pub build_information: BTreeMap<String, String>,
    pub sdk_bridge: Option<Arc<dyn crate::sdk_host::SdkCallBridge>>,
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
            .map(|s| (s.id, SourceLines::Ranges(s.lines.clone())))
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
            current_init_root: -1,
            active_globals: Vec::new(),
            service_metadata: BTreeMap::new(),
            build_information: BTreeMap::new(),
            sdk_bridge: None,
        }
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
    let bool_ty = StructType::new(
        engine,
        [
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I32)),
        ],
    )?;
    let unit_ty = StructType::new(
        engine,
        [FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64))],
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
        bool_struct: Arc::new(StructRefPre::new(&mut store, bool_ty)),
        unit_struct: Arc::new(StructRefPre::new(&mut store, unit_ty)),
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
    mut store: impl AsContextMut<Data = StoreState>,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<ArrayRef>> {
    let pre = Arc::clone(&store.as_context().data().host_pres.as_ref().unwrap().bytes_arr);
    if bytes.len() <= 64 {
        let mut buf: [Val; 64] = [const { Val::I32(0) }; 64];
        for (dst, &b) in buf[..bytes.len()].iter_mut().zip(bytes) {
            *dst = Val::I32(i32::from(b));
        }
        return ArrayRef::new_fixed(store.as_context_mut(), &pre, &buf[..bytes.len()]);
    }
    let elems: Vec<Val> = bytes.iter().map(|&b| Val::I32(i32::from(b))).collect();
    ArrayRef::new_fixed(store.as_context_mut(), &pre, &elems)
}

pub fn alloc_str_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<StructRef>> {
    let mut ctx = store.as_context_mut();
    let pre = Arc::clone(&ctx.data().host_pres.as_ref().unwrap().str_struct);
    let arr = alloc_byte_array_ref(ctx.as_context_mut(), bytes)?;
    let len = i32::try_from(bytes.len())?;
    StructRef::new(
        ctx.as_context_mut(),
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
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
    bytes: &[u8],
) -> wasmtime::Result<Rooted<StructRef>> {
    let mut ctx = store.as_context_mut();
    let pre = Arc::clone(
        &ctx.data()
            .host_pres
            .as_ref()
            .unwrap()
            .bytes_val_struct,
    );
    let arr = alloc_byte_array_ref(ctx.as_context_mut(), bytes)?;
    let len = i32::try_from(bytes.len())?;
    StructRef::new(
        ctx.as_context_mut(),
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
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
    val: i64,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&store.as_context().data().host_pres.as_ref().unwrap().int_struct);
    StructRef::new(store.as_context_mut(), &pre, &[Val::I64(loc_val), Val::I64(val)])
}

pub fn alloc_float_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
    val: f64,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&store.as_context().data().host_pres.as_ref().unwrap().float_struct);
    StructRef::new(
        store.as_context_mut(),
        &pre,
        &[Val::I64(loc_val), Val::F64(val.to_bits())],
    )
}

pub fn alloc_bool_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
    val: bool,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&store.as_context().data().host_pres.as_ref().unwrap().bool_struct);
    StructRef::new(
        store.as_context_mut(),
        &pre,
        &[Val::I64(loc_val), Val::I32(i32::from(val))],
    )
}

pub fn alloc_unit_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    loc_val: i64,
) -> wasmtime::Result<Rooted<StructRef>> {
    let pre = Arc::clone(&store.as_context().data().host_pres.as_ref().unwrap().unit_struct);
    StructRef::new(store.as_context_mut(), &pre, &[Val::I64(loc_val)])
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
            let msg = if code == ERROR_CYCLE && !caller.data().active_globals.is_empty() {
                let st = caller.data();
                let chain: Vec<&str> = st
                    .active_globals
                    .iter()
                    .filter_map(|&idx| st.manifest.globals.get(idx as usize).map(|g| g.name.as_str()))
                    .collect();
                if chain.is_empty() {
                    error_code_message(code).to_owned()
                } else {
                    format!("{}: {}", error_code_message(code), chain.join(" -> "))
                }
            } else {
                error_code_message(code).to_owned()
            };
            caller.data_mut().push_error(msg, loc_val);
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "warn",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, arr: Rooted<ArrayRef>, s: i32, e: i32| {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let msg = String::from_utf8(bytes)?;
            let locs = if loc_val != 0 { vec![loc_val] } else { vec![] };
            caller.data_mut().push_diag(1, msg, locs);
            Ok(())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_new",
        |mut caller: Caller<'_, StoreState>, loc_val: i64, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            let bytes = read_bytes_slice(&mut caller, &arr, s, e)?;
            let message = String::from_utf8(bytes)?;
            let locs = if loc_val != 0 { vec![loc_val] } else { vec![] };
            caller.data_mut().blames.push(BlameRecord { message, locs });
            Ok(i32::try_from(caller.data().blames.len())?)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_add_subject",
        |mut caller: Caller<'_, StoreState>, id: i32, subj_loc: i64| {
            if subj_loc != 0
                && let Some(idx) = (id as usize).checked_sub(1)
                && let Some(rec) = caller.data_mut().blames.get_mut(idx)
            {
                rec.locs.push(subj_loc);
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_raise",
        |mut caller: Caller<'_, StoreState>, call_loc: i64, id: i32| {
            if let Some(idx) = (id as usize).checked_sub(1)
                && let Some(rec) = caller.data().blames.get(idx).cloned()
            {
                let locs = if call_loc != 0 {
                    let mut out = vec![call_loc];
                    out.extend(rec.locs.into_iter().skip(1));
                    out
                } else {
                    rec.locs
                };
                caller.data_mut().push_diag(0, rec.message, locs);
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_message",
        |mut caller: Caller<'_, StoreState>, id: i32, loc_val: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let msg = (id as usize)
                .checked_sub(1)
                .and_then(|idx| caller.data().blames.get(idx))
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
            let locs = (id as usize)
                .checked_sub(1)
                .and_then(|idx| caller.data().blames.get(idx))
                .map(|b| b.locs.clone())
                .unwrap_or_default();
            caller.data_mut().blames.push(BlameRecord { message, locs });
            Ok(i32::try_from(caller.data().blames.len())?)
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
         val: Option<Rooted<AnyRef>>,
         ty_id: i32| -> wasmtime::Result<()> {
            let message = if ms < 0 {
                None
            } else {
                Some(String::from_utf8(read_bytes_slice(&mut caller, &msg_arr, ms, me)?)?)
            };
            let expr = String::from_utf8(read_bytes_slice(&mut caller, &expr_arr, es, ee)?)?;
            let repr = match (val, u32::try_from(ty_id)) {
                (Some(any_ref), Ok(tid)) => {
                    let types = std::mem::take(&mut caller.data_mut().manifest.types);
                    let decoded =
                        crate::output::decode_anyref_types(&mut caller, &types, tid, any_ref);
                    caller.data_mut().manifest.types = types;
                    decoded?.to_string()
                }
                _ => "<null>".to_owned(),
            };
            let (src_id, start_off, _) = loc::unpack(loc_val);
            let module = caller
                .data()
                .manifest
                .sources
                .iter()
                .find(|s| s.id == src_id)
                .map(|s| s.module.clone().unwrap_or_else(|| s.name.clone()))
                .unwrap_or_default();
            let line = caller
                .data()
                .line_indices
                .iter()
                .find(|(id, _)| *id == src_id)
                .map_or(0, |(_, idx)| idx.line_col(start_off).0 + 1);
            caller.data_mut().debug_events.push(GcDebugEvent {
                name: expr,
                repr,
                module,
                line,
                message,
            });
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
                sa.split('\n')
                    .map(|line| line.strip_suffix('\r').unwrap_or(line))
                    .collect()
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
            i32::from(fmt_nodes_eq(&caller.data().fmts, a as u32, b as u32))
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
            let parts = match scan_fmt_template(&src) {
                Ok(parts) => parts,
                Err(msg) => {
                    caller.data_mut().push_error(msg, loc_val);
                    return Ok(None);
                }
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

    linker.func_wrap("telora_host", "data_parse", data_parse_impl)?;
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
                    caller
                        .data_mut()
                        .push_error(format!("invalid regular expression: {err}"), loc_val);
                    Ok(-1)
                }
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "regex_is_match",
        |mut caller: Caller<'_, StoreState>, id: i32, arr: Rooted<ArrayRef>, s: i32, e: i32| -> wasmtime::Result<i32> {
            crate::host_json_fast::with_bytes_slice(&mut caller, &arr, s, e, |caller, bytes| {
                charge_fuel(caller, bytes.len() as u64 / 2)?;
                let text = core::str::from_utf8(bytes)?;
                Ok(i32::from(caller.data().regexes.get((id & 0xffff) as usize).is_some_and(|re| re.is_match(text))))
            })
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
            let Some(re) = caller.data().regexes.get((id & 0xffff) as usize) else {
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
                r.get((a & 0xffff) as usize)
                    .zip(r.get((b & 0xffff) as usize))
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
        |caller: Caller<'_, StoreState>, packed_loc: i64, kind: i32| -> i64 {
            let (src, start, end) = loc::unpack(packed_loc);
            let pt = if kind >= 2 { end } else { start };
            if kind == 1 || kind == 3 {
                return pt as i64;
            }
            caller
                .data()
                .line_indices
                .iter()
                .find(|(id, _)| *id == src)
                .map_or(0, |(_, idx)| idx.line_col(pt).0 as i64)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_from_last_json",
        |mut caller: Caller<'_, StoreState>| -> i32 {
            caller.data_mut().last_json_blame.take().unwrap_or(0)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "service_reply",
        |mut caller: Caller<'_, StoreState>,
         payload: Rooted<StructRef>,
         is_err: i32,
         diags: Option<Rooted<AnyRef>>,
         diags_ty: i32,
         call_loc: i64| -> wasmtime::Result<Rooted<StructRef>> {
            let payload_str = read_str_ref(&mut caller, &payload)?;
            let diags_json = match (diags, u32::try_from(diags_ty)) {
                (Some(any_ref), Ok(tid)) => {
                    let types = std::mem::take(&mut caller.data_mut().manifest.types);
                    let value_type = caller.data().manifest.value_type;
                    let decoded =
                        crate::output::decode_anyref_types(&mut caller, &types, tid, any_ref);
                    let json = decoded.and_then(|v| {
                        crate::output::gc_value_to_serde_json_types(&v, &types, value_type, tid)
                            .map_err(|e| wasmtime::format_err!("{e}"))
                    });
                    caller.data_mut().manifest.types = types;
                    serde_json::to_string(&json?)?
                }
                _ => "[]".to_owned(),
            };
            let reply = format!(
                "{{\"schema\":\"telora.service/v1\",\"ok\":{payload_str},\"error\":{},\"diagnostics\":{diags_json}}}",
                is_err != 0
            );
            alloc_str_ref(&mut caller, call_loc, reply.as_bytes())
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "publish_info",
        |mut caller: Caller<'_, StoreState>,
         kind: i32,
         name: Rooted<StructRef>,
         value: Rooted<StructRef>| -> wasmtime::Result<i32> {
            let name_str = read_str_ref(&mut caller, &name)?;
            let value_str = read_str_ref(&mut caller, &value)?;
            if name_str.is_empty() {
                return Ok(0);
            }
            let map = if kind == 0 {
                &mut caller.data_mut().service_metadata
            } else {
                &mut caller.data_mut().build_information
            };
            if map.contains_key(&name_str) {
                return Ok(0);
            }
            map.insert(name_str, value_str);
            Ok(1)
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "blame_warn",
        |mut caller: Caller<'_, StoreState>, call_loc: i64, id: i32| {
            if let Some(idx) = (id as usize).checked_sub(1)
                && let Some(rec) = caller.data().blames.get(idx).cloned()
            {
                let locs = if call_loc != 0 {
                    let mut out = vec![call_loc];
                    out.extend(rec.locs.into_iter().skip(1));
                    out
                } else {
                    rec.locs
                };
                caller.data_mut().push_diag(1, rec.message, locs);
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "set_init_root",
        |mut caller: Caller<'_, StoreState>, idx: i32| {
            caller.data_mut().current_init_root = idx;
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "global_enter",
        |mut caller: Caller<'_, StoreState>, idx: i32| {
            if let Ok(u) = u32::try_from(idx) {
                caller.data_mut().active_globals.push(u);
            }
        },
    )?;

    linker.func_wrap("telora_host", "global_leave", |mut caller: Caller<'_, StoreState>| {
        caller.data_mut().active_globals.pop();
    })?;

    linker.func_wrap(
        "telora_host",
        "regex_check_fields",
        |mut caller: Caller<'_, StoreState>,
         loc_val: i64,
         id: i32,
         arr: Rooted<ArrayRef>| -> wasmtime::Result<i32> {
            let elems: Vec<Val> = arr.elems(&mut caller)?.collect();
            let mut expected = std::collections::BTreeSet::new();
            for v in elems {
                if let Some(any) = v.anyref().flatten()
                    && let Ok(sref) = any.unwrap_struct(&caller)
                {
                    expected.insert(read_str_ref(&mut caller, &sref)?);
                }
            }
            let captured: Option<std::collections::BTreeSet<String>> = caller
                .data()
                .regexes
                .get((id & 0xffff) as usize)
                .map(|re| re.capture_names().flatten().map(str::to_owned).collect());
            if captured.as_ref() == Some(&expected) {
                Ok(1)
            } else {
                    caller
                        .data_mut()
                        .push_error("captures must match struct fields", loc_val);
                    Ok(0)
                }
            },
        )?;

    linker.func_wrap(
        "telora_host",
        "fmt_concat",
        |mut caller: Caller<'_, StoreState>,
         s_arr: Rooted<ArrayRef>,
         s_start: i32,
         s_len: i32,
         f_arr: Rooted<ArrayRef>,
         f_start: i32,
         f_len: i32| -> wasmtime::Result<i32> {
            let mut strings = Vec::with_capacity(s_len.max(0) as usize);
            for i in 0..s_len.max(0) as u32 {
                let sref = s_arr.get(&mut caller, s_start as u32 + i)?.unwrap_anyref().unwrap().unwrap_struct(&caller)?;
                strings.push(read_str_ref(&mut caller, &sref)?);
            }
            let mut items = Vec::with_capacity(f_len.max(0) as usize);
            for i in 0..f_len.max(0) as u32 {
                let fref = f_arr.get(&mut caller, f_start as u32 + i)?.unwrap_anyref().unwrap().unwrap_struct(&caller)?;
                let fid = fref.field(&mut caller, 1)?.unwrap_i32() as u32;
                items.push(fid);
            }
            let id = i32::try_from(caller.data().fmts.len())?;
            caller.data_mut().fmts.push(FmtNode::Template(strings, items));
            Ok(id)
        },
    )?;
    crate::sdk_host::bind_sdk_host_import(&mut linker)?;
    Ok(linker)
}
