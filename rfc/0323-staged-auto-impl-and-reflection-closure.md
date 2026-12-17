# RFC 0323：两阶段 AutoImpl 编译器插件与反射闭合

- 状态：Stage 0–2（含 A2 Trait 一体化语法与卫生宏 `quote!`）已落地 `next`，Stage 3–5 拆分支继续推进
- 日期：2026-12-17
- 分支：`next`
- 依赖：RFC 0280、RFC 0307、RFC 0316、RFC 0318

## 动机与范围

当前 Telora 通过运行期全局 `@property` 注册表、开放反射（`get_type_prop` / `get_field_prop` / `get_variant_prop`、`TypeDesc`、`Dyn`）与事后 `specialization` 支撑可编程元数据与构建期准备，在实际大型模型（如 `lab-ontology` IC 50 Dataset / NS 151 Dataset）中暴露出两个深层痛点：

1. **`@property` 没有静态闭合，构建产物较大**：
   - `Mir::seal_export` 保守拉入整图所有 concrete `@property` 及其 provider 闭包；
   - 动态按 `TypeId` 查表的 `get_*_prop` 生成线性分支表，运行期只要有一处触碰就会拖入同 carrier 的全部 property 与 Ready getter；
   - Stage 0 准备代码与 Stage 1 运行代码混编进同一 Wasm 模块，事后裁剪仍遗留上万个 trap stub、大量 Ready getter 及全量 `TypeImage` 反射数据段（IC 制品约 14.66 MB，保留 2,631 函数体 + 13,411 stub + 893 Ready getter）。
2. **`stage` 阶段初始化性能压力大（且受 GC 影响明显）**：
   - 全局 `@property` 急切初始化进入 `DEMANDS` 永久活根；
   - 开放反射迫使库代码构造大量 `TypeDesc` / `Dyn` / 闭包数组与 `TypeMemorizer` 堆图；
   - 构建期被迫与运行期共享同一套小请求导向的 `wasmi` 运行时、频繁 `ROOTS_SET` 跨函数调用以及基于 `BTreeSet` + 全量排序二分的 mark-sweep GC（NS 构建准备耗时 35~51 秒，累计分配 137~201 MB，触发 53~63 次全堆 GC）。

从 `dari ← telora` 的生产实践可以看到，把目标语言（Stage 1）的类型与声明降维为带来源的纯数据，交给封闭、纯、确定的元计算（Stage 0）求值后再单向交回目标语言（`type(S1) -> data -> calc(S0) -> data -> type/impl(S1)`），既能以单向信任获得接近 dependent type 的表达力，又能彻底隔离两阶段产物与运行时。

在 `next` 分支中，Telora 自身成为自己的 Stage 0 与 Stage 1：**Stage 0 是 Stage 1 的纯函数式编译器插件**。本 RFC 聚焦第一阶段最小集——**AutoImpl（基于静态签名的 Trait 自动实现）**与历史反射绕路的彻底清理（不追求向后兼容）：

- 确立 Crate 级 Stage 0 / Stage 1 严格有向无环分层与纯数据跨阶段边界；
- 定义 **AutoImpl 静态签名**：Stage 1 仅凭 Stage 0 声明的签名即可完成零执行快速类型闭合、coherence 校验、LSP 语义查询与入口可达性裁剪；
- 定义严格归属唯一 Trait 的标注约束（无自由 attribute、无 `Option(previous)` 回调链、无运行期 `get_*_prop`、外部只能通过 Trait 使用类型能力）；
- 定义最小 `std::meta` 纯数据结构与卫生性符号协议，支持按需 Stage 0 Codegen、确定性摘要缓存与 Stage 1 局部类型核验；
- 清理 `interpreter!`、`Dyn`/`FromDynFields`、旧 `@property`/`type_property`、`TypeMemorizer` 及 Stage 1 运行期 `TypeDesc` 反射表；
- 解耦 Stage 0 执行与 GC 路径，同步治理 `ROOTS_SET` 热路径与 GC 标记数据结构。

本 RFC 不包含（留待最小集验证后的后续 RFC）：
- 双相外部调用（编译期符号求值 + 运行期直接跨阶段调用，即 DARI `query_remote!` 模式内化）；
- 通用高阶语法糖容器（`mod::dsl! { ... }`、`.mod::op!(...)`）；
- Stage 0 直接合成新 `type` 声明骨架（本轮先收口在为已有具名类型合成 `impl Trait for T`、常量 `P1` 与外部 `P2`）。

## 用户可见语义

### 1. 严格分层的纯函数式编译器插件

- Stage 0 与 Stage 1 使用同一门 Telora 语言，遵守同样的纯、封闭、确定、有限停机与来源诊断契约。
- 分层严格按 **Crate 边界** 隔离，形成无环 DAG：
  - `telora-crate.json` 新增 `metaDependencies`，声明当前 Stage 1 crate 依赖的 Stage 0 插件 crate；
  - 插件 crate 必须先于消费它的 Stage 1 crate 独立封闭编译，不得反向引用当前 Stage 1 crate；
  - 插件 crate 自身编译时可继续依赖更底层的插件 crate。
- Stage 0 与 Stage 1 之间**只通过带源码 `Loc` 的纯不可变数据交换**，不共享堆、不共享 `TypeId`、不共享函数表槽位、不把 Stage 0 闭包带入 Stage 1。

### 2. 外部不可见 `@property`，一切 `@...` 严格归属唯一 Trait

- **废除开放 `@property` 注册表**：Stage 1 中不存在运行期 property 空间、不存在 `Property(P)` / `?Property(P)` 约束、不存在 `get_type_prop` / `get_field_prop` / `get_variant_prop` / `evidence` / `required` / `optional`。
- **外部封装铁律**：外部普通代码（包括其他类型的 `impl`）**只能通过 Trait 使用类型能力**，绝对不能直接读取任何类型的标注。
- **唯一归属与零孤儿标注（A2 Trait 一体化语法）**：
  - 在 `trait` 定义上通过 `@meta::auto_impl("plugin/mod:fn")` 与 `@meta::auto_impl_params(...)` 直接绑定 Stage 0 插件入口与泛型约束继承模式；
  - 在 `trait` 体内部通过 `@meta::attr(Type | Field | Variant)` 声明编译期属性成员（如 `skip`、`label: Fn(String)`、`kpi_expr: meta::ExprArg(...)`），消费侧统一使用 `@Show`、`@Show::label("port_no")`、`@Show::skip` 等写法，每个 `@...` 在定义时即静态绑定到唯一的 `TargetTrait` 与目标位置；
  - 只有 `TargetTrait` 绑定的唯一 Stage 0 合成器可以读取归属本 Trait 的标注；
  - 贴错目标形状或违反参数类型签名的标注在静态阶段直接报错，不存在静默忽略的自由 attribute；
  - 同一 `(TargetType, TargetTrait)` 上（含类型自身及直接成员）贴出的多个归属标注按源码顺序统一归组交给 Stage 0 合成器，不再使用 `Option(previous)` 隐式折叠链。
- **默认值语义**：原 `?Property(P)` 表达的可选配置统一改为 **Trait 默认 blanket impl + AutoImpl 合成 exact `impl` 覆盖**，沿用既有 coherence 优先级。

### 3. 零执行快速类型闭合（AutoImpl 静态签名）

Stage 1 的前端（`check --only-types`、`query`、`LSP`）**不执行任何 Stage 0 Codegen 代码**，仅凭 Stage 0 暴露的静态签名即可完成全图类型闭合与 coherence 检查。

每条 AutoImpl 契约静态声明 4 项事实：

1. **目标 Trait**：`TargetTrait`（例如 `fmt::Display`、`ev::DomainEnum`、`http::Routes`、`service::ServiceCollection`）；
2. **归属标注词表**：每个标注的名称、允许位置（`Struct` / `Enum` / `Newtype` / `Field` / `Variant`）与参数模式：
   - `Const(T)`：编译期常量实参（如 `@fmt::display_by("{host}:{port}")`、`@ev::rename("0")`），静态校验类型 `T`，求值为纯数据供 Stage 0 读取；
   - `Expr(T)`：透传 Stage 1 表达式实参（如 `@domain::relations(relations)`、`@samples::observation(metric::cpu_statistics, [])`），静态校验类型 `T`，作为卫生性表达式句柄 `ExprRef` 交给 Stage 0 原样拼入生成的方法体，无需 Stage 0 反向求值 Stage 1 的 `def`；
3. **静态 Impl Header 规则**：
   - 触发规则：只要目标具名类型（或其直接成员）出现至少一条归属标注，前端即登记一条合成的 `impl TargetTrait for TargetType`；
   - 形状约束与泛型约束规则：声明适用的类型种类（Struct/Enum/Newtype），以及对泛型类型族 `Foo(A, B)` 自动附加的泛型约束（如无约束 / 类型参数满足某 Trait）；
   - 合成的 `impl` 与手写 `impl` 共享同一套 coherence 与 orphan 规则，手写与自动同时存在时在静态阶段直接报重叠错误；
4. **Stage 0 生成器入口**：纯函数 `Fn(meta::AutoImplInput) -> meta::AutoImplOutput`，仅在进入执行闭包时按需调用。

### 4. 按需展开、求值时机与诊断语义

- **入口闭合按需触发**：`eval` / `run` / `build` 仅对进入入口静态可达闭包的 `(TargetType, TargetTrait)` 触发 Stage 0 AutoImpl；未被入口引用的类型与 Trait **不调用 Stage 0、不生成代码、不初始化、不进产物**。
- **全模块检查归属 `check`**：`telora check --only-types` 仅检查静态签名、类型闭合与 coherence（零 VM 执行）；完整 `telora check` 对选中模块内的所有 AutoImpl 触发 Stage 0 校验与方法体核验。
- **嵌套依赖与手写互通**：Stage 0 生成的方法体通过静态 `TraitCall` 调用字段类型 `F` 的 Trait（例如 `Display::fmt(value.host, f)`），不区分 `F` 是手写 `impl` 还是 AutoImpl；若方法体新引入另一个 AutoImpl `(F, SubTrait)`，按有限工作表迭代展开至不动点。
- **来源保真**：输入给 Stage 0 的类型骨架、成员、标注常量与 `ExprRef` 均携带原始 Stage 1 源码 `Loc`；Stage 0 中调用 `fail!(msg, subject)` 的诊断保留规则位置（Stage 0 插件）与数据位置（用户 Stage 1 源码精确字段/标注）。

## 内部语义与最小 `std::meta` 契约

### 1. 编译管线（4 步单向闭合）

```text
Stage 0 插件 crate（先期独立封闭编译，生成可缓存插件制品）
   │
   ▼ 仅暴露 AutoImpl 静态签名
Stage 1 前端（module-resolve → symbol-resolve → type-resolve）
   │  · 静态校验 @attr 位置与参数类型
   │  · 按 (TargetType, TargetTrait) 归组注入 TraitImplementation::AutoImpl
   │  · coherence + prove_bounds() 全部闭合（check --only-types / query / LSP 到此结束，0 执行）
   ▼
Mir::seal_export（严格入口可达性闭包）
   │  · 仅收集入口可达的 required_auto_impls（不再全量拉入整图 property）
   ▼
Stage 0 按需 Codegen 循环（带 (plugin_digest, input_digest) 摘要缓存）
   │  · 打包 AutoImplInput（纯数据 + Loc）→ 调用 Stage 0 插件 → 得到 AutoImplOutput
   │  · 将 meta::Expr lowering 为 Stage 1 HIR 挂入对应 AutoImpl 槽位
   │  · 仅对新回填方法体做局部类型检查（确保签名匹配与卫生性安全）
   │  · 若引入新的 AutoImpl 依赖，继续迭代直至不动点（受展开深度/数量保护）
   ▼
纯 Stage 1 Wasm Codegen
   · 所有 AutoImpl 已变成普通静态 impl，彻底移除 get_*_prop 分发与运行期反射表
   · 外部信息 P2（若有）写入 telora.build.information，不进入 Stage 1 活图
```

### 2. 最小 `std::meta` 纯数据协议

`std::meta` 仅作为 Stage 0 ↔ Stage 1 的权威数据契约，不引入源码字符串拼接：

```text
AutoImplInput = {
    target: TypeDecl,
    attrs: Array(AttrInstance),       # 仅含归属本 Trait 的类型级标注
}

TypeDecl = {
    symbol: Sym,
    name: String,
    kind: Struct | Enum | Newtype,
    type_params: Array(Sym),
    fields: Array({ name: String, index: Int, ty: TypeRef, attrs: Array(AttrInstance) }),
    variants: Array({ name: String, index: Int, payload: Option(TypeRef), attrs: Array(AttrInstance) }),
}

AttrInstance = {
    name: String,
    args: Array(Const(Value) | ExprRef(Int)),
}

AutoImplOutput = {
    methods: Array({ name: String, body: Expr }),
    information: Dict(Value),         # 可选外部 P2，不进 Stage 1 产物
}
```

最小 `meta::Expr` 节点集（支持 Stage 0 结构化卫生宏 `quote!(...)` 直接 lower 为 `std::meta::Expr` 构造指令）：
- 常量与字面量：`Const(Value)`、`Int`、`Float`、`String`、`Bool`、`Unit`
- 绑定与卫生引用：`Param(Int)`、`Local(String)`、`Sym(Sym)`（卫生性锁定符号，绝不按裸字符串在调用方重新查找）、`ExprRef(Int)`（原样插入用户标注传入的 Stage 1 表达式）
- `quote!(...)` 4 种显式 splice 形式：`$(expr)`（插入子表达式或绑定）、`$(...list)`（数组/参数列表展开）、`recv.$(field_name)`（按动态字段名访问记录字段）、`$(sym)::method(...)`（按卫生符号调用 Trait/模块方法）
- 数据构造与访问：`Field`、`TupleIndex`、`Record`、`Tuple`、`Array`、`EnumVariant`
- 控制流与调用：`Let`、`If`、`Match`、`Fn`、`Call`、`TraitCall(trait_sym, member, type_args, args)`

### 3. 清理清单（同步减负）

在 `next` 分支移除以下历史绕路，不保留兼容垫片：
1. **`interpreter!`**（`telora-core/type_resolve/interpreters.rs`、`telora-wasm/interpreters.rs`、`HirKind::Interpreter` 及语法节点）— 立即删除；
2. **`Dyn` 与 `FromDynFields`**（`std::dyn`、`telora-wasm/dynamic_*.rs`）— 随 `Display`、`ServiceCollection` 迁移到 AutoImpl 后整套删除；
3. **旧 `@property` 与 `std::type_property`**（`Property(P)` / `?Property(P)`、`PropertyTarget`、`get_type_prop` / `get_field_prop` / `get_variant_prop` / `evidence` / `required` / `optional`、`mir/properties.rs`、`type_resolve/properties.rs`、`telora-wasm/properties.rs`）— 随迁移完成后删除；
4. **`TypeMemorizer`**（`std::type_memorizer`、`telora-wasm/type_memorizer.rs`）— 随 Stage 0 摘要缓存与闭合 Trait 删除；
5. **Stage 1 运行期 `TypeDesc` 反射表**（`std::type_desc`、`telora-wasm/reflection_*.rs`）— 从 Stage 1 移除，类型结构只在 Stage 0 作为 `meta::TypeDecl` 数据存在。

保留纯净核心：`std::value::Value`、静态 `Encode`/`Decode`、`@check` 构造校验、静态 `trait`/`impl` 证据与 `@service` / `telora-run` 执行模型。

### 4. Stage 0 性能与 GC 治理

得益于 Stage 0 与 Stage 1 彻底切断堆共享与函数表绑定：
- **输入摘要缓存**：同一 `(plugin_digest, input_digest)` 直接复用已生成的 `AutoImplOutput`，避免全量重复展开；
- **消除热路径冗余 `ROOTS_SET`**：在 [emit.rs](file:///opt/userhome/h00629578/ws2/telora/crates/telora-wasm/src/emit.rs) 追踪真正发布过 root 的局部槽位，跳过纯标量/`i64` 局部槽复用时的 `root_clear` 与无 GC 引用类型的 `ROOTS_SET`；
- **Stage 0 独立 GC 阈值**：构建期/Stage 0 会话以较大初始阈值（如 `4~16 MiB`）启动，大幅减少冷启动频繁全扫；
- **替换 GC 标记数据结构**：将 [gc_mark.rs](file:///opt/userhome/h00629578/ws2/telora/crates/telora-wasm/rt/gc_mark.rs) 的 4 棵 `BTreeSet` 与 [direct_heap.rs](file:///opt/userhome/h00629578/ws2/telora/crates/telora-wasm-shared/src/direct_heap.rs) 的全量 `sort_unstable_by_key` + `partition_point` 改造为前置对象头 $O(1)$ mark bit，显著压低单次 GC 停顿；
- 长期架构上，纯数据边界允许编译器 Host 侧为 Stage 0 插件独立切换更高速的执行后端，同时保持 `telora-run` 仅依赖纯 `wasmi`。

## 放弃或延后的备选方案

- **松散自由 Attribute + 任意生成器读取**：容易产生静默被忽略的孤儿标注，且会重新长出跨模块偷读的标签包，破坏“外部只能通过 Trait 消费能力”的封装边界，因此放弃。
- **保留运行时 `get_type_prop@[T, P]()` 与 `TypeDesc` 反射表**：虽能减少部分全局分发，但无法优雅解决嵌套字段静态调用手写 `Trait` 的问题，也无法彻底把 Stage 0 反射对象和 GC 压力请出 Stage 1，因此放弃。
- **源码字符串拼接生成代码**：丢失卫生性与精确 `Loc` 溯源，且破坏诊断定位，因此坚持结构化 `std::meta` 数据协议。
- **同 crate 内混写 `meta mod`**：在单 crate 内引入两张模块图与复杂可见性规则，而 Telora workspace 原生支持多 member crate，因此先坚持严格的 Crate 级边界。
- **双相外部调用（DARI 模式）与通用高阶语法糖**：属于本两阶段插件架构的直接延展，待 AutoImpl + `quote!` 基础稳固并在 `next` 完成标准库迁移后再另立 RFC 接入。

## 实施计划

所有工作以 `next` 为主线分支，增量推进用独立分支开发并合入 `next`：

1. **阶段 0 · 清理先行（已合入 `next` 基线）**：删除未使用的 `interpreter!` 整条链路（语法、HIR、`type_resolve`、`telora-wasm`、相关测试），确认工作区编译与核心测试基线绿色。
2. **阶段 1 · Crate 插件边界与静态签名闭合（已合入 `next` 基线）**：在 `telora-core` 落地 `metaDependencies`、A2 Trait 一体化 `@meta::auto_impl` / `@meta::attr` 静态签名、归属标注校验、`TraitImplementation::AutoImpl` 注入与 `seal_export` 严格可达性收集；确保 `check --only-types` / `query` / `LSP` 零执行完成闭合。
3. **阶段 2 · 最小 `std::meta`、`quote!` 卫生宏与 Stage 0 按需展开闭环（已合入 `next` 基线）**：实现 `AutoImplInput` 打包、摘要缓存、Stage 0 执行驱动、`quote!(...)` 到 `meta::Expr` 的 Wasm 构造、Stage 1 HIR 卫生性 lowering、局部类型核验与不动点展开循环。
4. **阶段 3 · 三大样板迁移与旧反射彻底清理（后续独立分支）**：
   - 样板 1：将 `@fmt::display_by` 迁移至 AutoImpl（含泛型 struct 与嵌套手写 `Display` 字段）；
   - 样板 2：将 `@service::collection` / `@service::slot` 与独立 `@http::get/post`（`http::Routes`）迁移至 AutoImpl；
   - 样板 3：用 `lab-ontology` 缩微样本（`DeviceStatus` 多变体标注 + `NetworkDeviceKPI` 正交多模块字段标注 + `ExprRef` 透传）完成验证；
   - 迁移完成后彻底删除 `Dyn`/`FromDynFields`、旧 `@property`/`type_property`、`TypeMemorizer` 及 Stage 1 运行期 `TypeDesc` 反射表。
5. **阶段 4 · Stage 0 GC 与热路径优化**：落地 `ROOTS_SET` / `root_clear` 精准裁剪、Stage 0 独立 GC 间隔与前置对象头 $O(1)$ mark-sweep，并完成体积、冷启动与构建耗时对比验收。
6. **阶段 5 · 文档同步**：同步更新 `docs/design/LANGUAGE.md`、`docs/design/CONCEPT.md`、`docs/design/IMPLEMENTATION.md` 与 `guide/`。

## 可执行的验收条件

- **零执行快速闭合**：对包含 `@fmt::display_by`、`@service::collection`、多变体/多字段归属标注及泛型类型的模块运行 `telora check --only-types` 与 `telora query exports` / LSP hover，全程 **0 次** Stage 0 执行即可正确闭合 `Foo: Trait`；手写与 AutoImpl 重叠、标注贴错位置、参数类型错误均在静态阶段拒绝。
- **样板 1（`fmt::display_by`）**：支持嵌套字段调用手写 `impl Display` 与另一 AutoImpl `Display`、支持泛型 `struct Pair(A, B)`；模板引用不存在字段时 Stage 0 诊断精确指向模板字面量位置；最终产物不含 `Dyn` 或 `get_type_prop`。
- **样板 2（`service` + `http` 正交解耦）**：`MainService` 上 `@service::slot` 合成 `ServiceCollection`、`@http::get/post` 独立合成 `http::Routes`；仅用 JSONL `run` 时不拉入 `http::Routes`；彻底移除 `FromDynFields` 与 `Sources` 全局表。
- **样板 3（`lab-ontology` 缩微样本）**：覆盖枚举多变体标注（`@ev::rename` / `@ev::alias` / `@ev::description`）、多正交模块字段标注（`@m::column` / `@g::filterable`）、`ExprRef` 透传（`@domain::relations(relations)`）以及外部 `P2` 信息输出；未被引用的类型 0 次 Stage 0 调用、0 字节代码生成。
- **确定性摘要缓存与纯净产物**：重复构建同一未变更类型命中缓存；修改单个类型仅重算受影响 AutoImpl；Stage 1 最终 Wasm 产物中 Stage 0 插件函数、旧 `@property` 分发链与运行期 `TypeDesc` 反射表均为 0。
- **清理与性能基线**：`interpreter!`、`Dyn`、旧 `type_property`、`TypeMemorizer` 全部移除且全量 `cargo test --workspace` 通过；GC 与 `ROOTS_SET` 优化前后在同等规模模型上对比记录构建期耗时、分配字节数、GC 次数与产物体积。
