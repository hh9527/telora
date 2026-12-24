# RFC 0326: 预构建 SDK 制品 (`sdk.wasm`) 与纯内存 `SdkHost`

- **状态**: 草案与 Phase C 实现
- **关联**: [RFC 0325](0325-staged-type-computation-abi.md)

## 背景与目标

在 `dari + telora`（或 Agent 现场生成受限 Telora 脚本消费领域底座）场景下，系统自然分成两层：

1. **离线 / CI 构建端（持有 `.telora` 业务与本体源码）**：将库 crate、Stage 0 类型计算插件与静态数据打包为单一预构建制品 `sdk.wasm`。
2. **现场 / 运行端（零上游 `.telora` 源码暴露、可只读文件系统）**：
   - `SdkHost::load(&sdk_wasm)` 在服务启动时一次性加载 `telora.sdk.meta` 纯接口清单、预热 `telora.sdk.stage0` 插件、并冷启初始化一次 Stage 1 运行期实例（`__telora_sdk_init`）。
   - 每次 Agent 交互在纯内存中运行 `check_source` / `eval_export` / `eval_fn_json`：下游瞬态 WasmGC 模块只编译几十 KB 的胶水逻辑，通过 `telora_host::sdk_staged_call` 桥接调用常驻热实例的 `__telora_sdk_call`，返回边界由 WasmGC `Special::Decode` 恢复强类型并做完整性校验。

---

## `sdk.wasm` 制品结构

除了复用 RFC 0324 的 `telora.gc.manifest`、`telora.gc.data` 与 `telora.gc.build` 自定义段，`sdk.wasm` 额外导出并携带：

1. **Wasm 导出入口**：
   - `__telora_sdk_init() -> i32`：按拓扑序初始化所有公开 `@meta::staged_fn` 运行期函数所依赖的全局变量与打包静态数据，返回 `1`（成功）或 `0`（初始化失败，诊断保存在 `StoreState`）。
   - `__telora_sdk_call(op_idx: i32, plan: (ref null any), args_val: (ref null any), loc: i64) -> (ref null any)`：按算子索引分发至对应 `runtime_fn(plan, args)` 并返回 `std::value::Value`。
2. **`telora.sdk.meta`（JSON）**：
   - `version`: `1`
   - `crate_name`: SDK 根 crate 名
   - `modules`: 仅由编译器从已求解 MIR 公有导出合成的纯接口声明（只含公有结构体/枚举/Newtype 骨架、`@meta::indexed`、`@meta::type_fn`、`@meta::staged_fn` 签名与词汇表、公有 `pub use` 重导出；**严禁包含上游 `.telora` 原始源码或 `def`/`let`/`impl` 函数体**）。
   - `runtime_ops`: `{ op_name, module, export_name }` 顺序表，索引对应 `__telora_sdk_call` 的 `op_idx`。
   - `stage0_plugins`: `{ entry, sha256 }` 清单。
3. **`telora.sdk.stage0`（二进制长度前缀打包）**：
   - 格式：`u32_le count` + 重复 `[u32_le entry_len][entry_utf8][u32_le wasm_len][stage0_wasm_bytes]`，直接装载至 `PluginResolver::Prebuilt`。

---

## 外部运行期绑定：`StagedRuntimeTarget::External`

下游合成接口中的 `@meta::staged_fn` 第二参数允许字符串字面量 `"sdk:<op_name>"`：

```telora
@meta::staged_fn("plugins/lib:stage_from", "sdk:app/query:from", { Query: Query })
pub type from = meta::StagedFn;
```

- **本地绑定（`StagedRuntimeTarget::Local(SymbolId)`）**：同包编译或构建 `--sdk` 时绑定至本地 `def` 闭包。
- **外部绑定（`StagedRuntimeTarget::External(String)`）**：下游脚本检查与编译期无需本地实现函数，类型求解与冻结 `plan` 后，WasmGC 代码生成在编译期将 `plan` 预序列化为 UTF-8 JSON 字节常量，并把实参直接流式写入 `TY_JSON_BUF`（跳过中间 `Value` 构造与宿主 `stringify_value_ref`），发出 `telora_host::sdk_staged_call(op_arr, op_start, op_len, plan_arr, plan_start, plan_len, args_arr, args_start, args_len, loc)` 宿主导入调用（常驻热 SDK 实例仍通过 `__telora_sdk_call` 接收解码后的 `Value`），随后对返回字节解析出的 `Value` 执行 `Special::Decode(Value, result_type)`。

---

## 统一热实例 Stage 0：`sdk_stage0:<entry_name>`

为支持 Stage 0 在类型检查期直接读取 `sdk.wasm` 已初始化的本体/领域元数据与静态数据（`data ... = import(json)` 及预计算 `def` 全局索引），并消除多个独立 Stage 0 `.wasm` 副本：

1. **SDK 本地 Stage 0 符号绑定（`Stage0Target::Local(SymbolId)`）**：
   - `@meta::type_fn(local_stage0_fn[, vocab])`：编译器校验 `local_stage0_fn` 为非泛型值绑定，类型为 `Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic)`。
   - `@meta::staged_fn(local_stage0_fn, runtime_fn[, vocab])`：编译器校验 `local_stage0_fn` 为非泛型值绑定，类型为 `Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic)`。
2. **合成接口绑定（`Stage0Target::SdkEntry(String)`）**：
   - `telora build --sdk` 为使用本地 Stage 0 函数的导出符号在 `telora.sdk.meta` 合成接口中生成 `"sdk_stage0:<entry_name>"`（不暴露私有 Stage 0 辅助函数名），且不为这些条目打包冗余的 `telora.sdk.stage0` 二进制。
3. **单一 `sdk.wasm` 热执行**：
   - `sdk.wasm` 将 `stage0_symbols` 与 `runtime_symbols` 一并 seal 进同一模块，额外导出 `__telora_arg_witness` 与 `__telora_sdk_stage0_call(s0_idx: i32, input: (ref null any)) -> (ref null any)`；`SdkMetadata::stage0_entries` 记录 `{ entry_name, module, export_name, arg_type, ret_type }`。
   - `SdkHost` 在启动时从 `__telora_arg_witness` 提取一次 `TypePres`，并在类型检查期间将 `"sdk_stage0:<entry_name>"` 直接路由至同一常驻热实例的 `__telora_sdk_stage0_call`（命中结果同样按 `sdk_sha256` 缓存在内存表）。
4. **向后兼容**：继续通过 `"crate/module:export"` 与 `telora.sdk.stage0` + `PluginResolver::Prebuilt` 支持外部独立 Stage 0 插件 crate。

---

## 跨 crate 依赖类型静态链接（`ontology -> model_foo.wasm`）

在双层两阶段工作流中，`ontology` crate 向 `model_foo` 提供建模用 `trait` / `@meta::auto_impl` 与通用查询算子（中间不独立分发 `ontology.wasm`），最终仅交付单一制品 `model_foo.wasm`：

1. **按需静态链接外部纯类型骨架**：当 `model_foo` 的公有类型、`vocab` 或 `pub use` 引用了非 `std` 依赖 crate（如 `onto::onto::{ DateTimeUtc, Query, Table }`) 的类型时，`build_sdk_artifact` 传递闭包收集这些被引用的外部类型（以及所需的祖先 `pub mod` 模块壳），在 `telora.sdk.meta` 中一并合成脱源码纯类型骨架。
2. **裁剪内部建模资产**：依赖 crate 中的建模 `trait`、`@meta::auto_impl`、`onto_meta` 插件信息以及所有函数体均不写入 `telora.sdk.meta`；运行期与 Stage 0 函数实现已由编译器静态链接进 `model_foo.wasm` 的 WasmGC 字节码，现场 `SdkHost` 只需加载这一个 `.wasm` 文件。
