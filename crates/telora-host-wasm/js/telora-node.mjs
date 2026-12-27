// Zero-dependency Node.js (v22+/24+ V8 WasmGC) driver for unified `telora_host.wasm`.
const enc = new TextEncoder();
const dec = new TextDecoder();

function makeLinearDriver(
  exports,
  memExportName = "memory",
  outPtrName = "out_ptr",
  outLenName = "out_len"
) {
  function mem() { return new Uint8Array(exports[memExportName].buffer); }
  function view() { return new DataView(exports[memExportName].buffer); }
  function withBytes(bytes, fn) {
    const ptr = exports.alloc(bytes.length || 1);
    if (bytes.length > 0) mem().set(bytes, ptr);
    try { return fn(ptr, bytes.length); }
    finally { exports.dealloc(ptr, bytes.length || 1); }
  }
  function withStr(s, fn) { return withBytes(enc.encode(s), fn); }
  function readOut() {
    const p = exports[outPtrName]();
    const l = exports[outLenName]();
    return mem().slice(p, p + l);
  }
  function readOutStr() { return dec.decode(readOut()); }
  function readOutWasm() {
    const p = exports.out_wasm_ptr();
    const l = exports.out_wasm_len();
    return mem().slice(p, p + l);
  }
  return { exports, mem, view, withBytes, withStr, readOut, readOutStr, readOutWasm };
}

function packStrings(items) {
  const encoded = items.map((s) => enc.encode(s));
  let total = 4;
  for (const b of encoded) total += 4 + b.length;
  const buf = new Uint8Array(total);
  const dv = new DataView(buf.buffer);
  dv.setUint32(0, encoded.length, true);
  let cur = 4;
  for (const b of encoded) {
    dv.setUint32(cur, b.length, true); cur += 4;
    buf.set(b, cur); cur += b.length;
  }
  return buf;
}

function unpackStrings(bytes) {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const count = dv.getUint32(0, true);
  let cur = 4;
  const out = new Array(count);
  for (let i = 0; i < count; i++) {
    const len = dv.getUint32(cur, true); cur += 4;
    out[i] = dec.decode(bytes.subarray(cur, cur + len));
    cur += len;
  }
  return out;
}

function buildValueFromPlan(gc, planBytes) {
  const dv = new DataView(planBytes.buffer, planBytes.byteOffset, planBytes.byteLength);
  let cur = 0;
  const count = dv.getUint32(cur, true); cur += 4;
  const root = dv.getUint32(cur, true); cur += 4;
  const built = new Array(count);

  function gcStr(loc, bytes) {
    gc.__telora_gc_mem_ensure(bytes.length + 1);
    new Uint8Array(gc.__telora_gc_mem.buffer).set(bytes, 0);
    return gc.__telora_gc_str_new(loc, 0, bytes.length);
  }
  function gcBytesVal(loc, bytes) {
    gc.__telora_gc_mem_ensure(bytes.length + 1);
    new Uint8Array(gc.__telora_gc_mem.buffer).set(bytes, 0);
    return gc.__telora_gc_bytes_val_new(loc, 0, bytes.length);
  }

  for (let i = 0; i < count; i++) {
    const loc = dv.getBigInt64(cur, true); cur += 8;
    const tag = planBytes[cur++];
    switch (tag) {
      case 0: built[i] = gc.__telora_gc_val_none(loc); break;
      case 1: built[i] = gc.__telora_gc_val_bool(loc, 1); break;
      case 2: built[i] = gc.__telora_gc_val_bool(loc, 0); break;
      case 3: {
        const v = dv.getBigInt64(cur, true); cur += 8;
        built[i] = gc.__telora_gc_val_int(loc, v);
        break;
      }
      case 4: {
        const v = dv.getFloat64(cur, true); cur += 8;
        built[i] = gc.__telora_gc_val_float(loc, v);
        break;
      }
      case 5: {
        const len = dv.getUint32(cur, true); cur += 4;
        built[i] = gc.__telora_gc_val_str(loc, gcStr(loc, planBytes.subarray(cur, cur + len)));
        cur += len;
        break;
      }
      case 6: {
        const len = dv.getUint32(cur, true); cur += 4;
        const back = gc.__telora_gc_val_arr_backing_new(len);
        for (let j = 0; j < len; j++) {
          const cid = dv.getUint32(cur, true); cur += 4;
          gc.__telora_gc_val_arr_backing_set(back, j, built[cid]);
        }
        built[i] = gc.__telora_gc_val_arr_new(loc, back, len);
        break;
      }
      case 7: {
        const len = dv.getUint32(cur, true); cur += 4;
        const ks = gc.__telora_gc_val_dict_keys_new(len);
        const vs = gc.__telora_gc_val_dict_vals_new(len);
        for (let j = 0; j < len; j++) {
          const kloc = dv.getBigInt64(cur, true); cur += 8;
          const klen = dv.getUint32(cur, true); cur += 4;
          const kb = planBytes.subarray(cur, cur + klen); cur += klen;
          const cid = dv.getUint32(cur, true); cur += 4;
          gc.__telora_gc_val_dict_keys_set(ks, j, gcStr(kloc, kb));
          gc.__telora_gc_val_dict_vals_set(vs, j, built[cid]);
        }
        const dict = gc.__telora_gc_val_dict_new(loc, ks, vs, len);
        built[i] = gc.__telora_gc_val_object_new(loc, dict);
        break;
      }
      case 8: {
        const len = dv.getUint32(cur, true); cur += 4;
        built[i] = gc.__telora_gc_val_bytes(loc, gcBytesVal(loc, planBytes.subarray(cur, cur + len)));
        cur += len;
        break;
      }
      case 9:
      case 10:
      case 11:
      case 12: {
        const len = dv.getUint32(cur, true); cur += 4;
        const s = gcStr(loc, planBytes.subarray(cur, cur + len));
        cur += len;
        const ctor = tag === 9 ? gc.__telora_gc_val_local_date
          : tag === 10 ? gc.__telora_gc_val_local_time
          : tag === 11 ? gc.__telora_gc_val_local_date_time
          : gc.__telora_gc_val_offset_date_time;
        built[i] = ctor(loc, s);
        break;
      }
      default: throw new Error("unexpected plan tag " + tag);
    }
  }
  return built[root];
}

function makeTeloraHostImports(host, gcHolder, sdkCallFn) {
  function gc() { return gcHolder.exports; }
  function readArr(arr, start, end) {
    const len = end - start;
    if (len <= 0) return new Uint8Array(0);
    gc().__telora_gc_mem_ensure(len + 1);
    gc().__telora_gc_bytes_to_mem(arr, start, end, 0);
    return new Uint8Array(gc().__telora_gc_mem.buffer).slice(0, len);
  }
  function makeStrBytes(loc, bytes) {
    gc().__telora_gc_mem_ensure(bytes.length + 1);
    if (bytes.length > 0) new Uint8Array(gc().__telora_gc_mem.buffer).set(bytes, 0);
    return gc().__telora_gc_str_new(loc, 0, bytes.length);
  }
  function makeStr(loc, s) { return makeStrBytes(loc, enc.encode(s)); }
  function makeBytesVal(loc, bytes) {
    gc().__telora_gc_mem_ensure(bytes.length + 1);
    if (bytes.length > 0) new Uint8Array(gc().__telora_gc_mem.buffer).set(bytes, 0);
    return gc().__telora_gc_bytes_val_new(loc, 0, bytes.length);
  }
  function makeStrArray(loc, strings) {
    const arr = gc().__telora_gc_any_arr_new(strings.length);
    for (let i = 0; i < strings.length; i++) {
      gc().__telora_gc_any_arr_set(arr, i, makeStr(loc, strings[i]));
    }
    return arr;
  }

  const telora_host = {
    fail: (loc, arr, s, e) => {
      const b = readArr(arr, s, e);
      host.withBytes(b, (p, l) => host.exports.fail(loc, p, l));
    },
    fail_code: (loc, code) => host.exports.fail_code(loc, code),
    warn: (loc, arr, s, e) => {
      const b = readArr(arr, s, e);
      host.withBytes(b, (p, l) => host.exports.warn(loc, p, l));
    },
    blame_new: (loc, arr, s, e) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.blame_new(loc, p, l));
    },
    blame_add_subject: (id, loc) => host.exports.blame_add_subject(id, loc),
    blame_raise: (loc, id) => host.exports.blame_raise(loc, id),
    blame_message: (id, loc) => {
      host.exports.blame_message(id);
      return makeStrBytes(loc, host.readOut());
    },
    blame_with_message: (id, arr, s, e, _loc) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.blame_with_message(id, p, l));
    },
    diag_enter: () => host.exports.diag_enter(),
    diag_leave_count: () => host.exports.diag_leave_count(),
    diag_captured_severity: (idx) => host.exports.diag_captured_severity(idx),
    diag_captured_msg: (idx) => {
      host.exports.diag_captured_msg(idx);
      const loc = host.exports.out_loc();
      return makeStrBytes(loc, host.readOut());
    },
    diag_captured_loc_count: (idx) => host.exports.diag_captured_loc_count(idx),
    diag_captured_loc: (idx, k) => host.exports.diag_captured_loc(idx, k),
    debug_emit: () => {},
    bytes_eq: (a, as, ae, b, bs, be) => {
      const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
      if (ab.length !== bb.length) return 0;
      for (let i = 0; i < ab.length; i++) if (ab[i] !== bb[i]) return 0;
      return 1;
    },
    bytes_cmp: (a, as, ae, b, bs, be) => {
      const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
      const n = Math.min(ab.length, bb.length);
      for (let i = 0; i < n; i++) if (ab[i] !== bb[i]) return ab[i] < bb[i] ? -1 : 1;
      return ab.length < bb.length ? -1 : ab.length > bb.length ? 1 : 0;
    },
    bytes_concat: (a, as, ae, b, bs, be) => {
      const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
      const out = new Uint8Array(ab.length + bb.length);
      out.set(ab, 0); out.set(bb, ab.length);
      gc().__telora_gc_mem_ensure(out.length + 1);
      if (out.length > 0) new Uint8Array(gc().__telora_gc_mem.buffer).set(out, 0);
      return gc().__telora_gc_bytes_from_mem(0, out.length);
    },
    str_len_chars: (arr, s, e) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.str_len_chars(p, l));
    },
    str_starts_with: (a, as, ae, b, bs, be) => {
      const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
      if (bb.length > ab.length) return 0;
      for (let i = 0; i < bb.length; i++) if (ab[i] !== bb[i]) return 0;
      return 1;
    },
    str_ends_with: (a, as, ae, b, bs, be) => {
      const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
      if (bb.length > ab.length) return 0;
      const off = ab.length - bb.length;
      for (let i = 0; i < bb.length; i++) if (ab[off + i] !== bb[i]) return 0;
      return 1;
    },
    str_contains: (a, as, ae, b, bs, be) => {
      const asStr = dec.decode(readArr(a, as, ae));
      const bsStr = dec.decode(readArr(b, bs, be));
      return asStr.includes(bsStr) ? 1 : 0;
    },
    str_replace: (a, as, ae, p, ps, pe, t, ts, te, loc) => {
      const ab = readArr(a, as, ae), pb = readArr(p, ps, pe), tb = readArr(t, ts, te);
      host.withBytes(ab, (ap, al) =>
        host.withBytes(pb, (pp, pl) =>
          host.withBytes(tb, (tp, tl) => host.exports.str_replace(ap, al, pp, pl, tp, tl))
        )
      );
      return makeStrBytes(loc, host.readOut());
    },
    str_split: (a, as, ae, sep, seps, sepe, mode, loc) => {
      const ab = readArr(a, as, ae), sb = readArr(sep, seps, sepe);
      host.withBytes(ab, (ap, al) =>
        host.withBytes(sb, (sp, sl) => host.exports.str_split(ap, al, sp, sl, mode))
      );
      return makeStrArray(loc, unpackStrings(host.readOut()));
    },
    str_join: (arr, len, sep, seps, sepe, loc) => {
      const parts = [];
      for (let i = 0; i < len; i++) {
        const s = gc().__telora_gc_any_arr_get(arr, i);
        parts.push(dec.decode(readArr(...readStrRef(gc(), s))));
      }
      const sepStr = dec.decode(readArr(sep, seps, sepe));
      return makeStr(loc, parts.join(sepStr));
    },
    str_transform: (a, as, ae, op, n, p, ps, pe, loc) => {
      const ab = readArr(a, as, ae), pb = readArr(p, ps, pe);
      host.withBytes(ab, (ap, al) =>
        host.withBytes(pb, (pp, pl) => host.exports.str_transform(ap, al, op, n, pp, pl))
      );
      return makeStrBytes(loc, host.readOut());
    },
    int_to_str: (val, loc) => {
      host.exports.int_to_str(val);
      return makeStrBytes(loc, host.readOut());
    },
    float_to_str: (val, loc) => {
      host.exports.float_to_str(val);
      return makeStrBytes(loc, host.readOut());
    },
    parse_int: (arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      const ok = host.withBytes(b, (p, l) => host.exports.parse_int(p, l));
      return ok === 1 ? gc().__telora_gc_int_new(loc, host.exports.out_loc()) : null;
    },
    parse_float: (arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      const ok = host.withBytes(b, (p, l) => host.exports.parse_float(p, l));
      if (ok !== 1) return null;
      const bits = host.exports.out_loc();
      const buf = new ArrayBuffer(8);
      new DataView(buf).setBigInt64(0, bits, true);
      return gc().__telora_gc_float_new(loc, new DataView(buf).getFloat64(0, true));
    },
    float_rem: (a, b) => a % b,
    fmt_empty: () => host.exports.fmt_empty(),
    fmt_write_str: (f, arr, s, e) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.fmt_write_str(f, p, l));
    },
    fmt_write_int: (f, v) => host.exports.fmt_write_int(f, v),
    fmt_write_float: (f, v, jm) => host.exports.fmt_write_float(f, v, jm),
    fmt_encode_json_str: (f, arr, s, e) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.fmt_encode_json_str(f, p, l));
    },
    fmt_write_fmt: (f, other) => host.exports.fmt_write_fmt(f, other),
    fmt_render: (f, loc) => {
      host.exports.fmt_render(f);
      return makeStrBytes(loc, host.readOut());
    },
    fmt_eq: (a, b) => host.exports.fmt_eq(a, b),
    fmt_prepare: (arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      const ok = host.withBytes(b, (p, l) => host.exports.fmt_prepare(p, l, loc));
      if (ok < 0) return null;
      return makeStrArray(loc, unpackStrings(host.readOut()));
    },
    data_parse: (fmt, arr, s, e, callLoc, subjLoc) => {
      const b = readArr(arr, s, e);
      const ok = host.withBytes(b, (p, l) =>
        host.exports.data_parse_plan(fmt, p, l, 0, 0, subjLoc || callLoc, callLoc, 1)
      );
      if (ok !== 1) return null;
      return buildValueFromPlan(gc(), host.readOut());
    },
    json_stringify: () => { throw new Error("json_stringify host import unused in pure-WasmGC mode"); },
    regex_compile: (arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.regex_compile(p, l, loc));
    },
    regex_is_match: (id, arr, s, e) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.regex_is_match(id, p, l));
    },
    regex_group_span: (id, arr, s, e, g, gs, ge) => {
      const tb = readArr(arr, s, e), gb = readArr(g, gs, ge);
      return host.withBytes(tb, (tp, tl) =>
        host.withBytes(gb, (gp, gl) => host.exports.regex_group_span(id, tp, tl, s, gp, gl))
      );
    },
    regex_eq: (a, b) => host.exports.regex_eq(a, b),
    hash_sha256: (arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      host.withBytes(b, (p, l) => host.exports.hash_sha256(p, l));
      return makeStrBytes(loc, host.readOut());
    },
    hash_new: () => host.exports.hash_new(),
    hash_update: (id, kind, arr, s, e, intVal) => {
      const b = readArr(arr, s, e);
      return host.withBytes(b, (p, l) => host.exports.hash_update(id, kind, p, l, intVal));
    },
    hash_finish: (id, loc) => {
      host.exports.hash_finish(id);
      return makeBytesVal(loc, host.readOut());
    },
    hash_eq: (a, b) => host.exports.hash_eq(a, b),
    sort_string_pairs: (ks, vs, len) => {
      const entries = [];
      for (let i = 0; i < len; i++) {
        const kRef = gc().__telora_gc_any_arr_get(ks, i);
        const vRef = gc().__telora_gc_any_arr_get(vs, i);
        const kLen = gc().__telora_gc_str_len(kRef);
        gc().__telora_gc_mem_ensure(kLen + 1);
        gc().__telora_gc_str_to_mem(kRef, 0);
        const kb = new Uint8Array(gc().__telora_gc_mem.buffer).slice(0, kLen);
        entries.push({ k: dec.decode(kb), kb, kRef, vRef });
      }
      entries.sort((a, b) => {
        const n = Math.min(a.kb.length, b.kb.length);
        for (let i = 0; i < n; i++) if (a.kb[i] !== b.kb[i]) return a.kb[i] - b.kb[i];
        return a.kb.length - b.kb.length;
      });
      for (let i = 0; i < len; i++) {
        gc().__telora_gc_any_arr_set(ks, i, entries[i].kRef);
        gc().__telora_gc_any_arr_set(vs, i, entries[i].vRef);
        if (i > 0 && entries[i].k === entries[i - 1].k) return i;
      }
      return -1;
    },
    path_op: (op, arr, s, e, loc) => {
      const b = readArr(arr, s, e);
      const rc = host.withBytes(b, (p, l) => host.exports.path_op(op, p, l));
      return rc < 0 ? null : makeStrBytes(loc, host.readOut());
    },
    path_join: (arr, len, loc) => {
      const parts = [];
      for (let i = 0; i < len; i++) {
        const s = gc().__telora_gc_any_arr_get(arr, i);
        parts.push(dec.decode(readArr(...readStrRef(gc(), s))));
      }
      const pack = packStrings(parts);
      host.withBytes(pack, (p, l) => host.exports.path_join_pack(p, l));
      return makeStrBytes(loc, host.readOut());
    },
    source_name: (loc) => {
      host.exports.source_name(loc);
      return makeStrBytes(0n, host.readOut());
    },
    source_coords: (loc, kind) => host.exports.source_coords(loc, kind),
    blame_from_last_json: () => host.exports.blame_from_last_json(),
    service_reply: () => { throw new Error("service_reply unused in eval/sdk mode"); },
    publish_info: () => 1,
    blame_warn: (loc, id) => host.exports.blame_warn(loc, id),
    set_init_root: (idx) => host.exports.set_init_root(idx),
    global_enter: (idx) => host.exports.global_enter(idx),
    global_leave: () => host.exports.global_leave(),
    regex_check_fields: (loc, id, arr) => {
      const len = gc().__telora_gc_any_arr_len(arr);
      const fields = [];
      for (let i = 0; i < len; i++) {
        const s = gc().__telora_gc_any_arr_get(arr, i);
        fields.push(dec.decode(readArr(...readStrRef(gc(), s))));
      }
      const pack = packStrings(fields);
      return host.withBytes(pack, (p, l) => host.exports.regex_check_fields_pack(loc, id, p, l));
    },
    fmt_concat: (sArr, sStart, sEnd, fArr, fStart, fEnd) => {
      const sc = sEnd - sStart;
      const strings = [];
      for (let i = 0; i < sc; i++) {
        const s = gc().__telora_gc_any_arr_get(sArr, sStart + i);
        strings.push(dec.decode(readArr(...readStrRef(gc(), s))));
      }
      const sPack = packStrings(strings);
      const fc = fEnd - fStart;
      const idBytes = new Uint8Array(fc * 4);
      const dv = new DataView(idBytes.buffer);
      for (let i = 0; i < fc; i++) {
        const h = gc().__telora_gc_any_arr_get(fArr, fStart + i);
        dv.setUint32(i * 4, gc().__telora_gc_handle_val(h), true);
      }
      return host.withBytes(sPack, (sp, sl) =>
        host.withBytes(idBytes, (fp, _fl) => host.exports.fmt_concat_pack(sp, sl, fp, fc))
      );
    },
    sdk_staged_call: (opArr, opS, opE, planArr, planS, planE, argsArr, argsS, argsE, loc) => {
      if (!sdkCallFn) {
        host.withStr("sdk_staged_call invoked without a loaded SDK", (p, l) =>
          host.exports.fail(loc, p, l)
        );
        return null;
      }
      const opName = dec.decode(readArr(opArr, opS, opE));
      const planBytes = readArr(planArr, planS, planE);
      const argsBytes = readArr(argsArr, argsS, argsE);
      const retBytes = sdkCallFn(opName, planBytes, argsBytes);
      if (retBytes === null) {
        host.withStr(`SDK op '${opName}' failed`, (p, l) => host.exports.fail(loc, p, l));
        return null;
      }
      if (typeof gc().__telora_gc_json_to_val === "function") {
        gc().__telora_gc_mem_ensure(retBytes.length + 1);
        if (retBytes.length > 0) new Uint8Array(gc().__telora_gc_mem.buffer).set(retBytes, 0);
        return gc().__telora_gc_json_to_val(0, retBytes.length, loc);
      }
      const ok = host.withBytes(retBytes, (p, l) =>
        host.exports.data_parse_plan(1, p, l, 0, 0, loc, loc, 1)
      );
      return ok === 1 ? buildValueFromPlan(gc(), host.readOut()) : null;
    },
  };
  return { telora_host };
}

function readStrRef(_gc, _s) {
  throw new Error("readStrRef is not available without a string-bytes trampoline");
}

function formatNameToId(fmt) {
  if (fmt === "json") return 1;
  if (fmt === "yaml") return 2;
  if (fmt === "toml") return 3;
  throw new Error("unknown data format: " + fmt);
}

/**
 * Instantiate the Wasm-hosted Telora compiler in Node.js (v22+/24+).
 * Uses synchronous `new WebAssembly.Module/Instance` so Stage 0 callbacks run synchronously.
 */
export function createTeloraNodeCompiler(hostWasmOrOpts) {
  const hostWasm =
    hostWasmOrOpts instanceof Uint8Array ? hostWasmOrOpts : hostWasmOrOpts?.hostWasm;
  const hostMod = new WebAssembly.Module(hostWasm);

  let sdkRuntime = null;
  let compiler = null;

  function makeHost(manifest) {
    const inst = new WebAssembly.Instance(hostMod, {
      telora_compiler_host: {
        host_eval_stage0: () => 0,
      },
    });
    const driver = makeLinearDriver(inst.exports, "memory");
    if (manifest) {
      const metaJson = JSON.stringify({
        sources: manifest.sources || [],
        globals: manifest.globals || [],
      });
      const ok = driver.withStr(metaJson, (p, l) => driver.exports.init_manifest(p, l));
      if (ok !== 1) throw new Error("init_manifest failed: " + driver.readOutStr());
    }
    return driver;
  }

  function instantiateGc(wasmBytes, manifest, sdkCallFn) {
    const host = makeHost(manifest);
    const gcHolder = { exports: null };
    const mod = new WebAssembly.Module(wasmBytes);
    const inst = new WebAssembly.Instance(mod, makeTeloraHostImports(host, gcHolder, sdkCallFn));
    gcHolder.exports = inst.exports;
    return { gc: inst.exports, host };
  }

  function callStage0Callback(reqPtr, reqLen) {
    const reqBytes = compiler.mem().slice(reqPtr, reqPtr + reqLen);
    const req = JSON.parse(dec.decode(reqBytes));
    try {
      if (!sdkRuntime) {
        throw new Error(`Stage 0 call '${req.kind}:${req.entry}' without loaded SDK`);
      }
      const inputBytes = enc.encode(JSON.stringify(req.input));
      let respBytes = null;
      if (req.kind === "sdk_entry") {
        const idx = sdkRuntime.stage0EntryIndex.get(req.entry);
        if (idx === undefined) {
          throw new Error(`SDK stage0 entry '${req.entry}' not found`);
        }
        const g = sdkRuntime.gc;
        if (typeof g.__telora_js_sdk_stage0_call !== "function") {
          throw new Error("SDK artifact missing __telora_js_sdk_stage0_call trampoline");
        }
        g.__telora_gc_mem_ensure(inputBytes.length + 1);
        new Uint8Array(g.__telora_gc_mem.buffer).set(inputBytes, 0);
        const outLen = g.__telora_js_sdk_stage0_call(idx, 0, inputBytes.length);
        if (outLen < 0) {
          sdkRuntime.host.exports.get_diagnostics_json();
          throw new Error(`SDK stage0 '${req.entry}' failed: ${sdkRuntime.host.readOutStr()}`);
        }
        respBytes = new Uint8Array(g.__telora_gc_mem.buffer).slice(0, outLen);
      } else if (req.kind === "plugin") {
        const plug = sdkRuntime.plugins.get(req.entry);
        if (!plug) {
          throw new Error(`Stage 0 plugin '${req.entry}' not bundled in SDK`);
        }
        const g = plug.gc;
        if (typeof g.__telora_js_invoke1_json !== "function") {
          throw new Error(`Stage 0 plugin '${req.entry}' missing __telora_js_invoke1_json trampoline`);
        }
        g.__telora_gc_mem_ensure(inputBytes.length + 1);
        new Uint8Array(g.__telora_gc_mem.buffer).set(inputBytes, 0);
        const outLen = g.__telora_js_invoke1_json(0, inputBytes.length);
        if (outLen < 0) {
          plug.host.exports.get_diagnostics_json();
          throw new Error(`Stage 0 plugin '${req.entry}' failed: ${plug.host.readOutStr()}`);
        }
        respBytes = new Uint8Array(g.__telora_gc_mem.buffer).slice(0, outLen);
      } else {
        throw new Error(`unknown Stage 0 callback kind: ${req.kind}`);
      }
      compiler.withBytes(respBytes, (p, l) => compiler.exports.set_stage0_response(p, l));
      return 1;
    } catch (err) {
      compiler.withStr(String(err.message || err), (p, l) => compiler.exports.set_stage0_response(p, l));
      return 0;
    }
  }

  const compilerInst = new WebAssembly.Instance(hostMod, {
    telora_compiler_host: {
      host_eval_stage0: callStage0Callback,
    },
  });
  if (typeof compilerInst.exports.compile_meta_module_to_js !== "function") {
    throw new Error(
      "telora_host.wasm is missing compiler exports (compile_meta_module_to_js); build telora-host-wasm with compiler support (default)"
    );
  }
  compiler = makeLinearDriver(
    compilerInst.exports,
    "memory",
    "compiler_out_ptr",
    "compiler_out_len"
  );

  function callOpJsonBytes(opName, planBytes, argsBytes) {
    if (!sdkRuntime) return null;
    const idx = sdkRuntime.opIndex.get(opName);
    if (idx === undefined) return null;
    const g = sdkRuntime.gc;
    if (typeof g.__telora_js_sdk_call !== "function") {
      throw new Error("SDK artifact missing __telora_js_sdk_call trampoline");
    }
    const planLen = planBytes.length;
    const argsLen = argsBytes.length;
    const total = planLen + argsLen + 2;
    g.__telora_gc_mem_ensure(total);
    const m = new Uint8Array(g.__telora_gc_mem.buffer);
    if (planLen > 0) m.set(planBytes, 0);
    if (argsLen > 0) m.set(argsBytes, planLen);
    const outLen = g.__telora_js_sdk_call(idx, 0, planLen, planLen, argsLen);
    if (outLen < 0) return null;
    return new Uint8Array(g.__telora_gc_mem.buffer).slice(0, outLen);
  }

  function callOpValue(opName, plan, args) {
    const planBytes = enc.encode(JSON.stringify(plan === undefined ? null : plan));
    const argsBytes = enc.encode(JSON.stringify(args === undefined ? [] : args));
    const ret = callOpJsonBytes(opName, planBytes, argsBytes);
    if (ret === null) {
      throw new Error(`SDK op '${opName}' failed`);
    }
    return JSON.parse(dec.decode(ret));
  }

  function loadSdk(sdkWasmBytes) {
    const ok = compiler.withBytes(sdkWasmBytes, (p, l) => compiler.exports.load_sdk(p, l));
    const summary = JSON.parse(compiler.readOutStr());
    if (ok !== 1) {
      throw new Error("load_sdk failed: " + summary.error);
    }
    const { gc, host } = instantiateGc(sdkWasmBytes, summary.manifest, null);
    for (let i = 0; i < summary.bundled_data_count; i++) {
      const okData = compiler.exports.get_sdk_bundled_data(i);
      if (okData !== 1) throw new Error(`get_sdk_bundled_data(${i}) failed`);
      const meta = JSON.parse(compiler.readOutStr());
      const dataBytes = compiler.readOutWasm();
      const fmtId = formatNameToId(meta.format);
      const parsedOk = host.withStr(meta.name, (np, nl) =>
        host.withBytes(dataBytes, (dp, dl) =>
          host.exports.parse_source_data_plan(fmtId, np, nl, dp, dl)
        )
      );
      if (parsedOk !== 1) {
        throw new Error(`SDK bundled data '${meta.name}' parse failed: ${host.readOutStr()}`);
      }
      const val = buildValueFromPlan(gc, host.readOut());
      const inj = gc.__telora_inject_data(meta.symbol, val);
      if (inj !== 1) throw new Error(`SDK bundled data '${meta.name}' inject failed`);
    }
    const initOk = gc.__telora_sdk_init();
    if (initOk !== 1) {
      host.exports.get_diagnostics_json();
      throw new Error(`SDK __telora_sdk_init failed: ${host.readOutStr()}`);
    }
    const opIndex = new Map();
    summary.runtime_ops.forEach((op, i) => opIndex.set(op.op_name, i));
    const stage0EntryIndex = new Map();
    summary.stage0_entries.forEach((e, i) => stage0EntryIndex.set(e.entry_name, i));
    const plugins = new Map();
    for (const entry of summary.stage0_plugins) {
      const found = compiler.withStr(entry, (p, l) => compiler.exports.get_sdk_stage0_wasm(p, l));
      if (found === 1) {
        const pluginWasm = compiler.readOutWasm();
        const plug = instantiateGc(pluginWasm, null, null);
        plugins.set(entry, plug);
      }
    }
    sdkRuntime = { gc, host, opIndex, stage0EntryIndex, plugins, summary };
    return summary;
  }

  function invokeCompilerJson(fnName, req, withWasm = false) {
    const reqJson = JSON.stringify(req);
    const ok = compiler.withStr(reqJson, (p, l) => compiler.exports[fnName](p, l));
    const meta = JSON.parse(compiler.readOutStr());
    if (withWasm && ok === 1) {
      meta.wasm = compiler.readOutWasm();
    }
    return meta;
  }

  function runWasmEvalJson(wasmBytes, manifest) {
    const { gc, host } = instantiateGc(wasmBytes, manifest, callOpJsonBytes);
    if (typeof gc.__telora_js_eval_json !== "function") {
      throw new Error("compiled WasmGC module missing __telora_js_eval_json trampoline");
    }
    const outLen = gc.__telora_js_eval_json();
    host.exports.get_diagnostics_json();
    const diagnostics = JSON.parse(host.readOutStr());
    if (outLen < 0) {
      return { ok: false, value: null, diagnostics };
    }
    const jsonBytes = new Uint8Array(gc.__telora_gc_mem.buffer).slice(0, outLen);
    return { ok: true, value: JSON.parse(dec.decode(jsonBytes)), diagnostics };
  }

  function instantiateWasmInvoke1Json(wasmBytes, manifest) {
    const { gc, host } = instantiateGc(wasmBytes, manifest, callOpJsonBytes);
    if (typeof gc.__telora_js_invoke1_json !== "function") {
      throw new Error("compiled WasmGC module missing __telora_js_invoke1_json trampoline");
    }
    return function invoke1(arg) {
      const inBytes = enc.encode(JSON.stringify(arg));
      gc.__telora_gc_mem_ensure(inBytes.length + 1);
      new Uint8Array(gc.__telora_gc_mem.buffer).set(inBytes, 0);
      const outLen = gc.__telora_js_invoke1_json(0, inBytes.length);
      host.exports.get_diagnostics_json();
      const diagnostics = JSON.parse(host.readOutStr());
      if (outLen < 0) {
        return { ok: false, value: null, diagnostics };
      }
      const jsonBytes = new Uint8Array(gc.__telora_gc_mem.buffer).slice(0, outLen);
      return { ok: true, value: JSON.parse(dec.decode(jsonBytes)), diagnostics };
    };
  }

  function loadCreateModule(jsCode) {
    if (jsCode.trimStart().startsWith("(function ")) {
      return new Function("return " + jsCode)();
    }
    const body = jsCode
      .replace(/^export function createModule\(ctx = \{\}\) \{/, "function createModule(ctx = {}) {")
      .replace(/^export default createModule;\s*$/m, "return createModule;");
    return new Function(body)();
  }

  function runJs(jsCode, exportName) {
    const createModule = loadCreateModule(jsCode);
    const instance = createModule({ wasmModel: { callOp: callOpValue } });
    if (exportName && exportName in instance) {
      return instance[exportName];
    }
    if ("answer" in instance) return instance.answer;
    return instance;
  }

  function runJsDetailed(jsCode, exportName, opts = {}) {
    const diagnostics = [];
    const ctx = {
      wasmModel: { callOp: callOpValue },
      onDiagnostic: (d) => {
        diagnostics.push(d);
        if (typeof opts.onDiagnostic === "function") opts.onDiagnostic(d);
      },
      onWarn: typeof opts.onWarn === "function" ? opts.onWarn : undefined,
    };
    try {
      const createModule = loadCreateModule(jsCode);
      const instance = createModule(ctx);
      let target = instance;
      if (exportName && exportName in instance) {
        target = instance[exportName];
      } else if ("answer" in instance) {
        target = instance.answer;
      }
      const value =
        Array.isArray(opts.args) && typeof target === "function"
          ? target(...opts.args)
          : target;
      return { ok: true, value, diagnostics };
    } catch (e) {
      return {
        ok: false,
        value: null,
        error: String(e?.teloraMessage ?? e?.message ?? e),
        loc: e?.loc ?? null,
        locs: Array.isArray(e?.locs) ? e.locs : [],
        diagnostics,
        stack: String(e?.stack ?? ""),
      };
    }
  }

  function instantiateJs(jsCode, opts = {}) {
    const diagnostics = [];
    let callDiags = null;
    const ctx = {
      wasmModel: { callOp: callOpValue },
      onDiagnostic: (d) => {
        diagnostics.push(d);
        if (callDiags) callDiags.push(d);
        if (typeof opts.onDiagnostic === "function") opts.onDiagnostic(d);
      },
      onWarn: typeof opts.onWarn === "function" ? opts.onWarn : undefined,
    };
    const createModule = loadCreateModule(jsCode);
    const instance = createModule(ctx);
    return {
      instance,
      diagnostics,
      call(exportName, ...args) {
        const localDiags = [];
        callDiags = localDiags;
        try {
          if (!(exportName in instance)) {
            throw new Error(`export "${exportName}" not found in compiled JS module`);
          }
          const target = instance[exportName];
          const value = typeof target === "function" ? target(...args) : target;
          return { ok: true, value, diagnostics: localDiags };
        } catch (e) {
          return {
            ok: false,
            value: null,
            error: String(e?.teloraMessage ?? e?.message ?? e),
            loc: e?.loc ?? null,
            locs: Array.isArray(e?.locs) ? e.locs : [],
            diagnostics: localDiags,
            stack: String(e?.stack ?? ""),
          };
        } finally {
          callDiags = null;
        }
      },
    };
  }

  return {
    loadSdk,
    callOpValue,
    callOpJsonBytes,
    checkTelora: (req) => invokeCompilerJson("check_telora", req, false),
    checkMetaModule: (req) => invokeCompilerJson("check_meta_module", req, false),
    compileTeloraToJs: (req) => invokeCompilerJson("compile_telora_to_js", req, false),
    compileTeloraToWasm: (req) => invokeCompilerJson("compile_telora_to_wasm", req, true),
    compileMetaModuleToJs: (req) => invokeCompilerJson("compile_meta_module_to_js", req, false),
    compileMetaModuleToWasm: (req) => invokeCompilerJson("compile_meta_module_to_wasm", req, true),
    runWasmEvalJson,
    instantiateWasmInvoke1Json,
    runJs,
    runJsDetailed,
    instantiateJs,
  };
}
