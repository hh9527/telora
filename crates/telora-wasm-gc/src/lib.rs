//! Telora WasmGC compiler backend + deterministic Wasmtime Copying-GC runtime (RFC 0324).
pub mod artifact;
pub mod auto_impl;
pub mod codegen;
pub mod emit;
pub mod emit_codec;
pub mod emit_codec_decode;
pub mod emit_collections;
pub mod emit_expr;
mod emit_json_decode;
mod emit_json_encode;
mod emit_json_parse;
pub mod emit_natives;
pub mod emit_natives_coll;
pub mod emit_ops;
mod emit_opt;
pub mod emit_parse;
pub mod emit_pat;
pub mod emit_quote;
mod emit_regex_dfa;
pub mod emit_seq;
pub mod emit_staged;
mod emit_unboxed;
pub mod host;
pub mod host_abi;
pub mod host_encode;
pub mod host_json;
mod host_json_fast;
pub mod host_util;
pub mod js_trampolines;
pub mod json_text;
pub mod loc;
pub mod output;
pub mod plan;
pub mod poc;
mod runtime_helpers;
pub mod sdk;
pub mod sdk_build;
pub mod sdk_host;
pub mod session;
pub mod testing;
pub mod transform;
pub mod type_fn;
pub mod types;

pub use codegen::{
    CompiledGcModule, compile_check, compile_export, compile_service, compile_tests,
    compile_transient,
};
pub use host::{GcDebugEvent, GcRuntimeConfig};
pub use output::{GcDiagnostic, GcInitOrigin, GcSourceLoc, GcSourcePoint, GcValue};
pub use session::{GcCompiled, GcEngine, GcEvalOutcome, GcSession};

#[cfg(test)]
mod tests;
