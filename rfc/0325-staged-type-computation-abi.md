# RFC 0325：两阶段类型计算 ABI（`@meta::type_fn`、`@meta::indexed` 与内核匿名 `Record`）

- 状态：Phase A 实施中
- 日期：2026-12-18
- 分支：`feat/rfc-0325-type-fn`
- 依赖：RFC 0323（Stage 0 / Stage 1 两阶段模型与 `std::meta`）、RFC 0324（WasmGC 后端与宿主运行时）

## 动机与定位

RFC 0323 已将“为已有具名类型生成 Trait 实现”（`AutoImpl`）闭合到 Stage 0 纯函数式插件。在此基础上，真实领域编程（如 `dari` 风格的查询结果行类型推导，以及 Telora 自身的类型体操 `Pick` / `OptionField`）进一步要求支持另一类两阶段能力：

```text
Type(Stage 1) -> Plain Data(Stage 0) -> Pure Calc(Stage 0) -> Plain Data(Stage 0) -> Type(Stage 1)
```

本 RFC 确立并实现 **Phase A**（纯编译期类型计算 ABI 与内核匿名 `Record` 落地），同时为后续 **Phase B**（跨阶段依赖调用：编译期算类型 + 冻结 `plan`/代码并带入运行期）预留一致的协议接口。

## 核心设计原则

1. **Stage 0 彻底只见平凡数据，不理解 Stage 1 类型系统**：
   - Stage 0 插件签名固定为 `Fn(meta::TypeEvalInput) -> Result(meta::TypeData, meta::Diagnostic)`。
   - 插件 crate 依然零反向依赖，只需依赖 `std`，可脱离 Stage 1 独立单测。
   - 传入 Stage 0 的 Stage 1 用户自定义名义类型自动抽象为**不透明句柄**（`OpaqueTypeRef`：可按 `id` 判等、查单层字段/变体/标注结构、或原样带回），Stage 0 无需感知 Stage 1 模块路径或符号体系。
2. **普通库类型保持 100% 平凡**：
   - 如 `pub type DateTimeUtc = struct(Int);`、`pub type Table(Row) = struct(Array(Row));` 这类库类型无需任何 `@meta` 注解。
   - 若 `@meta::type_fn` 需要主动构造外部名义类型，必须在绑定处通过闭合词汇表字典显式引入（如 `@meta::type_fn("mod:fn", { DateTimeUtc: DateTimeUtc, Table: Table })`），由编译器边界完成 `Named` 字符串到真实 `SymbolId` 的双向映射与 arity 校验。
3. **匿名 `Record` 仅作内核通用表达，不污染表面类型语法（选择 1）**：
   - Telora 表面语法仍保持纯名义类型，不新增 `{ a: Int }` 手写记录类型语法；未绑定名义类型的误写 `{ a: 1 }` 在 `Mir::seal` 中继续报错拒绝。
   - 通过 `@meta::type_fn`（以及未来 `dari` 方言前端）算出的 `TypeConstructor::Record` 作为一等内核类型登记在 `Mir::computed_record_types` 中，全链路支持构造、`.field` 成员访问、WasmGC struct 布局与 JSON 编解码。
4. **L2 数据索引类型（`@meta::indexed`）零运行期开销**：
   - 普通名义类型可标注 `@meta::indexed`（如 `@meta::indexed pub type Intent = struct(Array(Value));`），允许在类型上附着一份有限、规范化、与 JSON 无歧义的 `TypeIndex::Data(Value)`。
   - MIR 层用挂载在 `Nominal(sym)` 末尾的虚拟参数 `TypeConstructor::TypeIndex(TypeIndexId)` 表达：由于字段布局实例化仅 zip 声明的泛型参数，运行期自动完全擦除；编译期类型相等检查按规范化 SHA-256 摘要实现 $O(1)$ 判定。
5. **严格 ground 求值与确定性缓存**：
   - 仅当类型实参与编译期常量实参全部已解决（ground，无未确定类型变量或开放类型参数）时才触发 Stage 0 求值。
   - 计算结果按 `(plugin_entry, canonical_input_json)` 做内存与磁盘缓存；源码位置（`arg_locs` / `call_loc`）走旁路传递，不参与缓存键，诊断出错时精准标回调用点或对应实参源码。

---

## `std::meta` ABI 协议

在 [meta.telora](file:///opt/userhome/h00629578/ws2/telora/crates/telora-core/modules/std/meta.telora) 中新增以下纯数据契约：

```telora
type TypeFn = struct { _tag: Int };

type TypeIndex = enum {
    Unindexed,
    Data(Value),
};

type NamedTypeRef = struct {
    name: String,
    type_args: Array(TypeData),
    index: TypeIndex,
};

type OpaqueTypeRef = struct {
    id: Int,
    display_name: String,
    type_args: Array(TypeData),
};

type TypeData = enum {
    Int,
    Float,
    String,
    Bool,
    Bytes,
    Unit,
    Never,
    Value,
    Tuple(Array(TypeData)),
    Array(TypeData),
    Option(TypeData),
    Result((TypeData, TypeData)),
    Dict(TypeData),
    Record(Array((String, TypeData))),
    Fn((Array(TypeData), TypeData)),
    Named(NamedTypeRef),
    Opaque(OpaqueTypeRef),
};

type TypeEvalArg = enum {
    Type(TypeData),
    Value(Value),
};

type OpaqueFieldDecl = struct {
    name: String,
    ty: TypeData,
    attrs: Array(AttrInstance),
};

type OpaqueVariantDecl = struct {
    name: String,
    payload: Option(TypeData),
    attrs: Array(AttrInstance),
};

type OpaqueTypeDecl = struct {
    id: Int,
    name: String,
    kind: TypeKind,
    fields: Array(OpaqueFieldDecl),
    variants: Array(OpaqueVariantDecl),
    attrs: Array(AttrInstance),
};

type TypeEvalInput = struct {
    args: Array(TypeEvalArg),
    arg_locs: Array(Loc),
    decls: Dict(OpaqueTypeDecl),
    call_loc: Loc,
};
```

> 注：`TypeIndex` 显式区分 `Unindexed` 与 `Data(Value)`，避免合法的 JSON `null` 索引在编码中与“无索引”混淆；`TypeEvalInput.decls` 的键为 `OpaqueTypeRef.id` 的十进制字符串，匹配 Telora `Dict(V)` 的 `String` 键协议。

---

## Stage 1 声明与使用形态

### 1. 声明类型函数（零词法/语法新增）

```telora
use std::meta as meta;

@meta::type_fn("gym_meta/lib:pick")
pub type Pick(Row, Fields) = meta::TypeFn;

@meta::type_fn("gym_meta/lib:option_field")
pub type OptionField(Row) = meta::TypeFn;

# 若需主动构造外部库类型，可选第 2 参数传入闭合词汇表字典
@meta::type_fn("query_meta/lib:infer", { DateTimeUtc: DateTimeUtc, Table: Table, Intent: Intent })
pub type InferResult(Q) = meta::TypeFn;
```

### 2. 声明 L2 可索引类型

```telora
@meta::indexed
pub type Intent = struct(Array(Value));
```

### 3. 调用侧（选项 A：标准类型应用语法）

```telora
type PublicUser = Pick(User, ["id", "name"]);

# 纯类型参数可直接内联写在 Fn(...) 等契约签名里
def accept_patch: Fn(OptionField(User)) -> Int = fn(u) { ... };

# 带字符串/数组/字典字面量实参的调用可直接用在 type / let / .ty! / @[...] 位置，
# 在 def/Fn 签名位置目前通过 type 别名引用（后续可扩展 contract_argument 文法放开字面量）
def get_name: Fn(PublicUser) -> String = fn(u) { u.name };
```

---

## ABI 边界校验规则

当 Stage 0 返回 `Ok(type_data)` 时，编译器在将其物化为 Stage 1 `TypeId` 之前执行严格验证，任一失败均报告编译错误：

1. `Named`：`name` 必须存在于当前 `@meta::type_fn` 的词汇表内；`type_args` 长度必须等于目标类型声明的泛型参数个数；若 `index` 为 `Data(_)`，目标类型必须标注了 `@meta::indexed`。
2. `Opaque`：`id` 必须在本次调用分配的输入句柄表中；`type_args` 长度必须与原始声明一致。
3. `Record`：字段列表必须非空且字段名互异（非空字符串）；编译器按字段名字典序排序入库并记入 `Mir::computed_record_types`。
4. `Dict` / `Result` / `Fn` / `Tuple` / `Array` / `Option`：递归核验所有子类型合法。
5. 当 Stage 0 返回 `Err(Diagnostic)` 时，按 `loc` 映射回原始 Stage 1 源码（默认回退到类型调用点 `call_loc`）。

---

## Phase B：跨阶段依赖调用（`@meta::staged_fn`）

### 1. Stage 0 ABI 类型（`std::meta`）

Stage 0 对 Stage 1 的调用实参/环境依旧保持“纯平凡数据”视角，仅通过 `TypeData`、`OpaqueTypeDecl` 与 `Value` 通信：

```telora
type StagedFn = struct {
    _tag: Int,
};

type StagedCallArg = struct {
    ty: TypeData,
    is_type: Bool,
    const_val: Option(Value),
};

type StagedCallInput = struct {
    args: Array(StagedCallArg),
    arg_locs: Array(Loc),
    decls: Dict(OpaqueTypeDecl),
    call_loc: Loc,
};

type StagedCallOutput = struct {
    result_type: TypeData,
    plan: Value,
};
```

Stage 0 插件函数签名固定为：

`Fn(meta::StagedCallInput) -> Result(meta::StagedCallOutput, meta::Diagnostic)`

- 当调用实参为静态类型引用（如 `from(User)` 中的 `User`）时：`is_type = True`，`ty` 为被引用类型，`const_val = None`（运行期向 `runtime_fn` 传 `Value::None`）。
- 当调用实参为普通值表达式时：`is_type = False`，`ty` 为其 Stage 1 静态类型（必须为 ground 类型，允许结构内含可传递的 `TypeId` 经由 `decls` 透明化）；若实参可静态折叠为 `Value` 常量（字面量、`Value::*` 构造或 `@type` 符号），`const_val = Some(val)`，否则为 `None`。

### 2. Stage 1 声明与调用（零语法改动）

```telora
use std::meta as meta;

def from_rt: Fn(Value, Array(Value)) -> Value = fn(plan, args) { ... };

@meta::staged_fn("query_meta/lib:from", from_rt, { DateTimeUtc: DateTimeUtc, Table: Table })
pub type from = meta::StagedFn;

@meta::staged_fn("query_meta/lib:project", project_rt, { DateTimeUtc: DateTimeUtc, Table: Table })
pub type project = meta::StagedFn;
```

调用侧直接兼容普通函数调用与 `|>` 管道：

```telora
from(User)
    |> filter_gt("age", min_age)
    |> take(2)
    |> project(["id", "name", "created_at"])
    |> execute(db_rows)
```

### 3. 编译期冻结与运行期信任边界

1. 编译期类型检查阶段：`Solver` 将 `from(...)` 等 `@meta::staged_fn` 调用降为 `StagedCallInput`，调用 WasmGC Stage 0 插件并缓存结果；将 `StagedCallOutput.result_type` 经与 Phase A 相同的词汇表/不透明句柄校验规则物化为该调用节点的静态返回类型（匿名 `Record` 同步记入 `Mir::computed_record_types`），并将 `StagedCallOutput.plan` 冻结进 `Mir::staged_calls`。
2. 运行期 WasmGC 代码生成阶段：对每个冻结的 `StagedCallRecord`，编译器在 WasmGC 内构造常量 `plan: Value`，将所有实参编码为 `Array(Value)`（类型实参传 `Value::None`），调用对应的 `runtime_fn(plan, args)`，并通过 `Special::Decode(Value, result_type)` 将返回的 `Value` 解码回 Stage 1 静态类型；若 `runtime_fn` 返回违背 `result_type` 的数据，则在运行期边界触发 blame 错误。
