# RFC 0326: 预构建 SDK 制品 (`sdk.wasm`) 与纯内存 `SdkHost`

- **状态**: 草案与 Phase C 实现
- **关联**: [RFC 0325](file:///opt/userhome/h00629578/ws2/telora/rfc/0325-staged-type-computation-abi.md)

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
- **外部绑定（`StagedRuntimeTarget::External(String)`）**：下游脚本检查与编译期无需本地实现函数，类型求解与冻结 `plan` 后，WasmGC 代码生成发出 `telora_host::sdk_staged_call(op_name, plan, args, loc)` 宿主导入调用，随后对返回值执行 `Special::Decode(Value, result_type)`。
