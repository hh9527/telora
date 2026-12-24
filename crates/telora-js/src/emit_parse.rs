//! Lazy `std/string.parse`, `FromStr`, and `@regex::parse_by` emitters for JS.
use crate::{emit::Emitter, layout::JsTypeKind, plan::regex_fallback};
use telora_core::mir::{PropertySite, TypeConstructor as T, TypeId};

impl Emitter<'_> {
    pub fn ensure_parser(&mut self, ty: TypeId) -> Result<String, String> {
        self.needs_parse = true;
        let name = format!("__parse_{}", ty.index());
        if !self.parsed_types.insert(ty) {
            return Ok(name);
        }
        let body = self.build_parser_body(ty)?;
        self.extra_fns.push(format!(
            "function {name}(s, path) {{\n\
             \x20 if (++__parseDepth > 512) {{ __parseDepth--; return {{ ok: false, error: path + \": string parse nesting limit\" }}; }}\n\
             \x20 try {{\n\
             {body}\n\
             \x20 }} finally {{ __parseDepth--; }}\n\
             }}"
        ));
        Ok(name)
    }

    fn build_parser_body(&mut self, ty: TypeId) -> Result<String, String> {
        let kind = self.mir.types[ty.index()].constructor.clone();
        if kind == T::Option {
            let inner = self.mir.types[ty.index()].arguments[0];
            let parse_inner = self.ensure_parser(inner)?;
            return Ok(format!(
                "    const _r = {parse_inner}(s, path);\n\
                 \x20   return _r.ok ? {{ ok: true, value: {{ tag: \"Some\", value: _r.value }} }} : _r;"
            ));
        }
        if !matches!(kind, T::String | T::Int | T::Float | T::Option)
            && let Some(&ev_idx) = self.plan.parser_evidence.get(&ty)
            && !regex_fallback(self.mir, ev_idx)
        {
            return self.build_from_str_body(ev_idx);
        }
        match kind {
            T::String => Ok("    return { ok: true, value: s };".into()),
            T::Int => Ok(
                "    const _r = __parseInt(s);\n\
                 \x20   return _r.ok ? _r : { ok: false, error: path + \": \" + _r.error };"
                    .into(),
            ),
            T::Float => Ok(
                "    const _r = __parseFloat(s);\n\
                 \x20   return _r.ok ? _r : { ok: false, error: path + \": \" + _r.error };"
                    .into(),
            ),
            _ => self.build_regex_record_body(ty),
        }
    }

    fn build_from_str_body(&mut self, ev_idx: usize) -> Result<String, String> {
        let ev = &self.mir.evidence[ev_idx];
        let implementation = ev.implementation.ok_or("telora-js: FromStr impl missing")?;
        let key = if let Some(inst) = ev.instance {
            self.plan.instances.get(&inst)
        } else {
            self.plan.globals.get(&implementation)
        }
        .copied()
        .ok_or("telora-js: FromStr impl missing from plan")?;
        let demand = self.demand_name(key, &format!("fromstr{ev_idx}"))?;
        Ok(format!(
            "    const _r = ({demand}()).from_str(s);\n\
             \x20   if (_r.tag === \"Err\") {{\n\
             \x20     const _msg = (typeof _r.value === \"object\" && _r.value !== null && \"message\" in _r.value) ? _r.value.message : String(_r.value);\n\
             \x20     return {{ ok: false, error: path + \": \" + _msg }};\n\
             \x20   }}\n\
             \x20   return {{ ok: true, value: _r.value }};"
        ))
    }

    fn build_regex_record_body(&mut self, ty: TypeId) -> Result<String, String> {
        let Some((&idx, &rx_key)) = self
            .plan
            .regex_parsers
            .iter()
            .find(|(idx, _)| self.mir.regex_parsers[**idx].owner == ty)
        else {
            return Ok(
                "    return { ok: false, error: path + \": type has no std/string.parse capability\" };"
                    .into(),
            );
        };
        let info = self.layout.info(ty).clone();
        if info.kind != JsTypeKind::Record {
            return Ok(
                "    __fail(\"std/regex.parse_by requires a struct type\");".into(),
            );
        }
        let demand = self.demand_name(rx_key, &format!("rx{idx}"))?;
        let field_names_json = serde_json::to_string(&info.field_names).unwrap();
        let mut lines = vec![
            format!("    const _rx = {demand}();"),
            format!("    __regexCheckFields(_rx, {field_names_json});"),
            "    const _m = _rx.exec(s);".to_string(),
            "    if (!_m) return { ok: false, error: path + \": input does not match regular expression\" };".to_string(),
            "    const _groups = _m.groups || {};".to_string(),
            "    const _out = {};".to_string(),
        ];
        for (raw, fty) in info.field_names.into_iter().zip(info.field_types) {
            let raw_lit = serde_json::to_string(&raw).unwrap();
            let is_opt = self.mir.types[fty.index()].constructor == T::Option;
            if is_opt {
                let inner = self.mir.types[fty.index()].arguments[0];
                let parse_inner = self.ensure_parser(inner)?;
                lines.push(format!(
                    "    if (_groups[{raw_lit}] === undefined) {{\n\
                     \x20     Object.defineProperty(_out, {raw_lit}, {{ value: {{ tag: \"None\" }}, enumerable: true, configurable: true, writable: true }});\n\
                     \x20   }} else {{\n\
                     \x20     const _fr = {parse_inner}(_groups[{raw_lit}], path + \".\" + {raw_lit});\n\
                     \x20     if (!_fr.ok) return _fr;\n\
                     \x20     Object.defineProperty(_out, {raw_lit}, {{ value: {{ tag: \"Some\", value: _fr.value }}, enumerable: true, configurable: true, writable: true }});\n\
                     \x20   }}"
                ));
            } else {
                let parse_field = self.ensure_parser(fty)?;
                lines.push(format!(
                    "    if (_groups[{raw_lit}] === undefined) return {{ ok: false, error: path + \": required capture is absent\" }};\n\
                     \x20   {{ const _fr = {parse_field}(_groups[{raw_lit}], path + \".\" + {raw_lit}); if (!_fr.ok) return _fr; Object.defineProperty(_out, {raw_lit}, {{ value: _fr.value, enumerable: true, configurable: true, writable: true }}); }}"
                ));
            }
        }
        let check = self.build_decode_check_snippet(
            ty,
            PropertySite::Type,
            "_out",
            "return { ok: false, error: _err };",
        )?;
        if !check.is_empty() {
            lines.push(check);
        }
        lines.push("    return { ok: true, value: _out };".into());
        Ok(lines.join("\n"))
    }
}
