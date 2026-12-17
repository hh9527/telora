//! Minimal WasmGC publication envelope reader.
use anyhow::Result;
pub use telora_wasm_gc::artifact::GcPublication as Publication;

pub(crate) struct Artifact {
    pub publication: Publication,
}

impl Artifact {
    pub fn read(bytes: &[u8]) -> Result<Self> {
        let parsed = telora_wasm_gc::artifact::read_artifact(bytes).map_err(anyhow::Error::msg)?;
        let publication = parsed
            .publication
            .ok_or_else(|| anyhow::anyhow!("not a telora WasmGC build artifact"))?;
        Ok(Self { publication })
    }
}
