use crate::codegen::compile_export;
use std::path::PathBuf;
use std::process::Command;
use telora_core::mir::{Mir, ModuleKind};
use telora_core::module_resolve::{self, ModuleSpec};
use telora_core::static_sources::{BUILTINS, native_module};
use telora_core::{symbol_resolve, type_resolve};

fn solve_with_data(source: &str, data_modules: &[&str]) -> Mir {
    let mut inventory: Vec<ModuleSpec> = BUILTINS
        .iter()
        .map(|&(name, _)| ModuleSpec {
            name: name.into(),
            kind: ModuleKind::Source,
            native: native_module(name),
            implicit_imports: if name == "std/prelude" {
                vec![]
            } else {
                vec!["std/prelude".into()]
            },
        })
        .collect();
    inventory.push(ModuleSpec {
        name: "app".into(),
        kind: ModuleKind::Source,
        native: None,
        implicit_imports: vec!["std/prelude".into()],
    });
    for &dm in data_modules {
        inventory.push(ModuleSpec {
            name: dm.into(),
            kind: ModuleKind::Data,
            native: None,
            implicit_imports: vec!["std/prelude".into()],
        });
    }
    let mut mir = module_resolve::resolve(inventory, &["app".into()], |_, name| {
        Ok(if name == "app" {
            source.to_owned()
        } else {
            BUILTINS
                .iter()
                .find(|(m, _)| *m == name)
                .map(|(_, t)| (*t).to_owned())
                .unwrap_or_default()
        })
    });
    assert!(mir.diagnostics.is_empty(), "module diagnostics: {:?}", mir.diagnostics);
    symbol_resolve::resolve(&mut mir);
    assert!(mir.diagnostics.is_empty(), "symbol diagnostics: {:?}", mir.diagnostics);
    type_resolve::resolve_with_expanded(&mut mir, Default::default(), &Default::default());
    assert!(mir.diagnostics.is_empty(), "type diagnostics: {:?}", mir.diagnostics);
    mir
}

fn compile_app_export(source: &str, data_modules: &[&str], export_name: &str) -> (Vec<u8>, crate::types::Manifest) {
    let mir = solve_with_data(source, data_modules);
    let export = mir
        .exports
        .iter()
        .flatten()
        .copied()
        .find(|id| mir.symbols[id.index()].name == export_name)
        .unwrap_or_else(|| panic!("missing export {export_name}"));
    let exe = mir.seal_export(export).expect("seal_export");
    let compiled = compile_export(&exe).expect("compile_export");
    (compiled.wasm_bytes, compiled.manifest)
}

fn host_wasm_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wasm32-unknown-unknown/release/telora_host.wasm")
}

#[test]
fn host_wasm_drives_yaml_toml_data_and_provenance_in_node() {
    let host_wasm = host_wasm_path();
    assert!(
        host_wasm.is_file(),
        "missing {}; build with `cargo build -p telora-host-wasm --target wasm32-unknown-unknown --release`",
        host_wasm.display()
    );

    let ok_src = r#"
use std::yaml as yaml;
use std::toml as toml;
use std::value::{ Value };
data ycfg = import(yaml) "./cfg.yaml";
data tcfg = import(toml) "./cfg.toml";

pub def answer: Value = {
    let y_dyn = yaml::parse("tag: !!binary SGk=\n").unwrap!();
    let t_dyn = toml::parse("day = 2024-02-29\n").unwrap!();
    let y_ok = ycfg == Value::Object({
        name: Value::String("Ada"),
        blob: Value::Bytes(b"Hi"),
    });
    let t_ok = tcfg == Value::Object({
        when: Value::LocalDate("2024-02-29"),
        time: Value::LocalTime("12:34:56"),
    });
    let yd_ok = y_dyn == Value::Object({ tag: Value::Bytes(b"Hi") });
    let td_ok = t_dyn == Value::Object({ day: Value::LocalDate("2024-02-29") });
    if y_ok && t_ok && yd_ok && td_ok { Value::True } else { Value::False }
};
"#;
    let err_src = r#"
use std::codec as codec;
data bad = import(yaml) "./bad.yaml";
type Cfg = struct { title: String, port: Int };

pub def answer: Int = codec::decode@[(Cfg)](bad).unwrap!().port;
"#;

    let (ok_wasm, ok_manifest) = compile_app_export(ok_src, &["app/cfg.yaml", "app/cfg.toml"], "answer");
    let (err_wasm, err_manifest) = compile_app_export(err_src, &["app/bad.yaml"], "answer");

    let dir = std::env::temp_dir().join(format!("telora-host-wasm-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ok.wasm"), &ok_wasm).unwrap();
    std::fs::write(dir.join("ok_manifest.json"), serde_json::to_vec(&ok_manifest).unwrap()).unwrap();
    std::fs::write(dir.join("err.wasm"), &err_wasm).unwrap();
    std::fs::write(dir.join("err_manifest.json"), serde_json::to_vec(&err_manifest).unwrap()).unwrap();

    let script = r#"
import fs from "node:fs";
import assert from "node:assert/strict";

const [hostWasmPath, dir] = process.argv.slice(2);
const enc = new TextEncoder();
const dec = new TextDecoder();

function makeHostDriver(hostExports) {
  function mem() { return new Uint8Array(hostExports.memory.buffer); }
  function view() { return new DataView(hostExports.memory.buffer); }
  function withBytes(bytes, fn) {
    const ptr = hostExports.alloc(bytes.length || 1);
    if (bytes.length > 0) mem().set(bytes, ptr);
    try { return fn(ptr, bytes.length); }
    finally { hostExports.dealloc(ptr, bytes.length || 1); }
  }
  function withStr(s, fn) { return withBytes(enc.encode(s), fn); }
  function readOut() {
    const p = hostExports.out_ptr();
    const l = hostExports.out_len();
    return mem().slice(p, p + l);
  }
  function readOutStr() { return dec.decode(readOut()); }
  return { exports: hostExports, withBytes, withStr, readOut, readOutStr, view };
}

function buildValueFromPlan(gc, host, planBytes) {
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
        const b = planBytes.subarray(cur, cur + len); cur += len;
        built[i] = gc.__telora_gc_val_str(loc, gcStr(loc, b));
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
        const b = planBytes.subarray(cur, cur + len); cur += len;
        built[i] = gc.__telora_gc_val_bytes(loc, gcBytesVal(loc, b));
        break;
      }
      case 9:
      case 10:
      case 11:
      case 12: {
        const len = dv.getUint32(cur, true); cur += 4;
        const b = planBytes.subarray(cur, cur + len); cur += len;
        const s = gcStr(loc, b);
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

function makeImports(host, gcHolder) {
  function gc() { return gcHolder.exports; }
  function readArr(arr, start, end) {
    const len = end - start;
    if (len <= 0) return new Uint8Array(0);
    gc().__telora_gc_mem_ensure(len + 1);
    gc().__telora_gc_bytes_to_mem(arr, start, end, 0);
    return new Uint8Array(gc().__telora_gc_mem.buffer).slice(0, len);
  }
  function makeStr(loc, s) {
    const b = enc.encode(s);
    gc().__telora_gc_mem_ensure(b.length + 1);
    new Uint8Array(gc().__telora_gc_mem.buffer).set(b, 0);
    return gc().__telora_gc_str_new(loc, 0, b.length);
  }
  const stub = (name) => () => { throw new Error("unexpected host import: " + name); };
  const names = [
    "fail","fail_code","warn","blame_new","blame_add_subject","blame_raise","blame_message",
    "blame_with_message","diag_enter","diag_leave_count","diag_captured_severity",
    "diag_captured_msg","diag_captured_loc_count","diag_captured_loc","debug_emit",
    "bytes_eq","bytes_cmp","bytes_concat","str_len_chars","str_starts_with","str_ends_with",
    "str_contains","str_replace","str_split","str_join","str_transform","int_to_str",
    "float_to_str","parse_int","parse_float","float_rem","fmt_empty","fmt_write_str",
    "fmt_write_int","fmt_write_float","fmt_encode_json_str","fmt_write_fmt","fmt_render",
    "fmt_eq","fmt_prepare","data_parse","json_stringify","regex_compile","regex_is_match",
    "regex_group_span","regex_eq","hash_sha256","hash_new","hash_update","hash_finish",
    "hash_eq","sort_string_pairs","path_op","path_join","source_name","source_coords",
    "blame_from_last_json","service_reply","publish_info","blame_warn","set_init_root",
    "global_enter","global_leave","regex_check_fields","fmt_concat","sdk_staged_call",
  ];
  const telora_host = Object.fromEntries(names.map((n) => [n, stub(n)]));
  telora_host.fail = (loc, arr, s, e) => {
    const b = readArr(arr, s, e);
    host.withBytes(b, (p, l) => host.exports.fail(loc, p, l));
  };
  telora_host.fail_code = (loc, code) => host.exports.fail_code(loc, code);
  telora_host.blame_new = (loc, arr, s, e) => {
    const b = readArr(arr, s, e);
    return host.withBytes(b, (p, l) => host.exports.blame_new(loc, p, l));
  };
  telora_host.blame_add_subject = (id, loc) => host.exports.blame_add_subject(id, loc);
  telora_host.blame_raise = (loc, id) => host.exports.blame_raise(loc, id);
  telora_host.blame_from_last_json = () => host.exports.blame_from_last_json();
  telora_host.global_enter = (idx) => host.exports.global_enter(idx);
  telora_host.global_leave = () => host.exports.global_leave();
  telora_host.bytes_eq = (a, as, ae, b, bs, be) => {
    const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
    if (ab.length !== bb.length) return 0;
    for (let i = 0; i < ab.length; i++) if (ab[i] !== bb[i]) return 0;
    return 1;
  };
  telora_host.bytes_cmp = (a, as, ae, b, bs, be) => {
    const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
    const n = Math.min(ab.length, bb.length);
    for (let i = 0; i < n; i++) if (ab[i] !== bb[i]) return ab[i] < bb[i] ? -1 : 1;
    return ab.length < bb.length ? -1 : ab.length > bb.length ? 1 : 0;
  };
  telora_host.bytes_concat = (a, as, ae, b, bs, be) => {
    const ab = readArr(a, as, ae), bb = readArr(b, bs, be);
    const out = new Uint8Array(ab.length + bb.length);
    out.set(ab, 0); out.set(bb, ab.length);
    gc().__telora_gc_mem_ensure(out.length + 1);
    new Uint8Array(gc().__telora_gc_mem.buffer).set(out, 0);
    return gc().__telora_gc_bytes_from_mem(0, out.length);
  };
  telora_host.source_name = (loc) => {
    host.exports.source_name(loc);
    return makeStr(0n, host.readOutStr());
  };
  telora_host.source_coords = (loc, kind) => host.exports.source_coords(loc, kind);
  telora_host.data_parse = (fmt, arr, s, e, callLoc, subjLoc) => {
    const b = readArr(arr, s, e);
    const ok = host.withBytes(b, (p, l) =>
      host.exports.data_parse_plan(fmt, p, l, 0, 0, subjLoc || callLoc, callLoc, 1)
    );
    if (ok !== 1) return null;
    return buildValueFromPlan(gc(), host, host.readOut());
  };
  return { telora_host };
}

async function runModule(wasmBytes, manifest, dataMap) {
  const hostMod = await WebAssembly.instantiate(fs.readFileSync(hostWasmPath), {
    telora_compiler_host: { host_eval_stage0: () => 0 },
  });
  const host = makeHostDriver(hostMod.instance.exports);
  const metaJson = JSON.stringify({
    sources: manifest.sources,
    globals: manifest.globals,
  });
  const okMeta = host.withStr(metaJson, (p, l) => host.exports.init_manifest(p, l));
  assert.equal(okMeta, 1, "init_manifest failed");

  const gcHolder = { exports: null };
  const gcMod = await WebAssembly.instantiate(wasmBytes, makeImports(host, gcHolder));
  gcHolder.exports = gcMod.instance.exports;

  for (const dm of manifest.data_modules) {
    const [fmt, text] = dataMap[dm.name];
    const ok = host.withStr(dm.name, (np, nl) =>
      host.withStr(text, (dp, dl) => host.exports.parse_source_data_plan(fmt, np, nl, dp, dl))
    );
    assert.equal(ok, 1, "parse_source_data_plan failed for " + dm.name + ": " + host.readOutStr());
    const val = buildValueFromPlan(gcHolder.exports, host, host.readOut());
    const injected = gcHolder.exports.__telora_inject_data(dm.symbol, val);
    assert.equal(injected, 1, "inject_data failed for " + dm.name);
  }
  const rootVal = gcHolder.exports.__telora_root();
  host.exports.get_diagnostics_json();
  const diags = JSON.parse(host.readOutStr());
  return { rootVal, diags, host, gc: gcHolder.exports };
}

// 1. Valid YAML (Bytes) + TOML (LocalDate/LocalTime) + dynamic parse
{
  const wasm = fs.readFileSync(dir + "/ok.wasm");
  const manifest = JSON.parse(fs.readFileSync(dir + "/ok_manifest.json", "utf8"));
  const res = await runModule(wasm, manifest, {
    "app/cfg.yaml": [2, "name: Ada\nblob: !!binary SGk=\n"],
    "app/cfg.toml": [3, "when = 2024-02-29\ntime = 12:34:56\n"],
  });
  assert.equal(res.diags.length, 0, JSON.stringify(res.diags));
  assert.equal(res.gc.__telora_gc_val_tag(res.rootVal), 1);
}

// 2. YAML decode failure keeps exact virtual source name & line/col
{
  const wasm = fs.readFileSync(dir + "/err.wasm");
  const manifest = JSON.parse(fs.readFileSync(dir + "/err_manifest.json", "utf8"));
  const res = await runModule(wasm, manifest, {
    "app/bad.yaml": [2, "title: ok\nport: \"oops\"\n"],
  });
  assert.equal(res.rootVal, null);
  assert.ok(res.diags.length >= 1, "expected decode diagnostic");
  const badLoc = res.diags.flatMap((d) => d.locs).find((l) => l.source === "app/bad.yaml");
  assert.ok(badLoc, "expected app/bad.yaml provenance in " + JSON.stringify(res.diags));
  assert.equal(badLoc.start.line, 1, "expected 0-based line 1 in " + JSON.stringify(badLoc));
  assert.equal(badLoc.start.column, 6, "expected col 6 in " + JSON.stringify(badLoc));
}

// 3. Duplicate TOML key via parse_source_data_plan keeps primary & secondary line/col
{
  const hostMod = await WebAssembly.instantiate(fs.readFileSync(hostWasmPath), {
    telora_compiler_host: { host_eval_stage0: () => 0 },
  });
  const host = makeHostDriver(hostMod.instance.exports);
  const ok = host.withStr("dup.toml", (np, nl) =>
    host.withStr('name = "first"\nname = "second"\n', (dp, dl) =>
      host.exports.parse_source_data_plan(3, np, nl, dp, dl)
    )
  );
  assert.equal(ok, 0);
  host.exports.get_diagnostics_json();
  const diags = JSON.parse(host.readOutStr());
  assert.equal(diags.length, 1);
  assert.ok(diags[0].message.includes("duplicate TOML key"));
  assert.equal(diags[0].locs.length, 2, JSON.stringify(diags));
  assert.equal(diags[0].locs[0].source, "dup.toml");
  assert.equal(diags[0].locs[0].start.line, 1);
  assert.equal(diags[0].locs[1].source, "dup.toml");
  assert.equal(diags[0].locs[1].start.line, 0);
}
console.log("host_wasm_e2e_ok");
"#;
    std::fs::write(dir.join("run.mjs"), script).unwrap();

    let output = Command::new("node")
        .arg(dir.join("run.mjs"))
        .arg(&host_wasm)
        .arg(&dir)
        .output()
        .expect("spawn node");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "node E2E failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("host_wasm_e2e_ok"));
}
