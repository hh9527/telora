# RFC 0327：Rust 风格固有 impl、方法调用语法与统一 Trait/Impl 声明语法

- 状态：Proposed（待实施）
- 日期：2026-12-24
- 分支：`feat/rfc-0327-inherent-impl-methods`
- 基线与依赖：`docs/design/LANGUAGE.md`（§6.4）、`docs/design/IMPLEMENTATION.md`、RFC 0017、RFC 0307、RFC 0323

## 动机与范围

当前 Telora 的类型能力与调用基线（见 `docs/design/LANGUAGE.md` §6.4）存在三处不一致或表达摩擦：

1. **缺乏固有方法与接收者调用**：当前只支持 `Trait::member(value)` 显式限定调用，明确不做 receiver method lookup；标准库中 `array::map`、`string::split`、`option::map` 等函数虽然首参天然是接收者，但无法链式书写 `xs.filter(p).map(f)`。
2. **`.` 调用语义冲突**：目前 `a.f(...)` 解析为“取字段 `f` 并调用其中保存的闭包”，在引入方法调用后，必须在语法层面彻底消歧，避免给 `struct` 增加字段导致方法调用被静默劫持。
3. **项容器语法不统一**：`trait` 与 `impl Trait for Target` 目前使用类似记录字面量的逗号分隔写法（`fmt: Fn(Self, Fmt) -> Fmt,`），而模块体与未来潜在的默认方法都使用 `decl` / `def` / `native` 加分号 `;` 的绑定语法，导致装饰器、可见性、类型注解与泛型参数的写法割裂。

鉴于 Telora 尚未正式 release，本 RFC 一次性完成以下设计：

- 统一 `trait`、`impl Trait for Target` 与新增固有 `impl Target` 的块内绑定语法（`decl` / `def` / `native` + `;`）；
- 引入 Rust 风格的固有 `impl`（含 `Self` 绑定、可见性、方法级泛型与非 `Self` 关联函数）；
- 确立 `a.f(...)` / `a.f@[T](...)` 方法调用与 `Type::f(...)` / `Type::f@[T](...)` 关联函数路径调用语义，将闭包字段调用统一迁移为 `(a.f)(...)`；
- 确立 Package 级孤儿原则（orphan rule）、固有 `impl` 重叠一致性（coherence）与 Rust 顺序的静态方法查找规则。

本 RFC **不包含**（明确延后或放弃）：

- `&` / `&mut` / `Deref` 等 autoref / autoderef 机制（Telora 的 receiver 始终是纯值 `Self`）；
- trait object / 动态分发 / vtable；
- `trait` 默认方法实现体（本次仅通过统一 `decl`/`def` 语法预留 `def` 位置，暂不开放求值）；
- associated type 与 specialization 覆盖；
- 方法引用 tear-off（无括号 `a.f` 仍是字段投影）与方法 section 语法 `a.f\(...)`。

## 用户可见语义

### 1. 统一 `trait`、`impl Trait for T` 与固有 `impl T` 块语法

`struct { host: String, port: Int }` 作为数据记录保持逗号分隔字段语法不变；`trait`、`impl Trait for Target` 和固有 `impl Target` 均视为项/绑定容器，统一使用 `decl` / `def` / `native` 加分号 `;`，并保留块尾分号 `;`：

```telora
# trait 声明：@meta::attr 装饰器贴在 decl 声明上，为将来默认方法预留 def
@meta::auto_impl("std/_meta/fmt:expand")
@meta::auto_impl_params(meta::ParamMode::Inherit)
trait Display {
    @meta::attr(Type)
    decl by: Fn(String);
    decl fmt: Fn(Self, Fmt) -> Fmt;
};

# trait impl：不允许写 pub（可见性沿用 trait），类型注解可省略（省略时由 trait 成员契约推导/校验）
impl Display for String {
    def fmt = fn(value, f) { write_str(f, value) };
};

# 固有 impl：支持 pub / 模块私有、def（含方法级 for(...)）、native 与关联函数
impl(A) Array(A) {
    pub def length: Fn(Self) -> Int = array::length;
    pub def map: for(B) Fn(Self, Fn(A) -> B) -> Array(B) = array::map;
    pub def is_empty: Fn(Self) -> Bool = fn(xs) { xs.length() == 0 };
};

impl Array(String) {
    pub def join: Fn(Self, String) -> String = string::join;
};
```

语法细节：

- 解析器在 `impl[(Params)] <Contract>` 之后根据下一个 token 分支：
  - 为 `for` → `impl Trait for Target { ... };`；
  - 为 `{` → 固有 `impl Target { ... };`。
- 在固有 `impl Target` 块内，`Self` 自动绑定为 `Target`（含其类型参数）；在 `trait` 与 `impl Trait for Target` 块内沿用既有 `Self` 语义。
- `impl Trait for Target` 中的成员禁止使用 `pub`；若给出 `: TypeScheme`，必须与 `Self` 代入后的 trait 成员契约精确匹配。
- 固有 `impl Target` 中的成员默认模块私有，`pub` 表示对外公开；首参类型不是 `Self` 的成员作为普通关联函数存在（例如 `Endpoint::new(host, port)`）。
- 固有 `impl` 成员允许使用 `native` 声明（仅限允许 `native` 的标准库模块），以直接绑定内建操作。

### 2. 方法调用 `a.f(...)` / `a.f@[T](...)` 与闭包字段 `(a.f)(...)`

- `a.ident(args...)` 与 `a.ident@[T](args...)` **一律**解析为接收者方法调用，等价于：
  - `method_of(a, ident)(a, args...)`
  - `method_of(a, ident)@[T](a, args...)`
- 不存在从方法调用向字段闭包调用的隐式回退。调用结构体/记录字段中保存的闭包必须显式加括号：`(a.ident)(args...)`（或 `(a.ident)@[T](args...)`）；仓库内现有旧代码将在实施阶段一并迁移。
- 以下现有后缀与表达式语义保持不变：
  - `a.field`、`a.{x, y}`、`a.type`、`a.$k`（纯结构/元数据投影）；
  - `a.0`、`a.0(args...)`（元组索引及其调用）；
  - `a.ident!(args...)`（后缀内建调用）；
  - `a |> f`（RFC 0017 统一反向应用管道，最低优先级）。

### 3. 关联函数路径调用 `Type::f(...)` / `Type::f@[T](...)`

- 可见的固有 `impl` 成员（无论首参是否为 `Self`）均可通过类型路径直接调用：
  - `Endpoint::new(host, port)`（关联函数）
  - `Array::length(xs)`（以函数形式调用接收者方法）
  - `Array::join(xs, ",")`
  - `Container::empty@[Int]()`（带显式类型实参）
- 对于 `enum` 类型，其固有 `impl` 成员名**禁止**与该 `enum` 的任何 variant 名重名，以保证 `MyEnum::Name` 路径无歧义。

### 4. 孤儿原则（Package 级）与一致性（Coherence）

- **目标规范化**：`impl` 目标先展开类型别名（例如 `type Dict(V) = Map(String, V)` 展开为 `Map(String, V)`）。固有 `impl Target` 的目标最外层构造器必须是具体的 nominal / native / primitive 类型，不能是裸类型参数、元组、匿名记录或 `Fn`。
- **Package 级孤儿原则（Rust 风格）**：
  - 固有 `impl Target` 必须声明在拥有 `Target` 最外层 nominal/native/primitive 类型构造器的 **package** 内（因此 `std::array`、`std::string` 可以合法地为 `std::prelude::Array`、`std::prelude::String` 定义固有 `impl`，用户包也可以将大类型的 `impl` 拆到子模块）。
  - `impl Trait for Target` 必须声明在拥有 `Trait` 或拥有 `Target` 最外层类型构造器的 **package** 内。
- **固有 `impl` 一致性（Coherence）**：
  - 多个目标模式重叠的固有 `impl`（复用既有 `overlapping_patterns` 判定）允许共存，前提是它们的成员名**两两不相交**。例如 `impl(A) Array(A)` 定义 `map`，`impl Array(String)` 定义 `join`，二者可以共存；
  - 若重叠的固有 `impl` 定义了同名成员（例如同时定义 `foo`），静态阶段直接报错拒绝，不允许特化覆盖。
- **`impl Trait for Target` 一致性**：继续沿用既有精确 impl 与 fallback blanket 的 coherence 规则（含 `@meta::auto_impl` 合成的 `TraitImplementation::AutoImpl`）。

### 5. `method_of(a, f)` 查找顺序与诊断

对于 `a.f(args...)`（或 `a.f@[T](args...)`）：

- **Receiver 资格判定**：只有首参匹配 `Self` 的成员才参与方法查找：
  - 固有 `impl` 成员：其首参类型须与 `impl` 的 `Target`（即 `Self`）匹配；
  - `trait` 成员：其声明签名首参须为 `Self`（因此像 `Decode::decode: Fn(Value) -> Result(Self, BlameError)` 这种非 receiver 关联函数不会误匹配成 `Value` 的方法）。
- **Step 1（固有 `impl` 优先）**：在 `a` 的类型所匹配的可见固有 `impl`（`pub` 全局可见；非 `pub` 仅声明模块内可见）中查找名为 `f` 且满足 receiver 资格的成员，并验证该 `impl` 头部泛型约束成立。
- **Step 2（当前作用域可见 `trait` 回退）**：若 Step 1 未命中，在当前词法作用域可见的 `trait`（本模块声明或经 `use` 引入）中查找拥有名为 `f` 的 receiver 成员、且 `a: Trait` 静态证据成立（含刚性泛型参数约束 `T: Bound`）的候选：
  - 唯一命中 → 等价于 `Trait::f(a, ...)`，复用既有静态 trait evidence；
  - 多个 `trait` 同时命中 → 报歧义错误，列出候选并提示使用 `Trait::f(a, ...)` 显式消歧。
- **Step 3（诊断提示）**：若仍未命中，且 `a` 为具名 `struct` 或记录并拥有同名字段 `f`，发出明确错误诊断，提示字段调用请写 `(a.f)(...)`。

## 内部语义与编译管线影响

1. **`telora-cst` 与 `tree-sitter-telora`**：
   - 表达式解析：在后缀链中区分 `a.ident(args)` / `a.ident@[T](args)` 为方法调用节点（如 `MethodCallSuffix` 或 `MethodCallExpr`），确保优先级高于二元运算符、低于/衔接现有 postfix 链（`a.items.map(f)[0]`、`a.parse()?` 均自然成立）。
   - 声明解析：扩展 `ImplBinding`（或拆分 `InherentImplBinding`）在第一个 `Contract` 后按 `for` / `{` 分支；统一 `TraitMember` 为 `[decorators] decl ident: TypeScheme;`；统一 `ImplMember` 为 `[pub] def/native ...;`（trait impl 中校验禁止 `pub`）。
   - 同步更新 `tree-sitter-telora` 的 `grammar.js`、`queries/{highlights,indents}.scm`、`src/` 生成产物及 corpus 测试（使用匹配的 `tree-sitter 0.25.10` 重新生成）。

2. **`telora-core` HIR 与 `symbol_resolve`**：
   - 为 `MethodCall` 节点保留当前词法作用域可见的 `trait` 列表（模块内声明及 `use` 引入，经 `pub use` 传递原始 `TraitId` 身份）。
   - 登记固有 `impl` 声明及其成员符号（记录所属 package、可见性、`Self` 绑定与成员类型槽位）。
   - 对 `enum` 校验固有 `impl` 成员名不与 variant 名冲突。

3. **`telora-core` `type_resolve`**：
   - 新增 package 级归属检查（区分固有 `impl` 与 `impl Trait for Target`）。
   - 新增固有 `impl` 重叠一致性检查（复用 `type_resolve/evidence.rs` 中现有的 `overlapping_patterns`）。
   - 在 `type_resolve/members.rs` 中新增延迟任务 `Task::MethodCall`：当 receiver 的类型头部或刚性参数尚未知时（如 `xs.map(fn(x) { x.length() })`）挂起等待，一旦确定头部立即按 Step 1 → Step 2 → Step 3 求解。
   - 扩展 `members.rs` 中 `metadata == true` 分支以支持 `Type::f(...)` 关联函数路径调用。
   - 求解结果落地为 `MemberSelection::InherentMethod` 或复用 `MemberSelection::TraitMember`，并生成标准 `GenericInstance` 与 `BoundRequirement` 证据。

4. **`Mir::seal`、后端（`telora-wasm-gc` / `telora-js`）与 Stage 0**：
   - 所有方法调用与关联函数调用在封箱前均降级为静态直接调用或静态 trait evidence 分发，**零运行期查表与 vtable 开销**。
   - `std/_meta/*` 插件生成的是 `meta::Expr` 数据而非源码字符串，因此 `@meta::auto_impl` 与新 `trait`/`impl` 语法完全兼容；仅需同步修改各 `std/_meta` 消费处的 `trait` / `impl` 声明语法。

## 放弃或延后的备选方案

1. **采用 `a->f(...)` 运算符**：
   - 优点是与 `a.f` 彻底零冲突，且与 `a |> f` 形似神似；
   - 放弃原因：`a.f(...)` 更符合主流语言习惯，项目尚未正式 release，将旧闭包字段调用迁移为 `(a.f)(...)` 的一次性代价可接受。
2. **纯词法 UFCS（`a.f(x) ≡ f(a, x)`）**：
   - 放弃原因：`array::map`、`option::map`、`result::map`、`string::length`、`array::length` 等同名函数极易冲突，不写模块前缀难以使用。
3. **不引入固有 `impl`，直接按类型定义模块作为方法集**：
   - 放弃原因：同一模块定义多个类型时容易串名或撞名，且无法自然归属 `std::prelude` 原生类型与 `Array(String)` 等特化目标。
4. **`a.f(...)` 未找到方法时隐式回退到字段闭包 `(a.f)(...)`**：
   - 放弃原因：会造成“新增方法/引入 trait 静默改变字段调用语义”的隐患，不如强制 `(a.f)(...)` 并提供清晰诊断。
5. **延后特性**：`trait` 默认方法实现体、associated type、`a.f\(...)` 方法 section、bound method tear-off。

## 分阶段实施计划

- **Phase 1（语法统一与迁移）**：完成 `telora-cst`、`tree-sitter-telora` 语法/查询/corpus、AST/HIR lowering；将 `std`、`tests`、`examples`、`crates` 中现有 `trait` / `impl` 声明统一为 `decl` / `def` + `;`，将旧 `a.f(...)` 闭包字段调用迁移为 `(a.f)(...)`。
- **Phase 2（固有 `impl` 与一致性）**：实现固有 `impl` 声明、`Self` 绑定、package 级孤儿原则、`enum` variant 重名拒绝与固有 `impl` 重叠一致性检查。
- **Phase 3（方法查找、关联函数与下游集成）**：实现 `a.f(...)`、`a.f@[T](...)`、`Type::f(...)`、作用域 `trait` 回退与 `T: Bound` 刚性参数解析、延迟推断、`Step 3` `(a.f)(...)` 诊断，并打通 `Mir::seal`、`telora-wasm-gc`、`telora-js`、`query` / LSP。
- **Phase 4（标准库固有 `impl`）**：为 `std::array`、`std::string`、`std::option`、`std::result`、`std::map`/`std::dict`、`std::fmt` 等核心类型补齐固有 `impl`，新增端到端运行期测试。
- **Phase 5（文档同步与全量验收）**：同步更新 `docs/design/LANGUAGE.md`、`docs/design/IMPLEMENTATION.md`、`guide/TELORA.md`、`guide/LIBSTD.md`，完成全工作区校验后合入 `main`。

## 可执行验收条件

1. **语法与 `tree-sitter`**：
   - `trait`（含 `@meta::attr` + `decl`）、`impl Trait for T`（`def ...;`）、固有 `impl[(A)] Target`（`pub def`/`def`/`native`）、`a.f(...)`、`a.f@[T](...)`、`(a.f)(...)`、`Type::f(...)` 均可通过 CST 与 `tree-sitter` 解析；
   - `impl Trait for T` 内写 `pub` 报错；旧逗号分隔 `trait`/`impl` 语法按预期报语法错误；
   - `tree-sitter test` 全部通过。
2. **孤儿原则与一致性**：
   - 跨 package 为外部类型定义固有 `impl` 报错；同 package 子模块（如 `std::array` 为 `std::prelude::Array`）允许定义固有 `impl`；
   - `impl(A) Array(A)`（`map`）与 `impl Array(String)`（`join`）允许共存；两者同时定义同名成员报错；
   - `enum` 固有成员与 variant 重名报错。
3. **方法查找与推断**：
   - 固有 `impl` 优先于同作用域同名 `trait` 方法；
   - 未导入 `trait` 时不匹配该 `trait` 方法；导入后唯一命中正常调用；多个 `trait` 同时命中报歧义并提示 `Trait::f(a, ...)`；
   - 泛型函数 `def g: for(T: Display) Fn(T, Fmt) -> Fmt = fn(x, f) { x.fmt(f) }` 正常求解并通过 WasmGC / JS 运行；
   - 延迟推断场景 `xs.map(fn(x) { x.length() })` 正常推断并运行；
   - 非 `Self` 首参成员（如 `Decode::decode: Fn(Value) -> Result(Self, BlameError)`）不能作为 `val.decode()` 调用；
   - 调用 struct 闭包字段写 `s.cb(1)` 时报错并明确提示 `(s.cb)(1)`，改为 `(s.cb)(1)` 后正常通过；
   - `Endpoint::new(...)`、`Array::length(xs)`、`Array::join(xs, ",")` 关联函数路径调用正常通过。
4. **测试与回归**：
   - `cargo test --release -p telora-cst -p telora-core -p telora-wasm-gc -p telora-js` 全部通过；
   - `cargo test --release -p telora --lib` 及语言验收测试全部通过。
