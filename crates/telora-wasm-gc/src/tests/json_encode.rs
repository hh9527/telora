//! Parity and correctness tests for pure-WasmGC `json::stringify(Value)` (L1),
//! `json::encode` / fused `json::stringify(codec::encode(..))` (L2), and custom `impl Encode`.
use super::{eval_main, eval_val};
use crate::GcValue;

#[test]
fn stringify_value_primitives_escapes_utf8_and_large_buffer() {
    let src = r#"
use std::json as json;
use std::value::{ Value };
use std::string as string;

def rep: Fn(String, Int) -> String = fn(s, n) {
    if n <= 0 {
        ""
    } else {
        string::join([s, rep(s, n - 1)], "")
    }
};

pub def answer: String = {
    let esc = json::parse("\"hi \\\"\\\\\\n\\r\\t\\b\\f\\u0001\\u001f中文\"").unwrap!();
    let kobj = json::parse("{\"k\\\"1\":{}}").unwrap!();
    let len_ok = string::length("") == 0
        && string::length("abc") == 3
        && string::length("a中文🚀") == 4;
    let v = Value::Object({
        z_arr: Value::Array([
            Value::None,
            Value::True,
            Value::False,
            Value::Int(0),
            Value::Int(-1),
            Value::Int(-9223372036854775807 - 1),
            Value::Int(9223372036854775807),
            Value::Float(0.0),
            Value::Float(-0.0),
            Value::Float(3.5),
        ]),
        a_str: esc,
        k: kobj,
        empty: Value::Array([]),
        big: Value::String(rep("abcdef", 60)),
    });
    if len_ok { json::stringify(v) } else { "bad-len" }
};
"#;
    let expected_big = "abcdef".repeat(60);
    let expected = format!(
        r#"{{"a_str":"hi \"\\\n\r\t\b\f\u0001\u001f中文","big":"{expected_big}","empty":[],"k":{{"k\"1":{{}}}},"z_arr":[null,true,false,0,-1,-9223372036854775808,9223372036854775807,0,-0,3.5]}}"#
    );
    assert_eq!(eval_val(src), GcValue::String(expected));
}

#[test]
fn stringify_value_errors_preserve_origin_and_pretty_works() {
    let bytes_src = r#"
use std::json as json;
use std::value::{ Value };

pub def answer: String = json::stringify(Value::Bytes(b"Hi"));
"#;
    let bytes_out = eval_main(bytes_src);
    assert!(bytes_out.value.is_none());
    assert!(
        bytes_out
            .diagnostics
            .iter()
            .any(|d| d.message.contains("Value.Bytes cannot be emitted as semantic JSON")
                && !d.locs.is_empty()),
        "expected Value.Bytes diagnostic with origin, got {:?}",
        bytes_out.diagnostics
    );

    let date_src = r#"
use std::json as json;
use std::value::{ Value };

pub def answer: String = json::stringify(Value::LocalDate("2024-02-29"));
"#;
    let date_out = eval_main(date_src);
    assert!(date_out.value.is_none());
    assert!(
        date_out
            .diagnostics
            .iter()
            .any(|d| d.message.contains("JSON cannot encode temporal values")
                && !d.locs.is_empty()),
        "expected temporal diagnostic with origin, got {:?}",
        date_out.diagnostics
    );

    let pretty_src = r#"
use std::json as json;
use std::value::{ Value };

pub def answer: String = json::stringify_pretty(2)(Value::Object({ b: Value::Int(2), a: Value::Int(1) }));
"#;
    assert_eq!(
        eval_val(pretty_src),
        GcValue::String("{\n  \"a\": 1,\n  \"b\": 2\n}".into())
    );
}

#[test]
fn direct_json_encode_and_fused_stringify_cover_all_shapes() {
    let src = r#"
use std::codec as codec;
use std::json as json;
use std::fmt as fmt;
use std::string as string;
use std::value::{ Value };

@json::rename_all(json::RenameCase::CamelCase)
type Config = struct {
    server_host: String,
    port_num: Int,
    ratio: Float,
    enabled: Bool,
    opt_tag: Option(String),
    meta: Value,
    pair: (Int, Bool),
};

@json::rename_all(json::RenameCase::CamelCase)
type Mode = enum {
    FastMode,
    CustomLimit(Int),
};

@json::untagged
type Flex = enum {
    Num(Int),
    Text(String),
    Empty,
};

type Label = struct(String);

type Tree = enum {
    Leaf(Int),
    Node((Tree, Tree)),
};

@string::encode_by_display
type Pair = struct {
    left: Int,
    right: String,
};
impl fmt::Display for Pair {
    def fmt = fn(self, f) {
        let f1 = fmt::write_int(f, self.left);
        let f2 = fmt::write_str(f1, ":");
        fmt::write_str(f2, self.right)
    };
};

pub def answer: String = {
    let cfg: Config = {
        server_host: "loc\"al",
        port_num: 8080,
        ratio: 1.5,
        enabled: True,
        opt_tag: Some("v1"),
        meta: Value::Object({ z: Value::Int(1), a: Value::None }),
        pair: (7, False),
    };
    let s1 = json::encode(cfg);
    let s2 = json::stringify(codec::encode(cfg));
    let enc_fn: Fn(Config) -> String = json::encode@[Config];
    let s3 = enc_fn(cfg);
    let expected_cfg = "{\"enabled\":true,\"meta\":{\"a\":null,\"z\":1},\"optTag\":\"v1\",\"pair\":[7,false],\"portNum\":8080,\"ratio\":1.5,\"serverHost\":\"loc\\\"al\"}";

    let m1 = json::encode(Mode::FastMode);
    let m2 = json::encode(Mode::CustomLimit(9));
    let f1 = json::encode(Flex::Num(42));
    let f2 = json::encode(Flex::Text("ok"));
    let f3 = json::encode(Flex::Empty);
    let u = json::encode(());
    let l = json::encode(Label("hi"));
    let d: Dict(Int) = { b: 2, a: 1 };
    let ds = json::encode(d);
    let arr = json::encode([1, 2, 3]);
    let res: Result(Int, String) = Ok(5);
    let rs = json::encode(res);
    let tr = json::encode(Tree::Node((Tree::Leaf(1), Tree::Leaf(2))));
    let pr = json::encode({ left: 12, right: "ab" }.ty!(Pair));
    let rt_ok = match json::decode@[Config](s1) {
        Ok(c) => c == cfg,
        Err(_) => False,
    };

    if !(s1 == expected_cfg) { "s1" }
    else if !(s2 == expected_cfg) { "s2" }
    else if !(s3 == expected_cfg) { "s3" }
    else if !(m1 == "\"fastMode\"") { "m1" }
    else if !(m2 == "{\"customLimit\":9}") { "m2" }
    else if !(f1 == "42") { "f1" }
    else if !(f2 == "\"ok\"") { "f2" }
    else if !(f3 == "null") { "f3" }
    else if !(u == "[]") { "u" }
    else if !(l == "\"hi\"") { "l" }
    else if !(ds == "{\"a\":1,\"b\":2}") { "ds" }
    else if !(arr == "[1,2,3]") { "arr" }
    else if !(rs == "{\"Ok\":5}") { "rs" }
    else if !(tr == "{\"Node\":[{\"Leaf\":1},{\"Leaf\":2}]}") { "tr" }
    else if !(pr == "\"12:ab\"") { "pr" }
    else if !rt_ok { "rt_ok" }
    else { "OK" }
};
"#;
    assert_eq!(eval_val(src), GcValue::String("OK".into()));
}

#[test]
fn direct_json_encode_respects_custom_encode_impl() {
    let src = r#"
use std::codec as codec;
use std::json as json;
use std::value::{ Value };

type Secret = struct { raw: Int };

impl codec::Encode for Secret {
    def encode = fn(self) {
        Value::Object({ masked: Value::Int(self.raw * 10) })
    };
};

pub def answer: Bool = {
    let s: Secret = { raw: 7 };
    let via_encode = json::encode(s);
    let via_fused = json::stringify(codec::encode(s));
    via_encode == "{\"masked\":70}"
        && via_fused == "{\"masked\":70}"
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}
