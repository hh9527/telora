//! Pure-WasmGC JSON byte-buffer writer (`buffer`), direct typed JSON encoder (`direct`),
//! and `Special::JsonSink` exit specialization (`sink`).
mod buffer;
mod direct;
mod sink;

pub(crate) use buffer::*;
pub(crate) use direct::*;
pub(crate) use sink::*;
