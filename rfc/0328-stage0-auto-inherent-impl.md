# RFC 0328：Stage 0 生成固有 impl（`@meta::auto_inherent`）

- 状态：Proposed（待检视确认后实施）
- 日期：2026-12-25
- 分支：`feat/rfc-0328-stage0-auto-inherent`
- 依赖：RFC 0323（Stage 0 `@meta::auto_impl` / `@meta::attr`）、RFC 0325（Stage 0 类型计算 ABI）、RFC 0327（固有 `impl`、方法调用与关联路径）

## 动机与范围

RFC 0323 将编译期元数据与自动实现收敛为受唯一 `trait` 约束的 `@meta::attr` + `@meta::auto_impl` 体系；RFC 0327 为 Telora 补齐了统一 `trait`/`impl` 块语法、Rust 风格固有 `impl`、静态方法调用 `a.f(...)` / `a.f@[T](...)`、关联函数路径 `Type(Args)::f(...)` 以及 LSP / `telora query methods` 工具链。

然而，在领域建模中，大量由元数据驱动的类型行为并不是“实现某个跨类型 Trait”，而是**随字段、注解或变体结构动态决定方法名与签名的固有 API**——例如：

- 根据 `@Entity::primary_key` 标注，为 `User` 生成 `user.primary_key() -> Int` 或 `User::from_id(id)`；
- 根据字段注解为 `Order` 生成 `order.with_status(next)`、`order.is_pending()`、`order.summary()` 等强类型构造/查询方法；
- 在泛型容器或领域值上生成带约束的固有方法（如 `impl(A: Display) Box(A) { pub def label: Fn(Self) -> String = ...; }`）。

这些能力如果强行塞进固定签名的 Trait，会丢失按字段/属性定制的方法名与精确类型；如果回退到运行期反射，则会破坏 RFC 0323 的零反射闭合目标。

本 RFC 将 RFC 0323 与 RFC 0327 打通，确立以下三项核心设计决策：

1. **数据驱动动态方法集**：允许 Stage 0 插件根据目标类型的结构与 `@meta::attr` 元数据动态决定生成的固有方法名、可见性、方法级泛型参数、签名与方法体；通过确定性缓存接入前端与工具链（与 RFC 0325 `type_fn` 的确定性编译期求值理念一致）。
2. **复用 `trait` 作为 `@meta::attr` 词表宿主**：新增 `@meta::auto_inherent("plugin/mod:fn")`。一个 `trait` 可以**仅**携带 `@meta::auto_inherent`（作为纯属性词表 + 固有方法生成器，不要求声明普通运行时 trait 方法），也可以同时携带 `@meta::auto_impl` 与 `@meta::auto_inherent`（同时派生 Trait 实现与固有 API）。
3. **严格限定目标为标注类型自身**：生成的固有 `impl` 只能以被标注的目标类型 `Target`（及其类型参数）为目标，支持可选的 `impl(A: Bound) Target(A)` 泛型约束，严格遵守 RFC 0327 的 package 级孤儿原则与重叠一致性规则。

本 RFC **不包含**（非目标）：

- 为外部包装类型生成固有 `impl`（例如标在 `User` 上却生成 `impl Dataset(User)`）；
- 放宽 RFC 0323 的“无自由 attribute”铁律（所有 `@...` 必须归属某个声明了 `@meta::attr` 的 `trait`）；
- 允许 Stage 0 生成 `native` 固有成员；
- 引入任何运行期反射表、动态方法查找或 vtable。

## 用户可见语义

### 1. Trait 宿主语法：`@meta::auto_inherent`

在 `trait` 定义上使用 `@meta::auto_inherent("crate/module:export")` 注册 Stage 0 固有 `impl` 生成器：

```telora
use std::meta as meta;

# 场景 A：纯属性词表 + 动态固有 impl 生成器（无运行时 trait 方法）
@meta::auto_inherent("model_meta/entity:expand")
@meta::auto_inherent_params(meta::ParamMode::Inherit) # 或复用 @meta::auto_impl_params
trait Entity {
    @meta::attr(Field) decl id;
    @meta::attr(Field) decl indexed;
    @meta::attr(Type) decl label: Fn(String);
};

# 场景 B：同一 trait 可同时注册 @meta::auto_impl 与 @meta::auto_inherent
@meta::auto_impl("model_meta/codec:expand_trait")
@meta::auto_inherent("model_meta/codec:expand_methods")
trait DomainRecord {
    @meta::attr(Type) decl table: Fn(String);
    decl table_name: Fn(Self) -> String;
};
```

规则：

- 同一 `trait` 上**禁止**重复注册 `@meta::auto_inherent`（与 `@meta::auto_impl` 一样报重复注册错误，附带上一处注册位置）。
- `@meta::auto_inherent` 同样受 `telora-crate.json` 的 `metaDependencies` 隔离约束，插件 crate 必须先于 Stage 1 crate 独立封闭编译。
- 参数约束继承模式复用既有 `meta::ParamMode`（默认 `Inherit`；若同时挂了 `@meta::auto_impl_params`，以显式声明为准，插件返回的 `bounds` 在 `Inherit` 模式下与类型参数约束合并去重）。
- 若 `trait` 仅声明 `@meta::auto_inherent` 而没有普通 `decl` 运行时成员，它是合法的属性宿主，但不能被手写 `impl MyTrait for T`。

### 2. 消费侧语法与触发规则

消费侧与 RFC 0323 完全一致：在具名类型声明（或其字段 / 变体）上贴归属该 `trait` 的 `@Trait` / `@Trait::attr(...)` 即可触发：

```telora
@Entity::label("user")
type User = struct {
    @Entity::id
    user_id: Int,
    @Entity::indexed
    email: String,
};

# 由 Stage 0 动态生成的固有方法与关联函数（无需手写 impl User）：
#   impl User {
#       pub def entity_label: Fn() -> String = fn() { "user" };
#       pub def key: Fn(Self) -> Int = fn(u) { u.user_id };
#       pub def with_email: Fn(Self, String) -> Self = fn(u, v) { u <~ { email: v } };
#   };
pub def example: (String, Int, String) = {
    let u: User = { user_id: 1, email: "a@b.com" };
    let u2 = u.with_email("c@d.com");
    (User::entity_label(), u2.key(), u2.email)
};
```

触发与归组规则：

- 与 `@meta::auto_impl` 共享同一套属性目标位置校验（`Type` / `Field` / `Variant`）与参数类型校验；
- 同一 `(TargetType, Trait)` 上的全部类型级、字段级、变体级归属标注按源码顺序统一归组，构成一条 `AutoInherentRecord`；
- 仅当 `TargetType` 是具名类型且所在模块拥有该类型（天然满足 RFC 0327 package 级孤儿原则）时合法。

### 3. 生成产物的语义边界（完全对齐 RFC 0327）

Stage 0 插件输出的固有 `impl[(P: Bounds...)] Target[(P...)] { ... };` 与手写固有 `impl` 走**完全相同的** HIR/MIR、类型求解与代码生成管线，不享有任何特权：

1. **显式 `: TypeScheme`**：每个生成的方法都必须携带由 `signature: meta::TypeRef` 渲染的完整签名；
2. **禁止未约束类型参数（E0207）**：生成的 `impl` 头部参数固定取自 `target.type_params`，天然全部出现在 `Target[(P...)]` 中；
3. **孤儿原则与 `enum` 变体互斥**：与 `enum` 任何 variant 同名的方法直接报静态错误；
4. **重叠一致性（Coherence）**：手写 `impl` 与生成 `impl`、或两个不同 `@meta::auto_inherent` trait 为同一类型生成的 `impl` 之间，若存在同名成员，静态阶段直接报错并保留来源位置；成员名两两不相交时允许共存；
5. **无静默劫持**：生成的固有方法与当前作用域内可用 `trait` 方法同名同时命中时，一律报编译期歧义错误并要求显式消歧（`Type::f(...)` / `Trait::f(...)`）；
6. **可见性与 receiver 资格**：`is_pub` 控制 `pub def` 或模块私有 `def`；首参在声明环境下与 `Self` 定义等价的成员具备 receiver 资格，其余为关联函数；方法支持自身 `for(...)` 泛型参数与约束；
7. **禁止 `native` 成员**：生成代码只能包含普通 `def` 成员。

### 4. 受约束固有 `impl`：`impl(A: Bound) Target(A)`

本 RFC 同步完善并测试**手写与生成**两种来源的受约束固有 `impl` 行为：

```telora
impl(A: fmt::Display) Box(A) {
    pub def label: Fn(Self) -> String = fn(b) {
        fmt::render(b.value.fmt(fmt::empty()))
    };
};
```

- 在 `Box(Int)` 上（`Int: Display` 成立），`b.label()` 与 `Box(Int)::label(b)` 均可调用；
- 在未实现 `Display` 的类型 `Box(Raw)` 上，调用 `b.label()` 报明确的约束未满足错误；
- 方法查找与 `MirQuery` 补全复用既有 `imp.bounds` / `imp.requirements` 与 `trait_satisfied_slot` 证据判定，确保静态语义与编辑器补全一致。

## `std::meta` 纯数据协议扩展

### 1. 复用输入与新增标记

- **输入复用**：插件函数接收现有 `meta::AutoImplInput`（`target: TypeDecl`, `trait_sym: Sym`, `trait_attrs: Array(AttrInstance)`），无需重复定义输入结构体。
- **新增标记**：
  ```telora
  def auto_inherent: Fn(String) -> Unit = fn(_entry) { () };
  ```
  并在 `std/meta.telora` 的 `pub use self::{ ... };` 中导出。

### 2. 扩展 `meta::TypeRef` 以完整表达固有方法签名

当前 `meta::TypeRef` 仅覆盖 `Named` / `Param` / `Tuple` / `Array` / `Option` 与基础标量。为支持动态固有方法签名与关联函数，扩展如下变体（并在 `telora-wasm-gc/src/auto_impl/render.rs` 实现完整的 `render_type_ref`）：

```telora
type TypeRef = enum {
    SelfType,                                  # 渲染为 `Self`
    Named((Sym, Array(TypeRef))),
    Param(String),
    Tuple(Array(TypeRef)),
    Array(TypeRef),
    Option(TypeRef),
    Result((TypeRef, TypeRef)),                # 渲染为 `Result(A, E)`
    Map((TypeRef, TypeRef)),                   # 渲染为 `Map(K, V)`
    Dict(TypeRef),                             # 渲染为 `Dict(V)`
    Record(Array((String, TypeRef))),          # 渲染为 `{ k: T, ... }`
    Fn((Array(TypeRef), TypeRef)),             # 渲染为 `Fn(A, B) -> R`
    Int,
    Float,
    String,
    Bool,
    Bytes,
    Unit,
    Never,
    Value,
};
```

- `SelfType` 只能出现在固有 `impl` 签名语境中（渲染为 `Self`），确保声明期 receiver 资格可被精确表达。
- `signature` 必须是 `TypeRef::Fn((params, ret))`；若插件返回非函数签名，在渲染阶段返回明确诊断错误（指向目标类型声明位置）。

### 3. 新增输出结构与插件函数签名

```telora
type InherentMethod = struct {
    name: String,
    is_pub: Bool,
    type_params: Array(String),
    type_param_bounds: Array(ImplBound),
    signature: TypeRef,
    body: Expr,
};

type AutoInherentOutput = struct {
    bounds: Array(ImplBound),
    methods: Array(InherentMethod),
};
```

插件入口函数契约：

```telora
Fn(meta::AutoImplInput) -> Result(meta::AutoInherentOutput, meta::Diagnostic)
```

`render_auto_inherent_snippet` 渲染规则：

```telora
impl(A: Display) Box(A) {
    pub def map_label: for(B: Display) Fn(Self, Fn(A) -> B) -> String = fn(b, f) { ... };
};
```

- 若 `type_params` 为空，省略 `for(...)`；否则按 `type_params` 顺序渲染，并将 `type_param_bounds` 合并到对应参数（支持 `+` 多约束）；
- `impl` 头部约束由 `output.bounds` 渲染（与 `AutoImplOutput` 一致），且 `Param` 名称必须在 `target.type_params` 内。

### 4. `meta::Expr` 表达式补充（按需）

为便于生成的方法体调用其他关联函数或带显式方法级泛型参数的方法，可按需补充：

- `AssocCall((TypeRef, String, Array(TypeRef), Array(Expr)))` → `Type::member@[T...](args...)`
- `MethodCallGeneric((Expr, String, Array(TypeRef), Array(Expr)))` → `recv.method@[T...](args...)`
- `RecordUpdate((Expr, Array((String, Expr))))` → `base <~ { field: value, ... }`

并与既有 `quote!` 卫生拼接保持兼容。

## 编译管线与缓存架构

### 1. 为什么必须采用 Pre-Seal 展开阶段

与 `@meta::auto_impl`（目标 Trait 签名已知、Round 1 即可 `seal()`）不同，**数据驱动的动态固有方法集**在 Stage 0 执行之前并不知道方法名与签名：调用点 `user.key()` 或 `User::entity_label()` 在 Round 1 中尚无对应 `inherent_impl_slots`。因此，不能等到 `mir.seal()` 之后再展开。

展开循环拆分为两个清晰有序的子阶段，共用 `MAX_EXPANSION_ROUNDS = 16`、同一 SHA-256 内存/磁盘缓存以及同一 `ExpansionPlan`：

```text
Round N: host.solve(&expanded)
   │
   ├─ 阶段 A：Pre-Seal Inherent 展开
   │    若存在尚未展开的 mir.auto_inherents：
   │      · 若目标类型声明本身或 @attr 参数存在前置错误 → 停止并上报原诊断
   │      · 打包 AutoImplInput → 查缓存 (telora.auto_inherent.output.gc.v1)
   │      · 未命中则执行 Stage 0 插件 → 渲染 `impl ... { ... };`
   │      · 追加到 target_mod → 进入 Round N+1 重解
   │    （仅在全部 auto_inherents 展开完毕后才进入阶段 B）
   │
   └─ 阶段 B：Post-Seal Trait auto_impl 展开（沿用 RFC 0323 既有流程）
        mir.seal() → select_auto_impls() → 展开入口可达的 auto_impl → 直至不动点
```

### 2. 缓存键与 Warm-Run 计划缓存

- **输出缓存键**：
  ```text
  sha256("telora.auto_inherent.output.gc.v1", plugin_fingerprint, target_mod, canonical_input_json)
  ```
- **热构建 `ExpansionPlan`**：与现有 `auto_impl` 共享同一份 `plan` 文件与 `original_module_hashes` / `used_plugins` 校验逻辑。同时记录 `auto_inherent` 与 `auto_impl` 产生的全部片段；当源码与插件指纹未变更时，热构建预置全部片段后 **单轮闭合（0 次 Stage 0 执行）**。
- **插件诊断溯源**：插件返回 `Err(Diagnostic)` 时，经既有 `map_plugin_location` 映射回用户 Stage 1 源码的字段/属性/类型位置。

### 3. CLI、`telora query` 与 LSP 集成

| 入口 | 无 `@meta::auto_inherent` | 存在 `@meta::auto_inherent` |
| --- | --- | --- |
| `check` / `eval` / `run` / `build` / `sdk-build` / `telora-js` | 原有路径 | 统一经过 Pre-Seal Inherent + Post-Seal Trait 展开 |
| `check --only-types` | 零执行快路径 | 复用缓存 / 按需执行 Pre-Seal Inherent 展开，确保调用点与 coherence 语义完整 |
| `telora query methods` / `at` / `exports` | 零执行快路径 | 复用缓存 / 按需执行 Pre-Seal Inherent 展开，返回动态生成的固有方法 |
| `LSP`（补全 / Hover / 跳转 / 引用 / 诊断） | 零执行快路径 | 在 `mir_workspace` 构建快照时按需触发带取消令牌与缓存的 Pre-Seal Inherent 展开 |

## 放弃或延后的备选方案

1. **强制静态签名（方法名与签名写在 `trait` 中，Stage 0 只生成方法体）**：
   - 放弃原因：无法根据字段名、主键注解、变体结构动态生成 `with_<field>`、`key()`、`is_<variant>()` 等领域 API，表达力不足。
2. **新增独立 `inherent` 顶层容器声明代替 `trait` 宿主**：
   - 放弃原因：RFC 0323 刚刚完成 `@meta::attr` 统一收敛到 `trait`，复用 `trait` 可零成本共享属性解析、位置校验、参数校验与 `metaDependencies` 隔离机制，且自然支持同一 `trait` 同时派生 Trait 实现与固有 API。
3. **允许标在 `T` 上为外部包装类型 `Dataset(T)` 生成固有 `impl`**：
   - 放弃原因：容易打破归属直觉并引入跨类型展开顺序与循环风险；本 RFC 先严格收敛在目标类型 `Target` 自身，包装类型扩展留待后续 RFC 评估。
4. **直接在类型上写无宿主 `@plugin::derive(...)`**：
   - 放弃原因：违反 RFC 0323“无自由 attribute”铁律，无法在语言层建立唯一归属与零孤儿标注保证。

## 分阶段实施计划

- **Phase 1（协议扩展与核心登记）**：
  - 扩展 `crates/telora-core/modules/std/meta.telora`（`auto_inherent`、`TypeRef` 新变体、`InherentMethod`、`AutoInherentOutput`）；
  - 在 `crates/telora-core/src/mir.rs` 新增 `AutoInherentTraitSpec`、`AutoInherentRecord` 与 `Mir::{auto_inherent_traits, auto_inherents}`；
  - 在 `crates/telora-core/src/type_resolve/auto_impl.rs` 识别 `@meta::auto_inherent`（含重复注册诊断、纯词表无运行时方法支持、与 `@meta::auto_impl` 共存、目标属性分组登记）；
  - 补充手写受约束固有 `impl(A: Bound) Target(A)` 的核心测试（含约束满足与未满足诊断）。
- **Phase 2（渲染、Pre-Seal 展开与缓存）**：
  - 在 `crates/telora-wasm-gc/src/auto_impl/input.rs` 构造 `AutoInherent` 输入（复用 `build_auto_impl_input`）；
  - 在 `crates/telora-wasm-gc/src/auto_impl/render.rs` 实现完整 `render_type_ref`、`render_auto_inherent_snippet` 与新增 `Expr` 节点渲染；
  - 在 `crates/telora-wasm-gc/src/auto_impl/runner.rs` 实现 Pre-Seal Inherent 展开子循环、SHA-256 输出缓存 `telora.auto_inherent.output.gc.v1` 与 `ExpansionPlan` 热构建预置。
- **Phase 3（CLI / JS / LSP / `query` 端到端集成）**：
  - 接入 `telora check`、`check --only-types`、`query`（含 `query methods`）、`run` / `build` / `sdk-build`、`telora-js`；
  - 在 `crates/telora/src/mir_workspace.rs` 为含 `@meta::auto_inherent` 的工作区接入带取消与缓存的 Pre-Seal 展开（无 `@meta::auto_inherent` 时保持零执行快路径）。
- **Phase 4（文档同步与全量验收）**：
  - 同步更新 `docs/design/LANGUAGE.md`、`docs/design/IMPLEMENTATION.md`、`guide/TELORA.md`、`guide/LIBSTD.md`；
  - 将本 RFC 状态更新为 `Implemented`；
  - 完成全工作区 release 测试与端到端回归。

## 可执行验收条件

1. **动态方法集与签名**：
   - 纯 `@meta::auto_inherent` `trait`（不含普通运行时 `decl` 方法）可为标注类型生成随字段/属性变化的固有方法与关联函数（含 `Self`、泛型 `for(...)`、`Option` / `Result` / `Array` / `Map` / `Dict` / `Record` / `Fn` 等签名），并在 WasmGC 与 JS 后端均正确执行；
   - 生成的方法体中 `a.f(...)`、`Type::f(...)`、`Type(Args)::f@[T](...)` 均按 RFC 0327 语义解析与执行。
2. **受约束固有 `impl(A: Bound) Target(A)`**：
   - 手写与 Stage 0 生成的 `impl(A: Display) Box(A)` 在满足约束的类型上正常调用，在不满足约束的类型上报清晰静态错误。
3. **共存与静态安全**：
   - 同一 `trait` 同时标注 `@meta::auto_impl` 与 `@meta::auto_inherent` 时两者均正确展开并互通；
   - 同一 `trait` 重复标注 `@meta::auto_inherent` 报错；
   - 手写固有 `impl` 与生成固有 `impl`、或两个生成固有 `impl` 定义同名成员时，报重叠一致性错误；
   - 生成的固有方法与作用域内 `trait` 方法同名同时命中时，报无静默劫持歧义错误；
   - 生成的成员与 `enum` variant 同名时报错；
   - 生成非函数 `signature` 时返回明确诊断错误；
   - 插件返回 `Err(Diagnostic)` 时，诊断精确定位回 Stage 1 源码字段/标注位置。
4. **缓存与工具链**：
   - 热构建（源码与插件指纹未变）命中 `ExpansionPlan` 与输出缓存，单轮闭合且 `executions == 0`；
   - 修改目标类型属性后缓存自动失效并重新展开；
   - 无 `@meta::auto_inherent` 的模块在 `check --only-types`、`telora query` 与 LSP 中保持零 Stage 0 执行；
   - 含 `@meta::auto_inherent` 的模块在 `telora query methods`、LSP `.` / `::` 补全、Hover 与诊断中可见动态生成的方法；
   - `cargo test --release` 覆盖 `telora-cst`、`telora-core`、`telora-wasm-gc`、`telora-js`、`telora --lib` 及相关 CLI 测试全部通过。
