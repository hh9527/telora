//! Fixed `telora_host` import table shared between Host linker and WasmGC codegen.
use crate::types::{TypeRegistry, ref_abstract};
use wasm_encoder::{AbstractHeapType, EntityType, ImportSection, ValType};

pub const IMP_FAIL: u32 = 0;
pub const IMP_FAIL_CODE: u32 = 1;
pub const IMP_WARN: u32 = 2;
pub const IMP_BLAME_NEW: u32 = 3;
pub const IMP_BLAME_ADD_SUBJECT: u32 = 4;
pub const IMP_BLAME_RAISE: u32 = 5;
pub const IMP_BLAME_MESSAGE: u32 = 6;
pub const IMP_BLAME_WITH_MESSAGE: u32 = 7;
pub const IMP_DIAG_ENTER: u32 = 8;
pub const IMP_DIAG_LEAVE_COUNT: u32 = 9;
pub const IMP_DIAG_CAPTURED_SEVERITY: u32 = 10;
pub const IMP_DIAG_CAPTURED_MSG: u32 = 11;
pub const IMP_DIAG_CAPTURED_LOC_COUNT: u32 = 12;
pub const IMP_DIAG_CAPTURED_LOC: u32 = 13;
pub const IMP_DEBUG_EMIT: u32 = 14;
pub const IMP_BYTES_EQ: u32 = 15;
pub const IMP_BYTES_CMP: u32 = 16;
pub const IMP_BYTES_CONCAT: u32 = 17;
pub const IMP_STR_LEN_CHARS: u32 = 18;
pub const IMP_STR_STARTS_WITH: u32 = 19;
pub const IMP_STR_ENDS_WITH: u32 = 20;
pub const IMP_STR_CONTAINS: u32 = 21;
pub const IMP_STR_REPLACE: u32 = 22;
pub const IMP_STR_SPLIT: u32 = 23;
pub const IMP_STR_JOIN: u32 = 24;
pub const IMP_STR_TRANSFORM: u32 = 25;
pub const IMP_INT_TO_STR: u32 = 26;
pub const IMP_FLOAT_TO_STR: u32 = 27;
pub const IMP_PARSE_INT: u32 = 28;
pub const IMP_PARSE_FLOAT: u32 = 29;
pub const IMP_FLOAT_REM: u32 = 30;
pub const IMP_FMT_EMPTY: u32 = 31;
pub const IMP_FMT_WRITE_STR: u32 = 32;
pub const IMP_FMT_WRITE_INT: u32 = 33;
pub const IMP_FMT_WRITE_FLOAT: u32 = 34;
pub const IMP_FMT_ENCODE_JSON_STR: u32 = 35;
pub const IMP_FMT_WRITE_FMT: u32 = 36;
pub const IMP_FMT_RENDER: u32 = 37;
pub const IMP_FMT_EQ: u32 = 38;
pub const IMP_FMT_PREPARE: u32 = 39;
pub const IMP_JSON_PARSE: u32 = 40;
pub const IMP_JSON_STRINGIFY: u32 = 41;
pub const IMP_REGEX_COMPILE: u32 = 42;
pub const IMP_REGEX_IS_MATCH: u32 = 43;
pub const IMP_REGEX_GROUP_SPAN: u32 = 44;
pub const IMP_REGEX_EQ: u32 = 45;
pub const IMP_HASH_SHA256: u32 = 46;
pub const IMP_HASH_NEW: u32 = 47;
pub const IMP_HASH_UPDATE: u32 = 48;
pub const IMP_HASH_FINISH: u32 = 49;
pub const IMP_HASH_EQ: u32 = 50;
pub const IMP_SORT_STRING_PAIRS: u32 = 51;
pub const IMP_PATH_OP: u32 = 52;
pub const IMP_PATH_JOIN: u32 = 53;
pub const IMP_SOURCE_NAME: u32 = 54;
pub const IMP_SOURCE_COORDS: u32 = 55;
pub const IMP_BLAME_FROM_LAST_JSON: u32 = 56;
pub const IMP_SERVICE_REPLY: u32 = 57;
pub const IMP_PUBLISH_INFO: u32 = 58;
pub const IMP_BLAME_WARN: u32 = 59;
pub const IMP_SET_INIT_ROOT: u32 = 60;
pub const IMP_GLOBAL_ENTER: u32 = 61;
pub const IMP_GLOBAL_LEAVE: u32 = 62;
pub const IMP_REGEX_CHECK_FIELDS: u32 = 63;
pub const IMP_FMT_CONCAT: u32 = 64;
pub const IMP_SDK_STAGED_CALL: u32 = 65;
pub const HOST_IMPORT_COUNT: u32 = 66;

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

pub fn append_host_imports(types: &mut TypeRegistry, imports: &mut ImportSection) {
    // `wasmtime::Func::wrap` exports `Rooted<ArrayRef>` as `(ref array)`, `Option<Rooted<ArrayRef>>`
    // as `(ref null array)`, `Rooted<StructRef>` as `(ref struct)`, and `Option<Rooted<StructRef>>`
    // as `(ref null struct)`. Concrete subtype values pass cleanly as arguments; callers cast
    // non-null host returns back to their concrete `TY_*` via `ref.cast`.
    let arr_r = ref_abstract(false, AbstractHeapType::Array);
    let any_arr_r = arr_r;
    let arr_opt = ref_abstract(true, AbstractHeapType::Array);
    let str_r = ref_abstract(false, AbstractHeapType::Struct);
    let bytes_val_r = str_r;
    let int_opt = ref_abstract(true, AbstractHeapType::Struct);
    let float_opt = int_opt;
    let abs_arr = arr_r;
    let abs_struct_opt = int_opt;
    let abs_struct = str_r;
    let any_opt = ref_abstract(true, AbstractHeapType::Any);

    let specs: [(&str, Vec<ValType>, Vec<ValType>); HOST_IMPORT_COUNT as usize] = [
        ("fail", vec![ValType::I64, arr_r, ValType::I32, ValType::I32], vec![]),
        ("fail_code", vec![ValType::I64, ValType::I32], vec![]),
        ("warn", vec![ValType::I64, arr_r, ValType::I32, ValType::I32], vec![]),
        ("blame_new", vec![ValType::I64, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("blame_add_subject", vec![ValType::I32, ValType::I64], vec![]),
        ("blame_raise", vec![ValType::I64, ValType::I32], vec![]),
        ("blame_message", vec![ValType::I32, ValType::I64], vec![str_r]),
        ("blame_with_message", vec![ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![ValType::I32]),
        ("diag_enter", vec![], vec![]),
        ("diag_leave_count", vec![], vec![ValType::I32]),
        ("diag_captured_severity", vec![ValType::I32], vec![ValType::I32]),
        ("diag_captured_msg", vec![ValType::I32], vec![str_r]),
        ("diag_captured_loc_count", vec![ValType::I32], vec![ValType::I32]),
        ("diag_captured_loc", vec![ValType::I32, ValType::I32], vec![ValType::I64]),
        ("debug_emit", vec![ValType::I64, arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32, any_opt, ValType::I32], vec![]),
        ("bytes_eq", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("bytes_cmp", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("bytes_concat", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![arr_r]),
        ("str_len_chars", vec![arr_r, ValType::I32, ValType::I32], vec![ValType::I64]),
        ("str_starts_with", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("str_ends_with", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("str_contains", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("str_replace", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![str_r]),
        ("str_split", vec![arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I32, ValType::I64], vec![any_arr_r]),
        ("str_join", vec![any_arr_r, ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![str_r]),
        ("str_transform", vec![arr_r, ValType::I32, ValType::I32, ValType::I32, ValType::I64, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![str_r]),
        ("int_to_str", vec![ValType::I64, ValType::I64], vec![str_r]),
        ("float_to_str", vec![ValType::F64, ValType::I64], vec![str_r]),
        ("parse_int", vec![arr_r, ValType::I32, ValType::I32, ValType::I64], vec![int_opt]),
        ("parse_float", vec![arr_r, ValType::I32, ValType::I32, ValType::I64], vec![float_opt]),
        ("float_rem", vec![ValType::F64, ValType::F64], vec![ValType::F64]),
        ("fmt_empty", vec![], vec![ValType::I32]),
        ("fmt_write_str", vec![ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("fmt_write_int", vec![ValType::I32, ValType::I64], vec![ValType::I32]),
        ("fmt_write_float", vec![ValType::I32, ValType::F64, ValType::I32], vec![ValType::I32]),
        ("fmt_encode_json_str", vec![ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("fmt_write_fmt", vec![ValType::I32, ValType::I32], vec![ValType::I32]),
        ("fmt_render", vec![ValType::I32, ValType::I64], vec![str_r]),
        ("fmt_eq", vec![ValType::I32, ValType::I32], vec![ValType::I32]),
        ("fmt_prepare", vec![arr_r, ValType::I32, ValType::I32, ValType::I64], vec![arr_opt]),
        ("json_parse", vec![arr_r, ValType::I32, ValType::I32, ValType::I64, ValType::I64], vec![abs_struct_opt]),
        ("json_stringify", vec![abs_struct, ValType::I32, ValType::I64], vec![abs_struct_opt]),
        ("regex_compile", vec![arr_r, ValType::I32, ValType::I32, ValType::I64], vec![ValType::I32]),
        ("regex_is_match", vec![ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("regex_group_span", vec![ValType::I32, arr_r, ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32], vec![ValType::I64]),
        ("regex_eq", vec![ValType::I32, ValType::I32], vec![ValType::I32]),
        ("hash_sha256", vec![arr_r, ValType::I32, ValType::I32, ValType::I64], vec![str_r]),
        ("hash_new", vec![], vec![ValType::I32]),
        ("hash_update", vec![ValType::I32, ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![ValType::I32]),
        ("hash_finish", vec![ValType::I32, ValType::I64], vec![bytes_val_r]),
        ("hash_eq", vec![ValType::I32, ValType::I32], vec![ValType::I32]),
        ("sort_string_pairs", vec![abs_arr, abs_arr, ValType::I32], vec![ValType::I32]),
        ("path_op", vec![ValType::I32, arr_r, ValType::I32, ValType::I32, ValType::I64], vec![abs_struct_opt]),
        ("path_join", vec![any_arr_r, ValType::I32, ValType::I64], vec![str_r]),
        ("source_name", vec![ValType::I64], vec![str_r]),
        ("source_coords", vec![ValType::I64, ValType::I32], vec![ValType::I64]),
        ("blame_from_last_json", vec![], vec![ValType::I32]),
        ("service_reply", vec![str_r, ValType::I32, any_opt, ValType::I32, ValType::I64], vec![str_r]),
        ("publish_info", vec![ValType::I32, str_r, str_r], vec![ValType::I32]),
        ("blame_warn", vec![ValType::I64, ValType::I32], vec![]),
        ("set_init_root", vec![ValType::I32], vec![]),
        ("global_enter", vec![ValType::I32], vec![]),
        ("global_leave", vec![], vec![]),
        ("regex_check_fields", vec![ValType::I64, ValType::I32, any_arr_r], vec![ValType::I32]),
        ("fmt_concat", vec![abs_arr, ValType::I32, ValType::I32, abs_arr, ValType::I32, ValType::I32], vec![ValType::I32]),
        ("sdk_staged_call", vec![arr_r, ValType::I32, ValType::I32, abs_struct, abs_struct, ValType::I64], vec![abs_struct_opt]),
    ];

    for (name, params, results) in specs {
        let fn_ty = types.alloc_fn_type(params, results);
        imports.import("telora_host", name, EntityType::Function(fn_ty));
    }
}
