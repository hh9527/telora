//! Host-side JSON/YAML/TOML <-> WasmGC Value conversion (`telora_data` + `json_text`).
use crate::{
    host::{
        StoreState, alloc_bytes_val_ref, alloc_float_ref, alloc_int_ref, alloc_str_ref,
        charge_fuel, read_str_ref,
    },
    json_text::Writer,
    loc,
    types::{Manifest, TypeKind},
};
use std::sync::Arc;
use telora_data::{
    DataLimits,
    data_plan::Format,
    json::{self, JsonKind, TemporalKind},
    source::SourceDatabase,
    toml::{self, TomlKind},
    yaml::{self, YamlKind},
};
use wasmtime::{
    ArrayRef, ArrayRefPre, AsContext, AsContextMut, Caller, HeapType, Rooted, StructRef,
    StructRefPre, Val, ValType,
};

#[derive(Clone, Copy, Debug)]
pub struct ValueTags {
    pub none: i32,
    pub true_: i32,
    pub false_: i32,
    pub int: i32,
    pub float: i32,
    pub string: i32,
    pub bytes: i32,
    pub array: i32,
    pub object: i32,
    pub local_date: i32,
    pub local_time: i32,
    pub local_date_time: i32,
    pub offset_date_time: i32,
}

impl ValueTags {
    pub fn from_manifest(manifest: &Manifest) -> wasmtime::Result<Self> {
        let vty = manifest
            .value_type
            .ok_or_else(|| wasmtime::format_err!("module has no Value type"))?;
        if manifest.types[vty as usize].kind != TypeKind::Enum {
            wasmtime::bail!("Value must be Enum");
        }
        Ok(Self {
            none: tag_for(manifest, "None")?,
            true_: tag_for(manifest, "True")?,
            false_: tag_for(manifest, "False")?,
            int: tag_for(manifest, "Int")?,
            float: tag_for(manifest, "Float")?,
            string: tag_for(manifest, "String")?,
            bytes: tag_for(manifest, "Bytes")?,
            array: tag_for(manifest, "Array")?,
            object: tag_for(manifest, "Object")?,
            local_date: tag_for(manifest, "LocalDate")?,
            local_time: tag_for(manifest, "LocalTime")?,
            local_date_time: tag_for(manifest, "LocalDateTime")?,
            offset_date_time: tag_for(manifest, "OffsetDateTime")?,
        })
    }
}

pub struct ValuePres {
    pub tags: ValueTags,
    pub v_none: StructRefPre,
    pub v_true: StructRefPre,
    pub v_false: StructRefPre,
    pub v_int: StructRefPre,
    pub v_float: StructRefPre,
    pub v_string: StructRefPre,
    pub v_bytes: StructRefPre,
    pub v_array: StructRefPre,
    pub v_object: StructRefPre,
    pub v_local_date: StructRefPre,
    pub v_local_time: StructRefPre,
    pub v_local_date_time: StructRefPre,
    pub v_offset_date_time: StructRefPre,
    pub arr_val_view: StructRefPre,
    pub arr_val_backing: ArrayRefPre,
    pub dict_val: StructRefPre,
    pub dict_keys_backing: ArrayRefPre,
    pub dict_vals_backing: ArrayRefPre,
}

pub fn extract_value_pres(
    store: &mut impl AsContextMut<Data = StoreState>,
    witness_fn: &wasmtime::Func,
) -> wasmtime::Result<Arc<ValuePres>> {
    let tags = ValueTags::from_manifest(&store.as_context().data().manifest)?;
    let ty = witness_fn.ty(&*store);
    let params: Vec<ValType> = ty.params().collect();
    if params.len() != 18 {
        wasmtime::bail!("expected 18 witness parameters, got {}", params.len());
    }
    let get_struct = |idx: usize, store: &mut wasmtime::StoreContextMut<'_, _>| -> wasmtime::Result<StructRefPre> {
        let ValType::Ref(r) = &params[idx] else {
            wasmtime::bail!("witness param {idx} is not a ref");
        };
        let HeapType::ConcreteStruct(st) = r.heap_type() else {
            wasmtime::bail!("witness param {idx} is not a concrete struct");
        };
        Ok(StructRefPre::new(store, st.clone()))
    };
    let get_array = |idx: usize, store: &mut wasmtime::StoreContextMut<'_, _>| -> wasmtime::Result<ArrayRefPre> {
        let ValType::Ref(r) = &params[idx] else {
            wasmtime::bail!("witness param {idx} is not a ref");
        };
        let HeapType::ConcreteArray(at) = r.heap_type() else {
            wasmtime::bail!("witness param {idx} is not a concrete array");
        };
        Ok(ArrayRefPre::new(store, at.clone()))
    };
    let mut ctx = store.as_context_mut();
    Ok(Arc::new(ValuePres {
        tags,
        v_none: get_struct(0, &mut ctx)?,
        v_true: get_struct(1, &mut ctx)?,
        v_false: get_struct(2, &mut ctx)?,
        v_int: get_struct(3, &mut ctx)?,
        v_float: get_struct(4, &mut ctx)?,
        v_string: get_struct(5, &mut ctx)?,
        v_array: get_struct(6, &mut ctx)?,
        v_object: get_struct(7, &mut ctx)?,
        arr_val_view: get_struct(8, &mut ctx)?,
        arr_val_backing: get_array(9, &mut ctx)?,
        dict_val: get_struct(10, &mut ctx)?,
        dict_keys_backing: get_array(11, &mut ctx)?,
        dict_vals_backing: get_array(12, &mut ctx)?,
        v_bytes: get_struct(13, &mut ctx)?,
        v_local_date: get_struct(14, &mut ctx)?,
        v_local_time: get_struct(15, &mut ctx)?,
        v_local_date_time: get_struct(16, &mut ctx)?,
        v_offset_date_time: get_struct(17, &mut ctx)?,
    }))
}

fn tag_for(manifest: &Manifest, name: &str) -> wasmtime::Result<i32> {
    let vty = manifest
        .value_type
        .ok_or_else(|| wasmtime::format_err!("module has no Value type"))?;
    let info = &manifest.types[vty as usize];
    let idx = info
        .variants
        .iter()
        .position(|v| v.name == name)
        .ok_or_else(|| wasmtime::format_err!("Value lacks variant {name}"))?;
    Ok(idx as i32)
}

fn pack_span(src_id: Option<u32>, start: u32, end: u32, fallback_loc: i64) -> i64 {
    src_id.map_or(fallback_loc, |id| loc::pack(id, start, end).unwrap_or(fallback_loc))
}

fn build_array_value(
    store: &mut impl AsContextMut<Data = StoreState>,
    pres: &ValuePres,
    node_loc: i64,
    built: &[Option<Rooted<StructRef>>],
    items: &[telora_data::json::DataNodeId],
) -> wasmtime::Result<Rooted<StructRef>> {
    let len = items.len() as i32;
    let vals: Vec<Val> = items
        .iter()
        .map(|id| Val::AnyRef(Some(built[id.index()].unwrap().to_anyref())))
        .collect();
    let backing = ArrayRef::new_fixed(&mut *store, &pres.arr_val_backing, &vals)?;
    let view = StructRef::new(
        &mut *store,
        &pres.arr_val_view,
        &[
            Val::I64(node_loc),
            Val::AnyRef(Some(backing.to_anyref())),
            Val::I32(0),
            Val::I32(len),
            Val::I32(len),
        ],
    )?;
    StructRef::new(
        &mut *store,
        &pres.v_array,
        &[
            Val::I64(node_loc),
            Val::I32(pres.tags.array),
            Val::AnyRef(Some(view.to_anyref())),
        ],
    )
}

fn build_object_value(
    store: &mut impl AsContextMut<Data = StoreState>,
    pres: &ValuePres,
    node_loc: i64,
    built: &[Option<Rooted<StructRef>>],
    mut sorted: Vec<(&str, i64, usize)>,
) -> wasmtime::Result<Rooted<StructRef>> {
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let len = sorted.len() as i32;
    let mut k_vals = Vec::with_capacity(sorted.len());
    let mut v_vals = Vec::with_capacity(sorted.len());
    for (ktext, key_loc, val_idx) in sorted {
        let ks = alloc_str_ref(&mut *store, key_loc, ktext.as_bytes())?;
        k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
        v_vals.push(Val::AnyRef(Some(built[val_idx].unwrap().to_anyref())));
    }
    let k_arr = ArrayRef::new_fixed(&mut *store, &pres.dict_keys_backing, &k_vals)?;
    let v_arr = ArrayRef::new_fixed(&mut *store, &pres.dict_vals_backing, &v_vals)?;
    let dict = StructRef::new(
        &mut *store,
        &pres.dict_val,
        &[
            Val::I64(node_loc),
            Val::AnyRef(Some(k_arr.to_anyref())),
            Val::AnyRef(Some(v_arr.to_anyref())),
            Val::I32(len),
        ],
    )?;
    StructRef::new(
        &mut *store,
        &pres.v_object,
        &[
            Val::I64(node_loc),
            Val::I32(pres.tags.object),
            Val::AnyRef(Some(dict.to_anyref())),
        ],
    )
}

fn build_temporal_value(
    store: &mut impl AsContextMut<Data = StoreState>,
    pres: &ValuePres,
    node_loc: i64,
    kind: TemporalKind,
    text: &str,
) -> wasmtime::Result<Rooted<StructRef>> {
    let inner = alloc_str_ref(&mut *store, node_loc, text.as_bytes())?;
    let (vpre, tag) = match kind {
        TemporalKind::LocalDate => (&pres.v_local_date, pres.tags.local_date),
        TemporalKind::LocalTime => (&pres.v_local_time, pres.tags.local_time),
        TemporalKind::LocalDateTime => (&pres.v_local_date_time, pres.tags.local_date_time),
        TemporalKind::OffsetDateTime => (&pres.v_offset_date_time, pres.tags.offset_date_time),
    };
    StructRef::new(
        &mut *store,
        vpre,
        &[
            Val::I64(node_loc),
            Val::I32(tag),
            Val::AnyRef(Some(inner.to_anyref())),
        ],
    )
}

pub fn parse_json_bytes_to_value_ref(
    store: impl AsContextMut<Data = StoreState>,
    bytes: &[u8],
    source_name: &str,
    src_id: Option<u32>,
    fallback_loc: i64,
) -> wasmtime::Result<Result<Rooted<StructRef>, String>> {
    parse_data_bytes_to_value_ref(store, Format::Json, bytes, source_name, src_id, fallback_loc)
}

pub fn parse_data_bytes_to_value_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    format: Format,
    bytes: &[u8],
    source_name: &str,
    src_id: Option<u32>,
    fallback_loc: i64,
) -> wasmtime::Result<Result<Rooted<StructRef>, String>> {
    let input = match core::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => return Ok(Err(err.to_string())),
    };
    let mut db = SourceDatabase::default();
    let sid = db.add(source_name, input);
    let join_diags = |diags: Vec<telora_data::source::Diagnostic>| {
        diags
            .into_iter()
            .map(|d| d.message)
            .collect::<Vec<_>>()
            .join("\n")
    };

    let pres = Arc::clone(
        store
            .as_context()
            .data()
            .value_pres
            .as_ref()
            .ok_or_else(|| wasmtime::format_err!("ValuePres not bound for data value construction"))?,
    );
    let tags = pres.tags;

    match format {
        Format::Json => {
            let parsed = json::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate());
            let (plan, ctx) = match parsed {
                Ok(ok) => ok,
                Err(diags) => return Ok(Err(join_diags(diags))),
            };
            let mut built: Vec<Option<Rooted<StructRef>>> = vec![None; plan.nodes.len()];
            for (idx, node) in plan.nodes.iter().enumerate() {
                let node_loc = pack_span(src_id, node.location.start, node.location.end, fallback_loc);
                let built_ref = match &node.kind {
                    JsonKind::Null => StructRef::new(
                        &mut store,
                        &pres.v_none,
                        &[Val::I64(node_loc), Val::I32(tags.none)],
                    )?,
                    JsonKind::Bool(true) => StructRef::new(
                        &mut store,
                        &pres.v_true,
                        &[Val::I64(node_loc), Val::I32(tags.true_)],
                    )?,
                    JsonKind::Bool(false) => StructRef::new(
                        &mut store,
                        &pres.v_false,
                        &[Val::I64(node_loc), Val::I32(tags.false_)],
                    )?,
                    JsonKind::Int(n) => {
                        let inner = alloc_int_ref(&mut store, node_loc, *n)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_int,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.int),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    JsonKind::Float(f) => {
                        let inner = alloc_float_ref(&mut store, node_loc, *f)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_float,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.float),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    JsonKind::String(span) => {
                        let inner = alloc_str_ref(&mut store, node_loc, ctx.text(span).as_bytes())?;
                        StructRef::new(
                            &mut store,
                            &pres.v_string,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.string),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    JsonKind::Array(items) => {
                        build_array_value(&mut store, &pres, node_loc, &built, items)?
                    }
                    JsonKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, field)| {
                                let kloc = pack_span(
                                    src_id,
                                    field.key_location.start,
                                    field.key_location.end,
                                    node_loc,
                                );
                                (ctx.text(kspan), kloc, field.value.index())
                            })
                            .collect();
                        build_object_value(&mut store, &pres, node_loc, &built, sorted)?
                    }
                };
                built[idx] = Some(built_ref);
            }
            Ok(Ok(built[plan.root.index()].unwrap()))
        }
        Format::Yaml => {
            let parsed = yaml::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate());
            let (plan, ctx) = match parsed {
                Ok(ok) => ok,
                Err(diags) => return Ok(Err(join_diags(diags))),
            };
            let mut built: Vec<Option<Rooted<StructRef>>> = vec![None; plan.nodes.len()];
            for (idx, node) in plan.nodes.iter().enumerate() {
                let node_loc = pack_span(src_id, node.location.start, node.location.end, fallback_loc);
                let built_ref = match &node.kind {
                    YamlKind::Null => StructRef::new(
                        &mut store,
                        &pres.v_none,
                        &[Val::I64(node_loc), Val::I32(tags.none)],
                    )?,
                    YamlKind::Bool(true) => StructRef::new(
                        &mut store,
                        &pres.v_true,
                        &[Val::I64(node_loc), Val::I32(tags.true_)],
                    )?,
                    YamlKind::Bool(false) => StructRef::new(
                        &mut store,
                        &pres.v_false,
                        &[Val::I64(node_loc), Val::I32(tags.false_)],
                    )?,
                    YamlKind::Int(n) => {
                        let inner = alloc_int_ref(&mut store, node_loc, *n)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_int,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.int),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    YamlKind::Float(f) => {
                        let inner = alloc_float_ref(&mut store, node_loc, *f)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_float,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.float),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    YamlKind::String(span) => {
                        let inner = alloc_str_ref(&mut store, node_loc, ctx.text(span).as_bytes())?;
                        StructRef::new(
                            &mut store,
                            &pres.v_string,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.string),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    YamlKind::Bytes(range) => {
                        let inner = alloc_bytes_val_ref(&mut store, node_loc, ctx.bytes(range))?;
                        StructRef::new(
                            &mut store,
                            &pres.v_bytes,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.bytes),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    YamlKind::Array(items) => {
                        build_array_value(&mut store, &pres, node_loc, &built, items)?
                    }
                    YamlKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, field)| {
                                let kloc = pack_span(
                                    src_id,
                                    field.key_location.start,
                                    field.key_location.end,
                                    node_loc,
                                );
                                (ctx.text(kspan), kloc, field.value.index())
                            })
                            .collect();
                        build_object_value(&mut store, &pres, node_loc, &built, sorted)?
                    }
                };
                built[idx] = Some(built_ref);
            }
            Ok(Ok(built[plan.root.index()].unwrap()))
        }
        Format::Toml => {
            let parsed = toml::parse_structure(sid, input, DataLimits::default())
                .and_then(|s| s.validate());
            let (plan, ctx) = match parsed {
                Ok(ok) => ok,
                Err(diags) => return Ok(Err(join_diags(diags))),
            };
            let mut built: Vec<Option<Rooted<StructRef>>> = vec![None; plan.nodes.len()];
            for (idx, node) in plan.nodes.iter().enumerate() {
                let node_loc = pack_span(src_id, node.location.start, node.location.end, fallback_loc);
                let built_ref = match &node.kind {
                    TomlKind::Bool(true) => StructRef::new(
                        &mut store,
                        &pres.v_true,
                        &[Val::I64(node_loc), Val::I32(tags.true_)],
                    )?,
                    TomlKind::Bool(false) => StructRef::new(
                        &mut store,
                        &pres.v_false,
                        &[Val::I64(node_loc), Val::I32(tags.false_)],
                    )?,
                    TomlKind::Int(n) => {
                        let inner = alloc_int_ref(&mut store, node_loc, *n)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_int,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.int),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    TomlKind::Float(f) => {
                        let inner = alloc_float_ref(&mut store, node_loc, *f)?;
                        StructRef::new(
                            &mut store,
                            &pres.v_float,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.float),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    TomlKind::String(span) => {
                        let inner = alloc_str_ref(&mut store, node_loc, ctx.text(span).as_bytes())?;
                        StructRef::new(
                            &mut store,
                            &pres.v_string,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.string),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                    TomlKind::Temporal { kind, value } => {
                        build_temporal_value(&mut store, &pres, node_loc, *kind, ctx.text(value))?
                    }
                    TomlKind::Array(items) => {
                        build_array_value(&mut store, &pres, node_loc, &built, items)?
                    }
                    TomlKind::Object(fields) => {
                        let sorted = fields
                            .iter()
                            .map(|(kspan, field)| {
                                let kloc = pack_span(
                                    src_id,
                                    field.key_location.start,
                                    field.key_location.end,
                                    node_loc,
                                );
                                (ctx.text(kspan), kloc, field.value.index())
                            })
                            .collect();
                        build_object_value(&mut store, &pres, node_loc, &built, sorted)?
                    }
                };
                built[idx] = Some(built_ref);
            }
            Ok(Ok(built[plan.root.index()].unwrap()))
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum OriginSegment {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug)]
pub struct LocatedOrigin {
    pub path: Vec<OriginSegment>,
    pub start: u32,
    pub end: u32,
    pub key: bool,
}

/// Convert a parsed `serde_json::Value` into a WasmGC `Value`, attaching explicit source spans.
pub fn parse_located_json_value_to_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    root: &serde_json::Value,
    origins: &[LocatedOrigin],
    src_id: u32,
) -> wasmtime::Result<Result<Rooted<StructRef>, String>> {
    let mut span_map: std::collections::HashMap<(bool, Vec<OriginSegment>), i64> =
        std::collections::HashMap::with_capacity(origins.len());
    for origin in origins {
        if origin.start > origin.end || origin.end >= loc::OFFSET_LIMIT {
            return Ok(Err(format!(
                "Invalid located input span {}..{}",
                origin.start, origin.end
            )));
        }
        let packed = match loc::pack(src_id, origin.start, origin.end) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        span_map.insert((origin.key, origin.path.clone()), packed);
    }

    let pres = Arc::clone(
        store
            .as_context()
            .data()
            .value_pres
            .as_ref()
            .ok_or_else(|| wasmtime::format_err!("ValuePres not bound for JSON value construction"))?,
    );
    let tags = pres.tags;

    fn build_rec(
        store: &mut impl AsContextMut<Data = StoreState>,
        pres: &ValuePres,
        tags: ValueTags,
        span_map: &std::collections::HashMap<(bool, Vec<OriginSegment>), i64>,
        path: &mut Vec<OriginSegment>,
        value: &serde_json::Value,
    ) -> wasmtime::Result<Result<Rooted<StructRef>, String>> {
        let node_loc = span_map.get(&(false, path.clone())).copied().unwrap_or(0);
        let built = match value {
            serde_json::Value::Null => StructRef::new(
                &mut *store,
                &pres.v_none,
                &[Val::I64(node_loc), Val::I32(tags.none)],
            )?,
            serde_json::Value::Bool(true) => StructRef::new(
                &mut *store,
                &pres.v_true,
                &[Val::I64(node_loc), Val::I32(tags.true_)],
            )?,
            serde_json::Value::Bool(false) => StructRef::new(
                &mut *store,
                &pres.v_false,
                &[Val::I64(node_loc), Val::I32(tags.false_)],
            )?,
            serde_json::Value::Number(num) => {
                if let Some(i) = num.as_i64() {
                    let inner = alloc_int_ref(&mut *store, node_loc, i)?;
                    StructRef::new(
                        &mut *store,
                        &pres.v_int,
                        &[
                            Val::I64(node_loc),
                            Val::I32(tags.int),
                            Val::AnyRef(Some(inner.to_anyref())),
                        ],
                    )?
                } else if let Some(u) = num.as_u64() {
                    if let Ok(i) = i64::try_from(u) {
                        let inner = alloc_int_ref(&mut *store, node_loc, i)?;
                        StructRef::new(
                            &mut *store,
                            &pres.v_int,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.int),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    } else {
                        let f = u as f64;
                        if !f.is_finite() {
                            return Ok(Err("Located input number must be finite".into()));
                        }
                        let inner = alloc_float_ref(&mut *store, node_loc, f)?;
                        StructRef::new(
                            &mut *store,
                            &pres.v_float,
                            &[
                                Val::I64(node_loc),
                                Val::I32(tags.float),
                                Val::AnyRef(Some(inner.to_anyref())),
                            ],
                        )?
                    }
                } else {
                    let Some(f) = num.as_f64().filter(|f| f.is_finite()) else {
                        return Ok(Err("Located input Float must be finite".into()));
                    };
                    let inner = alloc_float_ref(&mut *store, node_loc, f)?;
                    StructRef::new(
                        &mut *store,
                        &pres.v_float,
                        &[
                            Val::I64(node_loc),
                            Val::I32(tags.float),
                            Val::AnyRef(Some(inner.to_anyref())),
                        ],
                    )?
                }
            }
            serde_json::Value::String(s) => {
                let inner = alloc_str_ref(&mut *store, node_loc, s.as_bytes())?;
                StructRef::new(
                    &mut *store,
                    &pres.v_string,
                    &[
                        Val::I64(node_loc),
                        Val::I32(tags.string),
                        Val::AnyRef(Some(inner.to_anyref())),
                    ],
                )?
            }
            serde_json::Value::Array(items) => {
                let len = i32::try_from(items.len())
                    .map_err(|_| wasmtime::format_err!("located array too large"))?;
                let mut vals = Vec::with_capacity(items.len());
                for (i, item) in items.iter().enumerate() {
                    path.push(OriginSegment::Index(i));
                    let elem = build_rec(&mut *store, pres, tags, span_map, path, item)?;
                    path.pop();
                    match elem {
                        Ok(r) => vals.push(Val::AnyRef(Some(r.to_anyref()))),
                        Err(e) => return Ok(Err(e)),
                    }
                }
                let backing = ArrayRef::new_fixed(&mut *store, &pres.arr_val_backing, &vals)?;
                let view = StructRef::new(
                    &mut *store,
                    &pres.arr_val_view,
                    &[
                        Val::I64(node_loc),
                        Val::AnyRef(Some(backing.to_anyref())),
                        Val::I32(0),
                        Val::I32(len),
                        Val::I32(len),
                    ],
                )?;
                StructRef::new(
                    &mut *store,
                    &pres.v_array,
                    &[
                        Val::I64(node_loc),
                        Val::I32(tags.array),
                        Val::AnyRef(Some(view.to_anyref())),
                    ],
                )?
            }
            serde_json::Value::Object(map) => {
                let len = i32::try_from(map.len())
                    .map_err(|_| wasmtime::format_err!("located object too large"))?;
                let mut entries: Vec<(&str, &serde_json::Value)> =
                    map.iter().map(|(k, v)| (k.as_str(), v)).collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                let mut k_vals = Vec::with_capacity(entries.len());
                let mut v_vals = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    path.push(OriginSegment::Key(k.to_owned()));
                    let key_loc = span_map
                        .get(&(true, path.clone()))
                        .copied()
                        .unwrap_or(node_loc);
                    let elem = build_rec(&mut *store, pres, tags, span_map, path, v)?;
                    path.pop();
                    let val_ref = match elem {
                        Ok(r) => r,
                        Err(e) => return Ok(Err(e)),
                    };
                    let ks = alloc_str_ref(&mut *store, key_loc, k.as_bytes())?;
                    k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                    v_vals.push(Val::AnyRef(Some(val_ref.to_anyref())));
                }
                let k_arr = ArrayRef::new_fixed(&mut *store, &pres.dict_keys_backing, &k_vals)?;
                let v_arr = ArrayRef::new_fixed(&mut *store, &pres.dict_vals_backing, &v_vals)?;
                let dict = StructRef::new(
                    &mut *store,
                    &pres.dict_val,
                    &[
                        Val::I64(node_loc),
                        Val::AnyRef(Some(k_arr.to_anyref())),
                        Val::AnyRef(Some(v_arr.to_anyref())),
                        Val::I32(len),
                    ],
                )?;
                StructRef::new(
                    &mut *store,
                    &pres.v_object,
                    &[
                        Val::I64(node_loc),
                        Val::I32(tags.object),
                        Val::AnyRef(Some(dict.to_anyref())),
                    ],
                )?
            }
        };
        Ok(Ok(built))
    }

    let mut path = Vec::new();
    build_rec(&mut store, &pres, tags, &span_map, &mut path, root)
}

pub fn data_parse_impl(
    mut caller: Caller<'_, StoreState>,
    format_code: i32,
    arr: Rooted<ArrayRef>,
    start: i32,
    end: i32,
    call_loc: i64,
    subj_loc: i64,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let fallback = if subj_loc != 0 { subj_loc } else { call_loc };
    let (format, source_name, prefix) = match format_code {
        1 => (Format::Json, "<json>", "<json string>"),
        2 => (Format::Yaml, "<yaml>", "<yaml string>"),
        3 => (Format::Toml, "<toml>", "<toml string>"),
        _ => {
            caller
                .data_mut()
                .record_json_blame("unknown data format".into(), call_loc, fallback);
            return Ok(None);
        }
    };
    crate::host_json_fast::with_bytes_slice(&mut caller, &arr, start, end, |caller, bytes| {
        charge_fuel(caller, (bytes.len() as u64).max(16))?;
        if matches!(format, Format::Json)
            && let Some(root) = crate::host_json_fast::try_fast_parse_json_to_value_ref(&mut *caller, bytes, fallback)?
        {
            return Ok(Some(root));
        }
        match parse_data_bytes_to_value_ref(&mut *caller, format, bytes, source_name, None, fallback)? {
            Ok(root) => Ok(Some(root)),
            Err(msg) => {
                caller
                    .data_mut()
                    .record_json_blame(format!("{prefix}: {msg}"), call_loc, fallback);
                Ok(None)
            }
        }
    })
}

pub fn stringify_value_ref(
    caller: &mut Caller<'_, StoreState>,
    val: &Rooted<StructRef>,
) -> Result<Vec<u8>, String> {
    let tags = match caller.data().value_pres.as_ref() {
        Some(pres) => pres.tags,
        None => ValueTags::from_manifest(&caller.data().manifest).map_err(|e| e.to_string())?,
    };
    let mut writer = Writer::new(None);
    write_value_rec(caller, tags, val, &mut writer)?;
    Ok(writer.output.into_bytes())
}

pub fn json_stringify_impl(
    mut caller: Caller<'_, StoreState>,
    val: Rooted<StructRef>,
    indent: i32,
    call_loc: i64,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let tags = match caller.data().value_pres.as_ref() {
        Some(pres) => pres.tags,
        None => ValueTags::from_manifest(&caller.data().manifest)?,
    };
    let mut writer = Writer::new((indent >= 0).then_some(indent.min(16) as u32));
    if let Err(msg) = write_value_rec(&mut caller, tags, &val, &mut writer) {
        let loc = val.field(&mut caller, 0)?.i64().unwrap_or(call_loc);
        caller.data_mut().push_error(msg, loc);
        return Ok(None);
    }
    charge_fuel(&mut caller, (writer.output.len() as u64).max(8))?;
    let sref = alloc_str_ref(&mut caller, call_loc, writer.output.as_bytes())?;
    Ok(Some(sref))
}

fn write_value_rec(
    caller: &mut Caller<'_, StoreState>,
    tags: ValueTags,
    val: &Rooted<StructRef>,
    writer: &mut Writer,
) -> Result<(), String> {
    let tag = val
        .field(&mut *caller, 1)
        .map_err(|e| e.to_string())?
        .unwrap_i32();
    if tag == tags.none {
        writer.output.push_str("null");
    } else if tag == tags.true_ {
        writer.output.push_str("true");
    } else if tag == tags.false_ {
        writer.output.push_str("false");
    } else if tag == tags.int {
        let inner = val
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_struct(&*caller)
            .map_err(|e| e.to_string())?;
        let n = inner.field(&mut *caller, 1).map_err(|e| e.to_string())?.unwrap_i64();
        writer.integer(n);
    } else if tag == tags.float {
        let inner = val
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_struct(&*caller)
            .map_err(|e| e.to_string())?;
        let f = inner.field(&mut *caller, 1).map_err(|e| e.to_string())?.unwrap_f64();
        if !writer.float(f) {
            return Err("JSON cannot represent non-finite float".into());
        }
    } else if tag == tags.string {
        let inner = val
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_struct(&*caller)
            .map_err(|e| e.to_string())?;
        let s = read_str_ref(caller, &inner).map_err(|e| e.to_string())?;
        writer.quoted(&s);
    } else if tag == tags.array {
        let view = val
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_struct(&*caller)
            .map_err(|e| e.to_string())?;
        let backing = view
            .field(&mut *caller, 1)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_array(&*caller)
            .map_err(|e| e.to_string())?;
        let start = view.field(&mut *caller, 2).map_err(|e| e.to_string())?.unwrap_i32() as u32;
        let end = view.field(&mut *caller, 3).map_err(|e| e.to_string())?.unwrap_i32() as u32;
        writer.open(false);
        for (idx, pos) in (start..end).enumerate() {
            writer.item(idx as u32);
            let elem = backing
                .get(&mut *caller, pos)
                .map_err(|e| e.to_string())?
                .unwrap_anyref()
                .unwrap()
                .unwrap_struct(&*caller)
                .map_err(|e| e.to_string())?;
            write_value_rec(caller, tags, &elem, writer)?;
        }
        writer.close(false, start < end);
    } else if tag == tags.object {
        let dict = val
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_struct(&*caller)
            .map_err(|e| e.to_string())?;
        let keys = dict
            .field(&mut *caller, 1)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_array(&*caller)
            .map_err(|e| e.to_string())?;
        let vals = dict
            .field(&mut *caller, 2)
            .map_err(|e| e.to_string())?
            .unwrap_anyref()
            .unwrap()
            .unwrap_array(&*caller)
            .map_err(|e| e.to_string())?;
        let len = dict.field(&mut *caller, 3).map_err(|e| e.to_string())?.unwrap_i32() as u32;
        writer.open(true);
        for idx in 0..len {
            writer.item(idx);
            let k_struct = keys
                .get(&mut *caller, idx)
                .map_err(|e| e.to_string())?
                .unwrap_anyref()
                .unwrap()
                .unwrap_struct(&*caller)
                .map_err(|e| e.to_string())?;
            let k = read_str_ref(caller, &k_struct).map_err(|e| e.to_string())?;
            writer.quoted(&k);
            writer.colon();
            let v_struct = vals
                .get(&mut *caller, idx)
                .map_err(|e| e.to_string())?
                .unwrap_anyref()
                .unwrap()
                .unwrap_struct(&*caller)
                .map_err(|e| e.to_string())?;
            write_value_rec(caller, tags, &v_struct, writer)?;
        }
        writer.close(true, len > 0);
    } else if tag == tags.bytes {
        return Err("Value.Bytes cannot be emitted as semantic JSON".into());
    } else if tag == tags.local_date
        || tag == tags.local_time
        || tag == tags.local_date_time
        || tag == tags.offset_date_time
    {
        return Err("JSON cannot encode temporal values; use a codec first".into());
    } else {
        return Err("invalid Value variant tag".into());
    }
    Ok(())
}
