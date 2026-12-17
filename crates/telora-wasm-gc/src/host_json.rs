//! Host-side JSON <-> WasmGC Value conversion (`telora_data::json` + `json_text`).
use crate::{
    host::{
        StoreState, alloc_float_ref, alloc_int_ref, alloc_str_ref, charge_fuel,
        read_bytes_slice, read_str_ref,
    },
    loc,
    types::{Manifest, TypeKind},
};
use std::sync::Arc;
use telora_data::{
    DataLimits,
    json::{self, JsonKind},
    source::SourceDatabase,
};
use telora_wasm_shared::json_text::Writer;
use wasmtime::{
    ArrayRef, ArrayRefPre, AsContextMut, Caller, HeapType, Rooted, StructRef, StructRefPre, Val,
    ValType,
};

#[derive(Clone)]
pub struct ValuePres {
    pub v_none: Arc<StructRefPre>,
    pub v_true: Arc<StructRefPre>,
    pub v_false: Arc<StructRefPre>,
    pub v_int: Arc<StructRefPre>,
    pub v_float: Arc<StructRefPre>,
    pub v_string: Arc<StructRefPre>,
    pub v_array: Arc<StructRefPre>,
    pub v_object: Arc<StructRefPre>,
    pub arr_val_view: Arc<StructRefPre>,
    pub arr_val_backing: Arc<ArrayRefPre>,
    pub dict_val: Arc<StructRefPre>,
    pub dict_keys_backing: Arc<ArrayRefPre>,
    pub dict_vals_backing: Arc<ArrayRefPre>,
}

pub fn extract_value_pres(
    store: &mut impl wasmtime::AsContextMut,
    witness_fn: &wasmtime::Func,
) -> wasmtime::Result<ValuePres> {
    let ty = witness_fn.ty(&*store);
    let params: Vec<ValType> = ty.params().collect();
    if params.len() != 13 {
        wasmtime::bail!("expected 13 witness parameters, got {}", params.len());
    }
    let get_struct = |idx: usize, store: &mut wasmtime::StoreContextMut<'_, _>| -> wasmtime::Result<Arc<StructRefPre>> {
        let ValType::Ref(r) = &params[idx] else {
            wasmtime::bail!("witness param {idx} is not a ref");
        };
        let HeapType::ConcreteStruct(st) = r.heap_type() else {
            wasmtime::bail!("witness param {idx} is not a concrete struct");
        };
        Ok(Arc::new(StructRefPre::new(store, st.clone())))
    };
    let get_array = |idx: usize, store: &mut wasmtime::StoreContextMut<'_, _>| -> wasmtime::Result<Arc<ArrayRefPre>> {
        let ValType::Ref(r) = &params[idx] else {
            wasmtime::bail!("witness param {idx} is not a ref");
        };
        let HeapType::ConcreteArray(at) = r.heap_type() else {
            wasmtime::bail!("witness param {idx} is not a concrete array");
        };
        Ok(Arc::new(ArrayRefPre::new(store, at.clone())))
    };
    let mut ctx = store.as_context_mut();
    Ok(ValuePres {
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
    })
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

pub fn parse_json_bytes_to_value_ref(
    mut store: impl AsContextMut<Data = StoreState>,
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
    let parsed = json::parse_structure(sid, input, DataLimits::default())
        .and_then(|s| s.validate());
    let (plan, ctx) = match parsed {
        Ok(ok) => ok,
        Err(diags) => {
            let msg = diags
                .into_iter()
                .map(|d| d.message)
                .collect::<Vec<_>>()
                .join("; ");
            return Ok(Err(msg));
        }
    };

    let manifest = store.as_context().data().manifest.clone();
    let pres = store
        .as_context()
        .data()
        .value_pres
        .clone()
        .ok_or_else(|| wasmtime::format_err!("ValuePres not bound for JSON value construction"))?;
    let tag_none = tag_for(&manifest, "None")?;
    let tag_true = tag_for(&manifest, "True")?;
    let tag_false = tag_for(&manifest, "False")?;
    let tag_int = tag_for(&manifest, "Int")?;
    let tag_float = tag_for(&manifest, "Float")?;
    let tag_string = tag_for(&manifest, "String")?;
    let tag_array = tag_for(&manifest, "Array")?;
    let tag_object = tag_for(&manifest, "Object")?;

    let mut built: Vec<Option<Rooted<StructRef>>> = vec![None; plan.nodes.len()];
    for (idx, node) in plan.nodes.iter().enumerate() {
        let node_loc = src_id.map_or(fallback_loc, |id| {
            loc::pack(id, node.location.start, node.location.end).unwrap_or(fallback_loc)
        });
        let built_ref = match &node.kind {
            JsonKind::Null => StructRef::new(
                &mut store,
                &pres.v_none,
                &[Val::I64(node_loc), Val::I32(tag_none)],
            )?,
            JsonKind::Bool(true) => StructRef::new(
                &mut store,
                &pres.v_true,
                &[Val::I64(node_loc), Val::I32(tag_true)],
            )?,
            JsonKind::Bool(false) => StructRef::new(
                &mut store,
                &pres.v_false,
                &[Val::I64(node_loc), Val::I32(tag_false)],
            )?,
            JsonKind::Int(n) => {
                let inner = alloc_int_ref(&mut store, node_loc, *n)?;
                StructRef::new(
                    &mut store,
                    &pres.v_int,
                    &[Val::I64(node_loc), Val::I32(tag_int), Val::AnyRef(Some(inner.to_anyref()))],
                )?
            }
            JsonKind::Float(f) => {
                let inner = alloc_float_ref(&mut store, node_loc, *f)?;
                StructRef::new(
                    &mut store,
                    &pres.v_float,
                    &[Val::I64(node_loc), Val::I32(tag_float), Val::AnyRef(Some(inner.to_anyref()))],
                )?
            }
            JsonKind::String(span) => {
                let inner = alloc_str_ref(&mut store, node_loc, ctx.text(span).as_bytes())?;
                StructRef::new(
                    &mut store,
                    &pres.v_string,
                    &[Val::I64(node_loc), Val::I32(tag_string), Val::AnyRef(Some(inner.to_anyref()))],
                )?
            }
            JsonKind::Array(items) => {
                let len = items.len() as i32;
                let vals: Vec<Val> = items
                    .iter()
                    .map(|id| Val::AnyRef(Some(built[id.index()].unwrap().to_anyref())))
                    .collect();
                let backing = ArrayRef::new_fixed(&mut store, &pres.arr_val_backing, &vals)?;
                let view = StructRef::new(
                    &mut store,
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
                    &mut store,
                    &pres.v_array,
                    &[Val::I64(node_loc), Val::I32(tag_array), Val::AnyRef(Some(view.to_anyref()))],
                )?
            }
            JsonKind::Object(fields) => {
                let len = fields.len() as i32;
                let mut sorted: Vec<(&str, usize)> = fields
                    .iter()
                    .map(|(kspan, field)| (ctx.text(kspan), field.value.index()))
                    .collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                let mut k_vals = Vec::with_capacity(sorted.len());
                let mut v_vals = Vec::with_capacity(sorted.len());
                for (ktext, val_idx) in sorted {
                    let ks = alloc_str_ref(&mut store, node_loc, ktext.as_bytes())?;
                    k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                    v_vals.push(Val::AnyRef(Some(built[val_idx].unwrap().to_anyref())));
                }
                let k_arr = ArrayRef::new_fixed(&mut store, &pres.dict_keys_backing, &k_vals)?;
                let v_arr = ArrayRef::new_fixed(&mut store, &pres.dict_vals_backing, &v_vals)?;
                let dict = StructRef::new(
                    &mut store,
                    &pres.dict_val,
                    &[
                        Val::I64(node_loc),
                        Val::AnyRef(Some(k_arr.to_anyref())),
                        Val::AnyRef(Some(v_arr.to_anyref())),
                        Val::I32(len),
                    ],
                )?;
                StructRef::new(
                    &mut store,
                    &pres.v_object,
                    &[Val::I64(node_loc), Val::I32(tag_object), Val::AnyRef(Some(dict.to_anyref()))],
                )?
            }
        };
        built[idx] = Some(built_ref);
    }
    Ok(Ok(built[plan.root.index()].unwrap()))
}

pub fn json_parse_impl(
    mut caller: Caller<'_, StoreState>,
    arr: Rooted<ArrayRef>,
    start: i32,
    end: i32,
    call_loc: i64,
    subj_loc: i64,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let bytes = read_bytes_slice(&mut caller, &arr, start, end)?;
    charge_fuel(&mut caller, (bytes.len() as u64).max(16))?;
    let fallback = if subj_loc != 0 { subj_loc } else { call_loc };
    match parse_json_bytes_to_value_ref(&mut caller, &bytes, "<json>", None, fallback)? {
        Ok(root) => Ok(Some(root)),
        Err(msg) => {
            caller
                .data_mut()
                .record_json_blame(format!("<json string>: {msg}"), call_loc, fallback);
            Ok(None)
        }
    }
}

pub fn json_stringify_impl(
    mut caller: Caller<'_, StoreState>,
    val: Rooted<StructRef>,
    indent: i32,
    call_loc: i64,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let manifest = caller.data().manifest.clone();
    let vty = manifest
        .value_type
        .ok_or_else(|| wasmtime::format_err!("module has no Value type"))?;
    let info = &manifest.types[vty as usize];
    if info.kind != TypeKind::Enum {
        wasmtime::bail!("Value must be Enum");
    }
    let mut writer = Writer::new((indent >= 0).then_some(indent.min(16) as u32));
    if let Err(msg) = write_value_rec(&mut caller, &manifest, vty, &val, &mut writer) {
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
    manifest: &Manifest,
    vty: u32,
    val: &Rooted<StructRef>,
    writer: &mut Writer,
) -> Result<(), String> {
    let info = &manifest.types[vty as usize];
    let tag = val
        .field(&mut *caller, 1)
        .map_err(|e| e.to_string())?
        .unwrap_i32() as usize;
    let variant = info
        .variants
        .get(tag)
        .ok_or_else(|| "invalid Value variant tag".to_string())?;
    match variant.name.as_str() {
        "None" => writer.output.push_str("null"),
        "True" => writer.output.push_str("true"),
        "False" => writer.output.push_str("false"),
        "Int" => {
            let inner = val
                .field(&mut *caller, 2)
                .map_err(|e| e.to_string())?
                .unwrap_anyref()
                .unwrap()
                .unwrap_struct(&*caller)
                .map_err(|e| e.to_string())?;
            let n = inner.field(&mut *caller, 1).map_err(|e| e.to_string())?.unwrap_i64();
            writer.integer(n);
        }
        "Float" => {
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
        }
        "String" => {
            let inner = val
                .field(&mut *caller, 2)
                .map_err(|e| e.to_string())?
                .unwrap_anyref()
                .unwrap()
                .unwrap_struct(&*caller)
                .map_err(|e| e.to_string())?;
            let s = read_str_ref(caller, &inner).map_err(|e| e.to_string())?;
            writer.quoted(&s);
        }
        "Array" => {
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
                write_value_rec(caller, manifest, vty, &elem, writer)?;
            }
            writer.close(false, start < end);
        }
        "Object" => {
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
                write_value_rec(caller, manifest, vty, &v_struct, writer)?;
            }
            writer.close(true, len > 0);
        }
        other => return Err(format!("Value::{other} cannot be serialized as JSON")),
    }
    Ok(())
}
