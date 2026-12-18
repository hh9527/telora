//! Compact JS runtime preamble emitted inside `createModule(ctx = {})`.

pub const RUNTIME_PREAMBLE: &str = r#"
const __fail = (msg) => { throw new Error("Telora runtime error: " + String(msg)); };
const __int = (n) => {
  if (typeof n !== "number" || !Number.isSafeInteger(n)) __fail("integer overflow or non-integer");
  return n === 0 ? 0 : n;
};
const __float = (n) => {
  if (typeof n !== "number" || !Number.isFinite(n)) __fail("NonFiniteFloat");
  return n;
};
const __idiv = (a, b) => {
  if (b === 0) __fail("division by zero");
  return __int(Math.trunc(a / b));
};
const __irem = (a, b) => {
  if (b === 0) __fail("division by zero");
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
const __idx = (arr, i) => {
  if (!Number.isSafeInteger(i) || i < 0 || i >= arr.length) __fail("index out of bounds");
  return arr[i];
};
const __dictNew = (entries) => {
  const out = {};
  const sorted = [...entries].sort((a, b) => __cmpStr(a[0], b[0]));
  for (let i = 0; i < sorted.length; i++) {
    if (i > 0 && sorted[i][0] === sorted[i - 1][0]) __fail("duplicate dictionary key");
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
const __dictLookup = (d, k) => {
  if (!Object.hasOwn(d, k)) __fail("missing dictionary key: " + k);
  return d[k];
};
const __mapLookup = (m, k) => {
  for (const [ek, ev] of m) if (__eq(ek, k)) return ev;
  __fail("missing map key");
};
const __mapCmpKey = (a, b) => {
  if (a === b) return 0;
  if (typeof a === "number" && typeof b === "number") return a < b ? -1 : a > b ? 1 : 0;
  if (typeof a === "boolean" && typeof b === "boolean") return a === b ? 0 : a ? 1 : -1;
  if (typeof a === "string" && typeof b === "string") return __cmpStr(a, b);
  if (a instanceof Uint8Array && b instanceof Uint8Array) return __cmpBytes(a, b);
  return __eq(a, b) ? 0 : -1;
};
const __mapMerge = (a, b) => {
  let out = a.map(([k, v]) => [k, v]);
  for (const [k, v] of b) out = __mapInsert(out, k, v);
  return out;
};
const __mapInsert = (m, k, v) => {
  const out = [];
  let replaced = false;
  for (const [ek, ev] of m) {
    if (__eq(ek, k)) { out.push([k, v]); replaced = true; }
    else out.push([ek, ev]);
  }
  if (!replaced) out.push([k, v]);
  return out;
};
const __mapFromPairs = (pairs) => {
  let out = [];
  for (const [k, v] of pairs) out = __mapInsert(out, k, v);
  return out;
};
const __mapRemove = (m, k) => m.filter(([ek]) => !__eq(ek, k));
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
