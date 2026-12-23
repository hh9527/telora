//! Self-contained WasmGC publication artifact format (`telora.gc.*` custom sections).
use crate::types::Manifest;
use serde::{Deserialize, Serialize};
use wasm_encoder::{CustomSection, Section};

pub const SECTION_MANIFEST: &str = "telora.gc.manifest";
pub const SECTION_DATA: &str = "telora.gc.data";
pub const SECTION_BUILD: &str = "telora.gc.build";
pub const PUBLICATION_VERSION: u32 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GcDataFormat {
    #[default]
    Json,
    Yaml,
    Toml,
}

impl GcDataFormat {
    pub fn to_data_plan(self) -> telora_data::data_plan::Format {
        match self {
            Self::Json => telora_data::data_plan::Format::Json,
            Self::Yaml => telora_data::data_plan::Format::Yaml,
            Self::Toml => telora_data::data_plan::Format::Toml,
        }
    }

    pub fn from_data_plan(format: telora_data::data_plan::Format) -> Self {
        match format {
            telora_data::data_plan::Format::Json => Self::Json,
            telora_data::data_plan::Format::Yaml => Self::Yaml,
            telora_data::data_plan::Format::Toml => Self::Toml,
        }
    }

    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Json),
            2 => Some(Self::Yaml),
            3 => Some(Self::Toml),
            _ => None,
        }
    }

    pub fn to_code(self) -> u32 {
        match self {
            Self::Json => 1,
            Self::Yaml => 2,
            Self::Toml => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GcPublication {
    pub version: u32,
    pub initialization_fuel: u64,
    pub request_fuel: u64,
    pub memory_limit: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GcBundledData {
    pub symbol: u32,
    pub name: String,
    #[serde(default)]
    pub format: GcDataFormat,
    #[serde(alias = "json_bytes")]
    pub bytes: Vec<u8>,
}

pub struct GcArtifact {
    pub publication: Option<GcPublication>,
    pub manifest: Manifest,
    pub bundled_data: Vec<GcBundledData>,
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

pub fn attach_data(wasm: &[u8], data: &[GcBundledData]) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Ok(wasm.to_vec());
    }
    let payload = serde_json::to_vec(data).map_err(|e| format!("WasmGC data encode: {e}"))?;
    Ok(append_custom_section(wasm, SECTION_DATA, &payload))
}

pub fn finish_publication(wasm: &[u8], pub_meta: &GcPublication) -> Result<Vec<u8>, String> {
    if pub_meta.version != PUBLICATION_VERSION
        || pub_meta.initialization_fuel == 0
        || pub_meta.request_fuel == 0
        || pub_meta.memory_limit == 0
    {
        return Err("WasmGC invalid publication limits or version".into());
    }
    let payload =
        serde_json::to_vec(pub_meta).map_err(|e| format!("WasmGC build metadata encode: {e}"))?;
    Ok(append_custom_section(wasm, SECTION_BUILD, &payload))
}

pub fn read_artifact(wasm: &[u8]) -> Result<GcArtifact, String> {
    let mut manifest: Option<Manifest> = None;
    let mut publication: Option<GcPublication> = None;
    let mut bundled_data: Option<Vec<GcBundledData>> = None;

    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.map_err(|e| format!("invalid WasmGC artifact: {e}"))?;
        if let wasmparser::Payload::CustomSection(sec) = payload {
            match sec.name() {
                SECTION_MANIFEST => {
                    if manifest.is_some() {
                        return Err("duplicate WasmGC manifest".into());
                    }
                    manifest = Some(
                        serde_json::from_slice(sec.data())
                            .map_err(|e| format!("invalid WasmGC manifest: {e}"))?,
                    );
                }
                SECTION_BUILD => {
                    if publication.is_some() {
                        return Err("duplicate WasmGC build metadata".into());
                    }
                    let meta: GcPublication = serde_json::from_slice(sec.data())
                        .map_err(|e| format!("invalid WasmGC build metadata: {e}"))?;
                    if meta.version != PUBLICATION_VERSION {
                        return Err(format!("unsupported WasmGC publication version {}", meta.version));
                    }
                    if meta.initialization_fuel == 0
                        || meta.request_fuel == 0
                        || meta.memory_limit == 0
                    {
                        return Err("invalid WasmGC execution limits".into());
                    }
                    publication = Some(meta);
                }
                SECTION_DATA => {
                    if bundled_data.is_some() {
                        return Err("duplicate WasmGC data bundle".into());
                    }
                    bundled_data = Some(
                        serde_json::from_slice(sec.data())
                            .map_err(|e| format!("invalid WasmGC data bundle: {e}"))?,
                    );
                }
                _ => {}
            }
        }
    }

    let manifest = manifest.ok_or("missing WasmGC manifest custom section")?;
    Ok(GcArtifact {
        publication,
        manifest,
        bundled_data: bundled_data.unwrap_or_default(),
    })
}
