//! Self-contained prebuilt SDK artifact format (`telora.sdk.*` custom sections).
use crate::artifact::{GcArtifact, read_artifact};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wasm_encoder::{CustomSection, Section};

pub const SECTION_SDK_META: &str = "telora.sdk.meta";
pub const SECTION_SDK_STAGE0: &str = "telora.sdk.stage0";
pub const SDK_VERSION: u32 = 1;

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
    pub gc: GcArtifact,
    pub meta: SdkMetadata,
    pub stage0_wasms: BTreeMap<String, Vec<u8>>,
}

fn append_custom_section(wasm: &[u8], name: &str, data: &[u8]) -> Vec<u8> {
    let mut out = wasm.to_vec();
    CustomSection {
        name: name.into(),
        data: std::borrow::Cow::Borrowed(data),
    }
    .append_to(&mut out);
    out
}

fn encode_stage0_bundle(stage0_wasms: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    let count = u32::try_from(stage0_wasms.len()).map_err(|_| "SDK stage0 bundle overflow")?;
    buf.extend_from_slice(&count.to_le_bytes());
    for (entry, bytes) in stage0_wasms {
        let eb = entry.as_bytes();
        let elen = u32::try_from(eb.len()).map_err(|_| "SDK stage0 entry name too long")?;
        let wlen = u32::try_from(bytes.len()).map_err(|_| "SDK stage0 wasm too large")?;
        buf.extend_from_slice(&elen.to_le_bytes());
        buf.extend_from_slice(eb);
        buf.extend_from_slice(&wlen.to_le_bytes());
        buf.extend_from_slice(bytes);
    }
    Ok(buf)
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

pub fn attach_sdk_sections(
    wasm: &[u8],
    meta: &SdkMetadata,
    stage0_wasms: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<u8>, String> {
    if meta.version != SDK_VERSION {
        return Err(format!("unsupported SDK version {}", meta.version));
    }
    let meta_bytes =
        serde_json::to_vec(meta).map_err(|e| format!("SDK metadata encode: {e}"))?;
    let stage0_bytes = encode_stage0_bundle(stage0_wasms)?;
    let with_meta = append_custom_section(wasm, SECTION_SDK_META, &meta_bytes);
    Ok(append_custom_section(&with_meta, SECTION_SDK_STAGE0, &stage0_bytes))
}

pub fn read_sdk_artifact(wasm: &[u8]) -> Result<SdkArtifact, String> {
    let gc = read_artifact(wasm)?;
    let mut meta: Option<SdkMetadata> = None;
    let mut stage0_wasms: Option<BTreeMap<String, Vec<u8>>> = None;

    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.map_err(|e| format!("invalid SDK WasmGC artifact: {e}"))?;
        if let wasmparser::Payload::CustomSection(sec) = payload {
            match sec.name() {
                SECTION_SDK_META => {
                    if meta.is_some() {
                        return Err("duplicate SDK metadata custom section".into());
                    }
                    let decoded: SdkMetadata = serde_json::from_slice(sec.data())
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
                    stage0_wasms = Some(decode_stage0_bundle(sec.data())?);
                }
                _ => {}
            }
        }
    }

    let meta = meta.ok_or("missing telora.sdk.meta custom section (not an SDK artifact)")?;
    Ok(SdkArtifact {
        gc,
        meta,
        stage0_wasms: stage0_wasms.unwrap_or_default(),
    })
}
