//! Core Telora language runtime tests executed on WasmGC.
use super::{compile_export_cfg, eval_main, eval_val};
use crate::{GcRuntimeConfig, GcSession, GcValue};

#[test]
fn scalars_arithmetic_errors_and_short_circuit() {
    assert_eq!(
        eval_val("pub def answer: Int = (10 + 32) * 2 - 42 / 2 + 7 % 4;"),
        GcValue::Int(66)
    );
    assert_eq!(
        eval_val("pub def answer: Float = 1.5 + 2.5 * 3.0 - 1.0 / 2.0;"),
        GcValue::Float(8.5)
    );
    // Short-circuit && prevents division by zero on RHS
    assert_eq!(
        eval_val("pub def answer: Bool = False && (1 / 0 == 0);"),
        GcValue::Bool(false)
    );
    assert_eq!(
        eval_val("pub def answer: Bool = True || (1 / 0 == 0);"),
        GcValue::Bool(true)
    );
    // Overflow & division by zero report clean language failures
    let ov = eval_main("pub def answer: Int = 9223372036854775807 + 1;");
    assert!(ov.value.is_none());
    assert!(!ov.diagnostics.is_empty());

    let dz = eval_main("pub def answer: Int = 10 / 0;");
    assert!(dz.value.is_none());
    assert!(!dz.diagnostics.is_empty());

    let nf = eval_main("pub def answer: Float = 1.0 / 0.0;");
    assert!(nf.value.is_none());
    assert!(nf.diagnostics.iter().any(|d| d.message.contains("NonFiniteFloat")));
}

#[test]
fn strings_and_interpolation_work() {
    assert_eq!(
        eval_val(
            r#"
use std::string as string;
def parts: Array(String) = string::split("hello,telora,gc", ",");
def joined: String = string::join(parts, "-");
def chars_n: Int = string::length("中文🙂");
pub def answer: String = `\{joined}#\{chars_n}`;
"#
        ),
        GcValue::String("hello-telora-gc#3".into())
    );
    assert_eq!(
        eval_val(
            r#"
use std::string as string;
pub def answer: Bool =
    string::starts_with("abcdef", "abc")
    && string::ends_with("abcdef", "def")
    && string::contains("abcdef", "cd")
    && string::replace("foo bar foo", "foo", "baz") == "baz bar baz";
"#
        ),
        GcValue::Bool(true)
    );
    assert_eq!(
        eval_val(
            r#"
def name: String = "Ada";
def s: String = """
    | hi  \
    |   \t\x41
    """;
def raw: String = r"""
    | \d+ and """
    """;
def tmpl: String = ```
    | hello \{name}
    | ```ok```
    ```;
def b: Bytes = b"""
    | ab  \
    | cd
    """;
pub def answer: Bool =
    s == "hi  \n  \tA"
    && raw == "\\d+ and \"\"\""
    && tmpl == "hello Ada\n```ok```"
    && b == b"ab  \ncd";
"#
        ),
        GcValue::Bool(true)
    );
}

#[test]
fn arrays_spread_hofs_and_persistent_push() {
    assert_eq!(
        eval_val(
            r#"
use std::array as array;
def base: Array(Int) = [1, 2];
def xs: Array(Int) = [0, ...base, 3];
def doubled: Array(Int) = array::map(xs, fn(x) { x * 2 });
def evens: Array(Int) = array::filter(doubled, fn(x) { x > 2 });
pub def answer: Int = array::fold(evens, 0, fn(acc, x) { acc + x });
"#
        ),
        GcValue::Int(10)
    );

    // Persistent O(1) push must never corrupt older forked array versions!
    assert_eq!(
        eval_val(
            r#"
use std::array as array;
def a: Array(Int) = array::push([], 1);
def b: Array(Int) = array::push(a, 2);
def c: Array(Int) = array::push(b, 3);
def branch: Array(Int) = array::push(a, 9);
def d: Array(Int) = array::push(c, 4);
pub def answer: Array(Array(Int)) = [a, b, c, branch, d];
"#
        ),
        GcValue::Array(vec![
            GcValue::Array(vec![GcValue::Int(1)]),
            GcValue::Array(vec![GcValue::Int(1), GcValue::Int(2)]),
            GcValue::Array(vec![GcValue::Int(1), GcValue::Int(2), GcValue::Int(3)]),
            GcValue::Array(vec![GcValue::Int(1), GcValue::Int(9)]),
            GcValue::Array(vec![
                GcValue::Int(1),
                GcValue::Int(2),
                GcValue::Int(3),
                GcValue::Int(4),
            ]),
        ])
    );

    // fold_control, zip, enumerate, flat_map, concat, any, all, find
    assert_eq!(
        eval_val(
            r#"
use std::array as array;
def fc: FoldControl(Int, String) = array::fold_control([1, 2, 3, 4], 0, fn(acc, x) {
    if acc + x > 4 { FoldControl::Break("stopped") } else { FoldControl::Continue(acc + x) }
});
def z: Array((Int, String)) = match array::zip([1, 2], ["a", "b"]) {
    Some(v) => v,
    None => [],
};
def fm: Array(Int) = array::flat_map(z, fn(p) { [p.0, p.0 * 10] });
pub def answer: Bool =
    fc == FoldControl::Break("stopped")
    && array::concat([[1], [2, 3]]) == [1, 2, 3]
    && fm == [1, 10, 2, 20]
    && array::any(fm, fn(x) { x == 20 })
    && array::all(fm, fn(x) { x > 0 })
    && array::find(fm, fn(x) { x > 10 }) == Some(20);
"#
        ),
        GcValue::Bool(true)
    );
}

#[test]
fn dicts_and_maps_work() {
    let dict_res = super::eval_main(
        r#"
use std::dict as dict;
def d1: Dict(Int) = {b: 2, a: 1};
def d2: Dict(Int) = {...d1, b: 20, c: 30};
def d3: Dict(Int) = dict::from_pairs([("x", 5), ("y", 6)]);
pub def answer: Int =
    d2.a + d2["b"] + d2.c + dict::fold(d3, 0, fn(acc, _k, v) { acc + v });
"#,
    );
    assert_eq!(dict_res.value, Some(GcValue::Int(62)), "dict_res={dict_res:?}");

    assert_eq!(eval_val(
        r#"use std::map as map; pub def answer: Int = map::length(map::from_pairs([(2, "two"), (1, "one")]));"#
    ), GcValue::Int(2));
    assert_eq!(eval_val(
        r#"use std::map as map; def m1: Map(Int, String) = map::from_pairs([(2, "two"), (1, "one")]); pub def answer: Option(String) = map::get(map::remove(map::insert(m1, 3, "three"), 2), 2);"#
    ), GcValue::Enum("None".into(), None));

    let (eng, comp) = compile_export_cfg(
        r#"
use std::map as map;
def m1: Map(Int, String) = map::from_pairs([(2, "two"), (1, "one")]);
def m2: Map(Int, String) = map::insert(m1, 3, "three");
def m3: Map(Int, String) = map::remove(m2, 2);
pub def answer: Bool =
    map::length(m3) == 2
    && map::get(m3, 1) == Some("one")
    && map::get(m3, 2) == None
    && map::get(m3, 3) == Some("three");
"#,
        "answer",
        GcRuntimeConfig::default(),
    )
    .expect("compile map");
    let map_res = GcSession::eval(&eng, &comp).expect("eval map");
    assert_eq!(map_res.value, Some(GcValue::Bool(true)), "map_res={map_res:?}");
}

#[test]
fn records_updates_projections_enums_and_patterns() {
    assert_eq!(
        eval_val(
            r#"
type ProjA = struct {a: Int};
type Inner = struct {x: Int, y: Int};
type Expr = enum { Num(Int), Pair(Inner), Empty };

def describe: Fn(Expr) -> Option(Int) = fn(e) {
    match e {
        Expr::Num(n) if n > 10 => Some(n),
        Expr::Num(n) => Some(n + 1),
        Expr::Pair({x, y: yy}) => Some(x + yy),
        Expr::Empty => None,
    }
};

def combine: Fn(Expr, Expr) -> Option(Int) = fn(a, b) {
    let va = describe(a)?;
    let vb = describe(b)?;
    Some(va + vb)
};

pub def answer: Int = {
    let p: Inner = {x: 3, y: 4};
    let p2: Inner = p <~ {x: 10};
    let proj: ProjA = p2.{x as a};
    let opt = combine(Expr::Num(5), Expr::Pair(p2));
    let res = if let Some(v) = opt { v } else { 0 };
    res + proj.a
};
"#
        ),
        GcValue::Int(30)
    );
}

#[test]
fn recursive_closures_local_generics_and_tail_calls_in_2mb_heap() {
    let cfg = GcRuntimeConfig {
        fuel_budget: 200_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let src = r#"
def mutual: Fn(Int) -> Int = fn(n) {
    def even: Fn(Int, Int) -> Int = fn(k, acc) {
        if k == 0 { acc } else { odd(k - 1, acc + 1) }
    };
    def odd: Fn(Int, Int) -> Int = fn(k, acc) {
        if k == 0 { acc } else { even(k - 1, acc + 1) }
    };
    even(n, 0)
};

def id_wrap: for(T) Fn(T) -> (T, Int) = fn(x) {
    def inner: for(U) Fn(U) -> U = fn(u) { u };
    (inner(x), 1)
};

pub def answer: Int = mutual(50000) + id_wrap(41).0 + id_wrap("hi").1;
"#;
    let outcome = super::eval_export_with_cfg(src, "answer", cfg).expect("eval tail/mutual");
    assert_eq!(outcome.value, Some(GcValue::Int(50042)));
}

#[test]
fn construction_checks_diagnostics_and_warnings() {
    let ok_src = r#"
@check(fn(value) {
    if value.x > 0 {
        let ignored: Option(Int) = warn!(blame!("non-zero check", value.x));
        Ok(())
    } else {
        Err(blame!("must be positive", value.x))
    }
})
type Pos = struct {x: Int};
pub def answer: Pos = {x: 42};
"#;
    let outcome = eval_main(ok_src);
    assert!(matches!(outcome.value, Some(GcValue::Record(_))));
    assert_eq!(outcome.diagnostics.len(), 1);
    assert_eq!(outcome.diagnostics[0].severity, 1);
    assert_eq!(outcome.diagnostics[0].message, "non-zero check");

    let diag_src = r#"
use std::_rt as rt;
@check(fn(v) {
    if v.x > 0 { Ok(()) } else { Err(blame!("must be positive", v.x)) }
})
type Pos = struct {x: Int};
def build_pos: Fn(Int) -> Pos = fn(x) { {x: x} };
pub def answer: Int = {
    let wrap = rt::with_diagnostics(build_pos);
    let r1 = match wrap(10) { Ok((p, _)) => p.x, Err(_) => 0 };
    let r2 = match wrap(-5) {
        Ok(_) => 0,
        Err(ds) => match ds[0].severity {
            rt::Severity::Error => 100,
            rt::Severity::Warning => 1,
            rt::Severity::Info => 2,
        },
    };
    r1 + r2
};
"#;
    assert_eq!(eval_val(diag_src), GcValue::Int(110));
}

#[test]
fn json_codec_rename_untagged_and_regex_parse() {
    let src = r#"
use std::codec as codec;
use std::json as json;
use std::regex as regex;
use std::string as string;
use std::value::{Value};

@json::rename_all(json::RenameCase::CamelCase)
type Config = struct {
    server_host: String,
    port_num: Int,
    opt_tag: Option(String),
};

@json::untagged
type Flex = enum {
    Num(Int),
    Text(String),
    NoneUnit,
};

@regex::parse_by(regex::compile("^(?P<left>[0-9]+):(?P<right>[a-z]+)$"))
type Pair = struct {
    left: Int,
    right: String,
};

pub def answer: Bool = {
    let cfg: Config = {server_host: "localhost", port_num: 8080, opt_tag: None};
    let s: String = json::stringify(codec::encode(cfg));
    let dec: Config = match json::decode@[Config](s) {
        Ok(c) => c,
        Err(_) => fail!("bad config decode"),
    };
    let u1: Flex = match json::decode@[Flex]("42") { Ok(v) => v, Err(_) => fail!("u1") };
    let u2: Flex = match json::decode@[Flex]("\"ok\"") { Ok(v) => v, Err(_) => fail!("u2") };
    let u3: Flex = match json::decode@[Flex]("null") { Ok(v) => v, Err(_) => fail!("u3") };
    let p: Pair = match string::parse@[Pair]("12:abc") {
        Ok(v) => v,
        Err(_) => fail!("parse pair"),
    };
    dec == cfg
        && u1 == Flex::Num(42)
        && u2 == Flex::Text("ok")
        && u3 == Flex::NoneUnit
        && p.left == 12
        && p.right == "abc"
        && codec::encode(u1) == Value::Int(42)
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}

#[test]
fn hash_path_uri_and_deterministic_fuel_cap() {
    let src = r#"
use std::hash as hash;
use std::path as path;
use std::uri as uri;

pub def answer: Bool = {
    let h1 = hash::sha256("abc");
    let st = hash::finish(hash::update_string(hash::new(), "abc"));
    let p = path::normalize("/a/b/../c/./d");
    let fnm = path::file_name(p);
    let par = path::parent(p);
    let u = uri::encode_component("a b/c");
    h1 == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        && p == "/a/c/d"
        && fnm == Some("d")
        && par == Some("/a/c")
        && u == "a%20b%2Fc"
        && uri::decode_component(u) == Some("a b/c")
        && hash::finish(hash::update_string(hash::new(), "abc")) == st
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));

    let tight = GcRuntimeConfig {
        fuel_budget: 2_000,
        ..GcRuntimeConfig::default()
    };
    let (engine, compiled) = compile_export_cfg(
        "def spin: Fn(Int) -> Int = fn(n) { spin(n + 1) }; pub def answer: Int = spin(0);",
        "answer",
        tight,
    )
    .expect("compile loop");
    let outcome = GcSession::eval(&engine, &compiled).expect("eval returns trap");
    assert!(outcome.trap.is_some());
}

#[test]
fn yaml_and_toml_parse_and_json_stringify_rejections() {
    let src = r#"
use std::json as json;
use std::yaml as yaml;
use std::toml as toml;
use std::value::{ Value };
use std::diagnostics as diag;

pub def answer: Bool = {
    let y = yaml::parse("name: Ada\nbytes: !!binary SGk=\n").unwrap!();
    let t = toml::parse("day = 2024-02-29\ntime = 12:34:56\nlocal = 2024-02-29T12:34:56\noffset = 2024-02-29 12:34:56+00:00\n").unwrap!();
    let y_ok = y == Value::Object({
        name: Value::String("Ada"),
        bytes: Value::Bytes(b"Hi"),
    });
    let t_ok = t == Value::Object({
        day: Value::LocalDate("2024-02-29"),
        time: Value::LocalTime("12:34:56"),
        local: Value::LocalDateTime("2024-02-29T12:34:56"),
        offset: Value::OffsetDateTime("2024-02-29T12:34:56Z"),
    });
    let bytes_rejected = match diag::with_diagnostics(fn(v) { json::stringify(v) })(Value::Bytes(b"Hi")) {
        Err(_) => True,
        Ok(_) => False,
    };
    let date_rejected = match diag::with_diagnostics(fn(v) { json::stringify(v) })(Value::LocalDate("2024-02-29")) {
        Err(_) => True,
        Ok(_) => False,
    };
    y_ok && t_ok && bytes_rejected && date_rejected
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}

#[test]
fn inherent_methods_associated_paths_and_trait_methods_execute() {
    let src = r#"
use std::array as array;
use std::fmt as fmt;
use std::fmt::{ Display };

type Box(A) = struct { value: A };
impl(A) Box(A) {
    pub def get: Fn(Self) -> A = fn(b) { b.value };
    pub def map_to: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) {
        { value: f(b.value) }.ty!(Box(B))
    };
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
    def add_one_hidden: Fn(Self) -> Box(A) = fn(b) { b };
};

type Holder = struct { cb: Fn(Int) -> Int };

trait Double { decl twice: Fn(Self) -> Int; };
impl Double for Int { def twice = fn(n) { n * 2 }; };

def fmt_generic: for(T: Display) Fn(T, fmt::Fmt) -> fmt::Fmt = fn(x, f) { x.fmt(f) };

pub def answer: Bool = {
    let b = Box(Int)::wrap(20);
    let r1 = b.get() == 20;
    let r2 = b.map_to@[String](fn(n) { `v=\{n}` }).get() == "v=20";
    let r3 = Box(Int)::map_to@[Int](b, fn(n) { n + 1 }).get() == 21;
    let r4 = Box::map_to@[Int](Box::wrap(5), fn(n) { n * 3 }).get() == 15;
    let r5 = 21.twice() == 42;
    let r6 = fmt::render(fmt_generic(99, fmt::empty())) == "99";
    let h: Holder = { cb: fn(x) { x + 2 } };
    let r7 = (h.cb)(40) == 42;
    let r8 = array::map([Box::wrap(1), Box::wrap(2)], fn(x) { x.get() }) == [1, 2];
    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}

#[test]
fn std_inherent_method_chains_execute() {
    let src = r#"
use std::fmt as fmt;

pub def answer: Bool = {
    let r1 = [1, 2, 3].filter(fn(x) { x > 1 }).map(fn(x) { x * 10 }).fold(0, fn(a, b) { a + b }) == 50;
    let r2 = Array(String)::empty().is_empty() && ["a", "b"].join("-") == "a-b";
    let r3 = [[1, 2], [3]].concat() == [1, 2, 3];
    let r4 = "a,b,c".split(",").join("|") == "a|b|c";
    let r5 = "42".parse@[Int]().unwrap_or(0) == 42;
    let r6 = Some(20).map(fn(x) { x + 1 }).unwrap_or(0) == 21 && None.ty!(Option(Int)).is_none();
    let r7 = Ok(10).ty!(Result(Int, String)).map(fn(x) { x * 2 }).unwrap_or(0) == 20
        && Err("e").ty!(Result(Int, String)).is_err();
    let r8 = Map(String, Int)::empty().insert("a", 1).insert("b", 2).get("b").unwrap_or(0) == 2;
    let r9 = Dict(Int)::empty().insert("k", 9).length() == 1;
    let r10 = fmt::Fmt::empty().write_str("n=").write_int(7).render() == "n=7";
    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}

#[test]
fn p0_array_slice_set_init_and_map_batch_ops() {
    let src = r#"
use std::array as array;
use std::map as map;

pub def answer: Bool = {
    let base = array::init(6, fn(i) { i * 10 });
    let r1 = base == [0, 10, 20, 30, 40, 50];
    let sl = array::slice(base, 1, 4);
    let r2 = sl == [10, 20, 30];
    // Pushing onto a slice MUST NOT clobber base[4] (tail_used = -1)!
    let sl2 = array::push(sl, 999);
    let r3 = sl2 == [10, 20, 30, 999] && base == [0, 10, 20, 30, 40, 50];
    // Slice clamping edge cases
    let r4 = array::slice(base, -5, 2) == [0, 10]
        && array::slice(base, 4, 99) == [40, 50]
        && array::slice(base, 4, 2) == [];
    // array::set bounds check & immutability
    let s1 = array::set(base, 2, 222);
    let r5 = s1 == Some([0, 10, 222, 30, 40, 50])
        && base == [0, 10, 20, 30, 40, 50]
        && array::set(base, -1, 0) == None
        && array::set(base, 6, 0) == None;
    // Higher-order array::init (non-inline)
    let mk: Fn(Int) -> Int = fn(i) { i + 100 };
    let r6 = array::init(3, mk) == [100, 101, 102] && array::init(0, mk) == [] && array::init(-2, mk) == [];
    // Map O(N log N) from_pairs: sorting + duplicate key keeps first key, last value
    let m = map::from_pairs([(3, "c"), (1, "a1"), (2, "b"), (1, "a2"), (3, "c2")]);
    let r7 = map::pairs(m) == [(1, "a2"), (2, "b"), (3, "c2")];
    let r8 = map::pairs(map::map_values(m, fn(v) { `v:\{v}` })) == [(1, "v:a2"), (2, "v:b"), (3, "v:c2")];
    let r9 = map::pairs(map::filter(m, fn(v) { v != "b" })) == [(1, "a2"), (3, "c2")];
    let r10 = map::fold(m, 0, fn(acc, k, _v) { acc + k }) == 6;
    // Larger N merge sort stability & dedup (500 pairs descending with duplicates)
    let big_pairs = array::init(500, fn(i) { (500 - i, i) });
    let big_map = map::from_pairs(big_pairs);
    let r11 = map::length(big_map) == 500
        && map::get(big_map, 1) == Some(499)
        && map::get(big_map, 500) == Some(0);
    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10 && r11
};
"#;
    assert_eq!(eval_val(src), GcValue::Bool(true));
}

#[test]
fn p1_self_tco_sroa_and_local_fbip_preserve_immutability_in_2mb_heap() {
    let src = r#"
use std::array as array;

type LoopState = struct { i: Int, sum: Int, even: Bool, tag: String };

def run_sroa: Fn(LoopState) -> LoopState = fn(st) {
    if st.i <= 0 {
        st
    } else {
        run_sroa(st <~ {
            i: st.i - 1,
            sum: if st.even { st.sum + st.i } else { st.sum },
            even: !st.even,
        })
    }
};

def sum_tuple_sroa: Fn((Int, Int)) -> (Int, Int) = fn(p) {
    if p.0 <= 0 { p } else { sum_tuple_sroa((p.0 - 1, p.1 + p.0)) }
};

type Pair = struct { a: Int, b: Int };

def fbip_chain_and_swap: Fn(Pair) -> (Pair, Pair, Pair) = fn(shared) {
    // Non-unique update must NOT mutate `shared`.
    let copy1 = shared <~ { a: 99 };
    // Unique sequential `let` chain + swap (`a: b, b: a`).
    let u0: Pair = { a: 1, b: 2 };
    let u1 = u0 <~ { a: 10 };
    let u2 = u1 <~ { a: u1.b, b: u1.a };
    // Inline fresh nested update chain.
    let u3 = (({ a: 3, b: 4 }.ty!(Pair)) <~ { a: 30 }) <~ { b: 40 };
    (shared, copy1, { a: u2.a + u3.a, b: u2.b + u3.b })
};

pub def answer: Bool = {
    let init: LoopState = { i: 40000, sum: 0, even: True, tag: "ok" };
    let fin = run_sroa(init);
    // 20000 even numbers: 40000 + 39998 + ... + 2 = 20000 * 20001 = 400020000
    let r1 = fin.i == 0 && fin.sum == 400020000 && fin.even && fin.tag == "ok" && init.i == 40000;
    let tfin = sum_tuple_sroa((40000, 0));
    let r2 = tfin.0 == 0 && tfin.1 == 800020000;
    let base: Pair = { a: 7, b: 8 };
    let res = fbip_chain_and_swap(base);
    let r3 = res.0 == { a: 7, b: 8 } && res.1 == { a: 99, b: 8 } && res.2 == { a: 32, b: 50 };
    r1 && r2 && r3
};
"#;
    let cfg = GcRuntimeConfig {
        fuel_budget: 200_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let outcome = super::eval_export_with_cfg(src, "answer", cfg).expect("eval sroa/fbip");
    assert_eq!(outcome.value, Some(GcValue::Bool(true)));
}

#[test]
fn p2_array_chain_deforestation_and_pure_wasm_fmt() {
    let src = r#"
use std::array as array;
use std::fmt as fmt;
use std::string as string;

def build_fmt: Fn(Int, fmt::Fmt) -> fmt::Fmt = fn(n, f) {
    if n <= 0 {
        f
    } else {
        build_fmt(n - 1, fmt::write_str(fmt::write_int(f, n), ","))
    }
};

pub def answer: Bool = {
    // Fused method & free-fn chains: init -> filter -> map -> fold (unboxed i64!)
    let sum = array::init(1000, fn(i) { i })
        .filter(fn(x) { x % 2 == 0 })
        .map(fn(x) { x * 3 })
        .fold(0, fn(acc, x) { acc + x });
    // sum_{k=0..499} (2k * 3) = 6 * (499 * 500 / 2) = 748500
    let r1 = sum == 748500;
    // Enumerate -> filter -> map
    let ep = [10, 20, 30, 40].enumerate()
        .filter(fn(p) { p.0 % 2 == 1 })
        .map(fn(p) { p.0 * 100 + p.1 });
    let r2 = ep == [120, 340];
    // Short-circuiting any / all / find over fused chains
    let r3 = array::init(1000, fn(i) { i }).map(fn(x) { x * 2 }).any(fn(x) { x == 100 });
    let r4 = !array::init(100, fn(i) { i }).filter(fn(x) { x > 10 }).all(fn(x) { x < 50 });
    let r5 = array::init(100, fn(i) { i }).map(fn(x) { x + 5 }).find(fn(x) { x == 42 }) == Some(42);
    let r6 = array::init(50, fn(i) { i }).find(fn(x) { x == 999 }) == None;
    // Pure-WasmGC TY_FMT persistent rope: 5,000 writes, write_fmt, encode_json_string, concat, eq, float
    let f1 = build_fmt(5000, fmt::empty());
    let rendered = fmt::render(f1);
    let r7 = string::starts_with(rendered, "5000,4999,") && string::ends_with(rendered, ",2,1,");
    let fa = fmt::write_fmt(fmt::write_str(fmt::empty(), "a="), fmt::from_int(42));
    let fa2 = fmt::write_fmt(fmt::write_str(fmt::empty(), "a="), fmt::from_int(42));
    let fb = fmt::write_str(fmt::empty(), "a=42");
    let fc = fmt::write_str(fmt::empty(), "a=43");
    let r8 = (fa == fa2) && (fa != fb) && (fmt::render(fa) == fmt::render(fb)) && (fa != fc);
    let esc = fmt::render(fmt::encode_json_string(fmt::empty(), "hi\"\\\n\t\x01"));
    let r9 = esc == "\"hi\\\"\\\\\\n\\t\\u0001\"";
    let cc = fmt::render(fmt::concat(["[", ",", "]"], [fmt::from_int(1), fmt::from_string("x")]));
    let r10 = cc == "[1,x]";
    let fl = fmt::render(fmt::write_float(fmt::write_str(fmt::empty(), "f="), 1.5));
    let r11 = fl == "f=1.5";
    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10 && r11
};
"#;
    let cfg = GcRuntimeConfig {
        fuel_budget: 200_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let outcome = super::eval_export_with_cfg(src, "answer", cfg).expect("eval p2 deforestation & fmt");
    assert_eq!(outcome.value, Some(GcValue::Bool(true)));
}

#[test]
fn p2_unboxed_deforest_map_set_and_array_set_fbip() {
    let src = r#"
use std::array as array;
use std::map as map;
use std::set as set;

def fill_set_match: Fn(Int, Int, Array(Int)) -> Array(Int) = fn(i, n, xs) {
    if i >= n {
        xs
    } else {
        match array::set(xs, i, i * 2) {
            Some(next) => fill_set_match(i + 1, n, next),
            None => xs,
        }
    }
};

def fill_set_iflet: Fn(Int, Int, Array(Int)) -> Array(Int) = fn(i, n, xs) {
    if i >= n {
        xs
    } else {
        if let Some(next) = xs.set(i, i + 10) {
            fill_set_iflet(i + 1, n, next)
        } else {
            xs
        }
    }
};

def fill_set_oob: Fn(Int, Array(Int)) -> Array(Int) = fn(i, xs) {
    if let Some(next) = array::set(xs, i, 999) {
        next
    } else {
        xs
    }
};

pub def answer: Bool = {
    // Unboxed fused array chains: init -> filter -> map -> fold, init -> filter, any/all/find
    let sum = array::init(5000, fn(i) { i })
        .filter(fn(x) { x % 2 == 0 })
        .map(fn(x) { x * 3 + 1 })
        .fold(0, fn(acc, x) { acc + x });
    let r1 = sum == 18745000;
    let filt = array::init(100, fn(i) { i }).filter(fn(x) { x % 25 == 0 });
    let r2 = filt == [0, 25, 50, 75];
    let r3 = array::init(200, fn(i) { i }).map(fn(x) { x * 3 }).find(fn(x) { x == 99 }) == Some(99);
    let r4 = array::init(200, fn(i) { i }).map(fn(x) { x % 2 == 0 }).any(fn(b) { !b });
    let r5 = array::init(10, fn(i) { i }).filter(fn(x) { x < 5 }).all(fn(x) { x < 5 });
    let r6 = array::init(1000, fn(i) { i }).map(fn(x) { x * 2 }).filter(fn(x) { x % 4 == 0 }).fold(0, fn(a, b) { a + b }) == 499000;

    // Map binary-search insert/remove edge cases: empty, head, middle, tail, overwrite, missing remove
    let m0 = map::empty@[Int, String]();
    let m1 = map::insert(m0, 20, "b");
    let m2 = map::insert(m1, 10, "a");
    let m3 = map::insert(m2, 30, "c");
    let m4 = map::insert(m3, 25, "bc");
    let m5 = map::insert(m4, 20, "B");
    let r7 = map::pairs(m5) == [(10, "a"), (20, "B"), (25, "bc"), (30, "c")]
        && map::pairs(m4) == [(10, "a"), (20, "b"), (25, "bc"), (30, "c")];
    let m6 = map::remove(m5, 99);
    let m7 = map::remove(m6, 10);
    let m8 = map::remove(m7, 30);
    let m9 = map::remove(m8, 25);
    let m10 = map::remove(m9, 20);
    let r8 = map::length(m6) == 4 && map::pairs(m7) == [(20, "B"), (25, "bc"), (30, "c")]
        && map::pairs(m8) == [(20, "B"), (25, "bc")]
        && map::is_empty(m10);

    // std::set full API + inherent methods
    let s0 = set::empty@[Int]();
    let s1 = set::from_array([3, 1, 2, 1, 3]);
    let s2 = s1.insert(4).remove(2);
    let s3 = set::from_array([3, 4, 5]);
    let r9 = set::is_empty(s0) && s1.to_array() == [1, 2, 3]
        && s2.to_array() == [1, 3, 4]
        && s2.contains(3) && !s2.contains(2)
        && s2.union(s3).to_array() == [1, 3, 4, 5]
        && s2.intersection(s3).to_array() == [3, 4]
        && s2.difference(s3).to_array() == [1]
        && set::from_array([3, 4]).is_subset(s2)
        && !s2.is_subset(s3)
        && s2.filter(fn(x) { x >= 3 }).to_array() == [3, 4]
        && s2.fold(0, fn(acc, x) { acc + x }) == 8;

    // Linear array::set FBIP: caller immutability, None safety, and N=20000 inside 2 MB heap
    let seed = [1, 2, 3, 4];
    let updated = fill_set_match(0, 4, seed);
    let r10 = seed == [1, 2, 3, 4] && updated == [0, 2, 4, 6];
    let updated2 = fill_set_iflet(0, 4, seed);
    let r11 = seed == [1, 2, 3, 4] && updated2 == [10, 11, 12, 13];
    let r12 = fill_set_oob(-1, seed) == [1, 2, 3, 4] && fill_set_oob(4, seed) == [1, 2, 3, 4];
    let big_seed = array::init(10000, fn(_i) { 0 });
    let big_out = fill_set_match(0, 10000, big_seed);
    let r13 = array::get(big_seed, 9999) == Some(0) && array::get(big_out, 9999) == Some(19998);

    r1 && r2 && r3 && r4 && r5 && r6 && r7 && r8 && r9 && r10 && r11 && r12 && r13
};
"#;
    let cfg = GcRuntimeConfig {
        fuel_budget: 300_000_000,
        gc_heap_initial_bytes: 256 << 10,
        gc_heap_limit_bytes: 2 << 20,
        linear_memory_limit_bytes: 2 << 20,
    };
    let outcome = super::eval_export_with_cfg(src, "answer", cfg).expect("eval p2 unboxed/set/fbip");
    assert_eq!(
        outcome.value,
        Some(GcValue::Bool(true)),
        "trap={:?} fuel={} diagnostics={:?}",
        outcome.trap,
        outcome.fuel_consumed,
        outcome.diagnostics
    );
}

#[test]
fn wildcard_closure_parameters_execute() {
    assert_eq!(
        eval_val(
            r#"
use std::array as array;
def one: Fn(Int) -> Int = fn(_) { 42 };
def two: Fn(Int, String) -> Int = fn(_, _) { 42 };
def keep_second: Fn(Int, Int) -> Int = fn(_: Int, x: Int) -> Int { x };
pub def answer: Bool =
    one(7) == 42
    && two(1, "ignored") == 42
    && keep_second(99, 13) == 13
    && array::map([1, 2, 3], fn(_) { "x" }) == ["x", "x", "x"];
"#
        ),
        GcValue::Bool(true)
    );
}

#[test]
fn string_interpolation_bool_executes() {
    assert_eq!(
        eval_val(
            r#"
use std::array as array;

def fmt_combo: Fn(Array(String), Bool, Int, Int, Bool) -> Array(String) =
    fn(acc, dist, agg, ol, has_param) {
        let skip = if agg == 2 { ol != 0 || has_param } else { False };
        if skip {
            acc
        } else {
            array::fold([0, 1], acc, fn(acc4, pj) {
                let id = `d=\{dist}/a=\{agg}/ol=\{ol}/p=\{has_param}/pj=\{pj}`;
                array::push(acc4, id)
            })
        }
    };

def label: String = "ok";
pub def answer: Bool =
    `\{True}` == "True"
    && `\{False}` == "False"
    && `\{label}:\{True}:\{42}:\{False}` == "ok:True:42:False"
    && fmt_combo([].ty!(Array(String)), True, 1, 0, False) == [
        "d=True/a=1/ol=0/p=False/pj=0",
        "d=True/a=1/ol=0/p=False/pj=1",
    ]
    && fmt_combo([].ty!(Array(String)), False, 2, 1, False) == [].ty!(Array(String));
"#
        ),
        GcValue::Bool(true)
    );
}

#[test]
fn unboxed_bool_param_short_circuit_preserves_param() {
    assert_eq!(
        eval_val(
            r#"
def test_and: Fn(Bool, Int) -> Int = fn(flag, x) {
    if flag && x >= 0 {
        100
    } else {
        if flag { 1 } else { 2 }
    }
};

def test_or: Fn(Bool, Int) -> Int = fn(flag, x) {
    if flag || x >= 0 {
        if flag { 10 } else { 20 }
    } else {
        30
    }
};

pub def answer: Bool =
    test_and(True, -1) == 1
    && test_and(True, 5) == 100
    && test_and(False, -1) == 2
    && test_or(False, 5) == 20
    && test_or(True, -1) == 10
    && test_or(False, -1) == 30;
"#
        ),
        GcValue::Bool(true)
    );
}
