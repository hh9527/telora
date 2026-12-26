# Telora 标准库指南

本文是公开标准库的模块地图，帮助程序作者找到承载某项能力的模块。语言用法见
[`TELORA.md`](TELORA.md)，执行模式见 [`EXEC-MODE.md`](EXEC-MODE.md)。

标准库随 Telora binary 一起发布。接口以当前 binary 的查询结果为准，编写代码时应
优先使用工具发现类型和公开成员：

```bash
telora query modules -p std/
telora query exports std/array
telora query exports std/value -p Scalar
telora query at std/fmt -p display
```

模块使用静态路径绑定：

```telora
use std::array as array;
use std::value::{Value, ScalarValue};
```

## 基础与集合

- `std/prelude`：基础类型、enum 成员与 property 定义。每个源码模块在名称解析时
  获得可遮蔽的 prelude fallback；这不是运行时导入。
- `std/array`：不可变 Array 的读取、组合、映射、过滤、折叠、查找、O(1) 零拷贝 `slice`、`set` 与批量预分配 `init`；WasmGC 与 JS 后端均会对 `map`/`filter`/`fold`/`enumerate`/`init`/`any`/`all`/`find` 链自动融合成单循环（WasmGC 还会对链内 `Int`/`Bool` 自动拆箱），并在自尾递归循环内对线性使用的 `array::push` / `array::set` 执行就地 FBIP 优化。
- `std/dict`：不可变 Dict 的读取、键值枚举、构造、合并、映射、过滤和折叠。
- `std/map`：不可变有序 `Map(K, V)`（`Dict(V)` 为 `Map(String, V)` 的透明别名）；WasmGC `insert`/`remove` 采用二分查找与 `array.copy`。
- `std/set`：基于 `Map(T, Unit)` 的不可变有序集合 `Set(T)`（`empty` / `from_array` / `insert` / `remove` / `contains` / `length` / `is_empty` / `to_array` / `union` / `intersection` / `difference` / `is_subset` / `filter` / `fold`），支持固有方法调用。
- `std/seq` / `std/sink`：不可变流水线组合与终结规约。
- `std/pipeline`：惰性共享计算图与 `cache` 节点。
- `std/option`：Option 的变换、默认值和状态判断。
- `std/result`：Result 的变换、错误映射、默认值和状态判断。显式解包使用 `unwrap!`。

集合函数不修改输入值。可能缺失的读取返回 Option；可能失败的计算返回 Result 或带
blame 的 failure，具体契约可通过 `telora query exports` 查看。

`std/prelude` 已通过私有导入自动暴露 `Array`、`Array(Array(A))`、`Array(String)`、
`String`、`Option`、`Result` 与 `Map`/`Dict` 的固有方法（如
`xs.filter(p).map(f)`、`Array(String)::empty()`、`s.split(",").join("-")`、
`Map(String, Int)::empty()`）；`std/fmt` 也为 `Fmt` 提供 `fmt::Fmt::empty().write_str("...").render()`，
`std/lexer` 与 `std/parser` 分别为 `Re` 与 `NamedPat` 提供流式方法（如 `chars("0-9").plus()`、`r("Expr").sep_by_trailing("Comma").delim("LParen", "RParen")`）。
原有模块限定函数（`array::*`、`string::*`、`option::*`、`result::*`、`map::*`、`fmt::*`）全部保留。

具名 struct 的局部更新使用语言运算符 `base <~ patch`，结果保持 base 的类型；
更新字面量支持 `base <~ {field: value, ...patch}`。用法见
[`Struct 合并更新`](TELORA.md#struct-合并更新)。`std::dict::merge` 则按 `Dict(A)`
契约合并两个字典，同名键取右侧值。

## 文本与格式

- `std/string`：String 的拆分、连接、查找、替换、缩进、字节级读取（`byte_len` / `byte_at` / `slice_bytes`）和解析 property。
- `std/lexer`：纯 Telora 声明式多模式有状态词法器编译器（`"TLX2"` 二进制 DFA 表、字符类构造、`Re` 流式方法、自描述 token 压缩、无损重建与 `from_table` 零编译加载）。用法见 [`PARSER-DSL.md`](PARSER-DSL.md)。
- `std/parser`：纯 Telora 声明式 CST 语法组合子编译器（`"TPX1"` 显式栈 VM 表、Pratt 优先级、`WithMode` 上下文词法切换、`Try`/`Peek` 消歧、`POP_FIELD` 具名字段 `n_field`/`.field(...)`、错误恢复、`NamedPat` 流式方法、`define_grammar` 自动收集、`SyntaxNode`/`SyntaxToken` 视图、`non_trivia_text` / `unwrap_kinds` / `node_has_error` / `clean_children`、`LineIndex` / `LspPos` / 偏移导航 / `ParseDiagnostic` 诊断渲染、`load_grammar` 零编译加载、`emit_telora_bindings` / `emit_precompiled_meta_module` 强类型预编译前端生成与 AOT Rust 绑定）。用法见 [`PARSER-DSL.md`](PARSER-DSL.md)。
- `std/regex`：正则编译、匹配，以及用于类型字符串解析的 `ParseBy` property。
- `std/fmt`：`Display` trait、`Fmt` 值、基础格式项和 `@fmt::Display::by` 模板。
- `std/path`：纯字符串的路径连接、规范化、父路径和文件名操作，不访问文件系统。
- `std/hash`：SHA-256 一次性摘要和增量摘要状态。
- `std/test`：延迟 Test、正常/预期失败断言与 Host fixture 分组，由 `telora test` 执行。
- `std/diagnostics`：通过 `with_diagnostics` 在普通代码中捕获一次调用的 Warning
  或可恢复失败，返回类型化诊断；资源耗尽等终止性失败不可捕获。

`should_ok` 只要求正常返回，返回 False 或 Err 也会通过；业务断言必须显式检查结果。
测试组织、错误语义和 fixtures 示例见 [测试最佳实践](TESTING.md)。

名义 struct 可以用 Display 模板获得统一的格式与插值能力：

```telora
use std::fmt as fmt;

@fmt::Display::by("{host}:{port}")
type Endpoint = struct {host: String, port: Int};
```

## 数据边界

- `std/blame`：提供不透明 native 类型 `BlameError`。`blame!(message, values...)`
  保存消息和原值来源；`raise!(error)` 产生失败并返回 Never，`warn!(error)` 记录警告并返回
  `Option(T)` 的 `None`。两者也接受 String，但只取消息，不将其来源作为数据引用。
  `unwrap!` 和 `ok_or_warn!` 分别将 Result 的 Err 交给 raise!/warn!。
  构造或传递错误值本身不产生诊断。
- `std/value`：定义递归的 `Value`，以及数据库绑定等边界使用的 `ScalarValue`。
- `std/codec`：在名义类型与 Value 之间编码、解码，并统一消费 codec property。
- `std/json`：JSON 解析、类型化解码、`json::encode` 直写编码、文本输出与 JSON codec decorator。

- `std/yaml`：把 YAML 文本解析为 Value。
- `std/toml`：把 TOML 文本解析为 Value。

`Value` 是 source、服务和 JSON 共享的数据边界。`ScalarValue` 的 untagged codec
把 `ScalarValue::None`、`ScalarValue::Bool(...)`、`ScalarValue::Int(...)`、
`ScalarValue::Float(...)`、`ScalarValue::String(...)` 分别编码为普通
JSON null、boolean、number 和 string。

通常先在格式模块中得到 Value，再用 `codec::decode@[Target](value)` 进入业务名义类型；
输出时用 `codec::encode(value)` 回到数据边界，或用 `json::encode(value)` 直接编码为
JSON 文本（跳过中间 `Value` 构造；`json::stringify(codec::encode(value))` 在 WasmGC 与 JS 后端也会自动融合直写，`TransformService` 出口支持 `Special::JsonSink` 流式直写）。
解析和解码返回 `Result(A, BlameError)`，调用方可以通过 match 恢复，或用
`raise!(error)` 发出保留原始值来源的诊断。

## 编译期元编程与相等性

- `std/meta`：Stage 0 编译期元编程与预构建 SDK ABI 协议（`@meta::auto_impl`、`@meta::auto_inherent`、`@meta::type_fn`、`@meta::staged_fn`、`@meta::indexed`、`@meta::abi_export`、`@meta::abi_import`）；包含 `InherentMethod`、`AutoInherentOutput`，以及扩展的 `TypeRef`（`SelfType`/`Result`/`Map`/`Dict`/`Record`/`Fn`/`Never`/`Value`）与 `Expr`（`MethodCallGeneric`/`AssocCall`/`RecordUpdate`）。
- `std/build`：封闭构建期计算接口（当前 WasmGC 运行时 `--staged` 暂缓）。
- `std/eq`：提供相等比较能力；普通代码使用 `==`，两侧须具有同一静态类型。

编译期类型观察与代码派生统一通过 Stage 0 `std/meta` 协议完成。

## 服务与传输协议

- `std/transform_service`：提供 `TransformService`、`ServiceCollection`、`ServiceSources` 和 `Context`。
  服务导出标记 `@service::ServiceCollection` 的具体类型 `MainService`，各字段实现 `TransformService`；`run` 单次执行使用该协议，常驻 stdio JSONL 宿主使用 `telora service-host --artifact app.wasm`（`--serve` 在当前 WasmGC 运行时暂缓）。来源与请求隔离见 [执行模式](EXEC-MODE.md)。
- `std/http`：`Routes` trait 与 HTTP 路由标注（`@http::Routes::get/post`）及路径匹配辅助。
- `std/uri`：URI 解析辅助。

## 工具协议

- `std/argv`：检查、过滤和组合命令参数 Array。

## 按任务发现接口

```bash
# 查看模块的全部公开定义
telora query exports std/codec

# 搜索公开名称
telora query exports std/string -p parse

# 查看模块内相关定义
telora query at std/meta -p TypeData
```

查询输出是结构化 JSONL，可供人、编辑器和 Agent 使用。模块树和精确签名无需在应用
文档中复制维护。

自定义 `Display::fmt` 与 `@fmt::Display::by` 都使用 `Fn(value, Fmt) -> Fmt` 的不可变
累加器接口。WasmGC 后端以纯 guest 侧不可变 byte rope（`$Fmt`）执行 `write_str` /
`write_int` / `encode_json_string` / `write_fmt` / `concat` / `render`，消除宿主跨边界
开销并支持单次精确分配渲染；程序不需要也不能通过这一优化获得可修改的 Fmt/String 对象。
