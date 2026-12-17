# RFC 0324：WasmGC + Wasmtime 运行时与确定性 Host ABI

- 状态：Step 0 PoC（`crates/telora-wasm-gc`）已实测通过；Step 1–3 待分分支落地
- 日期：2026-12-17
- 分支：`next`
- 依赖：RFC 0280、RFC 0323

## 动机与现状诊断

在 RFC 0323 完成 Stage 0/Stage 1 反射闭合后，当前 Telora 运行时仍建立在「手写线性内存物理布局 + 自建 Guest RT/GC + `wasmi` 解释执行」之上，在稳定性、确定性与计算吞吐三方面均成为核心制约：

1. **手写物理布局与双套 GC 带来的复杂度与脆弱性**：
   - `crates/telora-wasm-shared` 与 `crates/telora-wasm/rt/` 共约 6,600 行、codegen 约 2.4 万行耦合在同一套手工线性内存布局（8 字节 `Loc` 值头、`INLINE_FIELDS`、`0x80000000` scratch 高位命名空间、`ROOTS_SET` shadow frame 协议、5 张对象/资源句柄表）之上；
   - 运行时是 `direct_heap`（`dlmalloc` + 只增不缩的 `Vec<Allocation>` + `gc_mark` 每次 GC 临时分配 4 个 `BTreeSet` + `O(N)` 线性扫槽的 `tables.rs`），快照与冻结又维护另一套复制压缩器（`rt/collect.rs`）；高内存压力下 GC 本身可能触发 `allocator-failure` trap，且代码生成漏掉一个局部根发布就会引发内存生命周期 bug。
2. **`telora-rt.wasm` 模板庞大，且重型计算在 `wasmi` 中解释执行（实测吞吐低于 Python）**：
   - 所有 Wasm 制品（含 Stage 0 AutoImpl 插件与最小业务模块）都强制预链接约 **1.42 MiB** 的 `telora-rt.wasm`（包含 `regex-automata` Unicode 数据表、JSON/YAML/TOML 解析器与 `dlmalloc`），导致最小服务构建产物即达 1.46 MiB；
   - `regex`（NFA PikeVM）、`telora-data` 解析、排序、哈希、格式化全部在 `wasmi` 解释器中逐指令运行，导致 `lab-ontology` 等重初始化、多请求业务性能甚至低于 Python（CPython 原生 C 扩展）。

本 RFC 决定彻底放弃「Telora 自管线性内存物理布局与 Guest RT」，全面转向 **WasmGC + Wasmtime（Cranelift JIT + `Collector::Copying`）+ 极简纯确定性 Host ABI**，并在本波暂时裁剪 TOML/YAML 支持（保留 JSON）。

## Step 0 PoC 实测结论

已新增最小验证 crate [telora-wasm-gc](file:///opt/userhome/h00629578/ws2/telora/crates/telora-wasm-gc/Cargo.toml)（基于 `wasmtime 51.0.1`，开启 `cranelift`, `gc`, `gc-copying`, `runtime`, `std`；`wasm-encoder 0.259`），同时开启：
- `Config::wasm_gc(true)`、`Config::wasm_function_references(true)`、`Config::wasm_tail_call(true)`
- `Config::consume_fuel(true)`
- `Config::collector(Collector::Copying)`
- `Config::gc_heap_initial_size`、`gc_heap_reservation`、`gc_heap_may_move(false)`、`gc_heap_reservation_for_growth(0)`

`cargo test --release -p telora-wasm-gc -- --nocapture` 3 项 PoC 用例全部通过，关键验证结果与工程约束如下：

1. **WasmGC 复合类型与分派**：`Struct`（带首字段 `loc: i64`）、`(array (mut i8))` 字符串切片、`sub` / `sub final` 枚举子类型 + `br_table` + `ref.cast`、以及基于 `return_call_ref` 的闭包分派全部正常验证执行。
2. **尾调用 + 复制收集器 + 环回收 + Fuel 确定性**：
   - 示例字节码体积 **202 B**（无 Guest RT）；Cranelift JIT 编译 **2.976 ms**；AOT 序列化反序列化 **0.061 ms**；
   - 在 **2 MiB 预留 / 256 KiB 初始 `Copying` GC 堆** 下执行 **50,000 次 `return_call` 尾递归**（每次分配新 GC `Struct`）耗时 **0.480 ms**，堆容量保持 **262,144 B** 未增长；
   - 在同堆下分配 **20,000 个互相引用的双节点环** 耗时 **0.144 ms**，证明 `Collector::Copying` 可确定性回收循环引用（避免 `DeferredReferenceCounting` 的环泄漏问题）；
   - 低配额触发确定性 `Trap::OutOfFuel`。
3. **关键 API 边界发现（PoC 直接排雷）**：
   - **Host GC Rooting 边界**：Host 回调返回值 `Rooted<StructRef>` / `Rooted<ArrayRef>` 必须直接分配在传入的 `&mut caller` 上；若在回调内新建子 `RootScope` 并用其分配返回对象，作用域 `Drop` 会在值返回 Wasm 前将其 unroot 并触发 trap。
   - **StoreLimits 与 GC 堆联动**：Wasmtime 51 中 `StoreLimitsBuilder::memory_size` 同样限制 `Collector::Copying` 的底层存储增长，配置 `linear_memory_limit_bytes` 时必须与 `gc_heap_limit_bytes` 协同（不再误用 64 KiB 线性内存上限卡死 GC 堆）。

## 核心架构设计

### 1. 执行引擎、GC 策略与确定性边界

- **引擎与 GC**：统一使用 `wasmtime`（Cranelift JIT）+ `Collector::Copying`（Cheney 半空间复制追踪收集器）。放弃 `DeferredReferenceCounting`，确保互递归闭包/环状对象图零泄漏且分配接近 bump-pointer。
- **栈根精确性**：栈上活跃 GC 引用完全由 Cranelift stack map 与 Wasmtime 运行时管理，删除 `ROOTS_ENTER` / `ROOTS_LEAVE` / `ROOTS_SET` / `ROOTS_SAFEPOINT`、`frame_scratch` 及手工 `direct_heap` 登记表。
- **资源上限**：每次初始化/请求由 `consume_fuel` 与 `gc_heap_reservation` + `StoreLimits` 共同约束；`Module::serialize` / `deserialize` 可支持后续快速加载。

### 2. WasmGC 统一值表示（v1）

v1 采用**「强类型 WasmGC Struct + 首字段 `loc: i64`」**，保持「1 Telora 值 = 1 引擎托管引用」：

| Telora 类型 | WasmGC 表示 | 说明 |
|---|---|---|
| `Int` / `Float` / `Bool` / `Unit` | `(struct (field $loc i64) (field $val i64/f64/i32))` | `Unit` 仅含 `$loc`；保留精确来源且类型统一 |
| `String` / `Bytes` | `(struct (field $loc i64) (field $buf (ref $Bytes)) (field $start i32) (field $end i32))` | `$Bytes = (array (mut i8))`，切片零拷贝 |
| `Struct` / `Tuple` / `Newtype` | `(struct (field $loc i64) (field $f0 (ref $F0)) ...)` | 字段布局全静态封闭，无需运行时 `INLINE_FIELDS` 标记 |
| `Enum` / `Option` / `Value` | 基类 `(sub (struct (field $loc i64) (field $tag i32)))` + 各变体 `(sub final $Base ...)` | `struct.get $tag` + `br_table` + `ref.cast` 精确解构 |
| `Array(T)` | `(struct (field $loc i64) (field $elems (ref $ArrT)) (field $start i32) (field $end i32))` | 切片共享底层 `(array (mut (ref $T)))`，COW 分叉 |
| `Dict(K, V)` | `(struct (field $loc i64) (field $keys (ref $ArrK)) (field $vals (ref $ArrV)) (field $len i32))` | 保持按规范键排序与二分查找语义 |
| `Function`（闭包） | `(struct (field $loc i64) (field $fn (ref $Sig)) (field $env (ref null any)))` | `$fn` 通过 `call_ref` / `return_call_ref` 调用 |

- **尾调用**：直接使用 Wasm 原生 `return_call` 与 `return_call_ref`，不再手工复制 `frame_scratch` transfer 包。
- **失败传播**：函数统一返回 `(ref null $Ret)`，`ref.null` 表示语言失败（`fail!`、`blame!`、`@check` 拒绝等）；不依赖异常提案，不改变 Wasm 调用栈展开语义。

### 3. 零 Guest RT 与确定性 Host ABI（`telora_host` v1）

彻底移除 `crates/telora-wasm/rt/` 与预链接 `telora-rt.wasm`（1.42 MiB 模板归零）。`telora` 与 `telora-run` 共用同一套无 I/O、无随机、无系统时钟的确定性 `telora_host` import 集合：

1. **JSON**：`json_parse`、`json_stringify`。复用 `crates/telora-data` 的两阶段 JSON 解析器与 `DataLimits`，Host 侧直接消费来源范围 `Loc` 构造并返回 WasmGC `Value` 对象图（解析失败写入诊断并返回 `null`）。
2. **Regex**：`regex_compile`、`regex_is_match`、`regex_captures` 等。使用 Host 原生 `regex` crate，per-Store 句柄表维护已编译正则，Store 生命周期结束自动释放，零手写表 sweep 负担。
3. **文本 / 格式化 / 哈希 / 排序 / 路径**：`sha256`、`dict_key_hash`、`string_compare`、`text_*`（split/replace/indent/trim_margin）、`float_to_string`、`parse_int/float`、`path_*`。
4. **诊断与来源**：`diag_push`、`diag_scope_enter` / `diag_scope_leave`（支撑 `rt::with_diagnostics` 嵌套捕获）、`source_name` / `subject_label`。

**确定性计费原则**：重型 Host call（JSON 解析/写出、Regex 编译/匹配、长数组排序、SHA-256 等）按输入字节或元素规模通过 `Caller::consume_fuel` 扣减等价燃料，避免 Guest 借 Host 调用绕过 fuel 预算。

### 4. 本波暂时裁剪边界

1. **暂时裁剪 TOML / YAML 支持**：仅保留 JSON 数据模块导入与 `std::json`（清理对应夹具或标为暂不支持），集中火力先把 WasmGC 主链路打通。
2. **`--snapshot` 后置**：切至 WasmGC 后冷启动、JIT 编译与初始化本身极快（PoC 编译 < 3 ms、AOT 反序列化 ~60 us）；先不在首版引入复杂跨存储 WasmGC 图序列化，待主链路全绿后再基于 Wasmtime `Module::serialize` + 值图重建补齐。

## 分阶段实施路线图（按分支推进合入 `next`）

- **Step 0（已完成，本 RFC）**：建立 `crates/telora-wasm-gc` 并验证 Wasmtime 51 WasmGC + `Collector::Copying` + `return_call`/`return_call_ref` + `consume_fuel` + Host `StructRef`/`ArrayRef` 互操作全通。
- **Step 1（核心语言 MVP + 首轮基准）**：
  - 在 `telora-wasm-gc` 实现完整类型表生成与核心表达式/模式/构造/函数/尾调用 codegen、JSON/Regex/Diag Host ABI 与 `eval` 执行器；
  - 跑通 `type_structure` 基线与 RFC 0323 后的 30 类型领域服务（对比旧 `wasmi` 后端的制品体积、编译/加载耗时、初始化耗时与执行吞吐）。
- **Step 2（服务模型、Stage 0 与全量验收切换）**：
  - 接通 `TransformService`、`ServiceCollection`、`http::Routes`、`telora test`、`telora build`、`telora-run` 以及 Stage 0 AutoImpl 插件执行器；
  - 裁剪/下线 `toml`/`yaml` 对应路径，使全量单元与语言验收测试在 WasmGC 后端上全部通过。
- **Step 3（彻底清理旧线性内存实现）**：
  - 移除 `crates/telora-wasm/rt/`、`telora-rt.wasm` 构建流水线、`direct_heap`、`gc_roots`、`frame_scratch`、`layout_image`、`trace` 以及 `wasmi` 依赖，完成文档与 SSOT 同步。

## 验收标准

1. **稳定性与确定性**：高并发/高迭代分配及成环图在受限 `gc_heap_reservation` 下通过 `Collector::Copying` 稳定回收，不触发 GC 自身分配 OOM；`OutOfFuel` 与内存限制均可预期拦截。
2. **体积与编译期**：彻底消除 1.42 MiB `telora-rt.wasm` 基线开销，Stage 0 插件与普通业务 `.wasm` 体积降至纯字节码量级。
3. **运行吞吐**：依托 Cranelift JIT + 原生 Host JSON/Regex，重计算、多请求与大规模初始化图负载相较 `wasmi` 线性内存方案实现数量级提升。
