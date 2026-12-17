//! WasmGC + Wasmtime PoC and future host runtime for Telora (RFC 0324).
use std::sync::Arc;
use telora_data::{
    DataLimits,
    json::{self, JsonKind},
    source::SourceDatabase,
};
use wasmtime::{
    ArrayRef, Caller, Collector, Config, Engine, FieldType, Linker, Mutability, Rooted,
    StorageType, Store, StoreLimits, StoreLimitsBuilder, StructRef, StructRefPre, StructType, Val,
    ValType,
};

pub mod poc;
#[cfg(test)]
mod tests;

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
            fuel_budget: 100_000_000,
            gc_heap_initial_bytes: 1 << 20,
            gc_heap_limit_bytes: 16 << 20,
            linear_memory_limit_bytes: 1 << 20,
        }
    }
}

pub struct StoreState {
    pub limits: StoreLimits,
    pub regexes: Vec<regex::Regex>,
    pub diagnostics: Vec<String>,
    pub int_struct_pre: Option<Arc<StructRefPre>>,
}

impl StoreState {
    pub fn new(config: &GcRuntimeConfig) -> Self {
        let limits = StoreLimitsBuilder::new()
            .memory_size(config.linear_memory_limit_bytes)
            .trap_on_grow_failure(true)
            .build();
        Self {
            limits,
            regexes: Vec::new(),
            diagnostics: Vec::new(),
            int_struct_pre: None,
        }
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

pub fn new_store(engine: &Engine, config: &GcRuntimeConfig) -> wasmtime::Result<Store<StoreState>> {
    let mut store = Store::new(engine, StoreState::new(config));
    store.limiter(|state| &mut state.limits);
    store.set_fuel(config.fuel_budget)?;
    let int_ty = StructType::new(
        engine,
        [
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
            FieldType::new(Mutability::Const, StorageType::ValType(ValType::I64)),
        ],
    )?;
    let pre = StructRefPre::new(&mut store, int_ty);
    store.data_mut().int_struct_pre = Some(Arc::new(pre));
    Ok(store)
}

fn read_gc_bytes(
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
    for (idx, val) in arr.elems(caller)?.enumerate() {
        if idx >= s && idx < e {
            let Val::I32(b) = val else {
                wasmtime::bail!("expected i8/i32 array element");
            };
            out.push(b as u8);
        }
    }
    Ok(out)
}

pub fn build_linker(engine: &Engine) -> wasmtime::Result<Linker<StoreState>> {
    let mut linker = Linker::new(engine);

    linker.func_wrap(
        "telora_host",
        "regex_compile",
        |mut caller: Caller<'_, StoreState>,
         arr: Rooted<ArrayRef>,
         start: i32,
         end: i32|
         -> wasmtime::Result<i32> {
            let bytes = read_gc_bytes(&mut caller, &arr, start, end)?;
            let pattern = String::from_utf8(bytes)?;
            match regex::Regex::new(&pattern) {
                Ok(re) => {
                    let id = i32::try_from(caller.data().regexes.len())?;
                    caller.data_mut().regexes.push(re);
                    Ok(id)
                }
                Err(err) => {
                    caller.data_mut().diagnostics.push(err.to_string());
                    Ok(-1)
                }
            }
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "regex_is_match",
        |mut caller: Caller<'_, StoreState>,
         id: i32,
         arr: Rooted<ArrayRef>,
         start: i32,
         end: i32|
         -> wasmtime::Result<i32> {
            let bytes = read_gc_bytes(&mut caller, &arr, start, end)?;
            let input = core::str::from_utf8(&bytes)?;
            let matched = caller
                .data()
                .regexes
                .get(usize::try_from(id).unwrap_or(usize::MAX))
                .is_some_and(|re| re.is_match(input));
            Ok(i32::from(matched))
        },
    )?;

    linker.func_wrap(
        "telora_host",
        "json_parse_int",
        |mut caller: Caller<'_, StoreState>,
         arr: Rooted<ArrayRef>,
         start: i32,
         end: i32,
         loc: i64|
         -> wasmtime::Result<Option<Rooted<StructRef>>> {
            let bytes = read_gc_bytes(&mut caller, &arr, start, end)?;
            let input = match core::str::from_utf8(&bytes) {
                Ok(s) => s,
                Err(e) => {
                    caller.data_mut().diagnostics.push(e.to_string());
                    return Ok(None);
                }
            };
            let mut db = SourceDatabase::default();
            let sid = db.add("json_input", input);
            let parsed = json::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate());
            let (plan, _ctx) = match parsed {
                Ok(ok) => ok,
                Err(diags) => {
                    for d in diags {
                        caller.data_mut().diagnostics.push(d.message);
                    }
                    return Ok(None);
                }
            };
            let n = match plan.nodes[plan.root.index()].kind {
                JsonKind::Int(n) => n,
                _ => {
                    caller
                        .data_mut()
                        .diagnostics
                        .push("json value is not an integer".into());
                    return Ok(None);
                }
            };
            let pre = Arc::clone(
                caller
                    .data()
                    .int_struct_pre
                    .as_ref()
                    .expect("int_struct_pre initialized"),
            );
            let sref = StructRef::new(&mut caller, &pre, &[Val::I64(loc), Val::I64(n)])?;
            Ok(Some(sref))
        },
    )?;

    Ok(linker)
}
