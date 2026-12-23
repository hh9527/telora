//! Single-pass RFC 8259 JSON fast path directly into WasmGC `Value` refs,
//! plus stack-buffered `with_bytes_slice` for zero-alloc short host reads.
use crate::{
    host::{StoreState, alloc_float_ref, alloc_int_ref, alloc_str_ref},
    host_json::ValuePres,
};
use std::borrow::Cow;
use std::sync::Arc;
use telora_data::DataLimits;
use wasmtime::{ArrayRef, AsContext, AsContextMut, Caller, Rooted, StructRef, Val};

/// Borrow a byte slice from a WasmGC `$TY_BYTES` array using a 256-byte stack buffer
/// when small (zero heap allocation).
pub(crate) fn with_bytes_slice<R>(
    caller: &mut Caller<'_, StoreState>,
    arr: &Rooted<ArrayRef>,
    start: i32,
    end: i32,
    f: impl FnOnce(&mut Caller<'_, StoreState>, &[u8]) -> wasmtime::Result<R>,
) -> wasmtime::Result<R> {
    let len = arr.len(&*caller)? as usize;
    let s = usize::try_from(start).unwrap_or(usize::MAX);
    let e = usize::try_from(end).unwrap_or(usize::MAX);
    if s > e || e > len {
        wasmtime::bail!("invalid slice bounds {start}..{end} for byte array len {len}");
    }
    let slice_len = e - s;
    if slice_len <= 256 {
        let mut buf = [0u8; 256];
        for (dst, val) in buf[..slice_len]
            .iter_mut()
            .zip(arr.elems(&mut *caller)?.skip(s).take(slice_len))
        {
            *dst = val.unwrap_i32() as u8;
        }
        f(caller, &buf[..slice_len])
    } else {
        let mut out = Vec::with_capacity(slice_len);
        for val in arr.elems(&mut *caller)?.skip(s).take(slice_len) {
            out.push(val.unwrap_i32() as u8);
        }
        f(caller, &out)
    }
}

/// Returns `Ok(Some(root))` when `bytes` is valid, simple RFC 8259 JSON within
/// `DataLimits::default()`. Returns `Ok(None)` on any error, `\u` escape, duplicate
/// object key, overflow, or limit hit so the caller falls back to `telora-data::json`
/// for exact diagnostics.
pub(crate) fn try_fast_parse_json_to_value_ref(
    store: &mut impl AsContextMut<Data = StoreState>,
    bytes: &[u8],
    fallback_loc: i64,
) -> wasmtime::Result<Option<Rooted<StructRef>>> {
    let Some(pres) = store.as_context().data().value_pres.clone() else {
        return Ok(None);
    };
    let mut p = FastJson {
        bytes,
        pos: 0,
        limits: DataLimits::default(),
        nodes: 0,
        payload_bytes: 0,
        pres,
        loc: fallback_loc,
    };
    let Some(val) = p.parse_value(store, 0)? else {
        return Ok(None);
    };
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Ok(None);
    }
    Ok(Some(val))
}

struct FastJson<'a> {
    bytes: &'a [u8],
    pos: usize,
    limits: DataLimits,
    nodes: usize,
    payload_bytes: usize,
    pres: Arc<ValuePres>,
    loc: i64,
}

impl<'a> FastJson<'a> {
    #[inline]
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn bump_node(&mut self) -> bool {
        self.nodes += 1;
        self.nodes <= self.limits.nodes
    }

    fn bump_payload(&mut self, len: usize) -> bool {
        if len > self.limits.string_len {
            return false;
        }
        match self.payload_bytes.checked_add(len) {
            Some(total) if total <= self.limits.payloads_bytes => {
                self.payload_bytes = total;
                true
            }
            _ => false,
        }
    }

    fn parse_string_cow(&mut self) -> Option<Cow<'a, [u8]>> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        let mut has_escape = false;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                let raw = &self.bytes[start..self.pos];
                self.pos += 1;
                if !has_escape {
                    if core::str::from_utf8(raw).is_err() {
                        return None;
                    }
                    if !self.bump_payload(raw.len()) {
                        return None;
                    }
                    return Some(Cow::Borrowed(raw));
                }
                break;
            }
            if b < 0x20 {
                return None;
            }
            if b == b'\\' {
                has_escape = true;
                break;
            }
            self.pos += 1;
        }
        if !has_escape {
            return None;
        }
        let mut buf = Vec::with_capacity(32);
        buf.extend_from_slice(&self.bytes[start..self.pos]);
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                self.pos += 1;
                if core::str::from_utf8(&buf).is_err() || !self.bump_payload(buf.len()) {
                    return None;
                }
                return Some(Cow::Owned(buf));
            }
            if b < 0x20 {
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                let decoded = match esc {
                    b'"' => b'"',
                    b'\\' => b'\\',
                    b'/' => b'/',
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    _ => return None, // `\u` or invalid escape falls back
                };
                buf.push(decoded);
            } else {
                buf.push(b);
                self.pos += 1;
            }
        }
        None
    }

    fn parse_number(&mut self, store: &mut impl AsContextMut<Data = StoreState>) -> wasmtime::Result<Option<Rooted<StructRef>>> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let first = match self.bytes.get(self.pos) {
            Some(&b) if b.is_ascii_digit() => b,
            _ => return Ok(None),
        };
        self.pos += 1;
        if first == b'0' {
            if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                return Ok(None); // leading zero forbidden by RFC 8259
            }
        } else {
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        let mut is_float = false;
        if self.bytes.get(self.pos) == Some(&b'.') {
            is_float = true;
            self.pos += 1;
            if !self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                return Ok(None);
            }
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        if self.bytes.get(self.pos).is_some_and(|b| matches!(b, b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if self.bytes.get(self.pos).is_some_and(|b| matches!(b, b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                return Ok(None);
            }
            while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
            }
        }
        let text = match core::str::from_utf8(&self.bytes[start..self.pos]) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let pres = Arc::clone(&self.pres);
        let tags = pres.tags;
        if is_float {
            let Ok(v) = text.parse::<f64>() else {
                return Ok(None);
            };
            if !v.is_finite() {
                return Ok(None);
            }
            let inner = alloc_float_ref(&mut *store, self.loc, v)?;
            Ok(Some(StructRef::new(
                &mut *store,
                &pres.v_float,
                &[
                    Val::I64(self.loc),
                    Val::I32(tags.float),
                    Val::AnyRef(Some(inner.to_anyref())),
                ],
            )?))
        } else {
            let Ok(v) = text.parse::<i64>() else {
                return Ok(None);
            };
            let inner = alloc_int_ref(&mut *store, self.loc, v)?;
            Ok(Some(StructRef::new(
                &mut *store,
                &pres.v_int,
                &[
                    Val::I64(self.loc),
                    Val::I32(tags.int),
                    Val::AnyRef(Some(inner.to_anyref())),
                ],
            )?))
        }
    }

    fn parse_value(
        &mut self,
        store: &mut impl AsContextMut<Data = StoreState>,
        depth: usize,
    ) -> wasmtime::Result<Option<Rooted<StructRef>>> {
        if depth > self.limits.depth || !self.bump_node() {
            return Ok(None);
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Ok(None);
        };
        let pres = Arc::clone(&self.pres);
        let tags = pres.tags;
        match b {
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(Some(StructRef::new(
                        &mut *store,
                        &pres.v_none,
                        &[Val::I64(self.loc), Val::I32(tags.none)],
                    )?))
                } else {
                    Ok(None)
                }
            }
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(Some(StructRef::new(
                        &mut *store,
                        &pres.v_true,
                        &[Val::I64(self.loc), Val::I32(tags.true_)],
                    )?))
                } else {
                    Ok(None)
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(Some(StructRef::new(
                        &mut *store,
                        &pres.v_false,
                        &[Val::I64(self.loc), Val::I32(tags.false_)],
                    )?))
                } else {
                    Ok(None)
                }
            }
            b'"' => {
                let Some(s) = self.parse_string_cow() else {
                    return Ok(None);
                };
                let inner = alloc_str_ref(&mut *store, self.loc, &s)?;
                Ok(Some(StructRef::new(
                    &mut *store,
                    &pres.v_string,
                    &[
                        Val::I64(self.loc),
                        Val::I32(tags.string),
                        Val::AnyRef(Some(inner.to_anyref())),
                    ],
                )?))
            }
            b'-' | b'0'..=b'9' => self.parse_number(store),
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                let mut items: Vec<Rooted<StructRef>> = Vec::new();
                if self.bytes.get(self.pos) == Some(&b']') {
                    self.pos += 1;
                } else {
                    loop {
                        if items.len() >= self.limits.container_size {
                            return Ok(None);
                        }
                        let Some(elem) = self.parse_value(store, depth + 1)? else {
                            return Ok(None);
                        };
                        items.push(elem);
                        self.skip_ws();
                        match self.bytes.get(self.pos) {
                            Some(b',') => {
                                self.pos += 1;
                            }
                            Some(b']') => {
                                self.pos += 1;
                                break;
                            }
                            _ => return Ok(None),
                        }
                    }
                }
                let len = items.len() as i32;
                let backing = if items.len() <= 16 {
                    let mut buf: [Val; 16] = [const { Val::I32(0) }; 16];
                    for (dst, it) in buf[..items.len()].iter_mut().zip(&items) {
                        *dst = Val::AnyRef(Some(it.to_anyref()));
                    }
                    ArrayRef::new_fixed(&mut *store, &pres.arr_val_backing, &buf[..items.len()])?
                } else {
                    let vals: Vec<Val> = items
                        .iter()
                        .map(|it| Val::AnyRef(Some(it.to_anyref())))
                        .collect();
                    ArrayRef::new_fixed(&mut *store, &pres.arr_val_backing, &vals)?
                };
                let view = StructRef::new(
                    &mut *store,
                    &pres.arr_val_view,
                    &[
                        Val::I64(self.loc),
                        Val::AnyRef(Some(backing.to_anyref())),
                        Val::I32(0),
                        Val::I32(len),
                        Val::I32(len),
                    ],
                )?;
                Ok(Some(StructRef::new(
                    &mut *store,
                    &pres.v_array,
                    &[
                        Val::I64(self.loc),
                        Val::I32(tags.array),
                        Val::AnyRef(Some(view.to_anyref())),
                    ],
                )?))
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                let mut entries: Vec<(Cow<'a, [u8]>, Rooted<StructRef>)> = Vec::new();
                if self.bytes.get(self.pos) == Some(&b'}') {
                    self.pos += 1;
                } else {
                    loop {
                        if entries.len() >= self.limits.container_size {
                            return Ok(None);
                        }
                        self.skip_ws();
                        let Some(k) = self.parse_string_cow() else {
                            return Ok(None);
                        };
                        self.skip_ws();
                        if self.bytes.get(self.pos) != Some(&b':') {
                            return Ok(None);
                        }
                        self.pos += 1;
                        let Some(v) = self.parse_value(store, depth + 1)? else {
                            return Ok(None);
                        };
                        entries.push((k, v));
                        self.skip_ws();
                        match self.bytes.get(self.pos) {
                            Some(b',') => {
                                self.pos += 1;
                            }
                            Some(b'}') => {
                                self.pos += 1;
                                break;
                            }
                            _ => return Ok(None),
                        }
                    }
                }
                entries.sort_by(|a, b| a.0.as_ref().cmp(b.0.as_ref()));
                for w in entries.windows(2) {
                    if w[0].0.as_ref() == w[1].0.as_ref() {
                        return Ok(None); // duplicate key falls back for exact diagnostic
                    }
                }
                let len = entries.len() as i32;
                let (k_arr, v_arr) = if entries.len() <= 16 {
                    let mut kbuf: [Val; 16] = [const { Val::I32(0) }; 16];
                    let mut vbuf: [Val; 16] = [const { Val::I32(0) }; 16];
                    for (i, (k, v)) in entries.iter().enumerate() {
                        let ks = alloc_str_ref(&mut *store, self.loc, k)?;
                        kbuf[i] = Val::AnyRef(Some(ks.to_anyref()));
                        vbuf[i] = Val::AnyRef(Some(v.to_anyref()));
                    }
                    (
                        ArrayRef::new_fixed(&mut *store, &pres.dict_keys_backing, &kbuf[..entries.len()])?,
                        ArrayRef::new_fixed(&mut *store, &pres.dict_vals_backing, &vbuf[..entries.len()])?,
                    )
                } else {
                    let mut k_vals = Vec::with_capacity(entries.len());
                    let mut v_vals = Vec::with_capacity(entries.len());
                    for (k, v) in &entries {
                        let ks = alloc_str_ref(&mut *store, self.loc, k)?;
                        k_vals.push(Val::AnyRef(Some(ks.to_anyref())));
                        v_vals.push(Val::AnyRef(Some(v.to_anyref())));
                    }
                    (
                        ArrayRef::new_fixed(&mut *store, &pres.dict_keys_backing, &k_vals)?,
                        ArrayRef::new_fixed(&mut *store, &pres.dict_vals_backing, &v_vals)?,
                    )
                };
                let dict = StructRef::new(
                    &mut *store,
                    &pres.dict_val,
                    &[
                        Val::I64(self.loc),
                        Val::AnyRef(Some(k_arr.to_anyref())),
                        Val::AnyRef(Some(v_arr.to_anyref())),
                        Val::I32(len),
                    ],
                )?;
                Ok(Some(StructRef::new(
                    &mut *store,
                    &pres.v_object,
                    &[
                        Val::I64(self.loc),
                        Val::I32(tags.object),
                        Val::AnyRef(Some(dict.to_anyref())),
                    ],
                )?))
            }
            _ => Ok(None),
        }
    }
}
