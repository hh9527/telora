//! Host-side `serde_json::Value` -> WasmGC `AnyRef` encoder using witness `StructRefPre` / `ArrayRefPre`.
use crate::{
    host::{
        StoreState, alloc_bool_ref, alloc_bytes_val_ref, alloc_float_ref, alloc_int_ref,
        alloc_str_ref, alloc_unit_ref,
    },
    types::{Manifest, TypeKind},
};
use std::{collections::HashMap, sync::Arc};
use wasmtime::{
    AnyRef, ArrayRef, ArrayRefPre, AsContextMut, HeapType, Rooted, StoreContextMut, StructRef,
    StructRefPre, Val, ValType,
};

#[derive(Clone, Default)]
pub struct TypePres {
    pub structs: HashMap<u32, Arc<StructRefPre>>,
    pub arrays: HashMap<u32, Arc<ArrayRefPre>>,
}

impl TypePres {
    pub fn extract(
        store: &mut impl AsContextMut<Data = StoreState>,
        manifest: &Manifest,
        witness_fn: &wasmtime::Func,
    ) -> wasmtime::Result<Self> {
        let ty = witness_fn.ty(&*store);
        let params: Vec<ValType> = ty.params().collect();
        if params.len() != manifest.arg_witness_types.len() {
            wasmtime::bail!(
                "arg witness param count mismatch: expected {}, got {}",
                manifest.arg_witness_types.len(),
                params.len()
            );
        }
        let mut out = Self::default();
        let mut ctx = store.as_context_mut();
        for (&w_idx, param) in manifest.arg_witness_types.iter().zip(params.iter()) {
            let ValType::Ref(r) = param else {
                wasmtime::bail!("arg witness param for type {w_idx} is not a ref");
            };
            match r.heap_type() {
                HeapType::ConcreteStruct(st) => {
                    out.structs
                        .insert(w_idx, Arc::new(StructRefPre::new(&mut ctx, st.clone())));
                }
                HeapType::ConcreteArray(at) => {
                    out.arrays
                        .insert(w_idx, Arc::new(ArrayRefPre::new(&mut ctx, at.clone())));
                }
                other => wasmtime::bail!("unexpected arg witness heap type {other:?}"),
            }
        }
        Ok(out)
    }

    fn struct_pre(&self, w_idx: u32) -> Result<Arc<StructRefPre>, String> {
        self.structs
            .get(&w_idx)
            .cloned()
            .ok_or_else(|| format!("WasmGC: missing struct witness for wasm type {w_idx}"))
    }

    fn array_pre(&self, w_idx: u32) -> Result<Arc<ArrayRefPre>, String> {
        self.arrays
            .get(&w_idx)
            .cloned()
            .ok_or_else(|| format!("WasmGC: missing array witness for wasm type {w_idx}"))
    }
}

pub fn encode_serde_json_to_value_ref(
    mut store: impl AsContextMut<Data = StoreState>,
    manifest: &Manifest,
    val: &serde_json::Value,
    loc_val: i64,
) -> Result<Rooted<StructRef>, String> {
    encode_serde_json_to_value_ref_ctx(store.as_context_mut(), manifest, val, loc_val)
}

fn encode_serde_json_to_value_ref_ctx(
    mut store: StoreContextMut<'_, StoreState>,
    manifest: &Manifest,
    val: &serde_json::Value,
    loc_val: i64,
) -> Result<Rooted<StructRef>, String> {
    let vty = manifest.value_type.ok_or("WasmGC: module has no Value type")?;
    let info = &manifest.types[vty as usize];
    let tag_for = |name: &str| -> Result<i32, String> {
        info.variants
            .iter()
            .position(|v| v.name == name)
            .map(|i| i as i32)
            .ok_or_else(|| format!("WasmGC: Value missing variant {name}"))
    };
    let pres = store
        .data()
        .value_pres
        .clone()
        .ok_or("WasmGC: ValuePres not bound")?;

    match val {
        serde_json::Value::Null => StructRef::new(
            &mut store,
            &pres.v_none,
            &[Val::I64(loc_val), Val::I32(tag_for("None")?)],
        )
        .map_err(|e| e.to_string()),
        serde_json::Value::Bool(true) => StructRef::new(
            &mut store,
            &pres.v_true,
            &[Val::I64(loc_val), Val::I32(tag_for("True")?)],
        )
        .map_err(|e| e.to_string()),
        serde_json::Value::Bool(false) => StructRef::new(
            &mut store,
            &pres.v_false,
            &[Val::I64(loc_val), Val::I32(tag_for("False")?)],
        )
        .map_err(|e| e.to_string()),
        serde_json::Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                let inner = alloc_int_ref(&mut store, loc_val, i).map_err(|e| e.to_string())?;
                StructRef::new(
                    &mut store,
                    &pres.v_int,
                    &[
                        Val::I64(loc_val),
                        Val::I32(tag_for("Int")?),
                        Val::AnyRef(Some(inner.to_anyref())),
                    ],
                )
                .map_err(|e| e.to_string())
            } else if let Some(f) = num.as_f64().filter(|f| f.is_finite()) {
                let inner = alloc_float_ref(&mut store, loc_val, f).map_err(|e| e.to_string())?;
                StructRef::new(
                    &mut store,
                    &pres.v_float,
                    &[
                        Val::I64(loc_val),
                        Val::I32(tag_for("Float")?),
                        Val::AnyRef(Some(inner.to_anyref())),
                    ],
                )
                .map_err(|e| e.to_string())
            } else {
                Err("WasmGC: JSON number out of range".into())
            }
        }
        serde_json::Value::String(s) => {
            let inner = alloc_str_ref(&mut store, loc_val, s.as_bytes()).map_err(|e| e.to_string())?;
            StructRef::new(
                &mut store,
                &pres.v_string,
                &[
                    Val::I64(loc_val),
                    Val::I32(tag_for("String")?),
                    Val::AnyRef(Some(inner.to_anyref())),
                ],
            )
            .map_err(|e| e.to_string())
        }
        serde_json::Value::Array(items) => {
            let len = i32::try_from(items.len()).map_err(|_| "WasmGC: array too large")?;
            let mut elems = Vec::with_capacity(items.len());
            for item in items {
                let v = encode_serde_json_to_value_ref_ctx(
                    store.as_context_mut(),
                    manifest,
                    item,
                    loc_val,
                )?;
                elems.push(Val::AnyRef(Some(v.to_anyref())));
            }
            let backing = ArrayRef::new_fixed(&mut store, &pres.arr_val_backing, &elems)
                .map_err(|e| e.to_string())?;
            let view = StructRef::new(
                &mut store,
                &pres.arr_val_view,
                &[
                    Val::I64(loc_val),
                    Val::AnyRef(Some(backing.to_anyref())),
                    Val::I32(0),
                    Val::I32(len),
                    Val::I32(len),
                ],
            )
            .map_err(|e| e.to_string())?;
            StructRef::new(
                &mut store,
                &pres.v_array,
                &[
                    Val::I64(loc_val),
                    Val::I32(tag_for("Array")?),
                    Val::AnyRef(Some(view.to_anyref())),
                ],
            )
            .map_err(|e| e.to_string())
        }
        serde_json::Value::Object(map) => {
            let len = i32::try_from(map.len()).map_err(|_| "WasmGC: dict too large")?;
            let mut sorted: Vec<(&String, &serde_json::Value)> = map.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut k_vals = Vec::with_capacity(sorted.len());
            let mut v_vals = Vec::with_capacity(sorted.len());
            for (k, v) in sorted {
                let ks = alloc_str_ref(&mut store, loc_val, k.as_bytes()).map_err(|e| e.to_string())?;
                let vs = encode_serde_json_to_value_ref_ctx(
                    store.as_context_mut(),
                    manifest,
                    v,
                    loc_val,
                )?;
                k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                v_vals.push(Val::AnyRef(Some(vs.to_anyref())));
            }
            let k_arr = ArrayRef::new_fixed(&mut store, &pres.dict_keys_backing, &k_vals)
                .map_err(|e| e.to_string())?;
            let v_arr = ArrayRef::new_fixed(&mut store, &pres.dict_vals_backing, &v_vals)
                .map_err(|e| e.to_string())?;
            let dict = StructRef::new(
                &mut store,
                &pres.dict_val,
                &[
                    Val::I64(loc_val),
                    Val::AnyRef(Some(k_arr.to_anyref())),
                    Val::AnyRef(Some(v_arr.to_anyref())),
                    Val::I32(len),
                ],
            )
            .map_err(|e| e.to_string())?;
            StructRef::new(
                &mut store,
                &pres.v_object,
                &[
                    Val::I64(loc_val),
                    Val::I32(tag_for("Object")?),
                    Val::AnyRef(Some(dict.to_anyref())),
                ],
            )
            .map_err(|e| e.to_string())
        }
    }
}

pub fn encode_json_to_anyref(
    mut store: impl AsContextMut<Data = StoreState>,
    type_pres: &TypePres,
    manifest: &Manifest,
    ty_id: u32,
    val: &serde_json::Value,
    loc_val: i64,
) -> Result<Rooted<AnyRef>, String> {
    encode_json_to_anyref_ctx(
        store.as_context_mut(),
        type_pres,
        manifest,
        ty_id,
        val,
        loc_val,
    )
}

fn encode_json_to_anyref_ctx(
    mut store: StoreContextMut<'_, StoreState>,
    type_pres: &TypePres,
    manifest: &Manifest,
    ty_id: u32,
    val: &serde_json::Value,
    loc_val: i64,
) -> Result<Rooted<AnyRef>, String> {
    if manifest.value_type == Some(ty_id) {
        return Ok(encode_serde_json_to_value_ref_ctx(store, manifest, val, loc_val)?.to_anyref());
    }
    let info = manifest
        .types
        .get(ty_id as usize)
        .ok_or_else(|| format!("WasmGC: missing type {ty_id} for host encode"))?;
    match info.kind {
        TypeKind::Int => {
            let i = val.as_i64().ok_or("WasmGC: expected JSON integer")?;
            Ok(alloc_int_ref(&mut store, loc_val, i)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Float => {
            let f = val
                .as_f64()
                .filter(|f| f.is_finite())
                .ok_or("WasmGC: expected finite JSON float")?;
            Ok(alloc_float_ref(&mut store, loc_val, f)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Bool => {
            let b = val.as_bool().ok_or("WasmGC: expected JSON boolean")?;
            Ok(alloc_bool_ref(&mut store, loc_val, b)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Unit => {
            if !val.is_null() {
                return Err("WasmGC: expected JSON null for Unit".into());
            }
            Ok(alloc_unit_ref(&mut store, loc_val)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::String => {
            let s = val.as_str().ok_or("WasmGC: expected JSON string")?;
            Ok(alloc_str_ref(&mut store, loc_val, s.as_bytes())
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Bytes => {
            let arr = val.as_array().ok_or("WasmGC: expected JSON byte array")?;
            let mut bytes = Vec::with_capacity(arr.len());
            for item in arr {
                let n = item
                    .as_u64()
                    .and_then(|u| u8::try_from(u).ok())
                    .ok_or("WasmGC: byte value out of range 0..=255")?;
                bytes.push(n);
            }
            Ok(alloc_bytes_val_ref(&mut store, loc_val, &bytes)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Newtype => {
            let w_idx = info.wasm_type.ok_or("WasmGC: newtype missing wasm_type")?;
            let pre = type_pres.struct_pre(w_idx)?;
            let inner_ty = info.fields.first().ok_or("WasmGC: newtype missing field")?.ty;
            let inner = encode_json_to_anyref_ctx(
                store.as_context_mut(),
                type_pres,
                manifest,
                inner_ty,
                val,
                loc_val,
            )?;
            let sref = StructRef::new(
                &mut store,
                &pre,
                &[Val::I64(loc_val), Val::AnyRef(Some(inner))],
            )
            .map_err(|e| e.to_string())?;
            Ok(sref.to_anyref())
        }
        TypeKind::Tuple => {
            let arr = val.as_array().ok_or("WasmGC: expected JSON array for tuple")?;
            if arr.len() != info.fields.len() {
                return Err(format!(
                    "WasmGC: tuple arity mismatch: expected {}, got {}",
                    info.fields.len(),
                    arr.len()
                ));
            }
            let w_idx = info.wasm_type.ok_or("WasmGC: tuple missing wasm_type")?;
            let pre = type_pres.struct_pre(w_idx)?;
            let mut fields = Vec::with_capacity(info.fields.len() + 1);
            fields.push(Val::I64(loc_val));
            for (item, f) in arr.iter().zip(&info.fields) {
                let fv = encode_json_to_anyref_ctx(
                    store.as_context_mut(),
                    type_pres,
                    manifest,
                    f.ty,
                    item,
                    loc_val,
                )?;
                fields.push(Val::AnyRef(Some(fv)));
            }
            Ok(StructRef::new(&mut store, &pre, &fields)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Record => {
            let obj = val.as_object().ok_or("WasmGC: expected JSON object for record")?;
            let w_idx = info.wasm_type.ok_or("WasmGC: record missing wasm_type")?;
            let pre = type_pres.struct_pre(w_idx)?;
            let mut fields = Vec::with_capacity(info.fields.len() + 1);
            fields.push(Val::I64(loc_val));
            for f in &info.fields {
                let fv_json = obj
                    .get(&f.name)
                    .ok_or_else(|| format!("WasmGC: record missing field {:?}", f.name))?;
                let fv = encode_json_to_anyref_ctx(
                    store.as_context_mut(),
                    type_pres,
                    manifest,
                    f.ty,
                    fv_json,
                    loc_val,
                )?;
                fields.push(Val::AnyRef(Some(fv)));
            }
            Ok(StructRef::new(&mut store, &pre, &fields)
                .map_err(|e| e.to_string())?
                .to_anyref())
        }
        TypeKind::Option => {
            if val.is_null() {
                let vinfo = &info.variants[0];
                let pre = type_pres.struct_pre(vinfo.wasm_type)?;
                Ok(StructRef::new(&mut store, &pre, &[Val::I64(loc_val), Val::I32(0)])
                    .map_err(|e| e.to_string())?
                    .to_anyref())
            } else {
                let vinfo = &info.variants[1];
                let pre = type_pres.struct_pre(vinfo.wasm_type)?;
                let pty = vinfo.payload.ok_or("WasmGC: Option::Some missing payload")?;
                let p = encode_json_to_anyref_ctx(
                    store.as_context_mut(),
                    type_pres,
                    manifest,
                    pty,
                    val,
                    loc_val,
                )?;
                Ok(StructRef::new(
                    &mut store,
                    &pre,
                    &[Val::I64(loc_val), Val::I32(1), Val::AnyRef(Some(p))],
                )
                .map_err(|e| e.to_string())?
                .to_anyref())
            }
        }
        TypeKind::Enum => {
            let (tag, vinfo, payload_json) = match val {
                serde_json::Value::String(name) => {
                    let (idx, vinfo) = info
                        .variants
                        .iter()
                        .enumerate()
                        .find(|(_, v)| v.name == *name)
                        .ok_or_else(|| format!("WasmGC: unknown enum variant {name:?}"))?;
                    if vinfo.payload.is_some() {
                        return Err(format!("WasmGC: enum variant {name:?} requires payload"));
                    }
                    (idx as i32, vinfo, None)
                }
                serde_json::Value::Object(map) if map.len() == 1 => {
                    let (name, inner) = map.iter().next().unwrap();
                    let (idx, vinfo) = info
                        .variants
                        .iter()
                        .enumerate()
                        .find(|(_, v)| v.name == *name)
                        .ok_or_else(|| format!("WasmGC: unknown enum variant {name:?}"))?;
                    if vinfo.payload.is_none() {
                        return Err(format!("WasmGC: unit enum variant {name:?} takes no payload"));
                    }
                    (idx as i32, vinfo, Some(inner))
                }
                _ => return Err("WasmGC: invalid JSON encoding for enum".into()),
            };
            let pre = type_pres.struct_pre(vinfo.wasm_type)?;
            match (vinfo.payload, payload_json) {
                (None, None) => Ok(StructRef::new(
                    &mut store,
                    &pre,
                    &[Val::I64(loc_val), Val::I32(tag)],
                )
                .map_err(|e| e.to_string())?
                .to_anyref()),
                (Some(pty), Some(pjson)) => {
                    let pv = encode_json_to_anyref_ctx(
                        store.as_context_mut(),
                        type_pres,
                        manifest,
                        pty,
                        pjson,
                        loc_val,
                    )?;
                    Ok(StructRef::new(
                        &mut store,
                        &pre,
                        &[Val::I64(loc_val), Val::I32(tag), Val::AnyRef(Some(pv))],
                    )
                    .map_err(|e| e.to_string())?
                    .to_anyref())
                }
                _ => Err("WasmGC: enum variant payload mismatch".into()),
            }
        }
        TypeKind::Array => {
            let items = val.as_array().ok_or("WasmGC: expected JSON array")?;
            let elem = info.elem.ok_or("WasmGC: Array missing elem")?;
            let view_pre = type_pres.struct_pre(info.wasm_type.ok_or("Array missing view")?)?;
            let arr_pre = type_pres.array_pre(info.backing_type.ok_or("Array missing backing")?)?;
            let len = i32::try_from(items.len()).map_err(|_| "WasmGC: array too large")?;
            let mut vals = Vec::with_capacity(items.len());
            for item in items {
                let ev = encode_json_to_anyref_ctx(
                    store.as_context_mut(),
                    type_pres,
                    manifest,
                    elem,
                    item,
                    loc_val,
                )?;
                vals.push(Val::AnyRef(Some(ev)));
            }
            let backing = ArrayRef::new_fixed(&mut store, &arr_pre, &vals).map_err(|e| e.to_string())?;
            let view = StructRef::new(
                &mut store,
                &view_pre,
                &[
                    Val::I64(loc_val),
                    Val::AnyRef(Some(backing.to_anyref())),
                    Val::I32(0),
                    Val::I32(len),
                    Val::I32(len),
                ],
            )
            .map_err(|e| e.to_string())?;
            Ok(view.to_anyref())
        }
        TypeKind::Dict => {
            let val_ty = info.elem.ok_or("WasmGC: Dict missing val")?;
            let key_ty = info.key.ok_or("WasmGC: Dict missing key")?;
            let dict_pre = type_pres.struct_pre(info.wasm_type.ok_or("Dict missing wasm_type")?)?;
            let k_pre = type_pres.array_pre(info.backing_type.ok_or("Dict missing k_arr")?)?;
            let v_pre = type_pres.array_pre(info.backing_val_type.ok_or("Dict missing v_arr")?)?;
            let key_is_str = manifest
                .types
                .get(key_ty as usize)
                .is_some_and(|k| k.kind == TypeKind::String);
            let mut k_vals = Vec::new();
            let mut v_vals = Vec::new();
            if key_is_str {
                let obj = val.as_object().ok_or("WasmGC: expected JSON object for Dict")?;
                let mut sorted: Vec<(&String, &serde_json::Value)> = obj.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                for (k, v) in sorted {
                    let ks = alloc_str_ref(store.as_context_mut(), loc_val, k.as_bytes())
                        .map_err(|e| e.to_string())?;
                    let vv = encode_json_to_anyref_ctx(
                        store.as_context_mut(),
                        type_pres,
                        manifest,
                        val_ty,
                        v,
                        loc_val,
                    )?;
                    k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                    v_vals.push(Val::AnyRef(Some(vv)));
                }
            } else {
                let arr = val.as_array().ok_or("WasmGC: expected pair array for Map")?;
                for pair in arr {
                    let items = pair.as_array().ok_or("WasmGC: expected 2-element Map pair")?;
                    if items.len() != 2 {
                        return Err("WasmGC: Map pair must have 2 elements".into());
                    }
                    let kv = encode_json_to_anyref_ctx(
                        store.as_context_mut(),
                        type_pres,
                        manifest,
                        key_ty,
                        &items[0],
                        loc_val,
                    )?;
                    let vv = encode_json_to_anyref_ctx(
                        store.as_context_mut(),
                        type_pres,
                        manifest,
                        val_ty,
                        &items[1],
                        loc_val,
                    )?;
                    k_vals.push(Val::AnyRef(Some(kv)));
                    v_vals.push(Val::AnyRef(Some(vv)));
                }
            }
            let len = i32::try_from(k_vals.len()).map_err(|_| "WasmGC: dict too large")?;
            let k_arr = ArrayRef::new_fixed(&mut store, &k_pre, &k_vals).map_err(|e| e.to_string())?;
            let v_arr = ArrayRef::new_fixed(&mut store, &v_pre, &v_vals).map_err(|e| e.to_string())?;
            let dict = StructRef::new(
                &mut store,
                &dict_pre,
                &[
                    Val::I64(loc_val),
                    Val::AnyRef(Some(k_arr.to_anyref())),
                    Val::AnyRef(Some(v_arr.to_anyref())),
                    Val::I32(len),
                ],
            )
            .map_err(|e| e.to_string())?;
            Ok(dict.to_anyref())
        }
        other => Err(format!("WasmGC: cannot encode JSON into {other:?}")),
    }
}
