//! Pure-Rust shared host core for Telora WasmGC (wasmtime and wasm32-unknown-unknown hosts).
pub use telora_data::data_plan as data_format;
pub mod error_codes;
pub mod host_util;
pub mod json_text;
pub mod loc;
pub mod state;
