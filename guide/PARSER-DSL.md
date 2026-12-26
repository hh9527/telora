# 声明式 Lexer / Parser 与 CST 指南

本文介绍如何用纯 Telora 标准库 [`std/lexer`](../crates/telora-core/modules/std/lexer.telora) 与
[`std/parser`](../crates/telora-core/modules/std/parser.telora) 编写声明式词法器、语法器与无损
CST（Concrete Syntax Tree）。标准库地图见 [`LIBSTD.md`](LIBSTD.md)。

## 定位与架构

```text
source --(std::lexer TLX2 + std::parser TPX1)--> CstTree
```

- **零回调、零宿主桥接**：纯 Telora 规则在初始化阶段编译为标准化二进制表（词法 DFA 表 `"TLX2"` + 语法 VM 表 `"TPX1"`），运行时不需要在规则表和业务代码之间反复回调。
- **三端语义一致**：同一份 `"TLX2"` / `"TPX1"` 表可由 WasmGC（原生 `i32` VM 快速路径）、JS（`telora-js`）以及 Rust（`telora_core::lexer_rt` / `parser_rt` / `cst`）以一致的行为执行。
- **边界说明**：编译器内建前端仍为 `telora-cst`；`std::lexer` 与 `std::parser` 面向通用 DSL、查询语言与自定义语法工具。

## 快速上手

下面示例定义了一个支持字符串字面量、数字、标识符、`let` 绑定、中缀 `+` 与点号字段索引（`x.0`）的迷你语法，并使用 `par::define_grammar` 自动收集 `modes`、`tokens` 与 `nodes`：

```telora
use std::array as array;
use std::lexer as lex;
use std::lexer::{ lit, chars, not_chars, seq as rseq };
use std::parser as par;
use std::parser::{
    n_tok as t, n_expect as exp, n_ref as r,
    n_seq as seq, n_choice as any_of,
    n_rule as rule, n_pratt as pratt,
    n_infix_left as infix_l, n_postfix as postfix,
};

def re_digits: lex::Re = chars("0-9").plus();
def re_ident: lex::Re = rseq([chars("A-Za-z_"), chars("A-Za-z0-9_").star()]);
def re_num: lex::Re = re_digits.or(rseq([re_digits, lit("."), re_digits]));

def code_rules: Fn(String) -> Array(par::NamedLexRule) = fn(mode) {
    par::lex_concat([
        # 关键字须排在 Ident 之前
        par::lex_lits(mode, [
            ("KwLet", "let"),
            ("Equal", "="),
            ("Plus", "+"),
            ("Dot", "."),
            ("Comma", ","),
            ("LParen", "("),
            ("RParen", ")"),
            ("Semi", ";"),
        ]),
        [par::lex_rule_action(mode, "StrStart", lit("\""), par::act_push("Str"))],
        par::lex_rules_in(mode, [
            ("Spaces", lit(" ").plus()),
            ("Num", re_num),
            ("Ident", re_ident),
        ]),
    ])
};

def mini_grammar: par::CompiledGrammar = par::define_grammar({
    name: "mini_dsl",
    error_token: "Error",
    trivia: ["Spaces"],
    root_node: "Program",
    error_node: "ErrorNode",
    lex_rules: par::lex_concat([
        code_rules("Normal"),
        code_rules("AfterDot"),
        [par::lex_rule_action("Str", "StrEnd", lit("\""), par::act_pop)],
        par::lex_rules_in("Str", [("StrText", not_chars("\"").plus())]),
    ]),
    parser_rules: [
        rule("Program", r("Stmt").many_until([])),
        rule("Stmt", any_of([r("LetStmt").try(), seq([r("Expr"), t("Semi").opt()])])),
        rule("LetStmt", seq([
            t("KwLet"), t("Ident").peek(), t("Ident").req(),
            exp("Equal"), r("Expr").req(), exp("Semi"),
        ])),
        rule("Expr", pratt({
            atom: any_of([
                t("Num"),
                t("Ident"),
                t("StrText").many().delim("StrStart", "StrEnd").node("StrLit"),
                r("Expr").sep_by_trailing("Comma").delim("LParen", "RParen").node("Tuple"),
            ]),
            prefix: [],
            infix: [infix_l(10, "Plus", "BinExpr")],
            postfix: [
                postfix(20, seq([t("Dot"), t("Num").in_mode("AfterDot").node("FieldIdx")]), "DotExpr"),
                postfix(20, r("Expr").sep_by("Comma").delim("LParen", "RParen").node("Args"), "CallExpr"),
            ],
        })),
    ],
});

pub def parse_demo: Fn(String) -> (Bool, Int) = fn(src) {
    let tree = par::parse_grammar(mini_grammar, src);
    (par::node_text(tree, tree.root) == src, array::length(tree.errors))
};
```

> 提示：若需要显式声明并锁定 `modes`、`tokens`、`nodes` 顺序（例如需要与既有枚举 ID 对齐），可改用 `par::compile_grammar(spec)`。

## 词法器（`std::lexer` / `"TLX2"`）

### 字符类与正则构造

- 字符集：`bs_empty`、`bs_single`、`bs_range`、`bs_any`、`bs_union`、`bs_diff`、`bs_chars`、`bs_not_chars`
- 正则节点：`lit`、`byte`、`range`、`chars`、`not_chars`、`any`、`class_of`、`seq`、`alt`、`opt`、`star`、`plus`
- 流式方法（`impl Re`）：`.opt()`、`.star()`、`.plus()`、`.or(other)`
- 批量规则辅助（`std::parser`）：`lex_lits(mode, pairs)`、`lex_rules_in(mode, pairs)`、`lex_concat(groups)`

### 自描述 Token 压缩

编译时会对每个 token kind 自动推导 `TokenRepr`：

- `Fixed(s)`：固定字面量（如 `"let"`、`"->"`、`";"`），重建时不存文本；
- `Repeat(u)`：单字节重复（如空格 `" "+`、制表符 `"\t"+`），仅需 `(kind_id, len)`；
- `AffixRepeat((pre, fill, suf))`：固定前后缀加单字节填充（如 `r#`）；
- `Dynamic`：动态文本（如标识符、数字、字符串内容、错误 token），按顺序存入 `dynamic_texts`。

通过 `par::node_text` 或 `lex::reconstruct` 即可无损还原原始源码；`error_token` 会被强制保留为 `Dynamic`。

### 有限有状态动作

`"TLX2"` 用有限的栈动作枚举替代任意回调，可在纯表驱动下表达嵌套模式：

| 构造函数（`std::parser`） | 语义 | 典型场景 |
| --- | --- | --- |
| `act_stay` | 保持当前 mode | 普通 token |
| `act_switch(mode)` | 替换栈顶 mode | 多行字符串 `AfterOpen -> LineStart -> LineBody` |
| `act_push(mode)` | 压入新 mode | 进入字符串或块注释 |
| `act_pop` | 弹出当前 mode | 字符串/块注释结束 |
| `act_inc_param` | 递增栈顶参数计数 | 字符串插值内嵌套 `{ ... }` |
| `act_dec_or_pop(alt_tok)` | 参数大于 0 则递减，否则弹出 mode 并产出 `alt_tok` | 插值 `\{ ... }` 闭合 |
| `act_push_with_len(mode, delta)` | 压入 mode 并记录 `tok_len - delta` 作为参数 | `r#*"..."#*` raw 字符串定界计数 |
| `act_pop_if_len_ge(delta, alt_tok)` | `tok_len - delta >= param` 时弹出，否则保持并产出 `alt_tok` | 匹配足够 `#` 个数的 raw 字符串结尾 |
| `act_pop_replay` | 弹出 mode 并重放当前输入 | 多行字符串缺少闭合符时的中段错误恢复 |

需要保留未闭合跨度时（例如 raw 字符串在 EOF 前未关闭），可使用 `lex_rule_keep`。

## 语法器（`std::parser` / `"TPX1"`）

### 组合子与流式 `NamedPat` 方法

基础构造：`n_tok`、`n_expect`、`n_ref`、`n_node`、`n_seq`、`n_choice`、`n_opt`、`n_many`、`n_many_until`、`n_sep_by`、`n_delimited`、`n_pratt`、`n_recover_until`、`n_with_mode`、`n_required`、`n_try`、`n_peek`、`n_tok_any`、`n_rule`。

`impl NamedPat` 提供的流式写法：

- `.opt()` / `.many()` / `.many_until(stop_tokens)`
- `.sep_by(sep)` / `.sep_by_trailing(sep)`
- `.delim(open, close)`
- `.req()`：要求至少匹配成功，否则产生恢复诊断
- `.try()`：匹配失败时回滚输入与事件，用于显式消歧
- `.peek()`：前瞻断言，不消费 token
- `.node(name)`：将匹配片段包裹为具名 CST 节点
- `.in_mode(mode)`：在该子模式内临时切换词法 mode（如 `.` 后 `AfterDot` 把 `x.0.1` 词法化为 `Int` 而非 `Float`）
- `.recover(sync_tokens)`：出错时同步跳过至恢复点

### Pratt 表达式优先级

`n_pratt({ atom, prefix, infix, postfix })` 通过 `forward_parent` 在显式栈 VM 上构建左/右结合的表达式树：

- `n_prefix(bp, op_tok, node_name)`
- `n_infix_left(bp, op_tok, node_name)` / `n_infix_right(bp, op_tok, node_name)`
- `n_postfix(bp, pat, node_name)`

### Trivia 与错误恢复

- 通过 `trivia: [...]` 声明空白与注释 token；运行时借助 `pending_starts` 将前导 trivia 挂接到正确的 CST 节点边界，保证任意节点与整树无损还原。
- 未闭合分隔符/字符串采用 `rowan` 风格闭合策略：正常关闭 CST 节点并发出诊断，不插入 `len == 0` 的合成终结符。
- `define_grammar` 会从 `lex_rules`、`parser_rules` 与 `error_token`/`root_node`/`error_node` 自动收集去重后的 `modes`、`tokens`、`nodes`，但**不会**从 `trivia`、`n_tok` 或 `n_ref` 反向猜测，因此拼写错误仍会静态报错。

## CST 消费、预编译表与强类型视图

### Telora 侧遍历与 `SyntaxNode` / `SyntaxToken` 视图

- 原始辅助：`node_text`、`node_trimmed_span`、`token_at`、`token_text`、`node_elements`、`nth_element`、`child_nodes`、`child_nodes_of`、`first_child_node`、`nth_child_node`、`nth_child_node_of`
- 零分配折叠：`fold_elements`、`fold_child_nodes`、`fold_child_nodes_of`
- 按名称查询（`CompiledGrammar`）：`child_nodes_named`、`first_child_named`、`first_token_of_named`、`first_token_text_named`
- 面向对象的 `rowan` 风格视图：
  - `tree.root_view() -> SyntaxNode`、`tree.has_errors()`、`tree.error_count()`、`tree.token_view(i)`、`tree.reconstruct()`、`tree.clean_children()`
  - `node.kind()` / `node.text()` / `node.non_trivia_text()` / `node.unwrap_kinds(kind_ids)` / `node.has_error()` / `node.span()` / `node.raw_span()` / `node.children()` / `node.children_of(k)` / `node.child(k)` / `node.child_by_field(fid)` / `node.children_by_field(fid)` / `node.token_by_field(fid)` / `node.tokens_by_field(fid)` / `node.token_text_by_field(fid)` / `node.first_non_trivia_token()` / `node.first_non_trivia_token_text()` / `node.elements()` / `node.tokens()` / `node.tokens_of(k)` / `node.first_token(k)` / `node.first_token_text(k)` / `node.has_token(k)` / `node.descendants()` / `node.descendants_of(k)`
  - `tok.kind()` / `tok.text()` / `tok.span()` / `tok.is_trivia()`
- 具名字段标注：`n_field(label, pat)` 或链式 `pat.field(label)`（底层通过零额外包装节点的 `TPX1` `POP_FIELD` 指令与 `CstNode.child_fields` 精确记录字段 ID，在 `opt`/`choice`/`many` 和错误恢复下均不发生下标错位；未标注节点 `child_fields` 为空数组，零内存开销；前导 trivia 始终归属字段外）。
- 可视化调试：`render_grammar_events`

### 预编译 `"TLX2" + "TPX1"` 表与自动派生强类型 Telora 前端

为了消除运行期 NFA/DFA/FIRST/LUT 构表开销（例如完整 Telora 文法从 ~210ms 降至 < 1ms），并获得类似 `rowan` 的强类型 CST 视图，可使用 `par::emit_telora_bindings(g)` 生成自包含 `.telora` 模块：

```telora
# 构建期生成（WasmGC 与 JS 输出逐字节一致）
let frontend_src = par::emit_telora_bindings(g);

# 也可以直接生成 JSON 安全的 MetaModule（内部通过 meta::Expr::LitBytes 嵌入十六进制字节）
let frontend_meta = par::emit_precompiled_meta_module(g);
```

生成的 `.telora` 模块内直接以单行 `b"\0...\xHH"` 字面量固化 `TLX2_TABLE` 与 `TPX1_TABLE`（`Telora` 字节字面量支持 `\0` 与完整 `\x00..\xff` 转义；JS 后端对 `> 64B` 自动采用紧凑 `__b64(...)` 解码），通过 `par::load_grammar` / `lex::from_table` / `par::from_table` 零编译加载，并为每个节点自动派生：

- `TokenKind` / `NodeKind` / `LexMode` 枚举及 `*_from_id` / `*_to_id` / `*_kind_of`，以及 `field_name(id)` / `diagnostics(tree, src)` / `format_diagnostics(filename, tree, src)`
- `FooNode` 包装 struct 及 `can_cast` / `cast` / `syntax` / `text` / `non_trivia_text` / `span` / `has_error`
- 优先按 `.field("label")` 生成的具名字段访问器（如 `.init()` / `.cond()` / `.alias_tok()` / `.alias_text()`）、Pratt 便捷访问器（infix: `.lhs()` / `.rhs()` / `.op_tok()` / `.op_text()`；prefix: `.operand()` / `.op_tok()` / `.op_text()`；postfix: `.base()`），以及按文法规则形状自动推导的类型化子节点/Token 访问器（如 `.ident_text()`、`.expr()`、`.let_stmts()`）
- `parse_root(src) -> (<Root>Node, par::CstTree)`
- 可直接用 `telora eval @src/grammar:emit --raw -o src/syntax.telora` 将 `emit_telora_bindings(g)` 原样导出为普通 `.telora` 模块（无 JSON 转义、无运行期 `define_grammar`）。

### 导出 AOT Rust 强类型前端

```telora
let tlx2_hex = par::grammar_tlx2_hex(g);
let tpx1_hex = par::grammar_tpx1_hex(g);
let rust_rs  = par::emit_rust_bindings(g, "MyDsl", "my_dsl.tlx2", "my_dsl.tpx1");
```

生成的代码实现 `telora_core::cst::SyntaxSchema`，可通过 `compiled_frontend()` 直接在 Rust 中构造 `telora_core::cst::CompiledFrontend<MyDsl>`，复用强类型 `TokenKind` / `NodeKind` / `LexMode` 枚举。

### LSP / 编辑器底座（`LineIndex` + 偏移导航 + 友好诊断）

`std::parser` 内置完整的 LSP / 编辑器支持（Rust `telora_core::cst` 提供同名对应 API）：

- **`LineIndex`**：`par::line_index(src)` 支持 O(log L) byte offset ↔ 1-based `LineCol`（Unicode 标量列）及 0-based `LspPos` / `LspRange`（UTF-16 代码单元，正确处理 CJK / 4 字节 emoji 代理对与 `\r\n`），并提供反向 `li.offset_of(lsp_pos)`（不拆分代理对）。
- **偏移导航**：`tree.token_at_offset(off)`、`tree.token_covering_offset(off)`（边界优先非 trivia）、`tree.ancestors_at_offset(off)`、`tree.node_at_offset(off)`、`tree.enclosing_of(off, kind_id)`、`tree.covering_node(start, end)`（`SyntaxNode` 同名方法可用于任意子树）。
- **友好诊断**：`g.diagnostics(tree, src) -> Array(ParseDiagnostic)` 与 `g.format_diagnostics(filename, tree, src) -> String`，把 `(tok_pos, expected, actual)` 渲染为带行列号、固定字面量名（如 `';'`）、`expression` / `end of file` 与 `^^^` 指示符的诊断片段。

### 与 `quote!` / `std::meta` 联动（零源码前端）

`par::emit_precompiled_meta_module(g)` 会直接产出包含完整强类型前端（`TLX2_TABLE` / `TPX1_TABLE` 经 `meta::Expr::LitBytes` 嵌入、`TokenKind` / `NodeKind` / `LexMode` 枚举、`*Node` 包装 struct 及 `inherent_impls`、`parse` / `parse_view` / `parse_root`）的 JSON 安全 `std::meta::Module`。在 `telora_host.wasm`（`telora-host-wasm`）中可通过 `extra_meta_modules` 直接挂载并被用户脚本 `use my_fe as fe;` 导入，无需携带生成源码。

`TLX2` 转移表在 `num_states <= 65535` 时默认启用行去重 `u16` 压缩（header offset `36` 置位 `TLX2_FLAG_ROW_DEDUP_U16 = 1 | (num_unique_rows << 8)`），同时向后兼容旧版扁平 `u32` 格式（offset `36` 为 `0`）；`telora.gc.manifest` 中的 `types` 使用稀疏压缩格式并兼容旧版 JSON 数组。

在 Telora 应用或 Stage 0 代码中，可遍历 `parse_grammar` 或 `parse_root` 得到的 `CstTree` / 强类型节点视图，结合 `quote!`（支持 `let $(k) = ...`、`fn($(p), $(...ps))`、`{ $(k): v, $(...fields) }`、`$(res)?`、`.ty!($(t))`）与 `std/meta` 协议（含 `meta::Expr::LitBytes(hex)`、`meta::Expr::TypeAscription`、`meta::Expr::Try`、`meta::TypeRef::Record` 与 `meta::with_span`）将其直接 lowering 为 Telora HIR / `MetaModule`。

在 `telora_host.wasm` 中，`compile_telora_to_js` / `compile_meta_module_to_js` 支持可选参数 `format`（`"esm"` 默认，或 `"iife"`）、`source_map`（`"none"` / `"inline"` / `"external"`）与 `provenance`（默认 `false`；开启后通过 `WeakMap` 记录对象构造源位置），响应体返回可选 `source_map`。当 `format: "iife"` 时输出表达式形态 `(function createModule(ctx = {}) { ... })`（无前导空行、无 `export`），宿主可直接用 `const createModule = new Function("return " + js)()` 或 `vm.runInNewContext(js, { TextEncoder, TextDecoder })` 同步实例化（避免 `data:` URL `import` 的永久模块缓存泄漏）。生成的 JS 模块在出错时抛出带 `loc`、`locs` 与 `diagnostic` 的 `TeloraRuntimeError`，并可通过 `ctx.onDiagnostic` / `ctx.onWarn` 收集诊断；`crates/telora-host-wasm/js/telora-node.mjs` 提供 `runJsDetailed(js, exportName, { args, onDiagnostic, onWarn })` 直接返回结构化结果与 DSL 双侧溯源位置。

同时，`telora_host.wasm` 支持多文件 `dsl_sources: { [filename]: text }` 与跳过代码生成的纯检查入口 `check_meta_module` / `check_telora`（返回 `exports` 签名及含 `end_line`/`end_col`/`lsp_start_line`/`lsp_start_char`/`lsp_end_line`/`lsp_end_char` UTF-16 范围的 LSP 诊断）；`telora-node.mjs` 提供 `checkMetaModule(req)` 与 `checkTelora(req)`。

`compile_telora_to_js` / `compile_meta_module_to_js` 支持多导出打包参数 `exports: ["fn_a", "fn_b", ...]`（共享内部 helper），`telora-node.mjs` 提供 `instantiateJs(js, opts)` 一次性实例化并反复调用 `mod.call(name, ...args)`。

平台默认构建单个全能产物 `telora_host.wasm`（包含运行时宿主 + JS 编译器 + WasmGC 编译器）：

```bash
# 默认：全能单产物 telora_host.wasm（宿主 + JS + WasmGC 编译器）
cargo build --profile wasm-release --target wasm32-unknown-unknown -p telora-host-wasm

# 可选裁剪：JS-only 单产物（移除 telora-wasm-gc、wasmparser、wasm_encoder、regex_automata）
cargo build --profile wasm-release --target wasm32-unknown-unknown -p telora-host-wasm --no-default-features --features compiler

# 可选裁剪：仅运行时宿主
cargo build --profile wasm-release --target wasm32-unknown-unknown -p telora-host-wasm --no-default-features
```

在 `crates/telora-host-wasm/js/telora-node.mjs` 中只需传入 `hostWasm`（`createTeloraNodeCompiler({ hostWasm })` 或直接传 `Uint8Array`）；底层会从同一个 `WebAssembly.Module` 实例化 1 个长驻编译器实例（输出缓冲区使用 `compiler_out_ptr`/`compiler_out_len`）以及按需新建的隔离宿主实例（使用 `out_ptr`/`out_len`）。

## 按任务发现接口

```bash
telora query exports std/lexer
telora query exports std/parser
telora query at std/parser -p define_grammar
```
