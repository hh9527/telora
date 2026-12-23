//! Reference WasmGC artifact runner.
mod artifact;
pub mod transport;
use anyhow::{Result, ensure};
pub use artifact::Publication;
use std::time::Instant;
use telora_wasm_gc::transform::GcTransformSession;

#[derive(Debug)]
pub struct InitializationError {
    pub diagnostics: Vec<serde_json::Value>,
}

impl std::fmt::Display for InitializationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("service initialization failed")
    }
}

impl std::error::Error for InitializationError {}

pub struct SourceInput {
    pub name: String,
    pub data: Vec<u8>,
    /// 1 = JSON, 2 = YAML, 3 = TOML.
    pub format: u32,
}

#[derive(Clone, Copy, Default)]
pub struct Options {
    pub initialization_fuel: Option<u64>,
    pub request_fuel: Option<u64>,
    pub memory_limit: Option<usize>,
}

#[derive(Default, serde::Serialize)]
pub struct Timings {
    pub metadata_ms: f64,
    pub module_ms: f64,
    pub instance_ms: f64,
    pub initialize_ms: f64,
    pub reset_ms: f64,
    pub request_ms: f64,
}

#[derive(serde::Serialize)]
pub struct Usage {
    pub fuel_limit: u64,
    pub fuel_consumed: u64,
    pub memory_bytes: usize,
    pub memory_limit_bytes: usize,
}

pub struct Runner {
    session: GcTransformSession,
    pub publication: Publication,
    pub timings: Timings,
}

impl Runner {
    pub fn load(bytes: &[u8], options: Options) -> Result<Self> {
        let now = Instant::now();
        let artifact = artifact::Artifact::read(bytes)?;
        let metadata_ms = now.elapsed().as_secs_f64() * 1000.;
        let initialization_fuel = fuel_override(
            artifact.publication.initialization_fuel,
            options.initialization_fuel,
        )?;
        let request_fuel = fuel_override(artifact.publication.request_fuel, options.request_fuel)?;
        let memory_limit = options
            .memory_limit
            .unwrap_or(usize::try_from(artifact.publication.memory_limit)?);
        ensure!(memory_limit > 0, "execution limits must be positive");
        let now = Instant::now();
        let session = GcTransformSession::load(bytes, initialization_fuel, request_fuel, memory_limit)
            .map_err(anyhow::Error::msg)?;
        let instance_ms = now.elapsed().as_secs_f64() * 1000.;
        Ok(Self {
            session,
            publication: artifact.publication,
            timings: Timings {
                metadata_ms,
                instance_ms,
                ..Default::default()
            },
        })
    }

    pub fn initialize(&mut self, sources: &[SourceInput]) -> Result<Vec<serde_json::Value>> {
        let now = Instant::now();
        let mut triples = Vec::with_capacity(sources.len());
        for s in sources {
            let format = telora_wasm_gc::artifact::GcDataFormat::from_code(s.format)
                .ok_or_else(|| anyhow::anyhow!("unknown data source format code {}", s.format))?;
            triples.push((s.name.as_str(), format, s.data.as_slice()));
        }
        let outcome = self
            .session
            .initialize_with_formats(&triples)
            .map_err(anyhow::Error::msg)?;
        self.timings.initialize_ms = now.elapsed().as_secs_f64() * 1000.;
        if !outcome.success {
            return Err(InitializationError {
                diagnostics: outcome.diagnostics,
            }
            .into());
        }
        Ok(outcome.diagnostics)
    }

    pub fn request(&mut self, input: &[u8]) -> Result<Vec<u8>> {
        let now = Instant::now();
        let reply = self.session.transform(input).map_err(anyhow::Error::msg)?;
        self.timings.request_ms = now.elapsed().as_secs_f64() * 1000.;
        Ok(reply)
    }

    pub fn reset(&mut self) -> Result<()> {
        let now = Instant::now();
        self.session.reset().map_err(anyhow::Error::msg)?;
        self.timings.reset_ms = now.elapsed().as_secs_f64() * 1000.;
        Ok(())
    }

    pub fn usage(&self) -> Usage {
        let u = self.session.usage();
        Usage {
            fuel_limit: u.fuel_limit,
            fuel_consumed: u.fuel_consumed,
            memory_bytes: 0,
            memory_limit_bytes: u.memory_limit_bytes,
        }
    }
}

fn fuel_override(published: u64, millions: Option<u64>) -> Result<u64> {
    millions.map_or(Ok(published), |n| {
        n.checked_mul(1_000_000)
            .filter(|&fuel| fuel != 0)
            .ok_or_else(|| anyhow::anyhow!("fuel budget must be positive and fit u64"))
    })
}

#[cfg(test)]
mod fuel_override_tests {
    #[test]
    fn overrides_published_fuel_in_millions() {
        assert_eq!(
            super::fuel_override(5_000_000_000, None).unwrap(),
            5_000_000_000
        );
        assert_eq!(
            super::fuel_override(5_000_000_000, Some(2500)).unwrap(),
            2_500_000_000
        );
        assert!(super::fuel_override(1, Some(0)).is_err());
        assert!(super::fuel_override(1, Some(u64::MAX)).is_err());
    }
}
