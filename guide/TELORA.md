# Telora 语言教程

本文面向第一次使用 Telora 的程序作者和库作者，说明当前已经实现并经过验证的
公开语言表面。完整语义以 [`../docs/design/LANGUAGE.md`](../docs/design/LANGUAGE.md)
为准；本文没有说明的行为不能据此推断为存在。

本文把嵌入 Telora、准备外部输入、执行数据转换并呈现诊断的 CLI 或运行时适配器
称为运行时宿主（Host）。

Telora 是一门确定、纯、面向表达式的语言，用于把意图编译为不可变计划。
值不可变，模块显式声明。模块、符号、类型及泛型实例在 MIR 中静态求解；
类型骨架不依赖 VM。T.type 把已确定的类型投影为元数据值，普通函数可以读取它，
property provider 在静态闭合后执行，但不能反向改变类型骨架。

最小 workspace 由 workspace 配置、crate manifest、lock 和入口模块组成：

```text
hello/
  telora-config.json
  telora-crate.json
  telora-lock.json
  src/lib.telora
```

```json
{"version":1,"members":["."]}
```

```json
{"name":"hello","dependencies":[]}
```

```telora
// src/lib.telora；// 引入行注释，/* ... */ 引入可嵌套的块注释
use std::transform_service as service;
use std::value::{Value};
type MainService = struct {};
impl service::TransformService for MainService {
    def init = fn(ctx) { {}.ty!(Self) };
    def transform = fn(self, input) { Value::String("hello, telora") };
};
pub use self::{MainService};

```

在 crate 目录运行：

```bash
telora lock
telora check --lib
printf 'null\n' | telora run @src/lib
telora query exports @src/lib
```

`check` 先静态检查，再初始化模块；`check --only-types` 只做静态检查。
`run` 调度服务入口，`query` 以 JSONL 查询模块事实。后文会进一步解释三者的边界。

除非示例明确展示完整模块，后文单独出现的 `let` 代码均表示函数体或 `do` block
中的局部片段，不能直接放在模块顶层。

## 值与绑定

```telora
42                         // Int
3.5                        // Float
1e6                        // 带十进制指数的 Float
"text"                     // String
b"bytes"                   // Bytes
BuildState::Ready           // BuildState 的无 payload variant
True                       // Bool 的 True variant
Some(1)                    // Option(Int) 的 Some variant
(1, "one")                // Tuple 值
[1, 2, 3]                  // Array
{name: "Ada", active: True} // record/Dict 值
```

Bool 值是 `True` 和 `False`；Telora 不进行 truthiness 转换。Float 是有限的
IEEE 754 binary64。Float 字面量接受小数点形式（`3.5`）和指数形式（`1e6`、
`1.25e-3`）。NaN、正无穷和负无穷都不是 Telora 值。

```telora
def answer: Int = 40 + 2;
def increment: Fn(Int) -> Int = fn(value) { value + 1 };
```

`let`、`def`、`type`、`for`、`fn`、`match`、`native`、`decl`、`mod`、`use`、
`pub`、`data` 和 `import` 是语言保留字。`import` 只用于 `data` 的格式装载语法。
`_` 用作模式或显式类型实参占位符；闭包参数使用具名
标识符。

## 运算符与控制流

### Unit 与 Block 返回值

`()` 是空元组值，也可在明确的类型位置表示空元组类型；`Unit` 是该类型的别名：

```telora
type Empty = ();
def nothing: Fn() -> () = fn() {};
def identity: Fn(()) -> Unit = fn(value: ()) { value };
```

Block 的无分号尾表达式决定返回值。表达式后加 `;` 会执行并丢弃其结果；没有尾
表达式时正常返回 `()`，适用于 `do`、函数体及分支 block：

```telora
let empty: Unit = do {};
let discarded: () = do { 42; };
let bindings: Unit = do { let a = 42; };
let answer: Int = do { 1; 42 };
```

分号不会吞掉失败，也不会把 `return` 或 `Never` 路径改成正常返回。`{}` 是空记录构造，
根据上下文取得空 Struct 或 Dict(T) 类型；顶层模块不允许表达式语句。`Fn()` 没有参数，`Fn(())` 有一个 Unit 参数。

非空元组类型写作 `(A, B)`，也保留 `Tuple([A, B])`。普通元数据实参需要显式 `.type`；其中的
数据实参 `()` 不会自动解释为类型。`Array(())` 则是类型构造，其实参属于类型位置。

### 比较与算术

比较运算符为：

```telora
left == right
left != right
left < right
left > right
left <= right
left >= right
```

相等和不等要求两侧具有同一静态语义类型；已知类型或形状不兼容时会在前端报错，
而不是返回 False。普通复合值保持结构相等语义，两个具名 struct/enum 值还要求
相同的名义类型。dict 字面量可以从另一侧获得具名类型上下文；具名 variant 构造
可以从另一侧补全泛型参数和 payload 的类型上下文。构造器名称确定 enum 类型族，
例如 `Wrapper::Box("x")` 始终构造 Wrapper 的 Box 成员。同一 enum 契约内的不同
运行时 variant 可以比较并返回 False。
有序比较只接受类型相同的
`Int`、`Float` 或 `String` 操作数；不存在混合数值强制转换。String 按其内部
UTF-8 字节序列精确地进行字典序比较，不做规范化，不使用 locale 规则、大小写
折叠或自然数排序。

`%` 接受类型相同的 Int 或 Float 操作数，与 `*` 和 `/` 具有相同优先级和左
结合性，并使用截断余数语义。非零结果与左操作数同号：`-7 % 3 == -1`，且
`7 % -3 == 1`。Int `% 0` 以 `DivisionByZero` 失败。

Float 的 `+`、`-`、`*`、`/` 和 `%` 必须产生有限 Float。产生 NaN 或无穷时，
抛出等价于 `fail!("NonFiniteFloat", left, right)` 的带来源 blame。这包括 Float
除以正零或负零、Float 对任一零求余，以及算术溢出。操作数按源码顺序各求值
一次。有限 Float 比较遵循普通数值语义，并且 `-0.0 == 0.0`。

前缀 `!` 对 Bool 返回相反的规范 Bool，对 Int 返回按位补。二元 `&`、`^` 和
`|` 支持 Int 按位运算，`<~` 用于具名 struct 的合并更新。从紧到松的优先级
依次为：一元运算、`*`/`/`/`%`、`+`/`-`、
`&`、`^`、`|`、`<~`、比较、`&&`、`||`。

### Struct 合并更新

`base <~ patch` 创建一个与 `base` 同类型的新值。左侧的具名 struct 类型决定
完整字段集合及泛型实参；右侧提供需要替换的字段，未提供的字段保留原值。

```telora
type State = struct {count: Int, label: String};
type Label = struct {label: String};
def update: Fn(State, Label) -> State = fn(base, label) {
    base <~ label <~ {count: 2, ...label}
};
```

右侧可以是具名 struct 值，也可以是更新字面量。更新字面量从左侧获得字段
类型上下文，其中 `...value` 展开一个具名 struct 的静态字段集合。所有更新
字段名必须属于左侧类型，最终生效的字段值必须符合对应字段类型。嵌套字段
按完整值替换；嵌套字面量可以按该字段的具名类型构造。更新字面量自身无需
独立的具名类型；结果身份始终来自左侧。`base <~ {}` 创建保留全部字段的新值。

Struct spread 用于更新字面量，普通 Dict spread 使用 `Dict(T)` 操作数。更新
操作数须具有已知的具名 struct 字段集合；Dict 的动态键集合不提供该证据。

字面量内从左到右覆盖，同名字段取最后一个值；显式书写的字段名须唯一。
`<~` 左结合，链中的每一步独立通过类型检查。操作数和更新字段按源码顺序各
求值一次，被覆盖的表达式也会求值。复制的字段保留原始位置，新容器的位置
来自更新表达式。

### 字段投影

`source.{x, y as Y}` 从具名 struct 选择字段，并可为目标字段指定新名称。

```telora
type Source = struct {x: Int, y: String, extra: Int};
type Foo = struct {x: Int, Y: String};
def select: Fn(Source) -> Foo = fn(source) { source.{x, y as Y} };
def update: Fn(Foo, Source) -> Foo = fn(base, source) {
    base <~ source.{x, y as Y}
};
```

构造时，由类型注解、函数参数、返回值或相等比较另一侧的类型确定目标具名类型；例如
`let selected: Foo = source.{x, y as Y};`。投影后的字段须完整匹配目标类型。
用于 `<~` 右侧时，投影提供更新字段子集，结果保持左侧类型。

源字段须存在，目标字段名须唯一，对应值须类型兼容。可把同一个源字段映射
到多个不同目标名。空投影 `.{}` 可用于构造具名空 struct 或提供空更新。
接收者只求值一次，所选字段保留原值的位置与类型身份。普通投影构造要求
目标类型上下文，字段形状本身不决定具名类型。

### 比较与控制流

六种比较共享一个不可结合的优先级层。需要比较某个比较结果时必须写括号；
`a < b <= c` 不是链式比较。`&&` 和 `||` 接受 Bool，并执行短路求值。
`if` 表达式始终具有 `else` 分支。`ctrl_block` 可以是普通 block、`if`、
`if let`、`match` 或 `return expression;`。`if` 和 `if let` 的 `else` 接受
`ctrl_block`；非 block 形式会被规范化为包含该控制流表达式的 block。因此可以
连续写 `else if`：

```telora
type Grade = enum {Excellent, Pass, Fail};
if score >= 90 { Grade::Excellent }
else if score >= 60 { Grade::Pass }
else { Grade::Fail }
```

```telora
if ready { value }
else if let Some(cached) = candidate { cached }
else match fallback { Some(value) => value, None => default }
```

也可以直接把提前返回用作分支：

```telora
if ready { value } else return fallback;
```

## 函数与契约

所有顶层普通 `def` 都需要完整类型签名，私有辅助函数和导出入口遵守同一规则。
局部 `let`、局部函数和调用实参仍可推导。`for(T)` 显式绑定泛型参数是完整签名；
顶层签名中的 `_` 不能靠实现或调用者补齐。也可以先 `decl name: Type;`，再定义 name。

```telora
fn(value) { value + 1 }

def identity: for(A) Fn(A) -> A = fn(value) { value };
def map_pair: Fn(Int, String) -> Tuple([String, Int]) =
    fn(number, text) { (text, number) };
```

函数类型写作 `Fn(P1, ..., Pn) -> R`。等价的静态类型构造写作
`Func([P1, ..., Pn], R)`：

```telora
type Unary = Func([Int], String);
```

`Fn(Int) -> String` 与 `Func([Int], String)` 表示相同函数类型，取元数据需要 `.type`。

泛型调用默认推断类型实参，也可以使用显式的 `@[...]` 应用：

```telora
identity@[Int](1)
pair@[Int, _](1, "text")
```

`_` 表示由完整调用上下文推断该类型实参。没有标记的 `value[index]` 只表示
Array 索引。

直接引用模板会独立实例化；普通值别名只实例化一次。例如下列局部代码中的 alias
是一个确定的 `Fn(Int) -> Int` 值，不能再调用 `alias("text")`：

```telora
let alias = identity;
let number = alias(42);
let text = identity("text");
```

`let identity = identity;` 同样先物化右侧模板，再由左侧局部值遮蔽模板名。

回调参数和 Result 分支需要足够的类型上下文。例如，`Err("bad")` 只提供错误
类型，可以用完整契约确定成功类型及回调参数：

```telora
let mapped: Result(Int, String) = result.map(Err("bad"), fn(value) { value });
let explicit = result.map@[Int, String, Int](Err("bad"), fn(value) { value });
```

prelude 提供 `True/False`、`Some/None` 和 `Ok/Err`，分别属于 Bool、Option 和
Result。成员名称确定枚举家族；泛型参数由载荷、完整调用和结果上下文共同确定。
`Some(1)` 的类型是 `Option(Int)`；单独使用 `None` 时，需要确定其元素类型。
`Ok(1)` 还需要错误类型，`Err("bad")` 还需要成功类型。

记录字面量参与完整调用上下文，但不会产生匿名 Struct 类型。为 fold 的状态
声明具名类型后，返回契约可向初始值和回调提供完整上下文：

```telora
type FoldState = struct {flag: Bool, items: Array(Int)};
def collect: Fn(Array(Int)) -> FoldState = fn(input) {
    array::fold(input, {flag: False, items: []}, fn(state, item) {
        {flag: item > 1 || state.flag, items: array::push(state.items, item)}
    })
};
```

同一家族的不同分支可以互相补全泛型参数，分支顺序不影响结果：

```telora
let selected = if True { Some(1) } else { None }; // Option(Int)
let result = match Some("hi") {
    Some(x) => Ok(x),
    None => Err(2),
}; // Result(String, Int)
```

这种证据合并适用于 `if`、`if let`、`match`、显式返回值和集合元素，也适用于
同一具名泛型 enum 的不同成员。嵌套参数逐层补全；不同枚举声明保持独立身份，
已有的具体类型必须相容。始终没有证据的参数需要返回类型注解、`.ty!(Ty)` 或
显式 `@[Ty]`。

## Trait、固有 impl 与方法调用

`trait`、`impl Trait for Target` 与固有 `impl[(P...)] Target` 统一使用 `decl` / `def` /
`native` 加分号 `;` 的块语法：

```telora
trait Norm {
    decl norm: Fn(Self) -> Int;
};

type Box(A) = struct { value: A };

impl(A) Box(A) {
    pub def wrap: Fn(A) -> Self = fn(v) { { value: v }.ty!(Self) };
    pub def get: Fn(Self) -> A = fn(b) { b.value };
    pub def map_to: for(B) Fn(Self, Fn(A) -> B) -> Box(B) = fn(b, f) {
        { value: f(b.value) }.ty!(Box(B))
    };
};

let b = Box(Int)::wrap(20);
let s = b.map_to@[String](fn(n) { `v=\{n}` }).get(); // "v=20"
```

- `impl Trait for Target` 不允许 `pub`；固有 `impl` 成员必须显式写出 `: TypeScheme`，且每个
  `impl` 类型参数都必须出现在 `Target` 中；跨 package 遵守孤儿原则。固有 `impl` 也支持约束头
  （如 `impl(A: fmt::Display) Box(A)`），在调用点按静态 `trait` 证据校验。
- 值表达式 `a.f(...)` / `a.f@[T](...)` 一律按方法调用解析；调用 struct 闭包字段需显式加括号
  `(a.f)(...)`。
- 固有方法与作用域内 `trait` 方法同名同时命中时会报编译期歧义错误（禁止静默劫持），需改用
  `Type::f(a, ...)`、`Trait::f(a, ...)` 或 `Trait(Type).f(a, ...)` 显式消歧。
- 两层泛型参数严格分离：`impl` 参数写在类型构造器上（如 `Array(String)::empty()`），方法自身
  `for(...)` 参数写在 `@[...]` 上（如 `xs.map@[String](f)` 或 `Array(Int)::map@[String](xs, f)`）。
- `Trait(Type).member(...)` 元数据调用语义（如 `ServiceCollection(C).sources()`）保持不变。

## Struct、enum 与模式

`Unchecked(T)` 为具名字段 struct T 提供独立的候选值类型，保留 T 的字段类型
和泛型参数。候选值可读取字段；需要 T 的上下文将候选值完成构造为 T。
重复应用保持同一类型：`Unchecked(Unchecked(T))` 等于 `Unchecked(T)`。

```telora
type Point = struct {x: Int, y: Int};
let candidate: Unchecked(Point) = {x: 1, y: 2};
let point: Point = candidate;
```

声明类型的构造可通过 `@check(func)` 校验候选值。校验函数返回 `Result((), BlameError)`：
`Ok(())` 接受原值，`Err(error)` 在普通构造处产生诊断。具名字段 struct 的参数为
`Unchecked(T)`，newtype 和带载荷 variant 的参数为载荷类型。无载荷 variant
直接成立，不接受 `@check`。

```telora
@check(fn(value) {
    if value.min <= value.max { Ok(()) }
    else { Err(blame!("invalid range", value.min, value.max)) }
})
type Range = struct {min: Int, max: Int};
let range: Range = {min: 1, max: 3};
```

校验函数可以用 `?` 组合返回 Result 的验证函数；成功结果必须是 `Ok(())`，
不能返回替换后的候选值。空块或分号结尾的块只返回 `()`，不会隐式提升为 Result。
仅发出警告并接受候选值时，写作
`let warning: Option(()) = warn!(blame!("message", value)); Ok(())`。
这里的注解为 `warn!` 返回的泛型 Option 提供类型上下文。
`Unit` 是 `()` 的类型别名，因此返回契约也可以写作 `Result(Unit, BlameError)`。

校验保留字段的来源位置。读取、复制和传递已完成构造的值不重复校验；
merge-update 的每个结果分别校验，投影构造的目标值也执行其校验。
静态类型求解只确定构造目标、校验器签名和依赖，不执行校验器。
工具阶段或应用执行阶段实际构造值时，才执行已封闭的校验函数。
泛型函数体内的构造也执行校验，包括推断出的局部泛型函数和递归构造。
校验发生在值的构造处，与函数最终返回该值还是返回其他类型无关。

`type UserId = struct(Int);` 声明单元素具名 tuple（newtype）。`value.0` 读取
内部的 Int；外层 UserId 与 Int 是不同类型。newtype 可以参数化，例如
`type Box(T) = struct(T);`。载荷为具名类型时，`.0` 保留其具名身份。
JSON 编解码使用载荷的表示，成功解码后得到目标 newtype。

值位置的类型声明名称提供构造器函数：`UserId(1)` 构造 UserId，
`let make = UserId;` 可将构造器作为函数传递。`Box(1)` 推断载荷类型，
`Box@[Int](1)` 显式指定类型参数。类型注解使用裸类型名；普通 Type 参数或 Type 值契约
必须显式取得元数据，例如 `let ty: Type = UserId.type;`。`use` 和 `pub use`
保留声明的这两个用途；普通 Type 变量与返回 Type 的函数保持其值契约。

构造器模式按声明解构 newtype：`let UserId(value) = id;` 读取载荷，
`match id { UserId(0) => "zero", UserId(value) => "other" }` 按载荷匹配。
模式可以嵌套，支持泛型和模块限定名称，例如 `Box(UserId(value))` 与
`model::UserId(value)`。模式中的构造器名称引用类型声明；载荷保留自己的类型。

元数据计算和 decorator 参数也可以使用构造器。例如
`type Wrapped = struct(Type); let metadata = Wrapped(Int.type).0;` 得到元数据数据。
它不能用于 `type Selected = metadata;`；静态类型必须来自声明、结构构造器或类型族。

enum 成员通过类型名称引用：`type Event = enum { Progress(Int), Finished };`
声明后，`Event::Progress(1)` 构造带载荷的值，`Event::Finished` 表示无载荷的值。
`Event::Progress` 本身具有 `Fn(Int) -> Event` 契约，可以作为函数传递。
泛型成员支持上下文推断与显式参数，例如 `Option::Some(1)` 和
`Result::Ok@[Int, String](1)`；无载荷成员同样需要完整的类型证据，
例如 `let empty: Option(Int) = Option::None;`。限定名称确定所属 enum，
`use` / `pub use` 的类型别名保持这个身份。

模式同样可以使用限定成员名称：

```telora
match event {
    Event::Progress(value) => value,
    Event::Finished => 0,
}
```

限定模式检查所属声明与被匹配值的类型一致；带载荷成员要求载荷模式，
无载荷成员直接使用成员名称。它们可以用于嵌套模式、`if let` 和 `let else`。
模式构造器由声明身份确定；保存构造函数的普通函数绑定仅用于调用。

选择性成员导入为成员建立本地名称；成员导出同时建立本地名称和公开名称：

```telora
use Event::{Progress, Finished as Done};
pub use Result::{Ok as Success, Err as Failure};

let progress = Progress(1);
let result = Success@[Int, String](2);
```

成员名称保留所属声明和完整泛型参数。带载荷的成员名称可以用于调用、作为函数
传递和写在模式中，例如 `Progress(value)`。成员导入产生的名称须与同一作用域
中的其他绑定不同；重命名可以区分不同 enum 的同名成员。其他模块可以通过
    普通 `use` 取得公开的成员名称，后续 `pub use` 保留其声明身份。
类型可以保持模块私有，同时通过成员导出提供构造与模式匹配能力，例如
`pub use Status::{Ready};`。调用方通过公开的成员名称引用该声明。

在 `match`、`if let` 和 `let else` 的模式中，导入的无载荷成员直接写名称：

```telora
use Option::{Some, None};
match result {
    Some(value) => value,
    None => fallback,
}
```

名称解析依据成员的声明来源，不区分首字母大小写。无载荷成员模式参与穷尽性
检查；带载荷成员须写载荷模式。普通名称可以引入模式变量，普通值别名不取得
成员模式身份。`let name = value;` 建立普通变量绑定，可以遮蔽外层名称。

```telora
type Entity = enum {
    Ticket,
    Agent,
};

type Requirement = struct {
    target: Entity,
    reason: String,
};
```

Struct 和 enum 都是封闭的具名声明。不同声明即使结构相同也不是同一个类型；alias、
`use` 和 `pub use` 保留原声明身份。字段使用 `.field`；enum 值使用声明提供的
成员名称。`struct` 和 `enum` 用于 `type` 的直接初始化。

成员名称确定所属 enum，泛型参数可以从注解、函数参数、返回契约或完整调用中的
其他实参推断，也可以显式指定：

```telora
let entity = Entity::Ticket;
let explicit = Entity::Agent::ty!(Entity);
let enabled = True;
let some: Fn(Int) -> Option(Int) = Some;
let value = some(7);
```

尚未确定的泛型参数需要显式证据，例如 `None::ty!(Option(Int))`。
模式中的成员按声明身份和被匹配值的类型检查。

声明上下文中的记录字面量取得预期类型的声明身份。成员构造器的载荷也接收完整
调用提供的上下文，例如 `Some([{value: 7}])` 可以从另一个 `Option(Array(Item))`
实参取得内部记录的 `Item` 类型。外部 JSON/TOML/YAML
数据可以在 `codec::decode` 这类有精确 witness 的解码边界取得
身份。已经产生的 Dict 或另一个声明类型的值，不能只因结构相同而在后续标注、
参数或返回值边界被重新标记；应在字面量的产生点给出声明契约。

静态标注与 codec 解码是不同边界：

```telora
let empty = [].ty!(Array(Int));
let truth = True::ty!(Bool);
```

`ty!` 为表达式提供静态目标类型，无法证明时编译失败。它不是运行时转换。
外部 `Value` 到业务类型使用 `codec::decode@[Target](value)`（文本使用 `json::decode@[Target](text)`）；
正向编码使用 `codec::encode(value)` 或直接输出 JSON 文本的 `json::encode(value)`；数值和文本转换
使用各自的显式库函数。语言不提供 `cast!`。

```telora
match result {
    Some(value) => value,
    None => fallback,
}

match pair {
    (left, right) => left,
}
```

对已知封闭 variant 的 match 必须穷尽，或者包含 catch-all。`_` 是通配模式。

## Array

显式导入标准 Array 模块：

```telora
use std::array as array;
```

常用操作包括：

```telora
array::length(values)                 // Int
values[index]                        // A；以 OutOfRange blame 失败
array::get(values, index)             // Option(A)
array::enumerate(values)              // Array(Tuple([Int, A]))
array::find(values, predicate)        // Option(A)
array::any(values, predicate)         // Bool
array::all(values, predicate)         // Bool
array::map(values, mapper)            // Array(B)
array::flat_map(values, mapper)       // Array(B)
array::filter(values, predicate)      // Array(A)
array::fold(values, initial, folder)  // State
array::concat([left, right])          // Array(A)
array::push(values, item)             // 新的 Array(A)
```

Array 保留顺序。`find` 返回第一个匹配项，`filter` 保留输入顺序，fold 从左到右
处理各项。这些顺序属性可以成为确定性程序契约的一部分。

在结构对应的 `if`、`if let` 或 `match` 结果中，含有具体 Array 或 Dict 元素的
分支会向空分支提供元素类型证据，该行为与分支顺序无关。如果每个可达分支都为
空，且不存在预期元素类型，应添加显式标注，例如
`let none: Array(Item) = [];`。

两种索引形式都使用从零开始的 Int 索引。`values[index]` 直接返回元素；索引为
负数或越界时，以 `fail!("OutOfRange", values, index)` 失败。对于同样的缺失
位置，`array::get` 返回 `None`。`enumerate` 在保留来源顺序和重复项的同时，
把每一项与其从零开始的 Int 索引配对：

```telora
array::get(["a", "b"], 1)       // Some("b")
["a", "b"][1]                 // "b"
array::enumerate(["a", "b"])   // [(0, "a"), (1, "b")]
```

缺失属于预期控制流时使用 `array::get`；缺失违反不变量时使用直接索引。算法需要
保留位置时使用 `array::enumerate(values)`。

图或集合等任何必要的有界结构，都使用有类型的不可变值和普通库函数构建。

## 惰性序列与多个答案

`std::seq` 用不可变的处理描述组织逐元素计算。Array 源保持原值，
`map/filter/filter_map` 在终结操作执行时才调用回调，不生成中间 Array：

```telora
use std::seq as seq;
use std::sink as sink;

let source = seq::from_array([1, 2, 3, 4]);
let selected = seq::filter_map(source, fn(x) {
    if x > 2 { Some(x * 10) } else { None }
});
let values = seq::collect(selected);  // [30, 40]
let count = seq::count(selected);     // 2；独立重新执行，不读取隐式缓存
```

终结操作有 `collect/fold/count/any/all/find`；参数顺序与对应 Array 操作相同。
Seq 的具体类型为 `seq::Seq(A, P)`，`P` 保留处理结构，通常由推导确定。
同结构的序列可经过普通函数、条件选择、闭包捕获及集合字段传递；不同结构
具有不同类型。需要统一为 Array 时显式 `collect`。序列不暴露 `next`、
游标或消费后失效状态，也不会因一次求值改变后续求值。

多个答案使用 `seq::compute` 与 `sink::both`，共享的处理前缀每项只执行一次：

```telora
let answers = seq::compute(selected, sink::both(
    sink::collect(),
    sink::fold(0, fn(total, item: Int) { total + item }),
));  // ([30, 40], 70)
```

`sink::collect/fold/count/any/all/find` 构造消费者。`sink::map/filter/filter_map`
先接收回调，再接收下游消费者，可为分支添加变换；`both` 可以嵌套。
Sink 的具体类型为 `sink::Sink(A, R, P)`，描述输入、结果与处理结构。

求值顺序是每项先经过公共处理，再从左到右执行分支。`find/any/all` 的分支
得到答案后停止自身回调，其他分支继续；全部分支完成才停止遍历。
失败立即终止，诊断保留这个顺序。Array 的分步物化顺序与之不同，迁移代码时
应核对诊断和失败行为。需要多处复用结果时，可在分叉处物化并共享 Array，
也可显式组合消费者；分别终结同一 Seq 会重复计算。

Seq/Sink 是普通 struct；codec 按实际字段处理。
只有数据字段的 Array 源可编码往返，含函数回调的 plan 沿用 Function 无 JSON
codec 的失败规则。服务状态可保存 plan，源和捕获按普通对象图保活及快照恢复。
流水线的局部状态、输出缓冲、回调执行均受 Guest 内存和 fuel 限制。

## Tuple 元数据

Tuple 类型、Tuple 数据和类型元数据分别写作：

```telora
let pair: (Int, String) = (1, "one");
let number: Int = pair.0;
type Pair = (Int, String);
let metadata: TypeOf(Pair) = Pair.type;
let metadata_items = (Int.type, String.type);
```

`(A,)` 是单元素类型，`(A)` 是分组；`Tuple([A, B])` 仍可使用，但列表不能由普通函数计算。Tuple
值使用非负整数字面量投影，例如 `pair.0`。投影是可组合的后缀操作：
`value.1.0` 表示 `(value.1).0`，并且可以与字段选择、索引和调用组合。已知的
越界位置属于分析错误。`Fn(A) -> Array(Tuple([B, C]))` 等嵌套形式合法。

Tuple 字面量支持 `...` 展开：

```telora
let pair = (1, "hi");
let values = (...pair, True, 3);
// values: Tuple([Int, String, Bool, Int])
```

每个 spread 操作数须具有静态已知的 Tuple 类型；展开保留各位置的独立类型。
可组合多个 spread，空 Tuple 贡献零个元素。`(...pair)` 和 `(...pair,)` 都构造
展开后的 Tuple，`(pair)` 是普通分组，`(pair,)` 是包含 pair 的单元素 Tuple。
展开只进行一层，普通 tuple-valued 元素保持嵌套。

目标 Tuple 类型按展开后的位置提供上下文，包括 spread 中直接书写的字面量；
展开后的长度和每个元素类型须符合目标契约。操作数按源码顺序各求值一次，
空 spread 也会求值，复制元素保留原始位置和具名身份。Array spread 与 Tuple
spread 分别接受 Array 和 Tuple，不进行动态长度转换。

## 参数化类型族

`A.type` 是描述类型 A 的一等元数据值。`Type` 是任意有效 TypeMetadata 的类型；
`TypeOf(A)` 是描述 `A` 的元数据的精确证据。裸类型不能进入数据实参。需要静态选择
解码目标时使用类型参数，例如 `json::decode@[User](text)`。

`let` / `def` 绑定数据，`type` 绑定类型。元数据可以由普通函数传递、返回和组合，
但不能反向变成静态类型：`let m = Int.type; type Bad = m;` 非法，普通函数返回
`TypeOf(Int)` 也不能用于 annotation。类型名称的大小写不参与判定。

参数化声明定义可复用的静态类型族：

```telora
type Capability(Id, Input, Output) = struct {
    id: Id,
    lower: Fn(Id, Input) -> Option(Output),
};

type TicketCapability = Capability(TicketId, Request, TicketPlan);
```

family 应用通过 `Family(A).type` 获得元数据，不是可接收元数据的普通函数。family 必须接收全部参数，其阶数
为 rank-1，并且不能是 higher-kinded。family 可以引用同一模块中的具体
类型或另一个 family，且不受声明顺序影响：

```telora
type Build(Value) = struct {state: BuildState, value: Option(Value)};
type BuildState = enum {Ready, Pending};
```

名义 Struct/Enum family 可以形成有限的递归类型图：

```telora
type Expr(Leaf) = enum {
    Leaf(Leaf),
    Call(Array(Expr(Leaf))),
};
type Swap(A, B) = struct {next: Swap(B, A)};
```

同一声明与同一组规范实参复用 TypeId，递归使用图回边。参数置换，以及会截断
参数增长的常量替换也可闭合；不只是原参数自递归。持续包裹参数的增长环，例如
`type Grow(A) = struct {next: Grow(Array(A))};` 被拒绝。纯 alias 环没有类型骨架，
也不能闭合。类型展开还受 compiler 配置中的深度与宽度保护，触限不等于无限递归
证明。family 的实参仍是静态类型，不能由普通函数的返回值提供。

## Value、格式与 codec

JSON、YAML 和 TOML 统一归一化为 `std::value::Value`。它是普通的 nominal recursive
enum，表示归一化后的语义数据：

```telora
type Value = enum {
    None, True, False,
    Int(Int), Float(Float), String(String), Bytes(Bytes),
    Array(Array(Value)), Object(Dict(Value)),
    LocalDate(String), LocalTime(String),
    LocalDateTime(String), OffsetDateTime(String),
};
```

`std::value::ScalarValue` 是带 untagged codec 的标量子集，包含 null、Bool、Int、Float 和
String。参数化查询用它表达 bindings，codec 会直接产生对应的 JSON scalar。

`std/json` 负责 JSON 文本，`std/codec` 在 Value 与有类型值之间转换：

```telora
use std::codec as codec;
use std::json as json;
use std::value::{ Value };

type Query = struct {
    subject: String,
    limit: Int,
};

let raw = json::parse("{\"subject\":\"orders\",\"limit\":20}").unwrap!();
let query: Query = codec::decode@[Query](raw).unwrap!();
let encoded: Value = codec::encode(query);
let compact: String = json::stringify(encoded);
let direct: String = json::encode(query);
let pretty: String = encoded |> json::stringify_pretty(2);
```

也可以用 `json::decode@[Query](text)` 直接把 JSON 文本解码成 `Query`，或用
`json::encode(query)` 直接把有类型值编码为紧凑 JSON 文本（跳过中间 `Value` 构造）。
`json::stringify(codec::encode(query))` 在 WasmGC 与 JS 后端也会自动融合直写。
`json::parse` 只解析文本并返回 Value；`codec::decode` 对已经存在的
Value 施加类型契约。`codec::encode` 从实参的静态类型选择 `Encode` 实现并返回 Value；
`yaml::parse` 和 `toml::parse` 同样返回
`Result(Value, codec::BlameError)`。`codec::decode` 和 `json::decode` 返回
`Result(A, codec::BlameError)`；错误为不可观察的 native 对象，保留消息和失败值的来源。
解码试探失败可以作为普通 Result 继续处理。需要产生诊断时使用
`raise!(error)`，数据位置来自保留的失败 Value；缺失字段使用父对象。
解码构造带有 `@check` 的类型时，先校验子值，再校验包含它们的候选值。
校验返回 `Err(error)` 时，解码返回 `Err(error)`。untagged 解码将这种拒绝视为
分支不匹配，要求恰好一个分支成功；校验函数主动 `fail!` 则中止执行。
编码已经校验的值不会重复执行构造校验。
`string::parse@[T](text)` 通过静态 `T: string::FromStr` evidence 将文本解析为 T；
语法解析失败返回 `Err(ParseError)`。String、Int、Float、Option(T) 和带
`@regex::parse_by` 的 struct 具有标准实现，用户也可以显式
`impl string::FromStr for T`。普通 exact/structural impl 优先于 regex property
fallback；缺少实现会在类型求解阶段诊断，不会在运行时根据 TypeId 搜索 parser。
成功解析的候选值及其嵌套字段经过构造校验，校验拒绝产生失败诊断。
使用 `@string::decode_by_parse` 的 codec 文本桥接也执行这些校验，拒绝时返回
`Err(BlameError)`，可以参与 untagged 分支试探。解析字段的来源是输入字符串。
静态数据模块保留每个子节点的位置。字符串解析产生的节点保留输入字符串的来源，
解析错误可附加输入内容中的字节范围；不会把临时字符串内的偏移当作源码位置。

Value 的每个递归 Array/Object 子节点都有同一个 canonical Value TypeId，可以
穷尽 match。不同数据形态由 variant 区分，不代表表达式的静态类型未知。
Value 与业务类型之间的转换由 codec 显式完成，解码时执行目标的构造校验。

parse 和 decode 的错误可以通过 `match` 恢复或选择其他路径。encode 直接返回
`Value`；无法编码的输入或有冲突的编码配置产生诊断。Codec 失败不会发布部分结果。

Struct 和 enum 从封闭类型信息生成 codec。`std/json`
目前保留两个类型级 typed-property decorator：

```telora
@json::rename_all(json::RenameCase::CamelCase)
type Details = struct {
    order_id: String,
    note: Option(String),
};

@json::untagged
type Scalar = enum {
    Text(String),
    Count(Int),
};
```

`rename_all` 接受 `RenameCase` enum，支持 `json::RenameCase::CamelCase`。
`rename_all` 和 `untagged` 产生具名 property，codec 按目标 TypeId 与
property TypeId 查询同一份已初始化数据。字段和 variant property 按 owner TypeId、
canonical member index 和 property TypeId 安全存取。当前 JSON API 在类型层提供
`rename_all` 和 `untagged`；member 表示定制在领域模型或显式 codec 层表达。

### 编译期元编程（`std::meta`）

编译期扩展与类型派生统一通过 Stage 0 `std::meta` 完成：

- `@meta::auto_impl("crate/mod:fn")`：为具名类型展开静态 `trait impl`（例如 `@fmt::Display::by`、`@service::ServiceCollection`、`@service::ServiceSources::source`、`@http::Routes::get/post`）。
- `@meta::auto_inherent("crate/mod:fn")`：复用 `trait` 作为 `@meta::attr` 词表宿主（可单独使用或与 `@meta::auto_impl` 共存），在 Pre-Seal 阶段按类型字段/注解动态生成目标类型自身的固有 `impl`（支持 `Self`、约束头 `impl(A: Bound)` 与方法级泛型 `for(...)`，严格遵守 RFC 0327 一致性与零劫持规则）：

```telora
@meta::auto_inherent("entity_meta/lib:expand")
trait Entity {
    @meta::attr(Field) decl id;
    @meta::attr(Type) decl label: Fn(String);
};
```
- `@meta::type_fn("crate/mod:fn"[, vocab])`：在编译期接收 `TypeData` 与常量值并返回结果类型（可包含内核匿名 `Record`）。
- `@meta::staged_fn("crate/mod:fn", runtime_fn[, vocab])`：在编译期计算结果类型并冻结 `plan: Value`，运行期调用 `runtime_fn`（支持本地函数与预构建 `sdk.wasm` 的外部 `sdk_staged_call`）。
- `@meta::abi_export`：显式标记需跨预构建 `sdk.wasm` RPC 边界导出的顶层 `pub def` 或公开非泛型名义类型的固有 `impl` 成员 `pub def`。参数与返回值需满足可 `codec` 序列化（允许标量、`Bytes`、`Unit`/`Tuple`、`Array`、`Option`、`Result`、`Dict(V)`、`Value` 与递归名义类型，拒绝 `Fn`、类型元数据、`Never` 与非 `String` 键 `Map`）。公开的 `@meta::auto_inherent` / `@meta::auto_impl` trait 宿主也会随 `telora build --sdk` 一并导出并将插件打包到 `telora.sdk.stage0`，供下游脚本与 `telora compile-js` 直接使用：

```telora
@meta::abi_export
pub def add_fee: Fn(Int) -> Int = fn(amount) { amount + 15 };

impl Order {
    @meta::abi_export
    pub def is_large: Fn(Self) -> Bool = fn(o) { o.amount >= 100 };
};
```
- `@meta::indexed`：允许为名义类型附加零运行期开销的规范化数据索引。

Stage 0 只处理 `std::meta` 定义的平凡数据，不持有 Stage 1 运行时值；具体协议见 `RFC 0325`、`RFC 0326`、`RFC 0328` 和 `RFC 0329`。

`std::meta` 与 `quote!` 支持直接构造 `MetaModule`（包括匿名记录类型与动态拼接）：
- `meta::TypeRef::Record(Array((String, TypeRef)))`：直接 lowering 为内核匿名结构化 `Record` 类型（字段自动按字典序规范化，支持 `DictLit`、`FieldAccess` 与 `.ty!()`）。
- `meta::Expr::TypeAscription((Expr, TypeRef))` 与 `meta::Expr::Try(Expr)`：分别对应 `.ty!(T)` / `ty!(e, T)` 与 `?` 传播表达式。
- `meta::loc(source, start, end)`、`meta::spanned(loc, expr)`、`meta::with_span(source, start, end, expr)`：为 lowering 节点附加 DSL 源位置，用于诊断精确溯源。
- `quote!` 模板支持动态绑定名/参数/字段拼接：`let $(name) = $(val);`、`fn($(p), $(...ps)) { ... }`、`{ $(k): $(v), $(...fields) }`、`$(base) <~ { $(...updates) }`、`$(res)?`、`ty!($(e), $(t))` / `$(e).ty!(T)`；`{ $(body) }` 仍解析为 `Block`。

JSON/TOML/YAML 文件可以由 `data` 声明挂载。静态阶段只建立 `Value` 接口；类型闭合后、
初始化前才读取并解析内容。它们不授予程序文件 IO 能力：

```telora
data request = import(json) "./request.json";
data policy = import(yaml) "./policy.yaml";
data config = import(toml) "./config.toml";
```

JSON/TOML 拒绝越界 Int 和非有限 Float。YAML 只接受 String mapping key，拒绝
custom tag、anchor、alias 和 merge；`!!binary`
经过 canonical base64 校验后成为 `Value::Bytes(...)`。格式归一化保留 array index/object
key 的来源路径，内部 Value wrapper 不增加路径层级。
不要为了打印中间值而手写 `*_desc` 函数：公开结果需要稳定 JSON 形状时使用
codec，需要临时观察任意局部值时使用 `dbg!`：

```telora
let plan = dbg!(make_plan(model, request));
let checked = plan.dbg!("before lowering");
```

`dbg!` 返回原值并保留其精确类型，因此可以直接插入表达式或管道。后置写法是通用
contextual intrinsic 糖：`value.dbg!("message")` 等价于
`dbg!(value, "message")`。message 必须是 String literal。

`telora run` 把观察写到 stderr，每行是一个 JSON object：

```json
{"name":"plan","repr":"{...}","module":"@src/query","line":42,"message":"before lowering"}
```

`name` 是被观察表达式的源码文本，`repr` 是有界、确定且能处理 cycle 的临时表示。
它不是 JSON 编码契约。稳定结构化边界使用 codec，长期面向人的领域摘要应显式建模。
`dbg!` 不捕获其他局部变量，也不应观察敏感值或作为生产日志接口。

## 当前实现限制与缓解方法

本节描述当前实现中已经由源码和测试确认的边界。遇到这些边界时，应使用给出的
有类型写法，并通过类型参数保留输入输出之间的关系。

### 多元素能力目录的类型推断

显式 `Array(ConcreteFamily)` 契约会向每个元素下传完整的 expected item type。多个
能力记录字面量中的 variant 构造、不同闭包和空集合
因此可以直接按同一个 concrete family 检查：

```telora
type EventId = enum {Created, Updated};
type Event = struct {id: Int};
type Decision = enum {Accept, Reject};
type HandlerDefinition(Id, Input, Output) = struct {
    id: Id,
    handle: Fn(Input) -> Output,
};
type Handler = HandlerDefinition(EventId, Event, Decision);

let handlers: Array(Handler) = [
    {
        id: EventId::Created,
        handle: fn(event) { if event.id > 0 { Decision::Accept } else { Decision::Reject } },
    },
    {
        id: EventId::Updated,
        handle: fn(event) { if event.id == 0 { Decision::Reject } else { Decision::Accept } },
    },
];
```

元素顺序不影响检查结果；真正不兼容的字段会在对应元素处报告类型冲突。同样的原则
适用于其他高阶 family 的记录字面量。只有缺少共同的 Array expected
type，或记录需要先在数组之外分别构造时，才给完整记录或具名构建函数添加 concrete
family 契约。共同类型错误应首先检查是否缺少这个公共期望类型。

### 具名 enum 构造与类型推断

构造器名称确定 enum 类型族；类型上下文补全泛型参数和 payload 中的记录、闭包、
空集合等信息。完整契约会下传到 Array 元素、record 字段、函数参数和返回值、
`if`/`match` 分支以及带函数类型标注的 closure：

```telora
def make_expr: Fn() -> Expr = fn() { Expr::Column({alias: "orders", column: "id"}) };

def plan: Plan = do {
    let expr = if use_all { Expr::All } else { Expr::Column({alias: "orders", column: "id"}) };
    let operators = [Operator::Filter(expr), Operator::Project([expr])];
    {expr, operators}
};
```

prelude 提供 `Bool::{True, False}`、`Option::{Some, None}` 和 `Result::{Ok, Err}`。
同一类型族的分支和集合元素合并泛型参数证据，因此
`match Some("hi") { Some(x) => Ok(x), None => Err(2) }` 得到
`Result(String, Int)`，交换分支顺序结果相同。`None` 等没有提供全部参数证据的值
可使用类型注解、`.ty!(Ty)` 或 `@[Ty]` 补全参数。未知成员、不同类型族和不兼容
payload 都会产生类型错误。

### enum payload 不能是匿名 Struct 类型

Enum variant payload 是静态类型表达式。`struct { ... }` 只允许作为直接
`type` 初始化器，因此匿名 Struct 不能嵌入 payload；应先声明具名 Struct：

```telora
// 不支持：struct 初始化器不能嵌入 enum payload
// type Expr = enum {Column(struct {alias: String, column: String})};

type ColumnRef = struct {alias: String, column: String};
type Expr = enum {Column(ColumnRef)};

// 记录字面量按 ColumnRef 构造，不产生匿名类型
let expr: Expr = Expr::Column({alias: "o", column: "id"});
```

### Family 与递归具体类型

递归 enum/struct 在函数契约、参数化 family 契约和模块接口中保持精确类型。
Family 可以引用已经封闭的非参数化递归具体类型：

```telora
type Expr = enum {Literal(Value), Call(CallExpr)};
type CallExpr = struct {name: String, args: Array(Expr)};

type Dialect(Context) = struct {
    render: Fn(Context, Expr) -> String,
};
```

递归类型可以经 namespace、选择性或 alias `use` 进入其他模块的契约。
同一声明保持同一身份。类型族能否闭合取决于参数流是否形成有限图，并非一律
禁止互递归或参数置换；具体规则和增长保护见前面的参数化类型族一节。

### 复杂 family 值的 codec witness

`codec::encode(value)` 从输入的静态类型选择 `Encode` 实现并直接返回 `Value`，失败产生
诊断。codec 从输入
在 MIR 中确定的具体类型读取编码布局。对于参数很多的 concrete family，
规范做法仍是在定义模块中建立一次 concrete type alias，并导出 alias 或有类型的
边界函数：

```telora
use std::codec as codec;
use std::value::{ Value };

type Snapshot = PipelineSnapshot(Stage, Input, Expr, Plan, Output);

def encode_snapshot: Fn(Snapshot) -> Value = fn(value) {
    codec::encode(value)
};

pub use self::{ Snapshot, encode_snapshot };
```

下游调用 `encode_snapshot(value)`，不重建完整 TypeMetadata。该方式同样覆盖跨模块
调用和包含封闭递归类型参数的 family。Alias 和函数契约由静态检查，witness 来自明确的类型元数据。

### Bytes 没有默认 JSON 表示

公共 Value 可以显式携带 `Value::Bytes(bytes)`，YAML `!!binary` 也映射到该 variant；但
JSON 没有原生 Bytes 类别，`json::stringify` 不为 Bytes 选择隐式文本编码。
包含裸 `Bytes` 的类型不能直接作为 JSON 文本边界。设计需要稳定 JSON
表示的数据模型时，应显式选择 Bytes 的文本编码，或从输出类型中排除 Bytes：

```telora
type Val = enum {
    String(String),
    Int(Int),
    Float(Float),
    Bool(Bool),
};
```

若应用要求本身必须携带二进制数据，把它记录为当前模型无法覆盖的边界，不自行
选择 Base64、tagged object 或其他协议。不要用 String 假装 Bytes，也不要通过手写 JSON 绕过该限制。Array 元素、enum payload 和根 Bytes 同样没有
隐式表示。

### 泛型函数和外围类型参数

多态函数不能作为“尚未实例化的普通值”依赖后续任意使用来决定全部类型参数。
优先在调用点推断，必要时用 `@[...]` 显式应用，或给具名辅助函数声明完整契约。
定义契约中 `for(...)` 引入的类型参数在对应实现体的类型位置内可见，包括局部
`let` 标注、嵌套类型应用和内层闭包注解；它们不会泄漏到相邻定义或模块结果。

```telora
def collect: for(N) Fn(Array(Item(N))) -> Array(Item(N)) = fn(items) {
    let result: Array(Item(N)) = items;
    result
};
```

## String 与诊断

只需要判断整个 String 是否满足词法规则时，使用 `std/regex` 做整串匹配，不要先把
String 拆成字符数组。应在模块级编译一次规则并复用，例如 SQL identifier：

```telora
use std::regex as regex;

def sql_identifier: regex::Regex = regex::compile(r"^[A-Za-z_][A-Za-z0-9_]*$");
def is_sql_identifier: Fn(String) -> Bool = fn(text) {
    regex::is_match(sql_identifier, text)
};
```

不要用 `string::split(text, "")` 模拟字符遍历；它会物化中间数组，并包含首尾空串。

普通字符串不进行插值。插值使用反引号：

```telora
let message = `missing capability \{name}`;
let progress = `ratio=\{3.0}, offset=\{-0.0}`; // "ratio=3, offset=-0"
```

普通字符串支持 `\0`、`\n`、`\r`、`\t`、`\"`、`\\`、两位 ASCII `\xNN`、
Unicode scalar `\u{...}`；反斜杠后的连续 Unicode 空白被忽略，包括空格、Tab 和换行。反引号字符串使用 `` \` ``
代替 `\"`，并额外用 `\{...}` 表达插值。raw String 不处理 escape 或插值；正则、
SQL 模板等包含大量反斜杠的文本优先使用 raw String，并按需增加 `#` delimiter。

每个插值表达式都必须实现 `std/fmt::Display`；String、Int、Float 的实现
由标准能力提供。编译器静态选择 implementation，并把插值降低为对应方法调用。插值处需要已确定的类型及其 Display 实现。Bool 和其他
具名 enum 不会因运行时使用 Atom 表示而自动获得 `Display`。Float 使用有限
binary64 的稳定文本表示：最短、可往返、不受
locale 影响；`3.0` 显示为 `3`，`-0.0` 显示为 `-0`，原始小数或指数拼写不会保留。

没有 `Display` implementation 的 Enum、Struct、Array、Dict、Tuple 或用户值
不能插值。enum 值可以先通过 `match` 得到明确文本；Array/Dict
也可以显式 `array::map` 后使用 `string::join`。不要为了展示而把 Query binding 插入
SQL；仍应保持 `{ sql, bindings }` 的参数绑定边界。

`std/fmt` 是独立的显式 TypeMetadata-driven 能力：

```telora
use std::fmt as fmt;

@fmt::Display::by("{host}:{port}")
type Endpoint = struct { host: String, port: Int };

def endpoint_text: Fn(Endpoint) -> String = fn(endpoint) {
    `endpoint=\{endpoint}`
};
```

`display_by` 是受控模板 eDSL：它发布 `DisplayBy` typed property，标准 blanket impl
据此为 `Endpoint` 提供 `Display` evidence。模块加载时会准备一个捕获固定字段 index 与
Display closure 的普通函数；插值路径只投影固定字段并调用这些 closure。
模板字段支持 String、Int、Float 和嵌套 `DisplayBy` struct；模板解释器不会动态选择
字段类型的其他显式 `Display` impl。
`Display::fmt(value, f) -> Fmt` 接收不可变累加器并返回新值；显式物化写作
`fmt::render(fmt::Display::fmt(endpoint, fmt::empty()))`，便利入口是 `fmt::to_string(endpoint)`。
`fmt::write_str/write_int/write_float(f, value)`、`fmt::write_fmt(f, fragment)` 都保留旧值，
可以安全地复用前缀和分叉。`fmt::encode_json_string(f, value)` 追加完整 JSON 字符串
字面量（含双引号和转义）；`fmt::encode_json_float` 拒绝 NaN 和无穷，普通 `write_float`
遵循 Float 展示规则。连续追加不增加递归深度，嵌套 Fmt 仍受深度限制。
`fmt::display(Type, value)` 是从空累加器开始的 property 便利入口。`fmt::concat(strings, items)` 要求
`strings.len == items.len + 1`，并以延迟 fragment 组合常量文本与展示值。插值在
整个结果的末端物化。Fmt 及其输出保存在 Guest 内，计算受 Wasm fuel、内存和
格式渲染深度检查约束；不存在 Host payload 的逐对象预扣计费承诺。
Display 实现由 MIR 静态选择，模板不会转换成 Telora 源码。

`blame!(message, subjects...)` 构造 `std::blame::BlameError`，保存 String 消息及任意
类型原值的来源，不产生诊断。BlameError 是不透明 native 类型，可以保存和跨模块
传递，其消息和来源不能作为字段读取。`raise!(error)` 发出失败并返回 Never；
`warn!(error)` 发出 warning、继续执行并返回 `None`，所属 `Option(T)` 的 T 由上下文
确定。两者接受 String 或 BlameError，在实际宏调用处补上 rule 位置；String 只提供
消息，不将其来源作为数据引用，BlameError 保留创建错误时选择的原值来源。
`fail!(message, subjects...)` 等价于构造 BlameError 后立即 raise。

```telora
let error = blame!("invalid value", candidate);
let observed: Option(Int) = warn!(error);
raise!(error)
```

`dbg!` 的 `repr` 是运行时专用、有界且 cycle-safe 的观察文本，不进入 Telora String；
codec/JSON 是数据交换协议，也不是展示 API。Float 的 debug repr 会保留 `3.0` 和
`-0.0`，有意不同于插值及 `fmt::render` 的 `3` 和 `-0`。

```telora
def check_capability: Fn(Subject) -> Result(Capability, String) = fn(subject) {
    match find_capability(subject) {
        Some(capability) => Ok(capability),
        None => Err("missing capability"),
    }
};

let optional = check_capability(authored_subject).ok_or_warn!();
let required = check_capability(authored_subject).unwrap!();
let optional_existing = existing_result.ok_or_warn!();
let required_existing = existing_result.unwrap!();
fail!("missing capability", authored_subject)
```

Contextual intrinsic 支持 `receiver.ident!(arguments...)` 后置糖，严格等价于把 receiver
放到前置调用的第一个参数。它不是 method lookup，也不允许调用未由语言定义的
intrinsic。

普通调用返回 Result，由调用者选择显式匹配、传播或解包：

```text
result.unwrap!()     : R
result.ok_or_warn!() : Option(R)
```

- `unwrap!` 在 Ok 时返回原 payload，在 Err 时调用 `raise!(error)`。
- `ok_or_warn!` 在 Ok 时返回 Some(payload)，在 Err 时调用 `warn!(error)`，得到 None。
- 两者支持 Result(R, String) 和 Result(R, BlameError)。String 只提供消息，不附加
  数据引用；BlameError 保留显式 subjects。需要其他领域错误时先显式转换。
- 每个表达式只求值一次，rule 位于用户的宏调用处，包括嵌套或导入的函数体内。
  函数参数和 Result 容器不自动成为数据引用。
- `?` 只传播失败分支，不产生诊断或转换容器。
- `fail!(message, subjects...)` 等价于在原调用点执行
  `raise!(blame!(message, subjects...))`。
- `panic!(message)` 只用于实现错误或不变量破坏。

普通模块可以用 `std::diagnostics::with_diagnostics` 为一次函数调用建立可恢复的
诊断作用域：

```telora
use std::diagnostics as diagnostics;

let result = diagnostics::with_diagnostics(validate)(input);
// Ok((value, reports)) 包含成功值和 Warning；Err(reports) 包含普通失败及此前的 Warning。
```

捕获到的报告从外层诊断作用域移出，不会被服务入口重复报告；调用方应显式保留或
呈现它们。嵌套调用可各自捕获并继续执行。fuel、内存、调用深度等终止性失败不可
捕获，仍结束当前请求；诊断捕获也不回滚已经发生的其他效果。

仅需报告警告时可以直接使用返回 Option 的表达式：

```telora
let ignored: Option(Subject) = warn!(blame!("missing capability", subject));
```

### 面向契约的失败模式

函数的公共契约承诺返回 `T` 时，普通写法是直接返回 `T`；当当前输入无法产生一个
合法的 `T` 时，使用 `fail!(message, subjects...)`：

```telora
def make_plan: Fn(Model, Request) -> Plan = fn(model, request) {
    let checked = check_request(model, request);
    if checked.valid {
        assemble_plan(model, checked)
    } else {
        fail!("request cannot produce a complete plan", request, checked)
    }
};
```

普通函数表达成功结果、值依赖和失败来源；需要恢复时显式使用 Option、Result
或领域 enum。报告失败后，当前函数和依赖它的计算停止，不把失败伪装成普通值。

best-effort 仅用于 check 的多个初始化根之间。单个根内部，let initializer、
函数或 callback 失败即退出；共享失败依赖只保留原始根因，独立导出可继续尝试。
内部需求表可同时保留 Ready 与 Failed 条目，但 Failed 不是语言值，不能写入
容器或被源码模式匹配。存在错误就不对外发布本次初始化结果。静态 Unknown、
Conflicted 是 MIR 的分析结论，与运行时需求表的 Failed 不同。

`Fn(Input) -> Output` 可以通过 `fail!` 报告无法产生结果的原因，诊断记录和发布
状态由运行时管理。Telora 调用者需要恢复、分支或组合失败时，使用 `Option`、
`Result` 或领域 enum 建模。`panic!` 表示实现错误或不变量破坏。

## 模块

```telora
pub mod local;
use std::array as array;
use crate::local::{ compile as compile_local };
use plan-lib::types as types;

def defaults: Defaults = do {
    let base = load_defaults();
    normalize(base)
};
pub def compile: Fn(Input) -> Output = fn(input) { compile_local(input) };
pub use self::{Entity, Requirement};
```

每个 crate 从 `src/lib.telora` 开始；`mod` / `data` 建立模块图边，`use` 只绑定已挂载
身份，`pub` 定义公开接口。模块顶层是声明空间；普通模块值使用 `def`。`let` 只用于
函数或 `do` 等普通 block 中的顺序计算和局部 shadow。顶层 `let`、裸表达式和 final
expression 都不合法。声明默认私有，库必须用 `pub` 或 `pub use` 公开承诺的接口。

默认 prelude 提供 `PropertyAttr`、`True`、`False`、`Some`、`None`、`Ok` 和 `Err`。
它是可遮蔽的 fallback；本模块声明和显式 `use` 优先，其他名字由
prelude 提供 fallback。这些名字不是保留字，本地 binding 可以正常使用同名；
仍需访问内建项时使用显式别名，例如
`use std::prelude::{ PropertyAttr as BuiltinPropertyAttr };`。

`src/` 下的模块从 `lib.telora` 沿 `mod` 按需发现；`tests/` 下的入口由 Host 以
`@test/...` 选择，`telora test NAME` 是对应的测试命令。测试支持子目录，选中入口时
Host 建立 `tests/` 的临时访问边界，只解析和求值可达模块。测试可通过 `@test/...`
或测试内相对身份互相引用，并通过 crate 的公开树访问源码；源码不能反向依赖测试，
模块 cycle 仍被拒绝。`test` 初始化完成后执行入口直接公开的 `std::test::Test`。
`should_ok`、`should_fail`、`should_fail_with` 保存 thunk，`with_fixtures` 保存
数据源和返回 Test 的 factory；构造时不执行，不读取 fixture。普通导出函数仍是
helper。测试组织与断言见 [测试最佳实践](TESTING.md)，完整命令规则见
[CLI 指南](TELORA-CLI.md)。
模块既可以使用显式源码根路径，也可以使用相对路径：

```telora
// src/lib.telora
pub mod compiler;
use crate::compiler::{ compile };
```

稳定逻辑模块 ID 与 crate 布局一一对应：

```text
@src/lib         -> <crate>/src/lib.telora
my-crate/model   -> <crate>/src/model.telora
@test/compiler   -> <crate>/tests/compiler.telora
plan-lib/types     -> <plan-lib>/src/types.telora
```

模块公开带 `@service::ServiceCollection` 的 MainService struct，其字段类型实现
`std::transform_service::TransformService` 的 init 与 transform。MIR 封闭所有方法实例；
Host 准备声明的来源并初始化各字段服务，run 处理一个带 method/input 的 stdin JSON，
`run --serve URI` 通过 JSONL 或 HTTP 处理请求。每次调用从同一初始化状态开始，服务间隙 reset；fuel/memory 配额只
约束单次调用。来源与诊断细节见 [执行模式](EXEC-MODE.md)。

`check` 不调用 init/transform，不读取服务来源；行为验证使用 `run` 或 `run --serve URI`。

源码模块只能沿 `mod` 挂载，静态 `crate` / `self` / `super` 路径只在该树内导航；
测试根不能越出 crate，源码不能反向访问测试。`plan-lib::types` 等 package 路径只能
选择当前 crate manifest 声明的直接依赖；`std::...` 选择 Telora 内置模块。CLI 在模块图
发现前依据 config 与 lock 准备完整的 crate-name 到物理 root 映射；resolver 随后从
每个 crate 的 `lib.telora` 按需发现。依赖只公开其根模块通过 `pub mod` / `pub use`
形成的接口。

## 递归与有界工作

Telora 支持带显式契约的递归函数。调用和 back-edge 消耗 fuel；分配也受配额
限制。算法必须暴露其契约要求的任何语义深度界限，而不能依赖运行时 fuel
最终耗尽来终止。

## 编程建议

- 通过 selector 和回调保留精确的泛型类型。
- 嵌套回调约束不足时，优先使用带显式契约的小型具名辅助函数。
- 应用事实和物理映射留在可复用方法库之外。
- 用泛型参数和明确的输入输出契约表达类型关系。
- 优先让类型表达静态约束；动态失败使用 `fail!` 并携带原始证据。
- 纯导出使用 `eval` 验收，应用 service 使用严格 `run` 验收；失败排查时
  使用 `check` 收集初始化诊断。


## 构建期间计算

实验接口 `std::build::stage` 将构建期计算和运行期程序的装配显式分开：

```telora
use std::build as build;
use std::value::{Value};

pub def answer: Fn(Int) -> Int = build::stage(
    fn() { {runtime: 7, information: {"example": Value::Int(42)}} },
    fn(offset) { fn(input) { input + offset } }
);
```

两段函数都在构建期间执行，返回的查询函数才是运行期入口。`runtime` 可包含类型、
闭包和对象关系；`information` 必须能编码为 JSON，供外部工具从 Wasm 字节直接读取。
普通运行环境不允许执行 `stage`。当前 WasmGC 构建中 `--staged` 与 `--snapshot` 暂缓支持；预构建 SDK 制品请使用 `telora build --sdk <module> -o sdk.wasm`。

### 惰性共享 pipeline

```telora
use std::pipeline as p;
let c = p::merge(p::from_array([1, 2, 1]), p::from_array([3]))
    |> p::distinct_by(fn(n) { `key\{n}` });
let values = c |> p::map(fn(n) { n * 2 }) |> p::collect();
let text = c |> p::map(fn(n) { `value\{n}` }) |> p::collect_string();
let result = p::run(p::both(values, text));
```

绑定和操作符只建立计划，run 才执行。同一次 run 共享同一节点 c 的计算；both
组合终端输出，可嵌套。独立 run 默认重算；`let cached = c |> p::cache();` 显式
跨 run 保留成功结果。缓存没有读取状态、计数、清理或修改接口，失败不缓存。
collect_dict(key, value) 对重复 key 保留最后值；distinct_by(key) 保留首项和顺序。
公开结果均不可变；MapMut 是编译器/RT 的内部机制，不是语言类型。内部 ArrayMut／StringMut 布局不可导入。
当前原型完整物化各节点，尚不进行流式融合，最近结果随节点存活，需评估内存成本。


### 列式 Map 与持久化映射

`Map(K,V)` 是不可变有序映射，`Dict(V)` 是 `Map(String,V)` 的透明别名。keys 和 values 是按 key 排序的两列；查询使用二分查找。普通不可变更新复制结果，历史值保持不变。

```telora
use std::map as map;
let a: Map(Int,String) = map::from_pairs([(3,"three"),(1,"one")]);
let b = map::insert(a,3,"THREE");
let value = b[3];
let ordered = map::pairs(b); // [(1,"one"),(3,"THREE")]
let same = Dict(Int).type == Map(String,Int).type; // True
```

`empty`、`from_pairs`、`get`、`contains_key`、`insert`、`remove`、`merge`、`length`、`is_empty`、`keys`、`values`、`pairs`、`fold`、`map_values`、`filter` 由 `std::map` 提供。from_pairs 重复 key 保留首 key 代表、最后 value；merge 采用右侧 value。`std::dict::from_pairs` 保留重复 key 报错约定。

默认全序支持 Int、String、Bytes、Bool、Type/TypeOf，以及由这些类型组成的有限 tuple、struct 和 newtype。产品类型按字段声明顺序比较。Float、函数、递归 key 等没有隐式默认排序。Type 的排序编号仅在同一个封闭编译中稳定。

String key 的字面量、字段访问、JSON object codec 与 Dict API 共用同一存储；非 String key 在外部通过 `map::pairs` 和 `map::from_pairs` 显式转换，直接 JSON codec 和 host typed input 会给出明确错误。Host 输出将非 String Map 表达为有序 pairs。反射对 String 特化使用 Dict(value)，其余使用 Map(key,value)。

`pipeline::collect_map(key,value)` 在一次 pipeline 执行中使用私有 MapMut 批量构造。内部 keys/values 分列追加，有序 u32 index 使用二分查找与插入；finish 一次整理成不可变两列。不暴露可变对象或操作符。
