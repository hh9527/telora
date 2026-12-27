//! Compact JS runtime preamble emitted inside `createModule(ctx = {})`.

pub const RUNTIME_PREAMBLE: &str = r#"
const __prov = new WeakMap();
const __tag = (v, l) => { if (v !== null && typeof v === "object") __prov.set(v, l); return v; };
const __loc = (id) => { if (id == null || id < 0 || id >= __LOCS.length) return null; const e = __LOCS[id]; return { source: __SRCS[e[0]], start: e[1], end: e[2], line: e[3], col: e[4], endLine: e[5], endCol: e[6] }; };
const __subjLoc = (v, f) => (v !== null && typeof v === "object" && __prov.has(v)) ? __prov.get(v) : f;
const __fmtLoc = (l) => (l ? `${l.source}:${l.line}:${l.col}` : "");
const __diag = (sev, msg, p, ex) => {
  const locs = [], seen = new Set();
  const add = (id) => { const l = __loc(id); if (!l) return; const k = `${l.source}:${l.start}:${l.end}`; if (!seen.has(k)) { seen.add(k); locs.push(l); } };
  add(p); if (Array.isArray(ex)) for (const x of ex) add(x);
  const m = String(msg), h = locs.length ? __fmtLoc(locs[0]) + ": " : "";
  const t = locs.length > 1 ? " [also at " + locs.slice(1).map(__fmtLoc).join(", ") + "]" : "";
  return { severity: sev, message: m, locs, rendered: sev + ": " + h + m + t };
};
const __fail = (msg, l = -1, ex = null) => {
  const d = __diag("Error", msg, l, ex);
  if (ctx && typeof ctx.onDiagnostic === "function") ctx.onDiagnostic(d);
  const e = new Error("Telora runtime error: " + (d.locs.length ? __fmtLoc(d.locs[0]) + ": " : "") + d.message);
  e.name = "TeloraRuntimeError"; e.teloraMessage = d.message; e.loc = d.locs[0] || null; e.locs = d.locs; e.diagnostic = d;
  throw e;
};
const __warn = (msg, l = -1, ex = null) => {
  const d = __diag("Warning", msg, l, ex);
  if (ctx && typeof ctx.onDiagnostic === "function") ctx.onDiagnostic(d);
  if (ctx && typeof ctx.onWarn === "function") ctx.onWarn(d.message, d);
  return { tag: "None" };
};
const __blame = (msg, l = -1, ex = null) => { const ids = l != null && l >= 0 ? [l] : []; if (Array.isArray(ex)) for (const x of ex) if (x != null && x >= 0) ids.push(x); return { __blame: String(msg), __locs: ids }; };
const __failBlame = (b, l = -1) => __fail(b && typeof b === "object" && "__blame" in b ? b.__blame : b, l, b && b.__locs);
const __warnBlame = (b, l = -1) => __warn(b && typeof b === "object" && "__blame" in b ? b.__blame : b, l, b && b.__locs);
const __int = (n, loc = -1) => {
  if (typeof n !== "number" || !Number.isSafeInteger(n)) __fail("integer overflow or non-integer", loc);
  return n === 0 ? 0 : n;
};
const __float = (n, loc = -1) => {
  if (typeof n !== "number" || !Number.isFinite(n)) __fail("NonFiniteFloat", loc);
  return n;
};
const __idiv = (a, b, loc = -1) => {
  if (b === 0) __fail("division by zero", loc);
  return __int(Math.trunc(a / b), loc);
};
const __irem = (a, b, loc = -1) => {
  if (b === 0) __fail("division by zero", loc);
  const r = a % b;
  return r === 0 ? 0 : r;
};
const __eq = (a, b) => {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  if (a instanceof Uint8Array && b instanceof Uint8Array) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
    return true;
  }
  if (a instanceof RegExp && b instanceof RegExp) return a.source === b.source && a.flags === b.flags;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) if (!__eq(a[i], b[i])) return false;
    return true;
  }
  const ka = Object.keys(a), kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (let i = 0; i < ka.length; i++) {
    const k = ka[i];
    if (!Object.hasOwn(b, k) || !__eq(a[k], b[k])) return false;
  }
  return true;
};
const __enc = new TextEncoder();
const __cmpBytes = (a, b) => {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    if (a[i] < b[i]) return -1;
    if (a[i] > b[i]) return 1;
  }
  return a.length < b.length ? -1 : a.length > b.length ? 1 : 0;
};
const __cmpStr = (a, b) => (a === b ? 0 : __cmpBytes(__enc.encode(a), __enc.encode(b)));
const __B64_LUT = (() => {
  const t = new Int8Array(128).fill(-1);
  const a = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  for (let i = 0; i < 64; i++) t[a.charCodeAt(i)] = i;
  return t;
})();
const __b64 = (s) => {
  const n = s.length;
  let pad = 0;
  if (n > 0 && s.charCodeAt(n - 1) === 61) pad++;
  if (n > 1 && s.charCodeAt(n - 2) === 61) pad++;
  const out = new Uint8Array(((n * 3) >> 2) - pad);
  let j = 0;
  for (let i = 0; i < n; i += 4) {
    const c0 = __B64_LUT[s.charCodeAt(i)];
    const c1 = __B64_LUT[s.charCodeAt(i + 1)];
    const c2 = s.charCodeAt(i + 2) === 61 ? 0 : __B64_LUT[s.charCodeAt(i + 2)];
    const c3 = s.charCodeAt(i + 3) === 61 ? 0 : __B64_LUT[s.charCodeAt(i + 3)];
    const v = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
    if (j < out.length) out[j++] = (v >> 16) & 255;
    if (j < out.length) out[j++] = (v >> 8) & 255;
    if (j < out.length) out[j++] = v & 255;
  }
  return out;
};
const __idx = (arr, i, loc = -1) => {
  if (!Number.isSafeInteger(i) || i < 0 || i >= arr.length) __fail("index out of bounds", loc);
  return arr[i];
};
const __dictNew = (entries, loc = -1) => {
  const out = {};
  const sorted = [...entries].sort((a, b) => __cmpStr(a[0], b[0]));
  for (let i = 0; i < sorted.length; i++) {
    if (i > 0 && sorted[i][0] === sorted[i - 1][0]) __fail("duplicate dictionary key", loc);
    Object.defineProperty(out, sorted[i][0], { value: sorted[i][1], enumerable: true, configurable: true, writable: true });
  }
  return out;
};
const __dictSet = (d, k, v) => {
  const out = {};
  for (const key of Object.keys(d)) Object.defineProperty(out, key, { value: d[key], enumerable: true, configurable: true, writable: true });
  Object.defineProperty(out, k, { value: v, enumerable: true, configurable: true, writable: true });
  return __dictNew(Object.entries(out));
};
const __dictMerge = (a, b) => {
  const entries = [];
  for (const k of Object.keys(a)) if (!Object.hasOwn(b, k)) entries.push([k, a[k]]);
  for (const k of Object.keys(b)) entries.push([k, b[k]]);
  return __dictNew(entries);
};
const __dictLookup = (d, k, loc = -1) => {
  if (!Object.hasOwn(d, k)) __fail("missing dictionary key: " + k, loc);
  return d[k];
};
const __fmtRender = (parts) => parts.join("");
const __strChars = (s) => Array.from(s);
const __strLines = (s) => {
  if (s.length === 0) return [];
  const trimmed = s.endsWith("\n") ? s.slice(0, -1) : s;
  return trimmed.split(/\r?\n/);
};
const __strIndent = (s, n) => {
  if (n < 0) __fail("indentation width must be non-negative");
  const pad = " ".repeat(n);
  return s.split("\n").map((l) => (l.length ? pad + l : l)).join("\n");
};
const __strTrimMargin = (s, marker) => {
  if (!marker.length) __fail("margin marker must not be empty");
  return s.split("\n").map((l) => {
    const t = l.trimStart();
    return t.startsWith(marker) ? t.slice(marker.length) : l;
  }).join("\n");
};
const __valueToJson = (v) => {
  if (!v || typeof v !== "object") return v;
  switch (v.tag) {
    case "None": return null;
    case "True": return true;
    case "False": return false;
    case "Int": case "Float": case "String": return v.value;
    case "Bytes": return Array.from(v.value);
    case "Array": return v.value.map(__valueToJson);
    case "Object": {
      const out = {};
      for (const k of Object.keys(v.value).sort(__cmpStr)) {
        Object.defineProperty(out, k, { value: __valueToJson(v.value[k]), enumerable: true, configurable: true, writable: true });
      }
      return out;
    }
    default: __fail("invalid Value variant: " + String(v.tag));
  }
};
const __jsonToValue = (j) => {
  if (j === null || j === undefined) return { tag: "None" };
  if (j === true) return { tag: "True" };
  if (j === false) return { tag: "False" };
  if (typeof j === "number") return Number.isSafeInteger(j) ? { tag: "Int", value: j } : { tag: "Float", value: j };
  if (typeof j === "string") return { tag: "String", value: j };
  if (Array.isArray(j)) return { tag: "Array", value: j.map(__jsonToValue) };
  if (typeof j === "object") {
    const entries = Object.keys(j).map((k) => [k, __jsonToValue(j[k])]);
    return { tag: "Object", value: __dictNew(entries) };
  }
  __fail("unsupported JSON value");
};
const __sdkCall = (op, plan, args) => {
  if (!ctx || !ctx.wasmModel || typeof ctx.wasmModel.callOp !== "function") {
    __fail("ctx.wasmModel.callOp is required for staged operation " + op);
  }
  return ctx.wasmModel.callOp(op, plan, args);
};
"#;

pub const MAP_PREAMBLE: &str = r#"
const __mapCmpKey = (a, b) => {
  if (a === b) return 0;
  if (typeof a === "number" && typeof b === "number") return a < b ? -1 : a > b ? 1 : 0;
  if (typeof a === "boolean" && typeof b === "boolean") return a === b ? 0 : a ? 1 : -1;
  if (typeof a === "string" && typeof b === "string") return __cmpStr(a, b);
  if (a instanceof Uint8Array && b instanceof Uint8Array) return __cmpBytes(a, b);
  if (Array.isArray(a) && Array.isArray(b)) {
    const n = Math.min(a.length, b.length);
    for (let i = 0; i < n; i++) {
      const c = __mapCmpKey(a[i], b[i]);
      if (c !== 0) return c;
    }
    return a.length < b.length ? -1 : a.length > b.length ? 1 : 0;
  }
  if (a && b && typeof a === "object" && typeof b === "object") {
    const ka = Object.keys(a), kb = Object.keys(b);
    const n = Math.min(ka.length, kb.length);
    for (let i = 0; i < n; i++) {
      const c = __mapCmpKey(a[ka[i]], b[kb[i]]);
      if (c !== 0) return c;
    }
    return ka.length < kb.length ? -1 : ka.length > kb.length ? 1 : 0;
  }
  return __eq(a, b) ? 0 : -1;
};
const __mapBSearch = (m, k) => {
  let lo = 0, hi = m.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const c = __mapCmpKey(m[mid][0], k);
    if (c < 0) lo = mid + 1;
    else if (c > 0) hi = mid;
    else return mid;
  }
  return ~lo;
};
const __mapGet = (m, k) => {
  const i = __mapBSearch(m, k);
  return i >= 0 ? { tag: "Some", value: m[i][1] } : { tag: "None" };
};
const __mapLookup = (m, k, loc = -1) => {
  const i = __mapBSearch(m, k);
  if (i < 0) __fail("missing map key", loc);
  return m[i][1];
};
const __mapInsert = (m, k, v) => {
  const i = __mapBSearch(m, k);
  if (i >= 0) {
    const out = m.slice();
    out[i] = [m[i][0], v];
    return out;
  }
  const pos = ~i;
  const out = m.slice();
  out.splice(pos, 0, [k, v]);
  return out;
};
const __mapMerge = (a, b) => {
  const out = [];
  let ia = 0, ib = 0;
  while (ia < a.length && ib < b.length) {
    const c = __mapCmpKey(a[ia][0], b[ib][0]);
    if (c < 0) { out.push(a[ia]); ia++; }
    else if (c > 0) { out.push(b[ib]); ib++; }
    else { out.push(b[ib]); ia++; ib++; }
  }
  while (ia < a.length) out.push(a[ia++]);
  while (ib < b.length) out.push(b[ib++]);
  return out;
};
const __mapFromPairs = (pairs) => {
  if (pairs.length === 0) return [];
  const tmp = pairs.map((p, i) => [p[0], p[1], i]);
  tmp.sort((a, b) => {
    const c = __mapCmpKey(a[0], b[0]);
    return c !== 0 ? c : a[2] - b[2];
  });
  const out = [];
  for (let i = 0; i < tmp.length; i++) {
    const k = tmp[i][0], v = tmp[i][1];
    if (out.length > 0 && __mapCmpKey(out[out.length - 1][0], k) === 0) {
      out[out.length - 1] = [out[out.length - 1][0], v];
    } else {
      out.push([k, v]);
    }
  }
  return out;
};
const __mapRemove = (m, k) => {
  const i = __mapBSearch(m, k);
  if (i < 0) return m;
  const out = m.slice();
  out.splice(i, 1);
  return out;
};
"#;

pub const REGEX_PREAMBLE: &str = r#"
const __compileRegex = (pat) => {
  let out = "";
  let inClass = false;
  const names = [];
  for (let i = 0; i < pat.length; i++) {
    const ch = pat[i];
    if (ch === "\\" && i + 1 < pat.length) {
      out += ch + pat[i + 1];
      i++;
      continue;
    }
    if (ch === "[") {
      inClass = true;
      out += ch;
      continue;
    }
    if (ch === "]") {
      inClass = false;
      out += ch;
      continue;
    }
    if (!inClass && ch === "(" && pat[i + 1] === "?") {
      if (pat[i + 2] === "P" && pat[i + 3] === "<") {
        const end = pat.indexOf(">", i + 4);
        if (end !== -1) {
          const name = pat.slice(i + 4, end);
          names.push(name);
          out += "(?<" + name + ">";
          i = end;
          continue;
        }
      } else if (pat[i + 2] === "<" && pat[i + 3] !== "=" && pat[i + 3] !== "!") {
        const end = pat.indexOf(">", i + 3);
        if (end !== -1) {
          const name = pat.slice(i + 3, end);
          names.push(name);
          out += "(?<" + name + ">";
          i = end;
          continue;
        }
      }
    }
    out += ch;
  }
  try {
    const re = new RegExp(out);
    re.__captureNames = names;
    return re;
  } catch (_e) {
    __fail(_e && _e.message || _e);
  }
};
"#;

pub const PARSE_PREAMBLE: &str = r#"
let __parseDepth = 0;
const __regexCheckFields = (re, expected) => {
  const actual = new Set(re && re.__captureNames ? re.__captureNames : []);
  if (actual.size !== expected.length || !expected.every((name) => actual.has(name))) {
    __fail("captures must match struct fields");
  }
};
const __parseInt = (s) => {
  if (!/^[+-]?[0-9]+$/.test(s)) return { ok: false, error: "input is not a valid Int" };
  const n = Number(s);
  if (!Number.isSafeInteger(n)) return { ok: false, error: "input is not a valid Int" };
  return { ok: true, value: n === 0 ? 0 : n };
};
const __parseFloat = (s) => {
  if (!/^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$/.test(s)) {
    return { ok: false, error: "input is not a finite Float" };
  }
  const n = Number(s);
  if (!Number.isFinite(n)) return { ok: false, error: "input is not a finite Float" };
  return { ok: true, value: n };
};
"#;

pub const PATH_PREAMBLE: &str = r#"
const __pathNormalize = (input) => {
  const abs = input.startsWith("/");
  const parts = [];
  for (const seg of input.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (parts.length > 0 && parts[parts.length - 1] !== "..") {
        parts.pop();
        continue;
      }
      if (abs) continue;
    }
    parts.push(seg);
  }
  return (abs ? "/" : "") + parts.join("/") || ".";
};
const __pathJoin = (parts) => {
  let start = 0;
  for (let i = 0; i < parts.length; i++) {
    if (parts[i].startsWith("/")) start = i;
  }
  let joined = "";
  let empty = true;
  let slash = false;
  for (let i = start; i < parts.length; i++) {
    const p = parts[i];
    if (!empty && !slash) { joined += "/"; slash = true; }
    joined += p;
    if (p.length > 0) { empty = false; slash = p.endsWith("/"); }
  }
  return __pathNormalize(joined);
};
const __pathParent = (input) => {
  const norm = __pathNormalize(input);
  if (norm === "." || norm === "/") return { tag: "None" };
  const idx = norm.lastIndexOf("/");
  if (idx === 0) return { tag: "Some", value: "/" };
  if (idx > 0) return { tag: "Some", value: norm.slice(0, idx) };
  return { tag: "Some", value: "." };
};
const __pathFileName = (input) => {
  const norm = __pathNormalize(input);
  if (norm === "." || norm === "/" || norm === "..") return { tag: "None" };
  const idx = norm.lastIndexOf("/");
  return { tag: "Some", value: idx >= 0 ? norm.slice(idx + 1) : norm };
};
"#;

pub const URI_PREAMBLE: &str = r#"
const __utf8Dec = new TextDecoder("utf-8", { fatal: true });
const __uriEncode = (input) => {
  const HEX = "0123456789ABCDEF";
  const bytes = __enc.encode(input);
  let out = "";
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    const ok = (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A) || (b >= 0x30 && b <= 0x39)
      || b === 0x2D || b === 0x2E || b === 0x5F || b === 0x7E;
    if (ok) out += String.fromCharCode(b);
    else out += "%" + HEX[b >> 4] + HEX[b & 15];
  }
  return out;
};
const __hexDigit = (b) => {
  if (b >= 0x30 && b <= 0x39) return b - 0x30;
  if (b >= 0x41 && b <= 0x46) return b - 0x37;
  if (b >= 0x61 && b <= 0x66) return b - 0x57;
  return -1;
};
const __uriDecode = (input) => {
  const bytes = __enc.encode(input);
  const out = [];
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if (b === 0x25) {
      if (i + 2 >= bytes.length) return { tag: "None" };
      const hi = __hexDigit(bytes[i + 1]);
      const lo = __hexDigit(bytes[i + 2]);
      if (hi < 0 || lo < 0) return { tag: "None" };
      out.push((hi << 4) | lo);
      i += 2;
    } else {
      out.push(b);
    }
  }
  try {
    return { tag: "Some", value: __utf8Dec.decode(Uint8Array.from(out)) };
  } catch (_e) {
    return { tag: "None" };
  }
};
"#;

pub const HASH_PREAMBLE: &str = r#"
const __SHA256_K = new Uint32Array([
  0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
  0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
  0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
  0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
  0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
  0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
  0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
  0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2,
]);
const __sha256Bytes = (input) => {
  const len = input.length;
  const paddedLen = Math.ceil((len + 9) / 64) * 64;
  const buf = new Uint8Array(paddedLen);
  buf.set(input);
  buf[len] = 0x80;
  const dv = new DataView(buf.buffer);
  const bitLen = BigInt(len) * 8n;
  dv.setBigUint64(paddedLen - 8, bitLen, false);
  let h0=0x6a09e667, h1=0xbb67ae85, h2=0x3c6ef372, h3=0xa54ff53a;
  let h4=0x510e527f, h5=0x9b05688c, h6=0x1f83d9ab, h7=0x5be0cd19;
  const w = new Uint32Array(64);
  const ror = (x, n) => (x >>> n) | (x << (32 - n));
  for (let off = 0; off < paddedLen; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = ror(w[i - 15], 7) ^ ror(w[i - 15], 18) ^ (w[i - 15] >>> 3);
      const s1 = ror(w[i - 2], 17) ^ ror(w[i - 2], 19) ^ (w[i - 2] >>> 10);
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a=h0, b=h1, c=h2, d=h3, e=h4, f=h5, g=h6, h=h7;
    for (let i = 0; i < 64; i++) {
      const S1 = ror(e, 6) ^ ror(e, 11) ^ ror(e, 25);
      const ch = (e & f) ^ (~e & g);
      const t1 = (h + S1 + ch + __SHA256_K[i] + w[i]) >>> 0;
      const S0 = ror(a, 2) ^ ror(a, 13) ^ ror(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) >>> 0;
      h = g; g = f; f = e; e = (d + t1) >>> 0;
      d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    h0=(h0+a)>>>0; h1=(h1+b)>>>0; h2=(h2+c)>>>0; h3=(h3+d)>>>0;
    h4=(h4+e)>>>0; h5=(h5+f)>>>0; h6=(h6+g)>>>0; h7=(h7+h)>>>0;
  }
  const out = new Uint8Array(32);
  const odv = new DataView(out.buffer);
  odv.setUint32(0, h0, false); odv.setUint32(4, h1, false);
  odv.setUint32(8, h2, false); odv.setUint32(12, h3, false);
  odv.setUint32(16, h4, false); odv.setUint32(20, h5, false);
  odv.setUint32(24, h6, false); odv.setUint32(28, h7, false);
  return out;
};
const __sha256Hex = (s) => {
  const bytes = __sha256Bytes(__enc.encode(s));
  let out = "";
  for (let i = 0; i < bytes.length; i++) out += bytes[i].toString(16).padStart(2, "0");
  return out;
};
const __hashNew = () => ({ __hash: Uint8Array.from([116,101,108,111,114,97,46,104,97,115,104,0,1]) });
const __hashConcat = (a, b) => {
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
};
const __hashAppendTagged = (st, tag, data) => {
  const hdr = new Uint8Array(9);
  hdr[0] = tag;
  new DataView(hdr.buffer).setBigUint64(1, BigInt(data.length), false);
  return { __hash: __hashConcat(__hashConcat(st.__hash, hdr), data) };
};
const __hashUpdateBytes = (st, bytes) => __hashAppendTagged(st, 1, bytes);
const __hashUpdateString = (st, s) => __hashAppendTagged(st, 2, __enc.encode(s));
const __hashUpdateInt = (st, n) => {
  const chunk = new Uint8Array(9);
  chunk[0] = 3;
  new DataView(chunk.buffer).setBigInt64(1, BigInt(__int(n)), false);
  return { __hash: __hashConcat(st.__hash, chunk) };
};
const __hashFinish = (st) => __sha256Bytes(st.__hash);
"#;

pub const LEXER_PREAMBLE: &str = r#"
const __decFatal = new TextDecoder("utf-8", { fatal: true });
const __strByteLen = (s) => __enc.encode(s).length;
const __strByteAt = (s, i) => {
  const b = __enc.encode(s);
  if (!Number.isSafeInteger(i) || i < 0 || i >= b.length) return -1;
  return b[i];
};
const __strSliceBytes = (s, start, end) => {
  const b = __enc.encode(s);
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || start > end || end > b.length) {
    return { tag: "None" };
  }
  if (start < b.length && (b[start] & 0xC0) === 0x80) return { tag: "None" };
  if (end < b.length && (b[end] & 0xC0) === 0x80) return { tag: "None" };
  try {
    return { tag: "Some", value: __decFatal.decode(b.subarray(start, end)) };
  } catch (_e) {
    return { tag: "None" };
  }
};
const __lexByteToAscii = (b) => {
  const c = b < 0 ? 0 : b > 127 ? 127 : b | 0;
  return String.fromCharCode(c);
};
const __lexPackDfaTable = (modeStarts, byteClass, numClasses, numStates, trans, accept, ruleActions) => {
  const modeCount = modeStarts.length;
  const ruleCount = (ruleActions.length / 6) | 0;
  const offModeStarts = 296;
  const offTrans = offModeStarts + 4 * modeCount;
  const useDedup = numStates <= 65535;
  let flags = 0;
  let rowMap = null;
  let uniqStates = null;
  let offAccept = 0;
  if (useDedup) {
    rowMap = new Uint16Array(numStates);
    uniqStates = [];
    const seen = new Map();
    for (let st = 0; st < numStates; st++) {
      const base = st * numClasses;
      let key = "";
      for (let cl = 0; cl < numClasses; cl++) {
        key += (cl > 0 ? "," : "") + (trans[base + cl] >>> 0);
      }
      let rid = seen.get(key);
      if (rid === undefined) {
        rid = uniqStates.length;
        seen.set(key, rid);
        uniqStates.push(st);
      }
      rowMap[st] = rid;
    }
    flags = 1 | (uniqStates.length << 8);
    offAccept = offTrans + 2 * numStates + 2 * uniqStates.length * numClasses;
  } else {
    offAccept = offTrans + 4 * numStates * numClasses;
  }
  const offRuleActions = offAccept + 2 * numStates;
  const totalLen = offRuleActions + 8 * ruleCount;
  const out = new Uint8Array(totalLen);
  const dv = new DataView(out.buffer);
  out[0] = 0x54; out[1] = 0x4C; out[2] = 0x58; out[3] = 0x32; // "TLX2"
  dv.setUint32(4, modeCount, true);
  dv.setUint32(8, numClasses, true);
  dv.setUint32(12, numStates, true);
  dv.setUint32(16, ruleCount, true);
  dv.setUint32(20, offModeStarts, true);
  dv.setUint32(24, offTrans, true);
  dv.setUint32(28, offAccept, true);
  dv.setUint32(32, offRuleActions, true);
  dv.setUint32(36, flags >>> 0, true);
  for (let i = 0; i < byteClass.length; i++) out[40 + i] = byteClass[i] & 0xFF;
  for (let i = 0; i < modeCount; i++) dv.setUint32(offModeStarts + i * 4, modeStarts[i] >>> 0, true);
  if (useDedup) {
    for (let st = 0; st < numStates; st++) dv.setUint16(offTrans + st * 2, rowMap[st], true);
    const offRows = offTrans + 2 * numStates;
    for (let rid = 0; rid < uniqStates.length; rid++) {
      const srcBase = uniqStates[rid] * numClasses;
      const dstBase = offRows + rid * numClasses * 2;
      for (let cl = 0; cl < numClasses; cl++) {
        dv.setUint16(dstBase + cl * 2, trans[srcBase + cl] & 0xFFFF, true);
      }
    }
  } else {
    for (let i = 0; i < trans.length; i++) dv.setUint32(offTrans + i * 4, trans[i] >>> 0, true);
  }
  for (let i = 0; i < accept.length; i++) dv.setUint16(offAccept + i * 2, accept[i] & 0xFFFF, true);
  for (let r = 0; r < ruleCount; r++) {
    const si = r * 6;
    const di = offRuleActions + r * 8;
    dv.setUint16(di, ruleActions[si] & 0xFFFF, true);
    dv.setUint16(di + 2, ruleActions[si + 1] & 0xFFFF, true);
    out[di + 4] = ruleActions[si + 2] & 0xFF;
    out[di + 5] = ruleActions[si + 3] & 0xFF;
    out[di + 6] = ruleActions[si + 4] & 0xFF;
    out[di + 7] = ruleActions[si + 5] & 0xFF;
  }
  return out;
};
const __lexStepBytes = (table, dv, bytes, pos, mode) => {
  const modeCount = dv.getUint32(4, true);
  const numClasses = dv.getUint32(8, true);
  const numStates = dv.getUint32(12, true);
  const offModeStarts = dv.getUint32(20, true);
  const offTrans = dv.getUint32(24, true);
  const offAccept = dv.getUint32(28, true);
  const rowDedup = (dv.getUint32(36, true) & 1) !== 0;
  const offRows = offTrans + numStates * 2;
  if (pos < 0 || pos >= bytes.length || mode < 0 || mode >= modeCount) return [0, pos];
  let state = dv.getUint32(offModeStarts + mode * 4, true);
  let i = pos;
  let lastRule = 0;
  let lastEnd = pos;
  while (i < bytes.length) {
    const cls = table[40 + bytes[i]];
    if (rowDedup) {
      const row = dv.getUint16(offTrans + state * 2, true);
      state = dv.getUint16(offRows + (row * numClasses + cls) * 2, true);
    } else {
      state = dv.getUint32(offTrans + (state * numClasses + cls) * 4, true);
    }
    if (state === 0) break;
    i++;
    const acc = dv.getUint16(offAccept + state * 2, true);
    if (acc !== 0) {
      lastRule = acc;
      lastEnd = i;
    }
  }
  return [lastRule, lastEnd];
};
const __lexDfaStep = (table, src, pos, mode) => {
  const dv = new DataView(table.buffer, table.byteOffset, table.byteLength);
  const bytes = __enc.encode(src);
  return __lexStepBytes(table, dv, bytes, pos, mode);
};
const __lexDfaLexAll = (table, src, initMode, errKind) => {
  const dv = new DataView(table.buffer, table.byteOffset, table.byteLength);
  const offRuleActions = dv.getUint32(32, true);
  const bytes = __enc.encode(src);
  const tokens = [];
  const dynTexts = [];
  const stack = [];
  let curMode = initMode;
  let curParam = 0;
  let spanStart = -1;
  let pos = 0;
  const emitTok = (kind, isDyn, start, end) => {
    tokens.push([kind, end - start]);
    if (isDyn) dynTexts.push(__decFatal.decode(bytes.subarray(start, end)));
  };
  while (pos < bytes.length) {
    const [ruleId, nextPos] = __lexStepBytes(table, dv, bytes, pos, curMode);
    if (ruleId > 0 && nextPos > pos) {
      const base = offRuleActions + (ruleId - 1) * 8;
      const kind = dv.getUint16(base, true);
      const altKind = dv.getUint16(base + 2, true);
      const flags = table[base + 4];
      const op = table[base + 5];
      const argMode = table[base + 6];
      const argParam = table[base + 7];
      if (op <= 4) {
        if (op === 1) { curMode = argMode; curParam = 0; }
        else if (op === 2) { if (stack.length < 256) stack.push([curMode, curParam]); curMode = argMode; curParam = 0; }
        else if (op === 3) { if (stack.length > 0) { const f = stack.pop(); curMode = f[0]; curParam = f[1]; } }
        else if (op === 4) { curParam = (curParam + 1) >>> 0; }
        if ((flags & 8) !== 0) {
          if (spanStart < 0) spanStart = pos;
        } else {
          const s = spanStart >= 0 ? spanStart : pos;
          spanStart = -1;
          if ((flags & 4) === 0) emitTok(kind, (flags & 1) !== 0, s, nextPos);
        }
        pos = nextPos;
      } else if (op === 5) {
        if (curParam > 0) {
          curParam--;
          if ((flags & 8) !== 0) {
            if (spanStart < 0) spanStart = pos;
          } else {
            const s = spanStart >= 0 ? spanStart : pos;
            spanStart = -1;
            if ((flags & 4) === 0) emitTok(altKind, (flags & 2) !== 0, s, nextPos);
          }
        } else {
          if (stack.length > 0) { const f = stack.pop(); curMode = f[0]; curParam = f[1]; }
          const s = spanStart >= 0 ? spanStart : pos;
          spanStart = -1;
          if ((flags & 4) === 0) emitTok(kind, (flags & 1) !== 0, s, nextPos);
        }
        pos = nextPos;
      } else if (op === 6) {
        if (spanStart >= 0 && spanStart < pos) {
          emitTok(altKind, (flags & 2) !== 0, spanStart, pos);
          spanStart = -1;
        }
        const cap = Math.max(0, (nextPos - pos) - argParam);
        if (stack.length < 256) stack.push([curMode, curParam]);
        curMode = argMode;
        curParam = cap >>> 0;
        if ((flags & 8) !== 0) spanStart = pos;
        else if ((flags & 4) === 0) emitTok(kind, (flags & 1) !== 0, pos, nextPos);
        pos = nextPos;
      } else if (op === 7) {
        const cand = Math.max(0, (nextPos - pos) - argParam);
        if (cand >= curParam) {
          if (spanStart >= 0 && spanStart < pos) {
            emitTok(altKind, (flags & 2) !== 0, spanStart, pos);
            spanStart = -1;
          }
          const emitEnd = Math.min(nextPos, pos + argParam + curParam);
          if (stack.length > 0) { const f = stack.pop(); curMode = f[0]; curParam = f[1]; }
          if ((flags & 4) === 0) emitTok(kind, (flags & 1) !== 0, pos, emitEnd);
          pos = emitEnd;
        } else {
          if (spanStart < 0) spanStart = pos;
          pos = nextPos;
        }
      } else if (op === 8) {
        if (stack.length > 0) {
          const f = stack.pop();
          curMode = f[0];
          curParam = f[1];
          if (spanStart >= 0 && spanStart < pos) {
            emitTok(altKind, (flags & 2) !== 0, spanStart, pos);
            spanStart = -1;
          }
        } else {
          const s = spanStart >= 0 ? spanStart : pos;
          spanStart = -1;
          if ((flags & 4) === 0) emitTok(kind, (flags & 1) !== 0, s, nextPos);
          pos = nextPos;
        }
      } else {
        pos = nextPos;
      }
    } else {
      if (spanStart >= 0 && spanStart < pos) {
        emitTok(errKind, true, spanStart, pos);
        spanStart = -1;
      }
      const b = bytes[pos];
      const rawStep = b < 0x80 ? 1 : b < 0xE0 ? 2 : b < 0xF0 ? 3 : 4;
      const step = Math.min(rawStep, bytes.length - pos);
      emitTok(errKind, true, pos, pos + step);
      pos += step;
    }
  }
  if (spanStart >= 0 && spanStart < bytes.length) {
    emitTok(errKind, true, spanStart, bytes.length);
  }
  return [tokens, dynTexts];
};
"#;

pub const PARSER_PREAMBLE: &str = r#"
const __parPackTable = (rootRule, errRule, triviaFlags, ruleRoots, nodesFlat, pool) => {
  const tokCount = triviaFlags.length;
  const ruleCount = ruleRoots.length;
  const nodeCount = (nodesFlat.length / 5) | 0;
  const poolLen = pool.length;
  const offTrivia = 44;
  const offRuleRoots = offTrivia + tokCount;
  const offNodes = offRuleRoots + 4 * ruleCount;
  const offPool = offNodes + 12 * nodeCount;
  const totalLen = offPool + 4 * poolLen;
  const out = new Uint8Array(totalLen);
  const dv = new DataView(out.buffer);
  out[0] = 0x54; out[1] = 0x50; out[2] = 0x58; out[3] = 0x31; // "TPX1"
  dv.setUint32(4, rootRule >>> 0, true);
  dv.setUint32(8, errRule >>> 0, true);
  dv.setUint32(12, ruleCount >>> 0, true);
  dv.setUint32(16, tokCount >>> 0, true);
  dv.setUint32(20, nodeCount >>> 0, true);
  dv.setUint32(24, poolLen >>> 0, true);
  dv.setUint32(28, offTrivia >>> 0, true);
  dv.setUint32(32, offRuleRoots >>> 0, true);
  dv.setUint32(36, offNodes >>> 0, true);
  dv.setUint32(40, offPool >>> 0, true);
  for (let i = 0; i < tokCount; i++) out[offTrivia + i] = triviaFlags[i] & 0xFF;
  for (let i = 0; i < ruleCount; i++) dv.setUint32(offRuleRoots + i * 4, ruleRoots[i] >>> 0, true);
  for (let i = 0; i < nodeCount; i++) {
    const si = i * 5;
    const di = offNodes + i * 12;
    out[di] = nodesFlat[si] & 0xFF;
    out[di + 1] = nodesFlat[si + 1] & 0xFF;
    dv.setUint16(di + 2, nodesFlat[si + 2] & 0xFFFF, true);
    dv.setUint32(di + 4, nodesFlat[si + 3] >>> 0, true);
    dv.setUint32(di + 8, nodesFlat[si + 4] >>> 0, true);
  }
  for (let i = 0; i < poolLen; i++) dv.setUint32(offPool + i * 4, pool[i] >>> 0, true);
  return out;
};
const __parRunVm = (lt, pt, src, initMode, errKind) => {
  const ldv = new DataView(lt.buffer, lt.byteOffset, lt.byteLength);
  const pdv = new DataView(pt.buffer, pt.byteOffset, pt.byteLength);
  const offRuleActions = ldv.getUint32(32, true);
  const rootRule = pdv.getUint32(4, true);
  const errRule = pdv.getUint32(8, true);
  const tokCount = pdv.getUint32(16, true);
  const offTrivia = pdv.getUint32(28, true);
  const offRuleRoots = pdv.getUint32(32, true);
  const offNodes = pdv.getUint32(36, true);
  const offPool = pdv.getUint32(40, true);
  const bytes = __enc.encode(src);
  const isTrivia = (k) => k >= 0 && k < tokCount && pt[offTrivia + k] !== 0;
  const ruleRoot = (r) => pdv.getUint32(offRuleRoots + r * 4, true);
  const poolAt = (i) => pdv.getUint32(offPool + i * 4, true);
  const nodeAt = (nid) => {
    const b = offNodes + nid * 12;
    return [pt[b], pt[b + 1], pdv.getUint16(b + 2, true), pdv.getUint32(b + 4, true), pdv.getUint32(b + 8, true)];
  };

  // Pull lexer (TLX2) with exact rewind for WithMode
  const tokens = [];
  const tokDyns = [];
  const dynTexts = [];
  const snaps = [];
  let bytePos = 0, curMode = initMode, curParam = 0, spanStart = -1;
  const lexStack = [];
  const emitTok = (kind, isDyn, start, end, snap) => {
    snaps.push(snap);
    tokens.push([kind, end - start]);
    if (isDyn) {
      tokDyns.push(dynTexts.length);
      dynTexts.push(__decFatal.decode(bytes.subarray(start, end)));
    } else {
      tokDyns.push(-1);
    }
  };
  const lexOne = (ovMode) => {
    while (bytePos < bytes.length) {
      const pos = bytePos;
      const wantMode = ovMode >= 0 ? ovMode : curMode;
      const snap = [pos, dynTexts.length, wantMode, curMode, curParam, lexStack.length, spanStart];
      const [ruleId, nextPos] = __lexStepBytes(lt, ldv, bytes, pos, wantMode);
      if (ruleId > 0 && nextPos > pos) {
        const base = offRuleActions + (ruleId - 1) * 8;
        const kind = ldv.getUint16(base, true);
        const altKind = ldv.getUint16(base + 2, true);
        const flags = lt[base + 4];
        const op = lt[base + 5];
        const argMode = lt[base + 6];
        const argParam = lt[base + 7];
        if (op <= 4) {
          if (op === 1) { curMode = argMode; curParam = 0; }
          else if (op === 2) { if (lexStack.length < 256) lexStack.push([curMode, curParam]); curMode = argMode; curParam = 0; }
          else if (op === 3) { if (lexStack.length > 0) { const f = lexStack.pop(); curMode = f[0]; curParam = f[1]; } }
          else if (op === 4) { curParam = (curParam + 1) >>> 0; }
          bytePos = nextPos;
          if ((flags & 8) !== 0) {
            if (spanStart < 0) spanStart = pos;
          } else {
            const s = spanStart >= 0 ? spanStart : pos;
            spanStart = -1;
            if ((flags & 4) === 0) { emitTok(kind, (flags & 1) !== 0, s, nextPos, snap); return true; }
          }
        } else if (op === 5) {
          bytePos = nextPos;
          if (curParam > 0) {
            curParam--;
            if ((flags & 8) !== 0) {
              if (spanStart < 0) spanStart = pos;
            } else {
              const s = spanStart >= 0 ? spanStart : pos;
              spanStart = -1;
              if ((flags & 4) === 0) { emitTok(altKind, (flags & 2) !== 0, s, nextPos, snap); return true; }
            }
          } else {
            if (lexStack.length > 0) { const f = lexStack.pop(); curMode = f[0]; curParam = f[1]; }
            const s = spanStart >= 0 ? spanStart : pos;
            spanStart = -1;
            if ((flags & 4) === 0) { emitTok(kind, (flags & 1) !== 0, s, nextPos, snap); return true; }
          }
        } else if (op === 6) {
          let flushed = false;
          if (spanStart >= 0 && spanStart < pos) {
            emitTok(altKind, (flags & 2) !== 0, spanStart, pos, snap);
            spanStart = -1;
            flushed = true;
          }
          const cap = Math.max(0, (nextPos - pos) - argParam);
          if (lexStack.length < 256) lexStack.push([curMode, curParam]);
          curMode = argMode;
          curParam = cap >>> 0;
          bytePos = nextPos;
          if ((flags & 8) !== 0) spanStart = pos;
          else if ((flags & 4) === 0) {
            const snap2 = [snap[0], dynTexts.length, snap[2], snap[3], snap[4], snap[5], snap[6]];
            emitTok(kind, (flags & 1) !== 0, pos, nextPos, snap2);
            return true;
          }
          if (flushed) return true;
        } else if (op === 7) {
          const cand = Math.max(0, (nextPos - pos) - argParam);
          if (cand >= curParam) {
            let flushed = false;
            if (spanStart >= 0 && spanStart < pos) {
              emitTok(altKind, (flags & 2) !== 0, spanStart, pos, snap);
              spanStart = -1;
              flushed = true;
            }
            const emitEnd = Math.min(nextPos, pos + argParam + curParam);
            if (lexStack.length > 0) { const f = lexStack.pop(); curMode = f[0]; curParam = f[1]; }
            bytePos = emitEnd;
            if ((flags & 4) === 0) {
              const snap2 = [snap[0], dynTexts.length, snap[2], snap[3], snap[4], snap[5], snap[6]];
              emitTok(kind, (flags & 1) !== 0, pos, emitEnd, snap2);
              return true;
            }
            if (flushed) return true;
          } else {
            if (spanStart < 0) spanStart = pos;
            bytePos = nextPos;
          }
        } else if (op === 8) {
          if (lexStack.length > 0) {
            const f = lexStack.pop();
            curMode = f[0];
            curParam = f[1];
            if (spanStart >= 0 && spanStart < pos) {
              emitTok(altKind, (flags & 2) !== 0, spanStart, pos, snap);
              spanStart = -1;
              return true;
            }
          } else {
            const s = spanStart >= 0 ? spanStart : pos;
            spanStart = -1;
            bytePos = nextPos;
            if ((flags & 4) === 0) {
              emitTok(kind, (flags & 1) !== 0, s, nextPos, snap);
              return true;
            }
          }
        } else {
          bytePos = nextPos;
        }
      } else {
        if (spanStart >= 0 && spanStart < pos) {
          emitTok(errKind, true, spanStart, pos, snap);
          spanStart = -1;
          return true;
        }
        const b = bytes[pos];
        const rawStep = b < 0x80 ? 1 : b < 0xE0 ? 2 : b < 0xF0 ? 3 : 4;
        const step = Math.min(rawStep, bytes.length - pos);
        bytePos = pos + step;
        emitTok(errKind, true, pos, pos + step, snap);
        return true;
      }
    }
    if (spanStart >= 0 && spanStart < bytes.length) {
      const ss = spanStart;
      spanStart = -1;
      emitTok(errKind, true, ss, bytes.length, [ss, dynTexts.length, curMode, curMode, curParam, lexStack.length, -1]);
      return true;
    }
    return false;
  };
  const ensure = (idx, ovMode) => {
    if (idx < tokens.length) {
      const sn = snaps[idx];
      const want = ovMode >= 0 ? ovMode : sn[3];
      if (sn[2] === want) return true;
      tokens.length = idx;
      tokDyns.length = idx;
      snaps.length = idx;
      dynTexts.length = sn[1];
      bytePos = sn[0];
      curMode = sn[3];
      curParam = sn[4];
      lexStack.length = sn[5];
      spanStart = sn[6];
    }
    while (tokens.length <= idx) {
      if (!lexOne(ovMode)) return false;
    }
    return true;
  };

  // EventBuilder & explicit-stack VM
  const rawEvents = [];
  const errors = [];
  const frames = [];
  const cps = [];
  let tokPos = 0, ovMode = -1, resOk = false, resComm = false;
  let peekTokPos = -1, peekOvMode = -2, peekKind = -1, peekNtIdx = 0;

  const peekNT = () => {
    if (tokPos === peekTokPos && ovMode === peekOvMode) return [peekNtIdx, peekKind];
    let idx = tokPos;
    let found = -1;
    while (ensure(idx, ovMode)) {
      const k = tokens[idx][0];
      if (isTrivia(k)) idx++;
      else { found = k; break; }
    }
    peekTokPos = tokPos;
    peekOvMode = ovMode;
    peekKind = found;
    peekNtIdx = idx;
    return [idx, found];
  };
  const consumePeeked = () => {
    while (tokPos <= peekNtIdx) {
      rawEvents.push([2, tokPos, -1]);
      tokPos++;
    }
    peekTokPos = -1;
  };
  const flushTrivia = () => {
    while (ensure(tokPos, ovMode)) {
      if (isTrivia(tokens[tokPos][0])) {
        rawEvents.push([2, tokPos, -1]);
        tokPos++;
      } else break;
    }
    peekTokPos = -1;
  };
  const tryConsume = (exp) => {
    const [, pk] = peekNT();
    if (pk === exp) {
      consumePeeked();
      return true;
    }
    return false;
  };
  const startAt = (cp, rid) => {
    const e = rawEvents[cp];
    if (e[0] === 3) {
      rawEvents[cp] = [0, rid, -1];
      return cp;
    }
    const pIdx = rawEvents.length;
    rawEvents.push([0, rid, -1]);
    e[2] = pIdx;
    return pIdx;
  };
  const prattContinue = (nid, minBp, cpIdx, startPostIdx) => {
    const nd = nodeAt(nid);
    const hasLut = (nd[1] & 1) !== 0;
    const desc = nd[4];
    const infOff = poolAt(desc + 2), infLen = poolAt(desc + 3);
    const postOff = poolAt(desc + 4), postLen = poolAt(desc + 5);
    const [, pk] = peekNT();
    if (postLen > 0) {
      let s = startPostIdx, e = postLen;
      if (hasLut) {
        if (pk < 0 || pk >= tokCount) {
          if ((nd[1] & 2) === 0) { s = postLen; e = postLen; }
        } else {
          const pv = poolAt(poolAt(desc + 8) + pk);
          if (pv === 0) { s = postLen; e = postLen; }
          else if ((pv & 0x80000000) === 0) {
            const pi = pv - 1;
            if (pi >= startPostIdx) { s = pi; e = pi + 1; } else { s = postLen; e = postLen; }
          } else {
            const fp = pv & 0x7FFFFFFF;
            s = startPostIdx > fp ? startPostIdx : fp;
          }
        }
      }
      for (let pi = s; pi < e; pi++) {
        const base = postOff + pi * 3;
        const bp = poolAt(base);
        if (bp >= minBp) {
          const pfCpIdx = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, tokPos]);
          frames.push([10, nid, minBp, pi, poolAt(base + 2), pfCpIdx, cpIdx]);
          frames.push([0, poolAt(base + 1)]);
          return;
        }
      }
    }
    if (pk >= 0 && infLen > 0) {
      if (hasLut && pk < tokCount) {
        const iv = poolAt(poolAt(desc + 7) + pk);
        if (iv !== 0 && (iv & 0x80000000) === 0) {
          const base = infOff + (iv - 1) * 4;
          const bp = poolAt(base);
          if (bp >= minBp) {
            consumePeeked();
            const nextBp = poolAt(base + 1) !== 0 ? bp : bp + 1;
            frames.push([11, nid, minBp, poolAt(base + 3), cpIdx]);
            frames.push([0, nid | (nextBp << 20)]);
            return;
          }
        } else if ((iv & 0x80000000) !== 0) {
          for (let ii = 0; ii < infLen; ii++) {
            const base = infOff + ii * 4;
            const bp = poolAt(base);
            if (bp >= minBp && poolAt(base + 2) === pk) {
              consumePeeked();
              const nextBp = poolAt(base + 1) !== 0 ? bp : bp + 1;
              frames.push([11, nid, minBp, poolAt(base + 3), cpIdx]);
              frames.push([0, nid | (nextBp << 20)]);
              return;
            }
          }
        }
      } else {
        for (let ii = 0; ii < infLen; ii++) {
          const base = infOff + ii * 4;
          const bp = poolAt(base);
          if (bp >= minBp && poolAt(base + 2) === pk) {
            consumePeeked();
            const nextBp = poolAt(base + 1) !== 0 ? bp : bp + 1;
            frames.push([11, nid, minBp, poolAt(base + 3), cpIdx]);
            frames.push([0, nid | (nextBp << 20)]);
            return;
          }
        }
      }
    }
    const cp = cps[cpIdx];
    cps.length = cpIdx;
    resOk = true;
    resComm = cp[3];
  };

  // Start root
  const rCpIdx = cps.length;
  cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
  rawEvents.push([0, rootRule, -1]);
  frames.push([1, rCpIdx]);
  frames.push([0, ruleRoot(rootRule)]);

  while (frames.length > 0) {
    const fr = frames.pop();
    const tag = fr[0];
    if (tag === 0) {
      const enc = fr[1];
      const minBp = enc >>> 20;
      const nid = enc & 0xFFFFF;
      const nd = nodeAt(nid);
      const op = nd[0];
      if (op === 0) {
        resOk = tryConsume(nd[2]);
        resComm = resOk;
      } else if (op === 1) {
        if (!tryConsume(nd[2])) {
          const [, pk] = peekNT();
          errors.push([tokPos, nd[2], pk]);
        }
        resOk = true; resComm = true;
      } else if (op === 2) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        rawEvents.push([0, nd[2], -1]);
        frames.push([1, ci]);
        frames.push([0, ruleRoot(nd[2])]);
      } else if (op === 3) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        rawEvents.push([0, nd[2], -1]);
        frames.push([1, ci]);
        frames.push([0, nd[3]]);
      } else if (op === 4) {
        const cnt = nd[4];
        if (cnt === 0) { resOk = true; resComm = false; }
        else {
          const ci = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
          frames.push([2, nd[3], 1, cnt, ci]);
          frames.push([0, poolAt(nd[3])]);
        }
      } else if (op === 5) {
        const cnt = nd[4];
        if (cnt === 0) { resOk = false; resComm = false; }
        else if ((nd[1] & 1) !== 0) {
          const [, pk] = peekNT();
          if (pk < 0 || pk >= tokCount) {
            if ((nd[1] & 2) !== 0) {
              const fbi = nd[2];
              const ci = cps.length;
              cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
              frames.push([3, nd[3], fbi + 1, cnt, ci]);
              frames.push([0, poolAt(nd[3] + fbi)]);
            } else { resOk = false; resComm = false; }
          } else {
            const dv = poolAt(nd[3] + cnt + pk);
            if (dv === 0) { resOk = false; resComm = false; }
            else if ((dv & 0x80000000) === 0) {
              frames.push([0, poolAt(nd[3] + (dv - 1))]);
            } else {
              const fbi = dv & 0x7FFFFFFF;
              const ci = cps.length;
              cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
              frames.push([3, nd[3], fbi + 1, cnt, ci]);
              frames.push([0, poolAt(nd[3] + fbi)]);
            }
          }
        } else {
          const ci = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
          frames.push([3, nd[3], 1, cnt, ci]);
          frames.push([0, poolAt(nd[3])]);
        }
      } else if (op === 6) {
        if ((nd[1] & 2) !== 0 && peekNT()[1] !== nd[2]) {
          resOk = true; resComm = false;
        } else {
          const ci = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
          frames.push([4, ci]);
          frames.push([0, nd[3]]);
        }
      } else if (op === 7) {
        const gt = (nd[1] & 2) !== 0 ? nd[2] : -1;
        if (gt >= 0 && peekNT()[1] !== gt) {
          resOk = true; resComm = false;
        } else {
          const ci = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, tokPos]);
          frames.push([5, nd[3], ci, gt]);
          frames.push([0, nd[3]]);
        }
      } else if (op === 8) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, tokPos]);
        frames.push([6, nd[3], nd[2], (nd[1] & 1) !== 0, 0, ci]);
        frames.push([0, nd[3]]);
      } else if (op === 9) {
        if (!tryConsume(nd[2])) { resOk = false; resComm = false; }
        else {
          frames.push([7, nd[4]]);
          frames.push([0, nd[3]]);
        }
      } else if (op === 10) {
        const desc = nd[4];
        const preOff = poolAt(desc), preLen = poolAt(desc + 1);
        const ph = rawEvents.length;
        rawEvents.push([3, 0, -1]);
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, ph]);
        let matched = null;
        if (preLen > 0) {
          const [, pk] = peekNT();
          if (pk >= 0) {
            if ((nd[1] & 1) !== 0 && pk < tokCount) {
              const pv = poolAt(poolAt(desc + 6) + pk);
              if (pv !== 0 && (pv & 0x80000000) === 0) {
                const base = preOff + (pv - 1) * 3;
                matched = [poolAt(base), poolAt(base + 2)];
              } else if ((pv & 0x80000000) !== 0) {
                for (let pi = 0; pi < preLen; pi++) {
                  const base = preOff + pi * 3;
                  if (poolAt(base + 1) === pk) { matched = [poolAt(base), poolAt(base + 2)]; break; }
                }
              }
            } else {
              for (let pi = 0; pi < preLen; pi++) {
                const base = preOff + pi * 3;
                if (poolAt(base + 1) === pk) { matched = [poolAt(base), poolAt(base + 2)]; break; }
              }
            }
          }
        }
        if (matched !== null) {
          consumePeeked();
          frames.push([8, nid, minBp, matched[1], ci]);
          frames.push([0, nid | (matched[0] << 20)]);
        } else {
          frames.push([9, nid, minBp, ci]);
          frames.push([0, nd[3]]);
        }
      } else if (op === 11) {
        frames.push([12, nd[4], nd[2]]);
        frames.push([0, nd[3]]);
      } else if (op === 12) {
        frames.push([13, ovMode]);
        ovMode = nd[2];
        peekTokPos = -1;
        frames.push([0, nd[3]]);
      } else if (op === 13) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        frames.push([14, ci]);
        frames.push([0, nd[3]]);
      } else if (op === 14) {
        const stopOff = nd[4], stopLen = nd[2];
        const [, pk] = peekNT();
        let atStop = pk < 0;
        if (!atStop) {
          for (let si = 0; si < stopLen; si++) if (poolAt(stopOff + si) === pk) { atStop = true; break; }
        }
        if (atStop) {
          resOk = true; resComm = false;
        } else {
          const ci = cps.length;
          cps.push([tokPos, rawEvents.length, errors.length, false, tokPos]);
          frames.push([15, nd[3], stopOff, stopLen, ci]);
          frames.push([0, nd[3]]);
        }
      } else if (op === 15) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        frames.push([16, ci]);
        frames.push([0, nd[3]]);
      } else if (op === 16) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        frames.push([17, ci]);
        frames.push([0, nd[3]]);
      } else if (op === 17) {
        const ci = cps.length;
        cps.push([tokPos, rawEvents.length, errors.length, false, 0]);
        rawEvents.push([4, nd[2], -1]);
        frames.push([18, ci]);
        frames.push([0, nd[3]]);
      } else {
        resOk = false; resComm = false;
      }
    } else if (tag === 1) {
      const ci = fr[1]; const cp = cps[ci]; cps.length = ci;
      if (resOk || resComm) rawEvents.push([1, 0, -1]);
      else { tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1; }
    } else if (tag === 2) {
      const [, pOff, nextI, cnt, ci] = fr;
      const newC = cps[ci][3] || resComm;
      if (resOk) {
        if (nextI < cnt) {
          cps[ci][3] = newC;
          frames.push([2, pOff, nextI + 1, cnt, ci]);
          frames.push([0, poolAt(pOff + nextI)]);
        } else {
          cps.length = ci; resOk = true; resComm = newC;
        }
      } else {
        const cp = cps[ci];
        if (!newC) { tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1; }
        cps.length = ci; resOk = false; resComm = newC;
      }
    } else if (tag === 3) {
      const [, pOff, nextI, cnt, ci] = fr;
      if (resOk || resComm) { cps.length = ci; }
      else {
        const cp = cps[ci];
        tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        if (nextI < cnt) {
          frames.push([3, pOff, nextI + 1, cnt, ci]);
          frames.push([0, poolAt(pOff + nextI)]);
        } else {
          cps.length = ci; resOk = false; resComm = false;
        }
      }
    } else if (tag === 4) {
      const ci = fr[1]; const cp = cps[ci];
      if (!resOk && !resComm) {
        tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        resOk = true; resComm = false;
      }
      cps.length = ci;
    } else if (tag === 5) {
      const [, childN, ci, gt] = fr;
      if (resOk && tokPos > cps[ci][4]) {
        if (gt >= 0 && peekNT()[1] !== gt) {
          cps.length = ci; resOk = true; resComm = true;
        } else {
          cps[ci][3] = true; cps[ci][4] = tokPos;
          cps[ci][0] = tokPos; cps[ci][1] = rawEvents.length; cps[ci][2] = errors.length;
          frames.push([5, childN, ci, gt]);
          frames.push([0, childN]);
        }
      } else if (!resOk && resComm) {
        cps.length = ci;
      } else {
        const cp = cps[ci];
        tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        cps.length = ci; resOk = true; resComm = cp[3];
      }
    } else if (tag === 6) {
      const [, elemN, sepT, allowT, phase, ci] = fr;
      if (phase === 0) {
        if (resOk && tokPos > cps[ci][4]) {
          cps[ci][3] = true;
          if (tryConsume(sepT)) {
            cps[ci][4] = tokPos;
            frames.push([6, elemN, sepT, allowT, 1, ci]);
            frames.push([0, elemN]);
          } else { cps.length = ci; resOk = true; resComm = true; }
        } else if (resComm) { cps.length = ci; }
        else {
          const cp = cps[ci];
          tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
          cps.length = ci; resOk = true; resComm = false;
        }
      } else {
        if (resOk && tokPos > cps[ci][4]) {
          if (tryConsume(sepT)) {
            cps[ci][4] = tokPos;
            frames.push([6, elemN, sepT, allowT, 1, ci]);
            frames.push([0, elemN]);
          } else { cps.length = ci; resOk = true; resComm = true; }
        } else if (resComm) {
          cps.length = ci; resOk = false; resComm = true;
        } else {
          if (!allowT) { const [, pk] = peekNT(); errors.push([tokPos, -2, pk]); }
          cps.length = ci; resOk = true; resComm = true;
        }
      }
    } else if (tag === 7) {
      if (!tryConsume(fr[1])) { const [, pk] = peekNT(); errors.push([tokPos, fr[1], pk]); }
      resOk = true; resComm = true;
    } else if (tag === 8) {
      const [, nid, minBp, preRule, ci] = fr;
      if (!resOk) { const [, pk] = peekNT(); errors.push([tokPos, -3, pk]); }
      cps[ci][4] = startAt(cps[ci][4], preRule);
      rawEvents.push([1, 0, -1]);
      cps[ci][3] = true;
      prattContinue(nid, minBp, ci, 0);
    } else if (tag === 9) {
      const [, nid, minBp, ci] = fr;
      if (!resOk) {
        if (!resComm) {
          const cp = cps[ci];
          tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        }
        cps.length = ci;
      } else { cps[ci][3] = resComm; prattContinue(nid, minBp, ci, 0); }
    } else if (tag === 10) {
      const [, nid, minBp, postIdx, pfRule, pfCi, ci] = fr;
      const pfCp = cps[pfCi];
      if ((resOk && tokPos > pfCp[4]) || (!resOk && resComm)) {
        cps.length = pfCi;
        cps[ci][4] = startAt(cps[ci][4], pfRule);
        rawEvents.push([1, 0, -1]);
        cps[ci][3] = true;
        prattContinue(nid, minBp, ci, 0);
      } else {
        tokPos = pfCp[0]; rawEvents.length = pfCp[1]; errors.length = pfCp[2]; peekTokPos = -1;
        cps.length = pfCi;
        prattContinue(nid, minBp, ci, postIdx + 1);
      }
    } else if (tag === 11) {
      const [, nid, minBp, infRule, ci] = fr;
      if (!resOk) { const [, pk] = peekNT(); errors.push([tokPos, -3, pk]); }
      cps[ci][4] = startAt(cps[ci][4], infRule);
      rawEvents.push([1, 0, -1]);
      cps[ci][3] = true;
      prattContinue(nid, minBp, ci, 0);
    } else if (tag === 12) {
      const [, syncOff, syncLen] = fr;
      if (!resOk && !resComm) continue;
      const isSync = (k) => {
        if (k < 0) return true;
        for (let si = 0; si < syncLen; si++) if (poolAt(syncOff + si) === k) return true;
        return false;
      };
      const [, pk] = peekNT();
      if (resOk && isSync(pk)) continue;
      const errPos = tokPos;
      let skipped = false;
      while (ensure(tokPos, ovMode)) {
        const [, cpk] = peekNT();
        if (isSync(cpk)) break;
        if (!skipped) { rawEvents.push([0, errRule, -1]); skipped = true; }
        flushTrivia();
        if (ensure(tokPos, ovMode)) { rawEvents.push([2, tokPos, -1]); tokPos++; peekTokPos = -1; }
      }
      if (skipped) {
        rawEvents.push([1, 0, -1]);
        errors.push([errPos, -2, pk]);
        resOk = true; resComm = true;
      }
    } else if (tag === 13) {
      ovMode = fr[1];
      peekTokPos = -1;
    } else if (tag === 14) {
      const ci = fr[1]; const cp = cps[ci];
      if (!resOk && !resComm) {
        tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        const [, pk] = peekNT();
        errors.push([tokPos, -3, pk]);
      }
      cps.length = ci;
      resOk = true; resComm = true;
    } else if (tag === 15) {
      const [, childN, stopOff, stopLen, ci] = fr;
      const isStop = (k) => {
        if (k < 0) return true;
        for (let si = 0; si < stopLen; si++) if (poolAt(stopOff + si) === k) return true;
        return false;
      };
      if (tokPos > cps[ci][4]) {
        cps[ci][3] = true; cps[ci][4] = tokPos;
        cps[ci][0] = tokPos; cps[ci][1] = rawEvents.length; cps[ci][2] = errors.length;
        const [, pk] = peekNT();
        if (isStop(pk)) { cps.length = ci; resOk = true; resComm = true; }
        else { frames.push([15, childN, stopOff, stopLen, ci]); frames.push([0, childN]); }
      } else {
        if (!resOk && !resComm) {
          const cp = cps[ci];
          tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        }
        const [, pk] = peekNT();
        if (isStop(pk)) {
          const comm = cps[ci][3] || resComm;
          cps.length = ci; resOk = true; resComm = comm;
        } else {
          if (errors.length === cps[ci][2]) errors.push([tokPos, -2, pk]);
          flushTrivia();
          if (ensure(tokPos, ovMode)) {
            rawEvents.push([0, errRule, -1]);
            rawEvents.push([2, tokPos, -1]);
            rawEvents.push([1, 0, -1]);
            tokPos++; peekTokPos = -1;
          }
          cps[ci][3] = true; cps[ci][4] = tokPos;
          cps[ci][0] = tokPos; cps[ci][1] = rawEvents.length; cps[ci][2] = errors.length;
          const [, pk2] = peekNT();
          if (isStop(pk2)) { cps.length = ci; resOk = true; resComm = true; }
          else { frames.push([15, childN, stopOff, stopLen, ci]); frames.push([0, childN]); }
        }
      }
    } else if (tag === 16) {
      const ci = fr[1]; const cp = cps[ci];
      if (!resOk) {
        tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
        resComm = false;
      }
      cps.length = ci;
    } else if (tag === 17) {
      const ci = fr[1]; const cp = cps[ci];
      tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1;
      cps.length = ci;
      resComm = false;
    } else if (tag === 18) {
      const ci = fr[1]; const cp = cps[ci]; cps.length = ci;
      if (resOk || resComm) rawEvents.push([5, 0, -1]);
      else { tokPos = cp[0]; rawEvents.length = cp[1]; errors.length = cp[2]; peekTokPos = -1; }
    }
  }

  // Trailing tokens flush
  const [, tailPk] = peekNT();
  if (tailPk >= 0) {
    const popF = rawEvents.length > 0 && rawEvents[rawEvents.length - 1][0] === 1;
    if (popF) rawEvents.pop();
    errors.push([tokPos, -2, tailPk]);
    rawEvents.push([0, errRule, -1]);
    while (ensure(tokPos, ovMode)) { rawEvents.push([2, tokPos, -1]); tokPos++; }
    rawEvents.push([1, 0, -1]);
    if (popF) rawEvents.push([1, 0, -1]);
  } else if (ensure(tokPos, ovMode)) {
    const popF = rawEvents.length > 0 && rawEvents[rawEvents.length - 1][0] === 1;
    if (popF) rawEvents.pop();
    while (ensure(tokPos, ovMode)) { rawEvents.push([2, tokPos, -1]); tokPos++; }
    if (popF) rawEvents.push([1, 0, -1]);
  }

  // Resolve forward_parent chains in O(N) with pending_starts trivia attachment
  const isFwd = new Uint8Array(rawEvents.length);
  for (let i = 0; i < rawEvents.length; i++) {
    if (rawEvents[i][0] === 0 && rawEvents[i][2] >= 0) isFwd[rawEvents[i][2]] = 1;
  }
  const events = [];
  const chain = [];
  const pending = [];
  let openDepth = 0;
  for (let i = 0; i < rawEvents.length; i++) {
    const e = rawEvents[i];
    if (e[0] === 0) {
      if (isFwd[i]) continue;
      chain.length = 0;
      let cur = i;
      while (cur >= 0) {
        const ce = rawEvents[cur];
        chain.push(ce[1]);
        cur = ce[2];
      }
      for (let j = chain.length - 1; j >= 0; j--) {
        if (openDepth === 0 && pending.length === 0) {
          events.push([0, chain[j]]);
          openDepth = 1;
        } else {
          pending.push([0, chain[j]]);
        }
      }
    } else if (e[0] === 4) {
      pending.push([4, e[1]]);
    } else if (e[0] === 5) {
      if (pending.length > 0) {
        for (let p = 0; p < pending.length; p++) {
          const pe = pending[p];
          events.push(pe);
          if (pe[0] === 0) openDepth++;
        }
        pending.length = 0;
      }
      events.push([5, 0]);
    } else if (e[0] === 1) {
      if (pending.length > 0) {
        for (let p = 0; p < pending.length; p++) {
          const pe = pending[p];
          events.push(pe);
          if (pe[0] === 0) openDepth++;
        }
        pending.length = 0;
      }
      events.push([1, 0]);
      if (openDepth > 0) openDepth--;
    } else if (e[0] === 2) {
      const tidx = e[1];
      const isTr = tidx < tokens.length && isTrivia(tokens[tidx][0]);
      if (!isTr && pending.length > 0) {
        for (let p = 0; p < pending.length; p++) {
          const pe = pending[p];
          events.push(pe);
          if (pe[0] === 0) openDepth++;
        }
        pending.length = 0;
      }
      events.push([2, tidx]);
    }
  }
  for (let p = 0; p < pending.length; p++) events.push(pending[p]);
  return [events, tokens, tokDyns, dynTexts, errors, rootRule];
};
const __parParseSource = (lt, pt, src, initMode, errKind) => {
  const r = __parRunVm(lt, pt, src, initMode, errKind);
  return [r[0], r[1], r[3], r[4]];
};
const __parParseCst = (lt, pt, src, initMode, errKind) => {
  const [events, tokens, tokDyns, dynTexts, errors, rootRule] = __parRunVm(lt, pt, src, initMode, errKind);
  const pView = new DataView(pt.buffer, pt.byteOffset, pt.byteLength);
  const tokCount = pView.getUint32(16, true);
  const offTrivia = pView.getUint32(28, true);
  const isTrivia = (k) => k >= 0 && k < tokCount && pt[offTrivia + k] !== 0;
  const cstTokens = new Array(tokens.length);
  let off = 0;
  for (let i = 0; i < tokens.length; i++) {
    const tk = tokens[i];
    const start = off;
    const end = off + tk[1];
    off = end;
    cstTokens[i] = { kind: tk[0], start, end, dyn_idx: tokDyns[i] };
  }
  const stack = [];
  const fieldStack = [];
  const activeField = (depth) => {
    for (let j = fieldStack.length - 1; j >= 0; j--) {
      if (fieldStack[j][0] === depth) return fieldStack[j][1];
    }
    return 0;
  };
  let root = null;
  let curOff = 0;
  for (let i = 0; i < events.length; i++) {
    const ev = events[i];
    const ek = ev[0];
    if (ek === 0) {
      stack.push({ kind: ev[1], start: curOff, children: [], childFields: [], hasField: false, myField: activeField(stack.length) });
    } else if (ek === 4) {
      fieldStack.push([stack.length, ev[1]]);
    } else if (ek === 5) {
      for (let j = fieldStack.length - 1; j >= 0; j--) {
        if (fieldStack[j][0] === stack.length) { fieldStack.splice(j, 1); break; }
      }
    } else if (ek === 1) {
      if (stack.length > 0) {
        const frame = stack.pop();
        const ch = frame.children;
        let s = frame.start, e = curOff;
        if (ch.length > 0) {
          const c0 = ch[0];
          s = c0.tag === "Node" ? c0.value.start : cstTokens[c0.value].start;
          const cl = ch[ch.length - 1];
          e = cl.tag === "Node" ? cl.value.end : cstTokens[cl.value].end;
        }
        const nd = { kind: frame.kind, start: s, end: e, children: ch, child_fields: frame.hasField ? frame.childFields : [] };
        if (stack.length === 0) {
          if (root === null) root = nd;
        } else {
          const par = stack[stack.length - 1];
          par.children.push({ tag: "Node", value: nd });
          par.childFields.push(frame.myField);
          if (frame.myField !== 0) par.hasField = true;
        }
      }
    } else {
      const tidx = ev[1];
      let isTr = false;
      if (tidx < cstTokens.length) {
        curOff = cstTokens[tidx].end;
        isTr = isTrivia(cstTokens[tidx].kind);
      }
      if (stack.length > 0) {
        const par = stack[stack.length - 1];
        const tf = isTr ? 0 : activeField(stack.length);
        par.children.push({ tag: "Token", value: tidx });
        par.childFields.push(tf);
        if (tf !== 0) par.hasField = true;
      }
    }
  }
  if (root === null) root = { kind: rootRule, start: 0, end: 0, children: [], child_fields: [] };
  return [root, cstTokens, dynTexts, errors];
};
"#;
