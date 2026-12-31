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
mod emit_lexer;
pub mod emit_natives;
pub mod emit_natives_coll;
pub mod emit_ops;
mod emit_opt;
pub mod emit_parse;
mod emit_parser;
pub mod emit_pat;
pub mod emit_quote;
mod emit_regex_dfa;
pub mod emit_seq;
pub mod emit_staged;
mod emit_static;
mod emit_tco;
mod emit_unboxed;
#[cfg(feature = "runtime")]
pub mod host;
pub mod host_abi;
#[cfg(feature = "runtime")]
pub mod host_encode;
#[cfg(feature = "runtime")]
pub mod host_json;
#[cfg(feature = "runtime")]
mod host_json_fast;
pub mod host_util;
pub mod js_json_trampolines;
pub mod js_trampolines;
pub mod json_text;
pub mod loc;
#[cfg(feature = "runtime")]
pub mod output;
pub mod plan;
#[cfg(feature = "runtime")]
pub mod poc;
mod runtime_helpers;
pub mod sdk;
#[cfg(feature = "runtime")]
pub mod sdk_build;
#[cfg(feature = "runtime")]
pub mod sdk_host;
#[cfg(feature = "runtime")]
pub mod session;
#[cfg(feature = "runtime")]
pub mod static_eval;
#[cfg(feature = "runtime")]
pub mod testing;
#[cfg(feature = "runtime")]
pub mod transform;
#[cfg(feature = "runtime")]
pub mod type_fn;
pub mod types;

pub use codegen::{
    CompiledGcModule, compile_check, compile_export, compile_service, compile_tests,
    compile_transient,
};
#[cfg(feature = "runtime")]
pub use auto_impl::PluginLimits;
#[cfg(feature = "runtime")]
pub use host::{GcDebugEvent, GcRuntimeConfig};
#[cfg(feature = "runtime")]
pub use output::{GcDiagnostic, GcInitOrigin, GcSourceLoc, GcSourcePoint, GcValue};
#[cfg(feature = "runtime")]
pub use session::{GcCompiled, GcEngine, GcEvalOutcome, GcSession};

#[cfg(all(test, feature = "runtime"))]
mod tests;
