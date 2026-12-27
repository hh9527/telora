//! Lightweight zero-dependency WASM custom-section reader for Telora SDK artifacts.
//! Replaces `wasmparser` inside `telora-compiler-wasm` so JS-only builds drop ~805 KB of parser code.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SECTION_MANIFEST: &str = "telora.gc.manifest";
pub const SECTION_DATA: &str = "telora.gc.data";
pub const SECTION_BUILD: &str = "telora.gc.build";
pub const SECTION_SDK_META: &str = "telora.sdk.meta";
pub const SECTION_SDK_STAGE0: &str = "telora.sdk.stage0";
pub const PUBLICATION_VERSION: u32 = 6;
pub const SDK_VERSION: u32 = 1;

const WASM_HEADER: [u8; 8] = [0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00];

#[derive(Clone, Debug, Deserialize)]
struct GcPublicationHeader {
    version: u32,
    initialization_fuel: u64,
    request_fuel: u64,
    memory_limit: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SdkBundledData {
    pub symbol: u32,
    pub name: String,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(alias = "json_bytes")]
    pub bytes: Vec<u8>,
}

fn default_format() -> String {
    "json".to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkModuleIface {
    pub name: String,
    pub source: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SdkOpKind {
    #[default]
    StagedFn,
    AbiExport,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkRuntimeOp {
    pub op_name: String,
    pub module: String,
    pub export_name: String,
    #[serde(default)]
    pub kind: SdkOpKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkStage0Plugin {
    pub entry: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkStage0Entry {
    pub entry_name: String,
    pub module: String,
    pub export_name: String,
    pub arg_type: u32,
    pub ret_type: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkMetadata {
    pub version: u32,
    pub crate_name: String,
    pub modules: Vec<SdkModuleIface>,
    pub runtime_ops: Vec<SdkRuntimeOp>,
    pub stage0_plugins: Vec<SdkStage0Plugin>,
    #[serde(default)]
    pub stage0_entries: Vec<SdkStage0Entry>,
}

pub struct SdkArtifact {
    pub manifest: serde_json::Value,
    pub bundled_data: Vec<SdkBundledData>,
    pub meta: SdkMetadata,
    pub stage0_wasms: BTreeMap<String, Vec<u8>>,
}

fn read_leb_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut val = 0u32;
    let mut shift = 0u32;
    loop {
        let Some(&b) = bytes.get(*pos) else {
            return Err("truncated LEB128 integer in WASM artifact".into());
        };
        *pos += 1;
        if shift >= 32 || (shift == 28 && (b & 0x70) != 0) {
            return Err("LEB128 u32 overflow in WASM artifact".into());
        }
        val |= u32::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

fn decode_stage0_bundle(data: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if data.len() < 4 {
        return Err("corrupt SDK stage0 bundle header".into());
    }
    let count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let mut pos = 4usize;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        if pos + 4 > data.len() {
            return Err("truncated SDK stage0 entry length".into());
        }
        let elen = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + elen > data.len() {
            return Err("truncated SDK stage0 entry name".into());
        }
        let entry = std::str::from_utf8(&data[pos..pos + elen])
            .map_err(|_| "invalid UTF-8 in SDK stage0 entry name")?
            .to_owned();
        pos += elen;
        if pos + 4 > data.len() {
            return Err("truncated SDK stage0 wasm length".into());
        }
        let wlen = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + wlen > data.len() {
            return Err("truncated SDK stage0 wasm payload".into());
        }
        let bytes = data[pos..pos + wlen].to_vec();
        pos += wlen;
        out.insert(entry, bytes);
    }
    if pos != data.len() {
        return Err("trailing bytes in SDK stage0 bundle".into());
    }
    Ok(out)
}

pub fn read_sdk_artifact(wasm: &[u8]) -> Result<SdkArtifact, String> {
    if wasm.len() < 8 || wasm[0..8] != WASM_HEADER {
        return Err("invalid WasmGC artifact header".into());
    }
    let mut manifest: Option<serde_json::Value> = None;
    let mut has_build = false;
    let mut bundled_data: Option<Vec<SdkBundledData>> = None;
    let mut meta: Option<SdkMetadata> = None;
    let mut stage0_wasms: Option<BTreeMap<String, Vec<u8>>> = None;

    let mut pos = 8usize;
    while pos < wasm.len() {
        let sec_id = wasm[pos];
        pos += 1;
        let sec_len = read_leb_u32(wasm, &mut pos)? as usize;
        let sec_end = pos
            .checked_add(sec_len)
            .filter(|&end| end <= wasm.len())
            .ok_or("truncated WASM section payload")?;
        if sec_id == 0 {
            let mut inner = pos;
            let name_len = read_leb_u32(wasm, &mut inner)? as usize;
            let name_end = inner
                .checked_add(name_len)
                .filter(|&end| end <= sec_end)
                .ok_or("truncated WASM custom section name")?;
            let sec_name = std::str::from_utf8(&wasm[inner..name_end])
                .map_err(|_| "invalid UTF-8 in WASM custom section name")?;
            let data = &wasm[name_end..sec_end];
            match sec_name {
                SECTION_MANIFEST => {
                    if manifest.is_some() {
                        return Err("duplicate WasmGC manifest".into());
                    }
                    manifest = Some(
                        serde_json::from_slice(data)
                            .map_err(|e| format!("invalid WasmGC manifest: {e}"))?,
                    );
                }
                SECTION_BUILD => {
                    if has_build {
                        return Err("duplicate WasmGC build metadata".into());
                    }
                    let hdr: GcPublicationHeader = serde_json::from_slice(data)
                        .map_err(|e| format!("invalid WasmGC build metadata: {e}"))?;
                    if hdr.version != PUBLICATION_VERSION {
                        return Err(format!(
                            "unsupported WasmGC publication version {}",
                            hdr.version
                        ));
                    }
                    if hdr.initialization_fuel == 0
                        || hdr.request_fuel == 0
                        || hdr.memory_limit == 0
                    {
                        return Err("invalid WasmGC execution limits".into());
                    }
                    has_build = true;
                }
                SECTION_DATA => {
                    if bundled_data.is_some() {
                        return Err("duplicate WasmGC data bundle".into());
                    }
                    bundled_data = Some(
                        serde_json::from_slice(data)
                            .map_err(|e| format!("invalid WasmGC data bundle: {e}"))?,
                    );
                }
                SECTION_SDK_META => {
                    if meta.is_some() {
                        return Err("duplicate SDK metadata custom section".into());
                    }
                    let decoded: SdkMetadata = serde_json::from_slice(data)
                        .map_err(|e| format!("invalid SDK metadata: {e}"))?;
                    if decoded.version != SDK_VERSION {
                        return Err(format!("unsupported SDK version {}", decoded.version));
                    }
                    meta = Some(decoded);
                }
                SECTION_SDK_STAGE0 => {
                    if stage0_wasms.is_some() {
                        return Err("duplicate SDK stage0 bundle custom section".into());
                    }
                    stage0_wasms = Some(decode_stage0_bundle(data)?);
                }
                _ => {}
            }
        }
        pos = sec_end;
    }

    let manifest = manifest.ok_or("missing WasmGC manifest custom section")?;
    let meta = meta.ok_or("missing telora.sdk.meta custom section (not an SDK artifact)")?;
    Ok(SdkArtifact {
        manifest,
        bundled_data: bundled_data.unwrap_or_default(),
        meta,
        stage0_wasms: stage0_wasms.unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_leb(out: &mut Vec<u8>, mut v: u32) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn push_custom(out: &mut Vec<u8>, name: &str, data: &[u8]) {
        let mut payload = Vec::new();
        push_leb(&mut payload, name.len() as u32);
        payload.extend_from_slice(name.as_bytes());
        payload.extend_from_slice(data);
        out.push(0);
        push_leb(out, payload.len() as u32);
        out.extend_from_slice(&payload);
    }

    #[test]
    fn scans_sdk_custom_sections_and_rejects_invalid_headers() {
        assert!(read_sdk_artifact(b"").is_err());
        assert!(read_sdk_artifact(b"not wasm").is_err());

        let mut wasm = WASM_HEADER.to_vec();
        // Dummy non-custom section (id=1, empty)
        wasm.push(1);
        push_leb(&mut wasm, 1);
        wasm.push(0);
        push_custom(&mut wasm, SECTION_MANIFEST, br#"{"root_type":0}"#);
        push_custom(
            &mut wasm,
            SECTION_BUILD,
            br#"{"version":6,"initialization_fuel":100,"request_fuel":100,"memory_limit":1024}"#,
        );
        push_custom(
            &mut wasm,
            SECTION_DATA,
            br#"[{"symbol":1,"name":"cfg","format":"yaml","bytes":[1,2,3]}]"#,
        );
        push_custom(
            &mut wasm,
            SECTION_SDK_META,
            br#"{"version":1,"crate_name":"onto","modules":[],"runtime_ops":[],"stage0_plugins":[]}"#,
        );
        let mut stage0 = Vec::new();
        stage0.extend_from_slice(&1u32.to_le_bytes());
        stage0.extend_from_slice(&3u32.to_le_bytes());
        stage0.extend_from_slice(b"a:b");
        stage0.extend_from_slice(&2u32.to_le_bytes());
        stage0.extend_from_slice(&[0xde, 0xad]);
        push_custom(&mut wasm, SECTION_SDK_STAGE0, &stage0);

        let parsed = read_sdk_artifact(&wasm).expect("parse synthetic SDK");
        assert_eq!(parsed.meta.crate_name, "onto");
        assert_eq!(parsed.manifest["root_type"], serde_json::json!(0));
        assert_eq!(parsed.bundled_data.len(), 1);
        assert_eq!(parsed.bundled_data[0].format, "yaml");
        assert_eq!(parsed.bundled_data[0].bytes, vec![1, 2, 3]);
        assert_eq!(parsed.stage0_wasms.get("a:b").unwrap(), &vec![0xde, 0xad]);
    }
}
