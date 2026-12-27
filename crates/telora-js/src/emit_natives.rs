//! Stdlib native function emitters for JS.
use crate::{emit::Emitter, layout::JsTypeKind, plan::native_identity};
use telora_core::mir::TypeId;

impl Emitter<'_> {
    pub fn emit_native_fn(&mut self) -> Result<String, String> {
        let Some((module, name)) = native_identity(self.mir, self.key.node) else {
            return Err("telora-js: callable is not a native binding".into());
        };
        let fn_ty = self.key.ty(self.mir, self.key.node)?;
        let args = &self.mir.types[fn_ty.index()].arguments;
        let output = *args.last().ok_or("telora-js: native missing return type")?;
        let param_tys = &args[..args.len() - 1];

        match (module, name) {
            (1, "equal") => Ok("(_a, _b) => __eq(_a, _b)".into()),
            (5, _) => self.native_array(name),
            (6, _) => self.native_dict(name),
            (7, _) => {
                if matches!(name, "byte_len" | "byte_at" | "slice_bytes") {
                    self.needs_lexer = true;
                }
                self.native_string(name)
            }
            (8, _) => {
                self.needs_path = true;
                self.native_path(name)
            }
            (16, _) => {
                self.needs_hash = true;
                self.native_hash(name)
            }
            (13, "encode_with") => {
                let src = param_tys[1];
                let enc = self.emit_encode_to_json_expr(src, "_v")?;
                Ok(format!("(_c, _v) => __jsonToValue({enc})"))
            }
            (13, "decode_with") => {
                let dst = self.layout.info(output).variant_payloads[1]
                    .ok_or("telora-js: decode_with Result.Ok missing")?;
                let dec = self.emit_decode_from_json_expr(dst, "__valueToJson(_v)", "\"$\"")?;
                Ok(format!(
                    "(_c, _v) => {{ const _r = {dec}; return _r.ok ? {{ tag: \"Ok\", value: _r.value }} : {{ tag: \"Err\", value: {{ __blame: _r.error }} }}; }}"
                ))
            }
            (17, "stringify") => Ok("(_v) => JSON.stringify(__valueToJson(_v))".into()),
            (17, "stringify_pretty") => Ok(
                "(_n) => { if (!Number.isSafeInteger(_n) || _n < 0 || _n > 16) __fail(\"std/json.stringify_pretty indent must be between 0 and 16\"); return (_v) => JSON.stringify(__valueToJson(_v), null, _n); }".into()
            ),
            (17, "parse_raw") => Ok(
                "(_t, _s) => { try { return { tag: \"Ok\", value: __jsonToValue(JSON.parse(_s)) }; } catch (_e) { return { tag: \"Err\", value: { __blame: \"<json string>: \" + String(_e && _e.message || _e) } }; } }".into()
            ),
            (19, "compile") => {
                self.needs_regex = true;
                Ok("(_p) => __compileRegex(_p)".into())
            }
            (19, "is_match") => Ok("(_r, _s) => _r.test(_s)".into()),
            (27, "parse_with") => {
                let target = self.mir.types[param_tys[0].index()].arguments[0];
                let err_ty = self.layout.info(output).variant_payloads[0];
                let parse_fn = self.ensure_parser(target)?;
                let err_expr = match err_ty {
                    Some(t)
                        if self.mir.types[t.index()].constructor
                            != telora_core::mir::TypeConstructor::String =>
                    {
                        "{ message: _r.error }"
                    }
                    _ => "_r.error",
                };
                Ok(format!(
                    "(_t, _s) => {{ const _r = {parse_fn}(_s, \"$\"); return _r.ok ? {{ tag: \"Ok\", value: _r.value }} : {{ tag: \"Err\", value: {err_expr} }}; }}"
                ))
            }
            (20, _) => self.native_fmt(name),
            (26, "build_time_active") => Ok("() => false".into()),
            (26, "publish_service_metadata" | "publish_build_information") => Ok("(_a, _b) => true".into()),
            (34, "message") => Ok("(_b) => String(_b && _b.__blame || \"\")".into()),
            (34, "with_message") => Ok("(_b, _m) => ({ __blame: _m, __locs: (_b && _b.__locs) || [] })".into()),
            (35, _) => {
                self.needs_uri = true;
                self.native_uri(name)
            }
            (41, _) => {
                let is_dict = match name {
                    "rt_from_pairs" => self.layout.info(output).kind == JsTypeKind::Dict,
                    "order_kind" | "compare" => false,
                    _ => param_tys
                        .first()
                        .is_some_and(|&t| self.layout.info(t).kind == JsTypeKind::Dict),
                };
                if !is_dict {
                    self.needs_map = true;
                }
                self.native_map(name, param_tys, output)
            }
            (43, _) => {
                self.needs_lexer = true;
                self.native_lexer(name)
            }
            (44, _) => {
                self.needs_lexer = true;
                self.needs_parser = true;
                self.native_parser(name)
            }
            _ => Err(format!("telora-js: native ({module}, {name:?}) not implemented")),
        }
    }

    fn native_array(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "length" => "(_a) => _a.length".into(),
            "get" => "(_a, _i) => (_i >= 0 && _i < _a.length) ? { tag: \"Some\", value: _a[_i] } : { tag: \"None\" }".into(),
            "push" => "(_a, _x) => [..._a, _x]".into(),
            "slice" => "(_a, _s, _e) => { const _n = _a.length; const _a0 = _s < 0 ? 0 : _s > _n ? _n : _s; const _b0 = _e < _a0 ? _a0 : _e > _n ? _n : _e; return _a.slice(_a0, _b0); }".into(),
            "set" => "(_a, _i, _v) => (_i >= 0 && _i < _a.length) ? { tag: \"Some\", value: (() => { const _o = _a.slice(); _o[_i] = _v; return _o; })() } : { tag: \"None\" }".into(),
            "init" => "(_n, _f) => { const _o = []; for (let _i = 0; _i < _n; _i++) _o.push(_f(_i)); return _o; }".into(),
            "enumerate" => "(_a) => _a.map((_x, _i) => [_i, _x])".into(),
            "zip" => "(_a, _b) => _a.length !== _b.length ? { tag: \"None\" } : { tag: \"Some\", value: _a.map((_x, _i) => [_x, _b[_i]]) }".into(),
            "concat" => "(_a) => { const _o = []; for (const _s of _a) _o.push(..._s); return _o; }".into(),
            "flat_map" => "(_a, _f) => { const _o = []; for (const _x of _a) _o.push(..._f(_x)); return _o; }".into(),
            "map" => "(_a, _f) => _a.map((_x) => _f(_x))".into(),
            "filter" => "(_a, _f) => _a.filter((_x) => _f(_x))".into(),
            "fold" => "(_a, _init, _f) => { let _acc = _init; for (const _x of _a) _acc = _f(_acc, _x); return _acc; }".into(),
            "fold_control" => {
                "(_a, _init, _f) => { let _acc = _init; for (const _x of _a) { const _r = _f(_acc, _x); if (_r.tag === \"Break\") return _r; _acc = _r.value; } return { tag: \"Continue\", value: _acc }; }".into()
            }
            "any" => "(_a, _f) => _a.some((_x) => _f(_x))".into(),
            "all" => "(_a, _f) => _a.every((_x) => _f(_x))".into(),
            "find" => "(_a, _f) => { for (const _x of _a) if (_f(_x)) return { tag: \"Some\", value: _x }; return { tag: \"None\" }; }".into(),
            _ => return Err(format!("telora-js: unknown array native {name:?}")),
        })
    }

    fn native_dict(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "get" => "(_d, _k) => Object.hasOwn(_d, _k) ? { tag: \"Some\", value: _d[_k] } : { tag: \"None\" }".into(),
            "keys" => "(_d) => Object.keys(_d).sort(__cmpStr)".into(),
            "values" => "(_d) => Object.keys(_d).sort(__cmpStr).map((_k) => _d[_k])".into(),
            "pairs" => "(_d) => Object.keys(_d).sort(__cmpStr).map((_k) => [_k, _d[_k]])".into(),
            "from_pairs" => "(_ps) => __dictNew(_ps)".into(),
            "merge" => "(_a, _b) => __dictMerge(_a, _b)".into(),
            "map_values" => {
                "(_d, _f) => { const _o = {}; for (const _k of Object.keys(_d).sort(__cmpStr)) Object.defineProperty(_o, _k, { value: _f(_d[_k]), enumerable: true, configurable: true, writable: true }); return _o; }".into()
            }
            "filter" => {
                "(_d, _f) => { const _o = {}; for (const _k of Object.keys(_d).sort(__cmpStr)) if (_f(_d[_k])) Object.defineProperty(_o, _k, { value: _d[_k], enumerable: true, configurable: true, writable: true }); return _o; }".into()
            }
            "fold" => {
                "(_d, _init, _f) => { let _acc = _init; for (const _k of Object.keys(_d).sort(__cmpStr)) _acc = _f(_acc, _k, _d[_k]); return _acc; }".into()
            }
            _ => return Err(format!("telora-js: unknown dict native {name:?}")),
        })
    }

    fn native_map(&self, name: &str, param_tys: &[TypeId], output: TypeId) -> Result<String, String> {
        let is_dict = match name {
            "rt_from_pairs" => self.layout.info(output).kind == JsTypeKind::Dict,
            "order_kind" | "compare" => false,
            _ => param_tys
                .first()
                .is_some_and(|&t| self.layout.info(t).kind == JsTypeKind::Dict),
        };
        if is_dict {
            return Ok(match name {
                "length" => "(_m) => Object.keys(_m).length".into(),
                "keys" => "(_m) => Object.keys(_m).sort(__cmpStr)".into(),
                "values" => "(_m) => Object.keys(_m).sort(__cmpStr).map((_k) => _m[_k])".into(),
                "pairs" => "(_m) => Object.keys(_m).sort(__cmpStr).map((_k) => [_k, _m[_k]])".into(),
                "rt_get" => "(_m, _k) => Object.hasOwn(_m, _k) ? { tag: \"Some\", value: _m[_k] } : { tag: \"None\" }".into(),
                "rt_merge" => "(_a, _b) => __dictMerge(_a, _b)".into(),
                "rt_insert" => "(_m, _k, _v) => { const _o = {}; for (const _ek of Object.keys(_m)) Object.defineProperty(_o, _ek, { value: _m[_ek], enumerable: true, configurable: true, writable: true }); Object.defineProperty(_o, _k, { value: _v, enumerable: true, configurable: true, writable: true }); return _o; }".into(),
                "rt_from_pairs" => "(_ps) => { const _o = {}; for (let _i = 0; _i < _ps.length; _i++) Object.defineProperty(_o, _ps[_i][0], { value: _ps[_i][1], enumerable: true, configurable: true, writable: true }); return _o; }".into(),
                "rt_remove" => "(_m, _k) => { if (!Object.hasOwn(_m, _k)) return _m; const _o = {}; for (const _ek of Object.keys(_m)) if (_ek !== _k) Object.defineProperty(_o, _ek, { value: _m[_ek], enumerable: true, configurable: true, writable: true }); return _o; }".into(),
                "rt_fold" => "(_m, _init, _f) => { let _acc = _init; for (const _k of Object.keys(_m).sort(__cmpStr)) _acc = _f(_acc, _k, _m[_k]); return _acc; }".into(),
                "rt_map_values" => "(_m, _f) => { const _o = {}; for (const _k of Object.keys(_m).sort(__cmpStr)) Object.defineProperty(_o, _k, { value: _f(_m[_k]), enumerable: true, configurable: true, writable: true }); return _o; }".into(),
                "rt_filter" => "(_m, _f) => { const _o = {}; for (const _k of Object.keys(_m).sort(__cmpStr)) if (_f(_m[_k])) Object.defineProperty(_o, _k, { value: _m[_k], enumerable: true, configurable: true, writable: true }); return _o; }".into(),
                _ => return Err(format!("telora-js: unknown Dict-backed Map native {name:?}")),
            });
        }
        Ok(match name {
            "order_kind" => "() => 1".into(),
            "compare" => "(_a, _b) => __mapCmpKey(_a, _b)".into(),
            "length" => "(_m) => _m.length".into(),
            "keys" => "(_m) => _m.map((_p) => _p[0])".into(),
            "values" => "(_m) => _m.map((_p) => _p[1])".into(),
            "pairs" => "(_m) => _m.map((_p) => [_p[0], _p[1]])".into(),
            "rt_get" => "(_m, _k) => __mapGet(_m, _k)".into(),
            "rt_merge" => "(_a, _b) => __mapMerge(_a, _b)".into(),
            "rt_insert" => "(_m, _k, _v) => __mapInsert(_m, _k, _v)".into(),
            "rt_from_pairs" => "(_ps) => __mapFromPairs(_ps)".into(),
            "rt_remove" => "(_m, _k) => __mapRemove(_m, _k)".into(),
            "rt_fold" => "(_m, _init, _f) => { let _acc = _init; for (let _i = 0; _i < _m.length; _i++) _acc = _f(_acc, _m[_i][0], _m[_i][1]); return _acc; }".into(),
            "rt_map_values" => "(_m, _f) => _m.map((_p) => [_p[0], _f(_p[1])])".into(),
            "rt_filter" => "(_m, _f) => _m.filter((_p) => _f(_p[1]))".into(),
            _ => return Err(format!("telora-js: unknown Map native {name:?}")),
        })
    }

    fn native_string(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "length" => "(_s) => __strChars(_s).length".into(),
            "byte_len" => "(_s) => __strByteLen(_s)".into(),
            "byte_at" => "(_s, _i) => __strByteAt(_s, _i)".into(),
            "slice_bytes" => "(_s, _a, _b) => __strSliceBytes(_s, _a, _b)".into(),
            "starts_with" => "(_s, _p) => _s.startsWith(_p)".into(),
            "ends_with" => "(_s, _p) => _s.endsWith(_p)".into(),
            "contains" => "(_s, _p) => _s.includes(_p)".into(),
            "replace" => "(_s, _pat, _with) => _s.replaceAll(_pat, _with)".into(),
            "split" => "(_s, _sep) => _s.split(_sep)".into(),
            "lines" => "(_s) => __strLines(_s)".into(),
            "join" => "(_arr, _sep) => _arr.join(_sep)".into(),
            "join_lines" => "(_arr) => _arr.join(\"\\n\")".into(),
            "indent" => "(_s, _n) => __strIndent(_s, _n)".into(),
            "ensure_trailing_newline" => "(_s) => (_s.endsWith(\"\\n\") ? _s : _s + \"\\n\")".into(),
            "trim_margin" => "(_s, _m) => __strTrimMargin(_s, _m)".into(),
            _ => return Err(format!("telora-js: unknown String native {name:?}")),
        })
    }

    fn native_fmt(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "make_empty" => "() => ({ __fmt: \"\" })".into(),
            "write_str" => "(_f, _s) => ({ __fmt: _f.__fmt + _s })".into(),
            "write_int" => "(_f, _n) => ({ __fmt: _f.__fmt + String(_n) })".into(),
            "write_float" => "(_f, _x) => ({ __fmt: _f.__fmt + String(__float(_x)) })".into(),
            "encode_json_float" => "(_f, _x) => ({ __fmt: _f.__fmt + JSON.stringify(__float(_x)) })".into(),
            "encode_json_string" => "(_f, _s) => ({ __fmt: _f.__fmt + JSON.stringify(_s) })".into(),
            "write_fmt" => "(_a, _b) => ({ __fmt: _a.__fmt + _b.__fmt })".into(),
            "render" => "(_f) => _f.__fmt".into(),
            "from_string" => "(_s) => ({ __fmt: _s })".into(),
            "from_int" => "(_n) => ({ __fmt: String(_n) })".into(),
            "from_float" => "(_x) => ({ __fmt: String(__float(_x)) })".into(),
            "concat" => "(_ss, _fs) => { if (_ss.length !== _fs.length + 1) __fail(\"strings.len == items.len + 1\"); let _o = _ss[0]; for (let _i = 0; _i < _fs.length; _i++) _o += _fs[_i].__fmt + _ss[_i + 1]; return { __fmt: _o }; }".into(),
            _ => return Err(format!("telora-js: unknown Fmt native {name:?}")),
        })
    }

    fn native_path(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "join" => "(_parts) => __pathJoin(_parts)".into(),
            "normalize" => "(_p) => __pathNormalize(_p)".into(),
            "parent" => "(_p) => __pathParent(_p)".into(),
            "file_name" => "(_p) => __pathFileName(_p)".into(),
            _ => return Err(format!("telora-js: unknown path native {name:?}")),
        })
    }

    fn native_uri(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "encode_component" => "(_s) => __uriEncode(_s)".into(),
            "decode_component" => "(_s) => __uriDecode(_s)".into(),
            _ => return Err(format!("telora-js: unknown uri native {name:?}")),
        })
    }

    fn native_hash(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "sha256" => "(_s) => __sha256Hex(_s)".into(),
            "new" => "() => __hashNew()".into(),
            "update_bytes" => "(_st, _b) => __hashUpdateBytes(_st, _b)".into(),
            "update_string" => "(_st, _s) => __hashUpdateString(_st, _s)".into(),
            "update_int" => "(_st, _n) => __hashUpdateInt(_st, _n)".into(),
            "finish" => "(_st) => __hashFinish(_st)".into(),
            _ => return Err(format!("telora-js: unknown hash native {name:?}")),
        })
    }

    fn native_lexer(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "byte_to_ascii_str" => "(_b) => __lexByteToAscii(_b)".into(),
            "pack_dfa_table" => "(_ms, _bc, _nc, _ns, _tr, _ac, _ra) => __lexPackDfaTable(_ms, _bc, _nc, _ns, _tr, _ac, _ra)".into(),
            "dfa_step" => "(_t, _s, _p, _m) => __lexDfaStep(_t, _s, _p, _m)".into(),
            "dfa_lex_all" => "(_t, _s, _m, _e) => __lexDfaLexAll(_t, _s, _m, _e)".into(),
            _ => return Err(format!("telora-js: unknown lexer native {name:?}")),
        })
    }

    fn native_parser(&self, name: &str) -> Result<String, String> {
        Ok(match name {
            "pack_parser_table" => "(_rr, _er, _tr, _ro, _nd, _pl) => __parPackTable(_rr, _er, _tr, _ro, _nd, _pl)".into(),
            "parse_source" => "(_lt, _pt, _s, _im, _ek) => __parParseSource(_lt, _pt, _s, _im, _ek)".into(),
            "parse_cst_native" => "(_lt, _pt, _s, _im, _ek) => __parParseCst(_lt, _pt, _s, _im, _ek)".into(),
            "bytes_to_hex" => "(_b) => Array.from(_b, (_x) => _x.toString(16).padStart(2, \"0\")).join(\"\")".into(),
            "bytes_to_telora_lit" => "(_b) => { let _o = \"b\\\"\"; for (let _i = 0; _i < _b.length; _i++) { const _x = _b[_i]; if (_x === 0) _o += \"\\\\0\"; else if (_x === 10) _o += \"\\\\n\"; else if (_x === 13) _o += \"\\\\r\"; else if (_x === 9) _o += \"\\\\t\"; else if (_x === 34) _o += \"\\\\\\\"\"; else if (_x === 92) _o += \"\\\\\\\\\"; else if (_x >= 32 && _x <= 126) _o += String.fromCharCode(_x); else _o += \"\\\\x\" + _x.toString(16).padStart(2, \"0\"); } return _o + \"\\\"\"; }".into(),
            _ => return Err(format!("telora-js: unknown parser native {name:?}")),
        })
    }
}
