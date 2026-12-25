//! Lazy JSON codec emitters (`__enc_<ty>` and `__dec_<ty>`) matching WasmGC Value wire semantics.
use crate::{emit::Emitter, layout::JsTypeKind};
use telora_core::mir::{CodecAttrs, PropertySite, TypeConstructor as T, TypeId};

pub(crate) fn external_names(
    names: impl IntoIterator<Item = String>,
    rename: bool,
) -> Result<Vec<String>, String> {
    let mut seen = std::collections::BTreeSet::new();
    names
        .into_iter()
        .map(|name| {
            let name = if rename { lower_camel_case(&name) } else { name };
            if !seen.insert(name.clone()) {
                return Err(format!("duplicate external codec name {name:?}"));
            }
            Ok(name)
        })
        .collect()
}

fn lower_camel_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for (i, ch) in name.chars().enumerate() {
        if ch == '_' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else if i == 0 {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

impl Emitter<'_> {
    fn codec_attrs(&self, ty: TypeId) -> CodecAttrs {
        match self.mir.types[ty.index()].constructor {
            T::Nominal(sym) => self.mir.codec_attrs.get(&sym).cloned().unwrap_or_default(),
            _ => CodecAttrs::default(),
        }
    }

    pub fn ensure_encoder(&mut self, ty: TypeId) -> Result<String, String> {
        let name = format!("__enc_{}", ty.index());
        if !self.encoded_codecs.insert(ty) {
            return Ok(name);
        }
        let body = self.build_encoder_body(ty)?;
        self.extra_fns
            .push(format!("function {name}(v) {{\n{body}\n}}"));
        Ok(name)
    }

    pub fn ensure_decoder(&mut self, ty: TypeId) -> Result<String, String> {
        let name = format!("__dec_{}", ty.index());
        if !self.decoded_codecs.insert(ty) {
            return Ok(name);
        }
        let body = self.build_decoder_body(ty)?;
        self.extra_fns
            .push(format!("function {name}(j, path) {{\n{body}\n}}"));
        Ok(name)
    }

    pub fn emit_encode_to_json_expr(&mut self, ty: TypeId, expr: &str) -> Result<String, String> {
        if self.layout.is_value_type(ty) {
            return Ok(format!("__valueToJson({expr})"));
        }
        let fn_name = self.ensure_encoder(ty)?;
        Ok(format!("{fn_name}({expr})"))
    }

    pub fn emit_decode_from_json_expr(
        &mut self,
        ty: TypeId,
        expr: &str,
        path_expr: &str,
    ) -> Result<String, String> {
        if self.layout.is_value_type(ty) {
            return Ok(format!("{{ ok: true, value: __jsonToValue({expr}) }}"));
        }
        let fn_name = self.ensure_decoder(ty)?;
        Ok(format!("{fn_name}({expr}, {path_expr})"))
    }

    fn build_encoder_body(&mut self, ty: TypeId) -> Result<String, String> {
        if self.layout.is_value_type(ty) {
            return Ok("  return __valueToJson(v);".into());
        }
        let attrs = self.codec_attrs(ty);
        if attrs.encode_by_display {
            let ev_idx = *self
                .plan
                .display_evidence
                .get(&ty)
                .ok_or("telora-js: Display evidence missing")?;
            let ev = &self.mir.evidence[ev_idx];
            let implementation = ev.implementation.ok_or("telora-js: Display impl missing")?;
            let key = if let Some(inst) = ev.instance {
                self.plan.instances.get(&inst)
            } else {
                self.plan.globals.get(&implementation)
            }
            .copied()
            .ok_or("telora-js: Display impl not in sealed plan")?;
            let demand = self.demand_name(key, &format!("disp{ev_idx}"))?;
            return Ok(format!(
                "  return (({demand}()).fmt(v, {{ __fmt: \"\" }})).__fmt;"
            ));
        }
        let info = self.layout.info(ty).clone();
        Ok(match info.kind {
            JsTypeKind::Int | JsTypeKind::Float | JsTypeKind::Bool | JsTypeKind::String => {
                "  return v;".into()
            }
            JsTypeKind::Unit => "  return null;".into(),
            JsTypeKind::Never => r#"  __fail("unreachable Never");"#.into(),
            JsTypeKind::Function | JsTypeKind::Meta | JsTypeKind::Handle | JsTypeKind::CompileTime => {
                r#"  __fail("cannot encode non-data type");"#.into()
            }
            JsTypeKind::Bytes => "  return Array.from(v);".into(),
            JsTypeKind::Newtype => {
                let inner = info.field_types[0];
                let call = self.emit_encode_to_json_expr(inner, "v")?;
                format!("  return {call};")
            }
            JsTypeKind::Option => {
                let inner = info.variant_payloads[1].ok_or("telora-js: Option.Some missing payload")?;
                let call = self.emit_encode_to_json_expr(inner, "v.value")?;
                format!(r#"  return v.tag === "None" ? null : {call};"#)
            }
            JsTypeKind::Tuple => {
                let mut parts = Vec::with_capacity(info.field_types.len());
                for (i, fty) in info.field_types.into_iter().enumerate() {
                    parts.push(self.emit_encode_to_json_expr(fty, &format!("v[{i}]"))?);
                }
                format!("  return [{}];", parts.join(", "))
            }
            JsTypeKind::Array => {
                let elem = info.elem.ok_or("telora-js: Array missing elem")?;
                let call = self.emit_encode_to_json_expr(elem, "_el")?;
                format!("  return v.map((_el) => {call});")
            }
            JsTypeKind::Map => {
                r#"  __fail("Map with non-String keys requires explicit pairs codec");"#.into()
            }
            JsTypeKind::Dict => {
                let elem = info.elem.ok_or("telora-js: Dict missing val")?;
                let call = self.emit_encode_to_json_expr(elem, "v[_k]")?;
                format!(
                    "  const out = {{}};\n\
                     \x20 for (const _k of Object.keys(v).sort(__cmpStr)) {{\n\
                     \x20   Object.defineProperty(out, _k, {{ value: {call}, enumerable: true, configurable: true, writable: true }});\n\
                     \x20 }}\n\
                     \x20 return out;"
                )
            }
            JsTypeKind::Record => {
                let ext_names = match external_names(info.field_names.clone(), attrs.rename_all) {
                    Ok(n) => n,
                    Err(e) => return Ok(format!("  __fail({});", serde_json::to_string(&e).unwrap())),
                };
                let mut entries: Vec<(String, String, TypeId)> = info
                    .field_names
                    .into_iter()
                    .zip(ext_names)
                    .zip(info.field_types)
                    .map(|((raw, ext), fty)| (ext, raw, fty))
                    .collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                let mut lines = vec!["  const out = {};".to_string()];
                for (ext, raw, fty) in entries {
                    let ext_lit = serde_json::to_string(&ext).unwrap();
                    let raw_lit = serde_json::to_string(&raw).unwrap();
                    let call = self.emit_encode_to_json_expr(fty, &format!("v[{raw_lit}]"))?;
                    lines.push(format!(
                        "  Object.defineProperty(out, {ext_lit}, {{ value: {call}, enumerable: true, configurable: true, writable: true }});"
                    ));
                }
                lines.push("  return out;".into());
                lines.join("\n")
            }
            JsTypeKind::Enum | JsTypeKind::Result | JsTypeKind::FoldControl => {
                if attrs.untagged && attrs.rename_all {
                    return Ok(r#"  __fail("rename_all is not meaningful on untagged Enum");"#.into());
                }
                let ext_names = match external_names(info.variant_names.clone(), attrs.rename_all) {
                    Ok(n) => n,
                    Err(e) => return Ok(format!("  __fail({});", serde_json::to_string(&e).unwrap())),
                };
                if attrs.untagged {
                    if info.variant_payloads.iter().filter(|p| p.is_none()).count() > 1 {
                        return Ok(r#"  __fail("untagged Enum may contain at most one unit variant");"#.into());
                    }
                    let mut cases = Vec::new();
                    for (raw, p_opt) in info.variant_names.into_iter().zip(info.variant_payloads) {
                        let raw_lit = serde_json::to_string(&raw).unwrap();
                        if let Some(pty) = p_opt {
                            let call = self.emit_encode_to_json_expr(pty, "v.value")?;
                            cases.push(format!("    case {raw_lit}: return {call};"));
                        } else {
                            cases.push(format!("    case {raw_lit}: return null;"));
                        }
                    }
                    format!("  switch (v.tag) {{\n{}\n    default: __fail(\"invalid enum variant\");\n  }}", cases.join("\n"))
                } else {
                    let mut cases = Vec::new();
                    for ((raw, ext), p_opt) in info
                        .variant_names
                        .into_iter()
                        .zip(ext_names)
                        .zip(info.variant_payloads)
                    {
                        let raw_lit = serde_json::to_string(&raw).unwrap();
                        let ext_lit = serde_json::to_string(&ext).unwrap();
                        if let Some(pty) = p_opt {
                            let call = self.emit_encode_to_json_expr(pty, "v.value")?;
                            cases.push(format!("    case {raw_lit}: return {{ [{ext_lit}]: {call} }};"));
                        } else {
                            cases.push(format!("    case {raw_lit}: return {ext_lit};"));
                        }
                    }
                    format!("  switch (v.tag) {{\n{}\n    default: __fail(\"invalid enum variant\");\n  }}", cases.join("\n"))
                }
            }
        })
    }

    fn build_decoder_body(&mut self, ty: TypeId) -> Result<String, String> {
        if self.layout.is_value_type(ty) {
            return Ok("  return { ok: true, value: __jsonToValue(j) };".into());
        }
        let attrs = self.codec_attrs(ty);
        if attrs.decode_by_parse {
            let parse_fn = self.ensure_parser(ty)?;
            return Ok(format!(
                "  if (typeof j !== \"string\") return {{ ok: false, error: path + \": expected String\" }};\n\
                 \x20 return {parse_fn}(j, path);"
            ));
        }
        let info = self.layout.info(ty).clone();
        Ok(match info.kind {
            JsTypeKind::Int => {
                "  if (typeof j !== \"number\" || !Number.isSafeInteger(j)) return { ok: false, error: path + \": expected Int\" };\n\
                 \x20 return { ok: true, value: j === 0 ? 0 : j };".into()
            }
            JsTypeKind::Float => {
                "  if (typeof j !== \"number\" || !Number.isFinite(j)) return { ok: false, error: path + \": expected Float\" };\n\
                 \x20 return { ok: true, value: j };".into()
            }
            JsTypeKind::Bool => {
                "  if (typeof j !== \"boolean\") return { ok: false, error: path + \": expected Bool\" };\n\
                 \x20 return { ok: true, value: j };".into()
            }
            JsTypeKind::String => {
                "  if (typeof j !== \"string\") return { ok: false, error: path + \": expected String\" };\n\
                 \x20 return { ok: true, value: j };".into()
            }
            JsTypeKind::Bytes => {
                "  if (!Array.isArray(j) || !j.every((b) => Number.isInteger(b) && b >= 0 && b <= 255)) return { ok: false, error: path + \": expected Bytes\" };\n\
                 \x20 return { ok: true, value: Uint8Array.from(j) };".into()
            }
            JsTypeKind::Unit => {
                "  if (j !== null && !(Array.isArray(j) && j.length === 0)) return { ok: false, error: path + \": expected Unit\" };\n\
                 \x20 return { ok: true, value: null };".into()
            }
            JsTypeKind::Option => {
                let inner = info.variant_payloads[1].ok_or("telora-js: Option.Some missing")?;
                let dec = self.emit_decode_from_json_expr(inner, "j", "path")?;
                format!(
                    "  if (j === null || j === undefined) return {{ ok: true, value: {{ tag: \"None\" }} }};\n\
                     \x20 const _r = {dec};\n\
                     \x20 return _r.ok ? {{ ok: true, value: {{ tag: \"Some\", value: _r.value }} }} : _r;"
                )
            }
            JsTypeKind::Newtype => {
                let inner = info.field_types[0];
                let dec = self.emit_decode_from_json_expr(inner, "j", "path")?;
                let check = self.build_decode_check_snippet(
                    ty,
                    PropertySite::Type,
                    "_r.value",
                    "return { ok: false, error: _err };",
                )?;
                format!(
                    "  const _r = {dec};\n\
                     \x20 if (!_r.ok) return _r;\n\
                     {check}\
                     \x20 return _r;"
                )
            }
            JsTypeKind::Array => {
                let elem = info.elem.ok_or("telora-js: Array missing elem")?;
                let dec = self.emit_decode_from_json_expr(elem, "j[_i]", "path + \"[\" + _i + \"]\"")?;
                format!(
                    "  if (!Array.isArray(j)) return {{ ok: false, error: path + \": expected Array\" }};\n\
                     \x20 const out = new Array(j.length);\n\
                     \x20 for (let _i = 0; _i < j.length; _i++) {{\n\
                     \x20   const _r = {dec};\n\
                     \x20   if (!_r.ok) return _r;\n\
                     \x20   out[_i] = _r.value;\n\
                     \x20 }}\n\
                     \x20 return {{ ok: true, value: out }};"
                )
            }
            JsTypeKind::Tuple => {
                let n = info.field_types.len();
                let mut lines = vec![
                    format!("  if (!Array.isArray(j) || j.length !== {n}) return {{ ok: false, error: path + \": expected tuple of length {n}\" }};"),
                    format!("  const out = new Array({n});"),
                ];
                for (i, fty) in info.field_types.into_iter().enumerate() {
                    let dec = self.emit_decode_from_json_expr(fty, &format!("j[{i}]"), &format!("path + \"[{i}]\""))?;
                    lines.push(format!("  {{ const _r = {dec}; if (!_r.ok) return _r; out[{i}] = _r.value; }}"));
                }
                lines.push("  return { ok: true, value: out };".into());
                lines.join("\n")
            }
            JsTypeKind::Map => {
                "  return { ok: false, error: path + \": Map with non-String keys requires explicit pairs codec\" };".into()
            }
            JsTypeKind::Dict => {
                let elem = info.elem.ok_or("telora-js: Dict missing elem")?;
                let dec = self.emit_decode_from_json_expr(elem, "j[_k]", "path + \".\" + _k")?;
                format!(
                    "  if (j === null || typeof j !== \"object\" || Array.isArray(j)) return {{ ok: false, error: path + \": expected Object\" }};\n\
                     \x20 const out = {{}};\n\
                     \x20 for (const _k of Object.keys(j).sort(__cmpStr)) {{\n\
                     \x20   const _r = {dec};\n\
                     \x20   if (!_r.ok) return _r;\n\
                     \x20   Object.defineProperty(out, _k, {{ value: _r.value, enumerable: true, configurable: true, writable: true }});\n\
                     \x20 }}\n\
                     \x20 return {{ ok: true, value: out }};"
                )
            }
            JsTypeKind::Record => {
                let ext_names = match external_names(info.field_names.clone(), attrs.rename_all) {
                    Ok(n) => n,
                    Err(e) => return Ok(format!("  __fail({});", serde_json::to_string(&e).unwrap())),
                };
                let known_json = serde_json::to_string(&ext_names).unwrap();
                let mut lines = vec![
                    "  if (j === null || typeof j !== \"object\" || Array.isArray(j)) return { ok: false, error: path + \": expected Object\" };".to_string(),
                    format!("  const _known = new Set({known_json});"),
                    "  for (const _k of Object.keys(j)) if (!_known.has(_k)) return { ok: false, error: path + \".\" + _k + \": unknown field\" };".to_string(),
                    "  const out = {};".to_string(),
                ];
                for ((raw, ext), fty) in info
                    .field_names
                    .into_iter()
                    .zip(ext_names)
                    .zip(info.field_types)
                {
                    let ext_lit = serde_json::to_string(&ext).unwrap();
                    let raw_lit = serde_json::to_string(&raw).unwrap();
                    let is_opt = self.layout.info(fty).kind == JsTypeKind::Option;
                    if !is_opt {
                        lines.push(format!(
                            "  if (!Object.hasOwn(j, {ext_lit})) return {{ ok: false, error: path + \".\" + {ext_lit} + \": missing required field\" }};"
                        ));
                    }
                    let src_expr = format!("(Object.hasOwn(j, {ext_lit}) ? j[{ext_lit}] : null)");
                    let dec = self.emit_decode_from_json_expr(fty, &src_expr, &format!("path + \".\" + {ext_lit}"))?;
                    lines.push(format!(
                        "  {{ const _r = {dec}; if (!_r.ok) return _r; Object.defineProperty(out, {raw_lit}, {{ value: _r.value, enumerable: true, configurable: true, writable: true }}); }}"
                    ));
                }
                let check = self.build_decode_check_snippet(
                    ty,
                    PropertySite::Type,
                    "out",
                    "return { ok: false, error: _err };",
                )?;
                if !check.is_empty() {
                    lines.push(check);
                }
                lines.push("  return { ok: true, value: out };".into());
                lines.join("\n")
            }
            JsTypeKind::Enum | JsTypeKind::Result | JsTypeKind::FoldControl => {
                if attrs.untagged && attrs.rename_all {
                    return Ok(r#"  __fail("rename_all is not meaningful on untagged Enum");"#.into());
                }
                let ext_names = match external_names(info.variant_names.clone(), attrs.rename_all) {
                    Ok(n) => n,
                    Err(e) => return Ok(format!("  __fail({});", serde_json::to_string(&e).unwrap())),
                };
                if attrs.untagged {
                    let mut attempts = Vec::new();
                    for (idx, (raw, p_opt)) in info
                        .variant_names
                        .into_iter()
                        .zip(info.variant_payloads)
                        .enumerate()
                    {
                        let raw_lit = serde_json::to_string(&raw).unwrap();
                        if let Some(pty) = p_opt {
                            let dec = self.emit_decode_from_json_expr(pty, "j", "path")?;
                            let check = self.build_decode_check_snippet(
                                ty,
                                PropertySite::Variant(idx as u32),
                                "_r.value",
                                "_chkErr = _err;",
                            )?;
                            if check.is_empty() {
                                attempts.push(format!(
                                    "  {{ const _r = {dec}; if (_r.ok) _matches.push({{ tag: {raw_lit}, value: _r.value }}); else _errs.push(_r.error); }}"
                                ));
                            } else {
                                attempts.push(format!(
                                    "  {{ const _r = {dec}; if (_r.ok) {{ let _chkErr = null; {check} if (_chkErr !== null) _errs.push(_chkErr); else _matches.push({{ tag: {raw_lit}, value: _r.value }}); }} else _errs.push(_r.error); }}"
                                ));
                            }
                        } else {
                            attempts.push(format!(
                                "  if (j === null || j === undefined) _matches.push({{ tag: {raw_lit} }});"
                            ));
                        }
                    }
                    format!(
                        "  const _matches = [], _errs = [];\n{}\n\
                         \x20 if (_matches.length === 1) return {{ ok: true, value: _matches[0] }};\n\
                         \x20 if (_matches.length > 1) return {{ ok: false, error: path + \": ambiguous untagged Enum value\" }};\n\
                         \x20 return {{ ok: false, error: _errs.join(\"; \") || (path + \": expected untagged Enum variant\") }};",
                        attempts.join("\n")
                    )
                } else {
                    let mut unit_cases = Vec::new();
                    let mut payload_cases = Vec::new();
                    for (idx, ((raw, ext), p_opt)) in info
                        .variant_names
                        .into_iter()
                        .zip(ext_names)
                        .zip(info.variant_payloads)
                        .enumerate()
                    {
                        let raw_lit = serde_json::to_string(&raw).unwrap();
                        let ext_lit = serde_json::to_string(&ext).unwrap();
                        if let Some(pty) = p_opt {
                            let dec = self.emit_decode_from_json_expr(pty, &format!("j[{ext_lit}]"), "path")?;
                            let check = self.build_decode_check_snippet(
                                ty,
                                PropertySite::Variant(idx as u32),
                                "_r.value",
                                "return { ok: false, error: _err };",
                            )?;
                            payload_cases.push(format!(
                                "if (_key === {ext_lit}) {{ const _r = {dec}; if (!_r.ok) return _r; {check} return {{ ok: true, value: {{ tag: {raw_lit}, value: _r.value }} }}; }}"
                            ));
                        } else {
                            unit_cases.push(format!("if (j === {ext_lit}) return {{ ok: true, value: {{ tag: {raw_lit} }} }};"));
                        }
                    }
                    format!(
                        "  if (typeof j === \"string\") {{\n    {}\n  }}\n\
                         \x20 if (j !== null && typeof j === \"object\" && !Array.isArray(j)) {{\n\
                         \x20   const _keys = Object.keys(j);\n\
                         \x20   if (_keys.length === 1) {{\n\
                         \x20     const _key = _keys[0];\n\
                         \x20     {}\n\
                         \x20   }}\n\
                         \x20 }}\n\
                         \x20 return {{ ok: false, error: path + \": expected a declared enum variant\" }};",
                        unit_cases.join("\n    "),
                        payload_cases.join("\n      else ")
                    )
                }
            }
            _ => r#"  return { ok: false, error: path + ": unsupported decode target" };"#.into(),
        })
    }

    pub(crate) fn build_decode_check_snippet(
        &mut self,
        owner: TypeId,
        site: PropertySite,
        val_expr: &str,
        on_err: &str,
    ) -> Result<String, String> {
        let mut out = String::new();
        let matching: Vec<(usize, _)> = self
            .plan
            .checks
            .iter()
            .filter_map(|(&idx, &key)| {
                let chk = &self.mir.construction_checks[idx];
                (chk.owner == owner && chk.site == site).then_some((idx, key))
            })
            .collect();
        for (idx, key) in matching {
            let demand = self.demand_name(key, &format!("_chk{idx}"))?;
            out.push_str(&format!(
                "  {{ const _cr = ({demand}())({val_expr}); if (_cr.tag === \"Err\") {{ const _err = path + \": \" + String(_cr.value?.__blame ?? _cr.value); {on_err} }} }}\n"
            ));
        }
        Ok(out)
    }
}
