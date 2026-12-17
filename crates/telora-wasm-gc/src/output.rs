//! Host-side decoding of WasmGC return values and diagnostics.
use crate::{
    host::StoreState,
    loc,
    types::{Manifest, TypeKind},
};
use std::fmt;
use wasmtime::{AnyRef, ArrayRef, AsContextMut, Rooted, StructRef};

#[derive(Clone, Debug, PartialEq)]
pub enum GcValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Unit,
    String(String),
    Bytes(Vec<u8>),
    Meta(u32),
    Handle(i32),
    Function,
    Tuple(Vec<GcValue>),
    Newtype(Box<GcValue>),
    Record(Vec<(String, GcValue)>),
    Enum(String, Option<Box<GcValue>>),
    Array(Vec<GcValue>),
    Dict(Vec<(GcValue, GcValue)>),
}

impl fmt::Display for GcValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GcValue::Int(v) => write!(f, "{v}"),
            GcValue::Float(v) => write!(f, "{v}"),
            GcValue::Bool(v) => write!(f, "{}", if *v { "True" } else { "False" }),
            GcValue::Unit => write!(f, "()"),
            GcValue::String(s) => write!(f, "{s:?}"),
            GcValue::Bytes(b) => write!(f, "Bytes(len={})", b.len()),
            GcValue::Meta(id) => write!(f, "Type#{id}"),
            GcValue::Handle(id) => write!(f, "Handle#{id}"),
            GcValue::Function => write!(f, "<fn>"),
            GcValue::Tuple(items) => {
                write!(f, "(")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                if items.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, ")")
            }
            GcValue::Newtype(inner) => write!(f, "Newtype({inner})"),
            GcValue::Record(fields) => {
                write!(f, "{{")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, "}}")
            }
            GcValue::Enum(name, None) => write!(f, "{name}"),
            GcValue::Enum(name, Some(p)) => write!(f, "{name}({p})"),
            GcValue::Array(items) => {
                write!(f, "[")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
            GcValue::Dict(entries) => {
                write!(f, "{{")?;
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, "}}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcSourcePoint {
    pub line: usize,
    pub column: usize,
    pub offset: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcSourceLoc {
    pub source: String,
    pub start: GcSourcePoint,
    pub end: GcSourcePoint,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcDiagnostic {
    pub severity: i32,
    pub message: String,
    pub locs: Vec<GcSourceLoc>,
}

pub fn decode_diagnostics(state: &StoreState) -> Vec<GcDiagnostic> {
    state
        .diagnostics
        .iter()
        .map(|d| {
            let locs = d
                .locs
                .iter()
                .filter_map(|&packed| {
                    let (src_id, start_off, end_off) = loc::unpack(packed);
                    let source = state
                        .manifest
                        .sources
                        .iter()
                        .find(|s| s.id == src_id)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| format!("source#{src_id}"));
                    let pt = |off: u32| -> GcSourcePoint {
                        if let Some((_, idx)) =
                            state.line_indices.iter().find(|(id, _)| *id == src_id)
                        {
                            let p = idx.point(off);
                            let (line, column) = telora_data::source::SourceCoordinates::position(p);
                            GcSourcePoint {
                                line: line as usize,
                                column: column as usize,
                                offset: off,
                            }
                        } else {
                            GcSourcePoint {
                                line: 0,
                                column: 0,
                                offset: off,
                            }
                        }
                    };
                    Some(GcSourceLoc {
                        source,
                        start: pt(start_off),
                        end: pt(end_off),
                    })
                })
                .collect();
            GcDiagnostic {
                severity: d.severity,
                message: d.message.clone(),
                locs,
            }
        })
        .collect()
}

fn read_bytes_from_arr(
    store: &mut impl AsContextMut,
    arr: &Rooted<ArrayRef>,
    start: i32,
    end: i32,
) -> wasmtime::Result<Vec<u8>> {
    let s = usize::try_from(start.max(0))?;
    let e = usize::try_from(end.max(start))?;
    let mut out = Vec::with_capacity(e - s);
    for (i, val) in arr.elems(&mut *store)?.enumerate() {
        if i >= s && i < e {
            out.push(val.unwrap_i32() as u8);
        }
    }
    Ok(out)
}

fn read_str_struct(store: &mut impl AsContextMut, sref: &Rooted<StructRef>) -> wasmtime::Result<Vec<u8>> {
    let arr = sref
        .field(&mut *store, 1)?
        .unwrap_anyref()
        .unwrap()
        .unwrap_array(&*store)?;
    let start = sref.field(&mut *store, 2)?.unwrap_i32();
    let end = sref.field(&mut *store, 3)?.unwrap_i32();
    read_bytes_from_arr(store, &arr, start, end)
}

pub fn decode_anyref(
    store: &mut impl AsContextMut,
    manifest: &Manifest,
    type_id: u32,
    val: Rooted<AnyRef>,
) -> wasmtime::Result<GcValue> {
    let info = manifest
        .types
        .get(type_id as usize)
        .ok_or_else(|| wasmtime::format_err!("manifest missing type {type_id}"))?;
    let sref = val.unwrap_struct(&*store)?;
    match info.kind {
        TypeKind::Int => Ok(GcValue::Int(sref.field(&mut *store, 1)?.unwrap_i64())),
        TypeKind::Float => Ok(GcValue::Float(sref.field(&mut *store, 1)?.unwrap_f64())),
        TypeKind::Bool => Ok(GcValue::Bool(sref.field(&mut *store, 1)?.unwrap_i32() != 0)),
        TypeKind::Unit => Ok(GcValue::Unit),
        TypeKind::String => {
            let bytes = read_str_struct(store, &sref)?;
            Ok(GcValue::String(String::from_utf8(bytes)?))
        }
        TypeKind::Bytes => Ok(GcValue::Bytes(read_str_struct(store, &sref)?)),
        TypeKind::Meta => Ok(GcValue::Meta(sref.field(&mut *store, 1)?.unwrap_i32() as u32)),
        TypeKind::Handle => Ok(GcValue::Handle(sref.field(&mut *store, 1)?.unwrap_i32())),
        TypeKind::Function => Ok(GcValue::Function),
        TypeKind::Never | TypeKind::CompileTime => Ok(GcValue::Unit),
        TypeKind::Tuple => {
            let mut items = Vec::with_capacity(info.fields.len());
            for (i, field) in info.fields.iter().enumerate() {
                let raw = sref.field(&mut *store, i + 1)?;
                let fv = *raw.unwrap_anyref().unwrap();
                items.push(decode_anyref(store, manifest, field.ty, fv)?);
            }
            Ok(GcValue::Tuple(items))
        }
        TypeKind::Newtype => {
            let inner_ty = info.fields[0].ty;
            let raw = sref.field(&mut *store, 1)?;
            let fv = *raw.unwrap_anyref().unwrap();
            Ok(GcValue::Newtype(Box::new(decode_anyref(
                store, manifest, inner_ty, fv,
            )?)))
        }
        TypeKind::Record => {
            let mut fields = Vec::with_capacity(info.fields.len());
            for (i, field) in info.fields.iter().enumerate() {
                let raw = sref.field(&mut *store, i + 1)?;
                let fv = *raw.unwrap_anyref().unwrap();
                fields.push((
                    field.name.clone(),
                    decode_anyref(store, manifest, field.ty, fv)?,
                ));
            }
            Ok(GcValue::Record(fields))
        }
        TypeKind::Enum => {
            let tag = sref.field(&mut *store, 1)?.unwrap_i32() as usize;
            let vinfo = info
                .variants
                .get(tag)
                .ok_or_else(|| wasmtime::format_err!("enum tag {tag} out of range"))?;
            let payload = match vinfo.payload {
                Some(pty) => {
                    let raw = sref.field(&mut *store, 2)?;
                    let pv = *raw.unwrap_anyref().unwrap();
                    Some(Box::new(decode_anyref(store, manifest, pty, pv)?))
                }
                None => None,
            };
            Ok(GcValue::Enum(vinfo.name.clone(), payload))
        }
        TypeKind::Array => {
            let elem_ty = info.elem.ok_or_else(|| wasmtime::format_err!("Array missing elem"))?;
            let back = sref
                .field(&mut *store, 1)?
                .unwrap_anyref()
                .unwrap()
                .unwrap_array(&*store)?;
            let start = sref.field(&mut *store, 2)?.unwrap_i32() as u32;
            let end = sref.field(&mut *store, 3)?.unwrap_i32() as u32;
            let mut items = Vec::with_capacity((end - start) as usize);
            for i in start..end {
                let raw = back.get(&mut *store, i)?;
                let item = *raw.unwrap_anyref().unwrap();
                items.push(decode_anyref(store, manifest, elem_ty, item)?);
            }
            Ok(GcValue::Array(items))
        }
        TypeKind::Dict => {
            let val_ty = info.elem.ok_or_else(|| wasmtime::format_err!("Dict missing val"))?;
            let key_ty = info.key.ok_or_else(|| wasmtime::format_err!("Dict missing key"))?;
            let k_back = sref
                .field(&mut *store, 1)?
                .unwrap_anyref()
                .unwrap()
                .unwrap_array(&*store)?;
            let v_back = sref
                .field(&mut *store, 2)?
                .unwrap_anyref()
                .unwrap()
                .unwrap_array(&*store)?;
            let len = sref.field(&mut *store, 3)?.unwrap_i32() as u32;
            let mut entries = Vec::with_capacity(len as usize);
            for i in 0..len {
                let rk = k_back.get(&mut *store, i)?;
                let kv = *rk.unwrap_anyref().unwrap();
                let rv = v_back.get(&mut *store, i)?;
                let vv = *rv.unwrap_anyref().unwrap();
                entries.push((
                    decode_anyref(store, manifest, key_ty, kv)?,
                    decode_anyref(store, manifest, val_ty, vv)?,
                ));
            }
            Ok(GcValue::Dict(entries))
        }
    }
}
