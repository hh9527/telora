//! Telora WasmGC compiler backend + deterministic Wasmtime Copying-GC runtime (RFC 0324).
pub mod codegen;
pub mod emit;
pub mod emit_codec;
pub mod emit_codec_decode;
pub mod emit_collections;
pub mod emit_expr;
pub mod emit_natives;
pub mod emit_natives_coll;
pub mod emit_ops;
pub mod emit_parse;
pub mod emit_pat;
pub mod host;
pub mod host_abi;
pub mod host_json;
pub mod loc;
pub mod output;
pub mod plan;
pub mod poc;
pub mod session;
pub mod types;

pub use codegen::{CompiledGcModule, compile_export};
pub use host::GcRuntimeConfig;
pub use output::{GcDiagnostic, GcSourceLoc, GcSourcePoint, GcValue};
pub use session::{GcCompiled, GcEngine, GcEvalOutcome, GcSession};

#[cfg(test)]
mod tests;
