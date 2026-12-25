# RFC 0329：预构建 SDK（`sdk.wasm`）导出固有方法、显式 ABI 函数（`@meta::abi_export`）与 Stage 0 自动派生插件

- 状态：Implemented（2026-12-25）
- 日期：2026-12-25
- 分支：`feat/rfc-0329-sdk-exports-and-auto-plugins`
- 依赖：RFC 0323（`@meta::auto_impl` / `@meta::attr`）、RFC 0326（预构建 `sdk.wasm` 与内存 `SdkHost`）、RFC 0327（固有 `impl` 与统一 `trait` 语法）、RFC 0328（`@meta::auto_inherent`）

## 动机与逻辑架构模型

RFC 0326 引入了单文件预构建制品 `sdk.wasm`，使上游领域包可以在零源码泄漏的前提下，通过纯接口头 `telora.sdk.meta` 与预编译插件段 `telora.sdk.stage0` 同时服务于 WasmGC（`SdkHost`）和 JavaScript（`telora compile-js`）。然而，当前 `sdk.wasm` 的导出与宿主能力仍停留在 RFC 0325 的 `@meta::type_fn` 与 `@meta::staged_fn` 阶段，与 RFC 0327/0328 之间存在两处明显断口：

1. **运行期链接断口**：上游 SDK 在公开类型上编写或生成的固有方法（`impl Order { pub def is_large: ... }`）以及普通顶层公开函数（`pub def make_order: ...`）无法跨 `sdk.wasm` 边界暴露给下游脚本与 `telora compile-js`。
2. **编译期插件断口**：上游 SDK 公开的 `@meta::auto_inherent` / `@meta::auto_impl` `trait` 宿主不会被导出到 `telora.sdk.meta`，对应的外部 plugin crate 也不会打包进 `telora.sdk.stage0`，`SdkHost` 在编译下游瞬态脚本时也尚未运行 Stage 0 展开循环。

本 RFC 建立清晰的正交二分架构：

```text
  [编译期 Stage 0]                              [运行期 Stage 1]
  a-plugin.wasm  ──(类型计算 + 代码生成)──▶  下游脚本 + 生成代码
                                                    │
                                        (RPC / Bridge 链接)
                                                    ▼
                                                 a.wasm
```

- **`a-plugin.wasm`（编译期扩展）**：逻辑上负责 `@meta::type_fn`、`@meta::staged_fn` 计划计算、`@meta::auto_impl` 与 `@meta::auto_inherent`。其中轻量、泛型、高阶操作（如 `with_<field>`、`key()`、`map`）由 `a-plugin.wasm` 直接生成到 Stage 1 本地，在 WasmGC 与 JS 两侧均保持本地直调、零序列化开销。
- **`a.wasm`（运行期黑盒服务/库）**：逻辑上承载业务实现、私有 helper 与常驻预加载数据（如 ontology 表）。下游 Stage 1 代码（含 `a-plugin.wasm` 生成的代码）通过统一的 **RPC / Bridge 链接**（复用现有 WasmGC `sdk_staged_call` 与 JS `ctx.wasmModel.callOp`）引用 `a.wasm`。
- **物理打包与逻辑解耦**：物理上 `a.wasm` 与 `a-plugin.wasm` 依然合装在同一个 `sdk.wasm` 文件中（运行期字节码 + `telora.sdk.stage0` custom section），零新增 Host ABI 导入，保持 `SDK_VERSION = 1` 向后兼容。

本 RFC **不包含**（非目标）：

- WasmGC 原生跨模块动态链接（`rec` type group ABI 脆弱，且无法复用给 `telora-js`）；
- `.rlib` 式静态 IR 链接包（序列化 MIR 供下游单态化泛型/高阶函数，留作后续独立方向评估，与本 RFC 正交）；
- 将 `WarmSdkRuntime` 内的本地 Stage 0 函数直接用作 `@meta::auto_inherent(local_fn)` / `@meta::auto_impl(local_fn)` 入口（留待 RFC 0330）。

## 能力一：显式 `@meta::abi_export` 导出普通函数与固有方法（`a.wasm` RPC 链接）

借鉴 Rust `cdylib` / `extern "C"` 的显式 ABI 契约设计，**只有显式标注 `@meta::abi_export` 的公开函数与固有方法才会跨越 `a.wasm` RPC 边界**。该标注表达的是脱离具体打包形态的稳定数据 ABI 契约（非泛型、参数与返回值可 `codec` 序列化），当前由 `telora build --sdk` 消费，未来也可直接复用于独立 Host 绑定、多语言绑定或远端 RPC 服务。未标注的普通 `pub def` 与泛型/高阶方法继续留在普通 package 依赖中正常使用，`telora build --sdk` 既不报错也不暴露它们，确保双用途 crate 友好。

### 1. 用户语法

```telora
use std::meta as meta;

pub type Order = struct {
    id: Int,
    amount: Int,
};

# ① 顶层公开函数导出
@meta::abi_export
pub def make_order: Fn(Int, Int) -> Order = fn(id, amount) {
    { id: id, amount: amount }
};

# ② 公开具名类型的固有方法导出（需支持 ImplMember 前置装饰器）
impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) {
        o.amount > 100
    };

    # 未标注的泛型/高阶方法仅对源码依赖可见，build --sdk 自动忽略
    pub def check_with: Fn(Self, Fn(Int) -> Bool) -> Bool = fn(o, pred) {
        pred(o.amount)
    };
};
```

为支持形态 ②，需同步在 `telora-cst`、`hir_lower`、`source_format` 与 `tree-sitter-telora` 中允许 `ImplMember` 携带前置装饰器（`@{decorator}* [pub] def|native ...`）。

### 2. 严格契约校验（零静默丢失）

一旦标注了 `@meta::abi_export`，编译器与 `telora build --sdk` 必须执行严格校验，不满足时直接报错并定位到原声明：

1. **声明位置与可见性**：
   - 只允许标注在**顶层 `pub def`** 或**公开具名类型（无类型参数）的非泛型固有 `impl` 的 `pub def` 成员**上；
   - 禁止标注在私有绑定、`let`、类型定义、`trait impl` 成员、`native` 成员或 `decl` 上。
2. **禁止泛型**：
   - 禁止函数级 `for(...)` 泛型参数；
   - 禁止带类型参数的 `impl(A) Target(A)` 成员。
3. **值边界可序列化（RPC-safe）**：
   - 签名必须是 `Fn(P1, ..., Pn) -> R`；
   - 所有参数 `Pi` 与返回值 `R` 必须为具体类型，且只由可 `codec` 编解码的类型组成（标量、`Unit`、`Tuple`、`Array`、`Option`、`Result`、`Dict`、`Map`、`Value` 以及全部字段/变体均可编解码的公开/标准库具名类型）；
   - 禁止 `Fn(...)` 闭包类型、`Type` / `TypeOf(...)`、无 codec 的不透明 native 类型，以及任何引用 SDK 私有类型（未从 SDK 公开导出）的签名。
4. **重复/冲突校验**：
   - 每个导出的 `SdkRuntimeOp` 使用稳定唯一名 `op_name`：
     - 顶层函数：`<module>:<fn_name>`；
     - 固有方法：`<module>:<TypeName>::<method_name>`；
   - 与已有 `staged_fn` 或其他 `abi_export` 的 `op_name` 冲突时在 `build --sdk` 阶段报错。

### 3. 零源码接口桩协议（内部 `@meta::abi_import`）

在 `std/meta.telora` 中新增严格对偶的一对标记：

- 面向用户的公开导出标记：`def abi_export: Unit = ();`
- 仅供接口头（如 `telora.sdk.meta`）使用的内部导入桩标记：`def abi_import: Fn(String) -> Unit = fn(_target) { () };`

`telora build --sdk` 为每个合法的 `@meta::abi_export` 在 `telora.sdk.meta` 中生成零源码接口桩（函数体固定为占位 `panic!("abi_import stub")`，不包含任何上游实现代码）：

```telora
@__sdk_meta::abi_import("sdk:onto_sdk:make_order")
pub def make_order: Fn(Int, Int) -> Order = panic!("abi_import stub");

impl Order {
    @__sdk_meta::abi_import("sdk:onto_sdk:Order::is_large")
    pub def is_large: Fn(Self) -> Bool = panic!("abi_import stub");
};
```

#### 下游（Stage 1，`telora-wasm-gc` 与 `telora-js`）语义

- `type_resolve` 识别 `@meta::abi_import("sdk:<op_name>")` 并登记到 `Mir::abi_imports: BTreeMap<SymbolId, AbiImportSpec>`，校验其参数必须符合 `"sdk:<op_name>"` 形式、声明必须为带完整签名的非泛型 `pub def`（顶层或固有成员），且跳过对占位 `panic!` 函数体的求值依赖收集。
- 代码生成（`telora-wasm-gc` 与 `telora-js`）为每个被引用的 `abi_imports` 符号合成普通闭包体：
  1. 将参数 `p0, p1, ..., pn-1` 依次 `codec::encode` 打包为 `args: Array(Value)`；
  2. 调用既有外部桥接：`sdk_staged_call(op_name, Value::None, args)`（WasmGC）或 `ctx.wasmModel.callOp(op_name, null, args)`（JS）；
  3. 将返回的 `Value` 通过 `codec::decode@[R]` 解码为真实返回类型 `R`（失败保留来源诊断）。
- 因为是真正的闭包/符号定义，下游脚本可以统一使用：
  - 直接调用：`make_order(1, 200)`；
  - 接收者方法调用：`order.is_large()`；
  - 关联路径调用：`Order::is_large(order)`；
  - 一等函数值传递：`array::map(orders, Order::is_large)`；
  - 在 `@meta::auto_inherent` / `@meta::auto_impl` 生成的 Stage 1 方法体中直接引用。

#### 上游（`sdk.wasm`，`codegen.rs::compile_sdk`）语义

`SdkRuntimeOp` 增加向后兼容的调用模式字段：

```rust
#[derive(Clone, Debug, Default, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SdkOpKind {
    /// 现有 @meta::staged_fn：Fn(plan: Value, args: Array(Value)) -> Value
    #[default]
    StagedFn,
    /// @meta::abi_export：按 param_types 解码 args -> 调用真实函数 -> 按 ret_type 编码 Value
    AbiExport,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SdkRuntimeOp {
    pub op_name: String,
    pub module: String,
    pub export_name: String,
    #[serde(default)]
    pub kind: SdkOpKind,
}
```

- `#[serde(default)]` 确保既有 `SDK_VERSION = 1` 制品无需重新构建即可正常加载。
- 对于 `SdkOpKind::AbiExport`，`compile_sdk` 在 `__telora_sdk_call` 分发分支中自动生成解码胶水：校验 `args.len() == params.len()`，按每个参数的真实 `TypeId` 调用 `codec::decode` 还原实参，调用 `rt_sym`，再按返回类型 `R` 调用 `codec::encode` 产出 `Value`。
- 上游 `rt_sym` 内部可自由访问 SDK 私有函数、私有类型与已初始化的预加载 `data` 表（例如 ontology 元数据），不向外部暴露任何内部细节。

## 能力二：SDK 导出 `@meta::auto_inherent` / `@meta::auto_impl` Trait 宿主与预构建插件（`a-plugin.wasm`）

### 1. `telora build --sdk` 导出 Trait 宿主与打包插件

在 `crates/telora-wasm-gc/src/sdk_build.rs` 中扩展导出集合：

1. 扫描 SDK crate 中所有公开导出的 `trait` 声明（`SymbolKind::Declaration(BindingKind::Trait)`）；
2. 若该 `trait` 挂载了 `@meta::auto_inherent("crate/mod:fn")` 或 `@meta::auto_impl("crate/mod:fn")`：
   - 将其 `plugin_entry` 与声明 crate 加入 `plugin_entries` 集合，复用 `compile_stage0_plugin` 编译为 WasmGC 字节码并去重打包进 `telora.sdk.stage0`（与 `type_fn` / `staged_fn` 共用 `SdkStage0Plugin`）；
   - 在 `telora.sdk.meta` 中完整还原该 `trait` 的纯接口声明：
     - `@__sdk_meta::auto_inherent("...")`、`@__sdk_meta::auto_impl("...")`、`@__sdk_meta::auto_impl_params(...)`（若存在）；
     - 全部 `@__sdk_meta::attr(Site)` 标记成员（含其参数签名 `Fn(...)` 或无参标记）；
     - 全部普通运行时 `decl name: TypeScheme;` 成员签名（若存在）；
   - 校验所有属性参数类型与 `decl` 成员签名只引用公开/标准库类型，禁止泄漏 SDK 私有类型；
3. 支持三种合法形态：
   - 纯 `@meta::auto_inherent` 宿主 trait（无普通运行时 `decl`）；
   - 纯 `@meta::auto_impl` 宿主 trait；
   - 同时挂载 `@meta::auto_inherent` 与 `@meta::auto_impl` 的双宿主 trait。
4. 同时支持 SDK 内部类型为自己应用 `@meta::auto_inherent` 生成的成员：若生成的方法上不带 `@meta::abi_export`（默认），它仅在 SDK 内部可用；若未来由插件主动为某方法输出 `abi_export` 属性，也自然服从同一显式契约（本 RFC 第一期先聚焦手写 `@meta::abi_export`，保留插件输出扩展空间）。

### 2. `SdkHost` 接入完整 Stage 0 展开循环

在 `crates/telora-wasm-gc/src/sdk_host.rs` 中：

- 为 `SdkHost` 增加内存级 `auto_impl_cache: AutoImplCache`（按 SDK 生命周期复用已编译插件与输出缓存，无需磁盘目录）；
- 在 `resolve_transient_mir(root_module, source)` 中接入 `expand_auto_impls`：
  - 使用 `PluginResolver::Prebuilt(self.stage0_plugins.clone())`；
  - `AutoImplHost::solve(&expanded)` 复用当前内存模块清单（`BUILTINS` + `self.meta.modules` + transient `root_module`）并注入 `SdkTypeFnEvaluator`；
  - `AutoImplHost::append_source(target_module, snippet)` 只允许向 transient `root_module`（及其子模块）追加生成代码，严禁篡改 `self.meta.modules` 中只读的 SDK 接口头；
  - **零开销快路径**：若首轮求解后 `mir.auto_inherents.is_empty()` 且 `mir.auto_impls.is_empty()`，直接结束，不触发任何 Stage 0 展开或二轮重解；
- 统一覆盖全部 `SdkHost` 入口：`check_source`、`eval_export`、`eval_fn_json`、`compile_transient_with`、`compile_transient_exports_with`（从而自动覆盖 `telora compile-js` 与 `telora sdk-host`）。
- 插件返回 `Err(Diagnostic)` 时，诊断经既有 `map_plugin_location` 精确映射回下游脚本源码位置。

### 3. 上下游组合闭环示例

```telora
# ===== 上游 plugin crate (onto_meta) =====
# 根据 @Entity::id 和字段生成本地零开销 key() / with_<field>()，
# 也可以调用 SDK 的 @meta::abi_export 固有方法或关联函数。

# ===== 上游 SDK crate (onto_sdk) =====
@meta::auto_inherent("onto_meta/lib:expand")
pub trait Entity {
    @meta::attr(Field) decl id;
};

pub type Policy = struct { min_amount: Int };
impl Policy {
    @meta::abi_export
    pub def is_strict: Fn(Self) -> Bool = fn(p) { p.min_amount >= 100 };
};

@meta::abi_export
pub def default_policy: Fn() -> Policy = fn() { { min_amount: 100 } };

# ===== 下游瞬态脚本 (plan.telora，零上游源码) =====
use onto_sdk::{ Entity, Policy, default_policy };

@Entity
type Order = struct {
    @Entity::id
    order_id: Int,
    amount: Int,
};

pub def answer: (Int, Int, Bool) = {
    let o: Order = { order_id: 1, amount: 50 };
    let o2 = o.with_amount(200);
    let p: Policy = default_policy();
    (o2.key(), o2.amount, p.is_strict()) # (1, 200, True) — WasmGC 与 JS 一致
};
```

## 放弃或延后的备选方案

1. **自动导出所有符合数据边界的 `pub def`（静默跳过泛型/`Fn`）**：
   - 放弃原因：用户更偏好类似 Rust `extern "C"` 的显式 `@meta::abi_export` 契约——导出面可审计，写错签名（如误加泛型或 `Fn` 参数）能立刻得到明确诊断，不会悄无声息地漏导出。
2. **将 SDK 方法体源码内联进 `telora.sdk.meta`**：
   - 放弃原因：破坏 RFC 0326 的零源码泄漏承诺，且内联方法体无法访问上游私有模块或预加载数据。
3. **WasmGC 原生跨模块动态链接**：
   - 放弃原因：WasmGC 跨模块 struct 依赖 isorecursive `rec` group 精确同构，ABI 极脆，且对 `telora-js` 完全不可用。
4. **`.rlib` 式序列化 MIR 静态链接包**：
   - 延后：适合未来无源码文本的纯泛型/高阶库分发场景，与本 RFC 的黑盒 RPC/Bridge 模型正交，可按需独立提案。
5. **在 `WarmSdkRuntime` 内直接运行 `@meta::auto_inherent(local_fn)`**：
   - 延后（RFC 0330）：本 RFC 先打通预构建外部 plugin crate（`telora.sdk.stage0`），控制复杂度并复用 `PluginResolver::Prebuilt`。

## 分阶段实施计划

- **Phase 1（语法、`std::meta` 协议与核心校验）**：
  - 在 `telora-cst`、`hir_lower`、`source_format` 与 `tree-sitter-telora` 中支持 `ImplMember` 前置装饰器；
  - 在 `crates/telora-core/modules/std/meta.telora` 新增并导出 `abi_export` 与 `abi_import`；
  - 在 `crates/telora-core/src/mir/` 新增 `AbiImportSpec`、`Mir::abi_imports`（以及 `abi_exports` 记录与 `seal.rs` 装饰器节点校验）；
  - 在 `type_resolve` 中实现 `@meta::abi_export`（位置/可见性/非泛型/RPC-safe 可序列化校验）与 `@meta::abi_import`（接口桩登记与跳过占位体检查）；
  - 补充核心单元测试（合法导出、私有用例拒绝、泛型/闭包参数拒绝、私有类型泄漏拒绝、重复导出拒绝）。
- **Phase 2（`sdk.wasm` 打包与 WasmGC 桥接代码生成）**：
  - 扩展 `crates/telora-wasm-gc/src/sdk.rs`（`SdkOpKind::{StagedFn, AbiExport}`，`#[serde(default)]`）；
  - 扩展 `crates/telora-wasm-gc/src/sdk_build.rs`：
    - 导出 `@meta::abi_export` 顶层函数与固有方法为 `SdkRuntimeOp` + 零源码 `@__sdk_meta::abi_import` 桩；
    - 导出公开 `trait` 宿主（`@meta::auto_inherent` / `@meta::auto_impl` / `@meta::attr` / `@meta::auto_impl_params`）并打包对应外部 plugin crate 到 `telora.sdk.stage0`；
  - 扩展 `crates/telora-wasm-gc/src/codegen.rs`：`compile_sdk` 为 `SdkOpKind::AbiExport` 生成 `codec::decode` 实参 → 调用真实 `rt_sym` → `codec::encode` 返回值的分发胶水；
  - 扩展 `crates/telora-wasm-gc/src/emit*.rs` 与 `plan.rs`：对下游 `Mir::abi_imports` 符号合成 `codec::encode(args)` → `sdk_staged_call` → `codec::decode(ret)` 闭包体；
  - 扩展 `crates/telora-wasm-gc/src/sdk_host.rs`：接入 `expand_auto_impls`（`PluginResolver::Prebuilt` + 内存 `AutoImplCache` + 无插件快路径 + 禁止修改 SDK 只读接口头）。
- **Phase 3（`telora-js` 与 CLI 端到端集成）**：
  - 扩展 `crates/telora-js/src/emit.rs` 与 `plan.rs`：对下游 `Mir::abi_imports` 符号合成 `codec::encode(args)` → `ctx.wasmModel.callOp(op, null, args)` → `codec::decode(ret)` 闭包体；
  - 补充 `telora build --sdk`、`telora compile-js`、`telora sdk-host` 的端到端测试（覆盖直接调用、`a.f(...)`、`Order::is_large`、一等函数传递、预加载数据访问、`@meta::auto_inherent` + `@meta::abi_export` 联动、零源码泄漏断言）。
- **Phase 4（SSOT 文档同步与全量验收）**：
  - 同步更新 `docs/design/LANGUAGE.md`、`docs/design/IMPLEMENTATION.md`、`guide/TELORA.md`、`guide/LIBSTD.md`；
  - 将本 RFC 状态更新为 `Implemented`；
  - 完成全工作区 release 测试（含 `telora-core`、`telora-cst`、`telora-wasm-gc`、`telora-js`、`telora --lib`、`telora --test cli`）。

## 可执行验收条件

1. **显式 `@meta::abi_export` 顶层函数与固有方法**：
   - SDK crate 中带 `@meta::abi_export` 的顶层 `pub def` 与非泛型公开类型固有 `pub def` 可经 `telora build --sdk` 成功打包为单文件 `sdk.wasm`，且二进制与 `telora.sdk.meta` 中不包含上游函数体源码或私有标识；
   - 未标注 `@meta::abi_export` 的泛型或含 `Fn` 参数的 `pub def` 不影响 `build --sdk` 成功，且不出现在 `telora.sdk.meta` 中；
   - 下游脚本在零上游源码环境下可通过 `make_order(...)`、`order.is_large()`、`Order::is_large(order)` 以及一等函数值 `array::map(orders, Order::is_large)` 调用，且在 WasmGC（`SdkHost`）与 Node.js（`telora compile-js`）得到完全一致结果；
   - 导出的 `@meta::abi_export` 函数/方法可访问 SDK 内部私有函数与已初始化的预加载 `data` 表。
2. **契约错误诊断**：
   - `@meta::abi_export` 标在私有绑定、`trait impl` 成员、泛型函数/泛型 `impl` 成员、含 `Fn` 参数或返回值的函数、含 `Type`/`TypeOf` 的函数或引用 SDK 私有类型的函数上时，报清晰静态错误并精确定位。
3. **SDK 导出 `@meta::auto_inherent` / `@meta::auto_impl` Trait 宿主**：
   - 纯 `@meta::auto_inherent`、纯 `@meta::auto_impl` 以及双宿主 `trait` 均可随 `telora build --sdk` 导出并预编译插件进 `telora.sdk.stage0`；
   - 下游脚本在 `SdkHost::check_source`、`eval_export`、`eval_fn_json` 与 `telora compile-js` 中均能展开并执行生成的方法，且生成的方法体可以调用 SDK 导出的 `@meta::abi_export` 函数/固有方法；
   - 插件返回的 `Err(Diagnostic)` 精确定位回下游脚本源码位置；
   - 下游脚本不使用 `@meta::auto_inherent` / `@meta::auto_impl` 时保持零 Stage 0 执行快路径；
   - 现有全部 RFC 0326 SDK 测试保持 100% 向后兼容通过。
4. **全量验证**：
   - `cargo test --release -p telora-cst -p telora-core -p telora-wasm-gc -p telora-js`
   - `cargo test --release -p telora --lib`
   - `cargo test --release -p telora --test cli`
   全部通过。
