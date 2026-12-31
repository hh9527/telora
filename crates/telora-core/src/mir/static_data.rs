//! Evaluated compile-time `static` data value representation (backend-agnostic).
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StaticValue {
    Int(i64),
    FloatBits(u64),
    Bool(bool),
    Unit,
    String(String),
    Bytes(Vec<u8>),
    Tuple(Vec<StaticValue>),
    Newtype(Box<StaticValue>),
    /// Field values in canonical `TypeLayout` field order.
    Record(Vec<StaticValue>),
    Enum {
        variant: u32,
        payload: Option<Box<StaticValue>>,
    },
    Array(Vec<StaticValue>),
    /// Sorted `(key, value)` pairs in canonical map order.
    Dict(Vec<(StaticValue, StaticValue)>),
}
