//! Error code constants and diagnostic messages shared across WasmGC hosts.

pub const ERROR_OVERFLOW: i32 = 1;
pub const ERROR_DIVISION: i32 = 2;
pub const ERROR_CYCLE: i32 = 3;
pub const ERROR_INDEX: i32 = 4;
pub const ERROR_KEY: i32 = 5;
pub const ERROR_MATCH: i32 = 7;
pub const ERROR_DATA: i32 = 8;
pub const ERROR_UNINITIALIZED_CALL: i32 = 10;
pub const ERROR_UNINITIALIZED_FUNCTION: i32 = 11;
pub const ERROR_CALL_DEPTH: i32 = 12;

pub fn error_code_message(code: i32) -> &'static str {
    match code {
        ERROR_OVERFLOW => "integer overflow",
        ERROR_DIVISION => "division by zero",
        ERROR_CYCLE => "initialization dependency cycle (cyclic demand)",
        ERROR_INDEX => "OutOfRange: array index out of bounds",
        ERROR_KEY => "dictionary key is absent",
        ERROR_MATCH => "no match arm accepted the value",
        ERROR_DATA => "data module has not been injected before initialization",
        ERROR_UNINITIALIZED_CALL => "function called before its declaration was initialized",
        ERROR_UNINITIALIZED_FUNCTION => "cannot copy an uninitialized function",
        ERROR_CALL_DEPTH => "call stack exhausted",
        _ => "runtime error",
    }
}
