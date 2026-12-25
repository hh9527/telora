
本文描述当前源码的编译器、运行时、模块系统与 Host。语言可观察语义以
[LANGUAGE.md](LANGUAGE.md) 为准，术语以 [CONCEPT.md](CONCEPT.md) 为准。
Rust 类型名、文件名和内存布局是实现事实，不构成公开 ABI 承诺。

整图 MIR 流水线延续 RFC 0280；RFC 0324 将主执行后端迁移至 WasmGC + Wasmtime
（Cranelift JIT + `Collector::Copying`）；RFC 0325/0326 引入两阶段 `@meta::type_fn` /
`@meta::staged_fn` 与预构建 SDK 制品。历史迁移过程保留在 RFC 中；本文描述当前实现路径。

## 1. 总体管线

所有编译入口共用同一个 session MIR：

```text
workspace/package 清单 + 所选根模块
  -> module-resolve：模块图、可达 CST（纯 Rust telora-cst）、扁平 HIR
  -> symbol-resolve：符号与引用槽闭合
  -> type-resolve：全图类型槽、泛型实例、静态证据与 Stage 0（@meta::auto_impl / auto_inherent / type_fn / staged_fn）闭合
  -> SealedMir / SealedExecutable：类型镜像与所选执行闭包
  -> WasmGC codegen（telora-wasm-gc）或 JS codegen（telora-js）
  -> Wasmtime Session（Cranelift JIT + Collector::Copying）：加载模块、注入数据
  -> 求值初始化根
  -> eval 调用、Test 或单次 MainService transform 调度
```

前三个 Pass 不持有 VM 或运行时 heap，不执行 Stage 1 Telora 代码（仅在显式 `@meta` 边界通过 Stage 0 插件执行纯数据计算）。Query/LSP 可以读取未成功
seal 的 MIR；执行入口必须通过 seal。后续阶段直接使用静态结果，不重新 resolve 名称、
推断类型或通过求值补全类型骨架。

主要源码入口如下，core 路径相对于 `crates/telora-core/src/`：

| 层次 | 当前实现 |
| --- | --- |
| 纯 Rust 语法 parser 与 CST | `crates/telora-cst/src/`、`syntax/telora/{cst,ast,token}.rs` |
| 共享数据 parser、source 与 document | `crates/telora-data/src/` |
| session 图与 HIR lowering | `mir.rs`、`hir_lower/`、`module_resolve.rs` |
| 符号、类型求解 | `symbol_resolve.rs`、`type_resolve.rs` 及其子目录 |
| 封闭与只读查询 | `mir/seal.rs`、`mir_query.rs` |
| 静态执行闭包与类型镜像 | `mir/executable.rs`、`type_image.rs` |
| WasmGC 代码生成与类型表 | `crates/telora-wasm-gc/src/{codegen,plan,types,emit,emit_expr,emit_pat,emit_ops,emit_opt,emit_collections,emit_codec,emit_codec_decode,emit_natives,emit_natives_coll,emit_unboxed,emit_regex_dfa,emit_json_parse,emit_json_decode,emit_staged,emit_seq}.rs` |
| WasmGC JSON 编码子模块 | `crates/telora-wasm-gc/src/emit_json_encode/{mod,buffer,direct,sink}.rs` |
| WasmGC Host ABI、运行时与会话 | `crates/telora-wasm-gc/src/{host,host_abi,host_json,host_json_fast,host_encode,output,session,transform,testing,artifact}.rs` |
| Stage 0 / SDK 制品与内存宿主 | `crates/telora-wasm-gc/src/{auto_impl,type_fn,sdk,sdk_build,sdk_host}.rs` |
| 共享 Host 抽象与 Wasm 辅助 | `crates/telora-host-core/src/`、`crates/telora-host-wasm/src/` |
| JS (ES Module) 后端 | `crates/telora-js/src/` |
| 独立 runner 与传输层 | `crates/telora-run/src/` |
| package 与 Host 契约 | `package.rs`、`runtime_host.rs` |
| CLI 静态输入与编辑器快照 | `crates/telora/src/static_input.rs`、`crates/telora/src/mir_workspace.rs` |
| CLI 命令消费者 | `crates/telora/src/{static_cli,eval_cli,test_cli,build_cli,js_cli,service_host_cli,fmt_cli,main}.rs` |

codegen 消费 SealedExecutable，直接生成 WasmGC 字节码，无预链接 Guest RT 模板（原 1.42 MiB `telora-rt.wasm` 与线性内存分配器已移除）。
主执行后端为 WasmGC + Wasmtime（Cranelift JIT + `Collector::Copying`）；`telora build` 输出 `telora.gc.*` 制品，`telora build --sdk` 输出自包含 SDK 制品，`telora-run` 独立执行制品。`--snapshot`、`--staged`、`--serve` 和 `--located-input` 在当前 WasmGC 运行时暂缓支持。

## 2. Frontend 与静态诊断

`.telora` 编译器与格式化器已切换至纯 Rust 的 `crates/telora-cst/`（完整对齐 Tree-sitter 语法语义，零 C/Tree-sitter 构建依赖），`syntax/telora/{cst,ast,token}.rs` 负责复用平坦 CST 与借用语法视图。`tree-sitter-telora/` 仅保留供编辑器语法高亮/外部工具使用。在 RFC 0327 中，CST 与 `tree-sitter-telora` 同步支持统一 `trait` / `impl` 块语法（`decl`/`def`/`native` + `;`）、`MethodCallSuffix`（`a.f(...)` / `a.f@[T](...)`）与 `AssociatedPathExpr`（`Type(Args)::f(...)` / `Type::f@[T](...)`）。

JSON 使用 `telora-data/src/json/` 中的 Logos 局部词法识别与显式状态栈，分为
parse-0 / parse-1：前者建立只有原文范围的扁平结构并检查资源配额，后者验证数字、
解码转义并按实际文本排序、检查重复 key。两个阶段复用等宽节点数组，不构造 CST
或递归 Owned AST。普通文本仍指向原文，所有需要解码的文本共用一个缓冲区；
节点以 Source / Decoded Span 区分两者，不持有 String 或 Arc。
YAML 使用 `telora-data/src/yaml/` 中的 Logos 局部词法识别、行索引、block 任务栈与 flow
容器栈；同样分为 parse-0 / parse-1，不构造 CST，不支持 anchor、alias 和 merge。
parse-0 只保留源码 span、扁平节点及块字符串的折叠/chomping 片段描述，并检查最终载荷配额；
不生成解码字符串或 Bytes。parse-1 转换数字、解码文本/base64，并按实际 key 内容排序、
累积重复 key 和数值错误；两个阶段复用等宽节点数组。普通文本及无转义的引号字符串
直接引用源码，转换文本共用一个 String，二进制共用一个 Vec<u8>，节点只保存范围。
行索引识别 LF/CRLF/CR；mapping、注释、flow 边界与字符串扫描共用外置引号状态。
TOML 使用 `telora-data/src/toml/` 中的 Logos 局部词法识别与显式任务栈，也采用两阶段。
parse-0 保留 `Table { header, items }` 语法段：表头是名称 span 列表，数组表有独立标记，
顶层赋值属于隐式段；dotted key 保留路径，不在此阶段合并表或判定重定义。四种字符串
模式外置，字符串、数字与日期时间仅保存原文范围，计量载荷但不分配解码文本。
parse-1 将转换文本写入同一缓冲区，冻结文本后以借用的键建立身份并组装数据树；
处理 dotted key、隐式/显式表、inline table 封闭与数组表，累积重复定义和标量诊断。
源码大小、语法嵌套、原始值数量和字面量长度在 parse-0 限制；最终节点数、深度、
容器大小及 key/value 累计载荷在 parse-1 构建时检查，任一资源超限立即停止。
成功的数据树以迭代方式计算后序编号并原地置换、重连边，不复制文本或递归遍历。
数据解析不再依赖 Lelwel 或 parser 生成器。
生成的状态机不受手写源文件大小限制，手写逻辑和测试使用正常子模块划分。

源码 parser 保留 lossless CST、恢复后的语法和诊断。module Pass 将可达源码挂入 MIR，
记录源码有效性，并分配扁平 HIR 节点及相应 resolve/type 槽。源码不完整也能产生可查询图，
但不能因此获得执行资格。

解析支持合作式取消：源码分块读取、token/CST 遍历和结构诊断
均检查取消。取消后不发布部分 CST/MIR，也不回退旧解析器。编辑器的 QueryContext
将取消及版本过期传入模块构图；单次节点操作和后续静态 Pass 仍有各自的检查粒度，
这一机制不等同于资源总量配额或抢占式调度。

CST 是语法数据的唯一所有者；`syntax/telora/ast.rs` 提供借用视图，不构造完整 Owned AST。
`hir_lower` 用显式任务栈读取这些视图，直接向 HIR arena 写入节点和 Id 边。
源码节点记录 `HirOrigin::Source`，脱糖节点记录 `HirOrigin::Desugared`，两者都引用所属模块
CST 中的节点；这不是一对一映射，同一处语法可以产生多个语义节点。
字符串等字面量在 lowering 时解码，后续阶段消费语义载荷，不重新解析源码。

语法恢复由 parser 决定，CST 保存恢复结果，借用视图允许必要子节点缺失。
HIR 保留仍有意义的操作和绑定，以 `Missing` 表示没有语法证据的必要位置；
缺失子节点不会把父节点变成错误节点。lowering 不重新扫描错误子树，也不按诊断文本
拼接或替换 parser 的结论。后续静态 Pass 可以继续求解已有信息，但含 `Missing` 的图不能 seal。

模块状态包括 `Unloaded`、`Source`、`Data` 和 `Unavailable`。符号求解结果包括
`Bound`、`Unresolved` 和 `Conflicted`；冲突区分重复定义、多个 `use` 候选等。
`ResolveState::Member` 表示已交给类型阶段的成员约束，不是遗留的词法名称查找。

类型求解中的槽状态为：

```text
Unknown
ProxyTo(TypeSlotId)
Structure(TypeTermId)
Known(TypeId)
Conflicted(TypeConflictId)
```

冲突发现时记录证据与诊断，最终归一化后记录仍未确定的必需槽。Unresolved/Conflicted
是前一阶段的权威结果；后续阶段继续处理独立信息，不回退到另一套解析或推导器。
静态阶段的诊断积累不采用 VM 的失败恢复语义。

### 静态 mini pass 调度

MIR 承载待填槽位和查询结论，任务只指定目标 Id 与局部操作，不递归调度子任务。
符号索引使用 `(HirId, ScopeId, IndexPass)` 显式工作表，保持源码顺序和稳定的符号分配。
符号、引用、命名空间、构造器分类使用 `ResolveTask`；查询方法只读取 MIR 的结果，
缺少输入时返回依赖任务，由外层循环登记等待并调度生产者。结果发布后只唤醒其消费者，
入队去重，不以反复扫描全部符号推进引用链。

`resolution_facts` 保存命名空间、构造器分类和等待边。尚未查询/仍在等待，与明确的
否定结论分开。队列耗尽时才分析无法推进的依赖环，发布无依据的引用或分类结论，
其余消费者继续正常求解。符号诊断在进入类型阶段前按来源排序；类型阶段消费最终
绑定、未解析或冲突结果，不自行重做名字查找。

类型阶段保留既有约束工作表及 revision 固定点轮次。结构相等与字面量兼容检查
共用一个局部约束队列，兼容处理不重新调用相等求解。匹配、参数检查和模式 occurs
使用显式工作表，访问去重保留 binder 上下文。已解析类型的替换把参数映射、子结果槽位
和结果放在 MIR 的 `type_substitution` 中，通过 Visit/Finish 工作项完成；同一上下文的
共享子类型只求解一次。结果进入规范类型表后，这组工作槽位可供下一次替换复用。

MIR dump 包含上述查询结论、等待原因和当前替换槽位，读取不触发求解。
module 图遍历、引用闭合、类型辅助遍历及 seal 的图检查不依赖输入深度递归调度。
诊断类型文本的渲染仍有显式上限（深度 32、节点预算 128），不随输入无限增长。
这不对生成 parser 或运行时的栈行为作出承诺。

源码位置从 CST/HIR 保留到 Wasm debug origins 和运行时值。逻辑模块名用于诊断，物理路径由 Host
单独保存。CLI JSONL 使用 1-based line、0-based UTF-8 byte column；LSP 根据客户端协商
编码转换位置。

## 3. 模块图、骨架和静态身份

let 的普通绑定、解构绑定和 let-else 共用语法前缀。解析完初始化表达式后，才根据
紧接的 `else` 或 `;` 确定绑定形式；插值和 if/else 的嵌套由表达式语法消费，不用
额外的括号计数前瞻扫描。CST 仍保留三种绑定节点，供 lowering 和诊断使用。

CLI 的 `package_host` 先准备 `ResolvedWorkspace`：发现 workspace、校验 lock 与 crate
manifest，并完成需要的 package 安装。解析器和 VM 不执行 package acquisition，也不
隐式重写 lock。package preparation 与业务服务初始化分离。

`static_input::Inventory` 保存 package root 和可按 cname 访问的来源。module Pass 从
固定根开始，解析 CST 后沿 `mod` / `data` 边发现并分配 ModuleId。共享依赖只读入并
解析一次；未挂载文件不进入 MIR。发现顺序确定，且与源码读取和初始化顺序无关。

源码访问边界以规范化 cname 为键，逻辑路径始终使用 `/`。Host 根据
`telora-config.json`、`telora-crate.json` 和 `telora-lock.json` 建立资源地图，
负责物理路径规范化、目录包含性检查和文件读取；传入 module Pass 的只有入口 cname、
发现回调和按 cname 读取文本的回调。物理路径不进入 MIR 的模块身份。
入口直接从固定根或测试访问边界选择，不构造假文件路径或 `<pending>` 模块。内置源码、磁盘源码和
编辑器文档使用同一逻辑身份边界。旧的基于物理路径的 `ModuleResolver` 已删除。

`telora-crate.json` 只声明 crate 名和直接依赖。每个 crate 固定从 `src/lib.telora`
开始，CST 中的 `mod` / `data` 声明驱动按需发现；`use` 不能装载未挂载文件。测试选择
额外递归建立当前 crate 的 `tests/` 访问边界并拒绝 symlink；测试模块可相互引用，
普通源码不能反向访问测试。

数据模块在静态阶段只有编译器生成的接口：

```telora
use std::value::{ Value };
decl data: Value;
pub use self::{ data };
```

数据内容在静态阶段不读取、不解析；因此类型检查成功不代表 JSON/YAML/TOML 内容有效。

数据模块导入与 Wasm RT 的 `json.parse`、`toml.parse`、`yaml.parse` 共用
`telora-data`。共享库使用 `no_std + alloc`，输出带来源位置的扁平数据图。
JSON 的词法模式、容器栈与配额计数显式保存；字符串按
QStart/QEnd/Text/EscChar/EscUtf16 消费，不接受 `\x`。parse-0 只计量解码长度，
不分配解码文本；文件大小、深度、节点数、容器宽度、解码字符串长度与累计 payload
在构建时准入，资源超限立即停止。可恢复的多余逗号、重复 key 和数字范围问题
可以产生多条带原文位置的诊断；错误输入不发布值计划。parse-1 只在需要转换时
向单个解码缓冲区追加文本。YAML 同样在 parse-0 检查这些限制，
base64 只计量 Bytes 长度，block scalar 按 folding/chomping 后的实际载荷计数；
可恢复的 flow 多余逗号、重复 key 与数值错误可一起报告，资源错误仍立即停止。
JSON/YAML 节点天然子节点优先；TOML 在 parse-1 完成后序整理。三个格式的 RT 导出均直接消费 span。
运行时产生的 Telora 值沿用输入字符串的来源位置。

代码来源保留可编辑的 Rope；数据来源直接接管读入的连续 String。Host 将原始数据字节传入 Guest，
静态数据模块、注入来源及测试 fixture 均在 Guest 完成 JSON/YAML/TOML 解析和语言值构造，
不在 Host 构造并复制数据树。发布时，数据模块在 Guest 中解析、物化并回收临时对象，
以二进制语言值镜像保存到 Wasm passive data segment。启动仅装载镜像，不重复解析。
外部静态来源仅在快照构建时固化；源码及数据文件原文不进入制品。
内置 `json.parse` / `yaml.parse` / `toml.parse` 借用 VM
中的输入字符串并直接导出 Span，每次解析的转换文本共用该次解析上下文中的缓冲区，
不创建临时 Rope 或逐字符串的 owned-plan。

Host 的 workspace/package 配置经共享 JSON 解析及 `json_serde` 适配取得 Rust 结构。
发布制品使用 `telora.gc.manifest`、`telora.gc.data` 与 `telora.gc.build` 自定义段；
`telora build --sdk` 额外携带脱源码纯接口清单 `telora.sdk.meta` 与可选独立插件段 `telora.sdk.stage0`（`SDK_VERSION = 1`）。`SdkRuntimeOp` 以 `#[serde(default)] kind: SdkOpKind` 区分 `StagedFn` 与 `AbiExport` 操作，下游通过既有 `sdk_staged_call`（WasmGC）与 `__sdkCall` / `ctx.wasmModel.callOp`（JS）统一调用。
旧的 `telora.tooling`、`telora.manifest` 和 `telora.snapshot` 段已随旧线性内存后端移除。
Guest 中的数据解析使用 telora-data。独立 runner 的制品 envelope、服务响应与 LSP
协议使用 serde_json；这些 Host 协议与 Telora 的 JSON 数据解析不是同一入口。
数据字节先传入 Guest，再接受格式与 DataLimits 检查；只有成功解析才安装为语言值。

symbol Pass 先索引模块声明、公开项和作用域，再闭合引用。`use` 的 namespace alias
和选择性绑定都建立普通静态绑定；显式绑定与遮蔽按普通名称解析规则处理。内置类型的特殊身份来自
native 声明的 NativeTypeId，不能根据 Int、Array 等拼写识别。默认的
`std::prelude` fallback 提供普通名称；`@property` 等装饰器也遵循这些绑定规则。

MIR 的模块、符号和类型身份都是本次完整构建中的索引。不要把旧 module/package API
的 ID 编码或预留区间套用到 MIR 的 ID，也不承诺源码改变后数字保持不变。

## 4. 全图类型求解与 SealedMir

MIR 拥有 HIR、resolve_slots、ty_slots、结构类型项、最终类型表及各种证据表。源码节点
在 lowering 时得到槽位；泛型实例等辅助槽在求解时按需增加。求解器通过相等、适配、
调用和成员等约束填空，合并代理根，再完成结构类型归一化。分支不复制整份模块类型环境。

类型声明直接链接其定义表达式的类型身份，不经过普通值的适配队列。类型位置的调用
显式登记结果槽：尚未求出的类型构造结果不等于自由推导变量，使用点的 Fit 必须等待
该结果确定形状，才能检查或适配字面量。这样跨模块的多个使用点不会抢先决定共享声明
的类型；无法求出的结果保留 Unknown/Conflicted，不在求解停机时放行适配约束。

`TypeTerm` 的参数仍可指向未知或代理槽；最终 `ResolvedType` 的参数都是 TypeId。
名义实例保留声明身份及类型实参。递归、泛型、部分应用和隐式类型实参的证据也进入图，
不能把尚未闭合的泛型调用留给 codegen 猜测。

泛型实例以声明 SymbolId 和按参数 SymbolId 排序的归一化类型绑定为键，先登记 ID
再展开，递归引用复用已登记的节点。实例图没有固定总数上限，也没有对应的配额参数。
源码义务和具体实例新产生的义务共用 MIR 的 evidence 图，以 (subject TypeId, bound
TypeId) 去重，先登记 ID，再展开候选实现及其依赖。增量游标只处理新节点；依赖展开
结束后，用反向依赖与待满足计数驱动证明队列。已有节点的依赖不再变化，后续批次直接
消费其结果。没有外部证明的循环不能自证，闭合后保留 Rejected；不使用失败回滚。

实例代入时，所有绑定到引用节点的泛型约束都会请求具体 evidence，不仅处理直接的
trait member 调用。调用所选实现继续产生具体 impl 实例，代码生成消费实例中的
implementation ID，不重新选择 trait。重复调用共享 evidence 和实现实例身份。

RFC 0327 的固有 `impl` 与静态方法分派复用同一封闭求解管线：HIR 使用 `HirKind::MethodTarget`、
`BindingKind::InherentImpl` 与 `Role::{PublicMember, PrivateMember}`，MIR 保存
`inherent_implementations`、`trait_member_is_receiver` 与 `inherent_member_symbols`。
`type_resolve/method_index.rs` 在声明期固定 receiver 资格并提供只读模式匹配（逐元素兼容
`ArrayLiteral` / `TupleLiteral`），延迟 `Task::Member` / `Task::TypeApply` 完成无静默劫持候选收集与
两层泛型作用域 `@[...]` 绑定，求解结果为 `MemberSelection::{InherentMethod, InherentAssoc, TraitMethod}`。
`mir/executable.rs` 在 `InherentMethod` / `TraitMethod` 上遍历 `Role::Receiver` 以保持链式调用闭包完整；
`telora-wasm-gc` 与 `telora-js` 均直接按静态实例或 evidence 发射调用（无运行期查表与 vtable）。

`mir/seal.rs` 同时校验 `auto_impl_traits`、`auto_inherent_traits`、`auto_impls` 与 `auto_inherents` 的全部装饰器节点。

RFC 0328 的 Stage 0 固有 `impl` 展开（`crates/telora-wasm-gc/src/auto_impl/`）与既有 `@meta::auto_impl` 共用展开循环与 `ExpansionPlan`，拆分为两个有序阶段：

- **Phase A（Pre-Seal）**：在 `mir.seal()` 之前展开 `mir.auto_inherents`（缓存键 `telora.auto_inherent.output.gc.v1`），将插件输出的 `AutoInherentOutput` 渲染为卫生 `impl[(P: Bound, ...)] Target[(P...)] { ... };`（拒绝非 `TypeRef::Fn` 签名）并追加到目标模块，直至全部动态固有方法进入 `inherent_implementations`；插件 `Err(Diagnostic)` 经 `map_plugin_location` 映射回 Stage 1 源码。
- **Phase B（Post-Seal）**：沿用既有 `mir.seal()` -> `select_auto_impls()` 流程展开入口可达的 `mir.auto_impls`。
- 热构建共享同一 `ExpansionPlan`（以 `inherent:` 前缀区分固有展开记录），源码与插件指纹未变时单轮闭合且 `executions == 0`。
- `expand_auto_inherents_from_initial` 提供仅 Pre-Seal 入口（当 `mir.auto_inherents.is_empty()` 时零开销直接返回）：`check --only-types` 与 `telora query` 经 `wasm_cli::expand_auto_inherents_only` 接入；LSP `mir_workspace::Workspace` 使用懒初始化 `auto_impl_cache`、`expanded_overlays`（避免覆写 `Source::File` 与丢失 `module_paths()`）并透传 `CancellationToken`。
- `auto_impl/render.rs` 对单段根模块引用自动生成选择性别名导入（`use acme::{ f as __ai_... };`），对多段模块引用生成命名空间别名（`use std::fmt as __ai_...;`），确保插件生成代码可同时引用 SDK 根模块与子模块导出。

旧的保守参数流增长拒绝及其符号匹配近似已经移除；不再仅因“无法证明有限展开”而
拒绝实例。nominal 成员原有的确定性增长检测仍提供类型布局诊断。一般实例增长由
`expansion_limits` 兜底：初始限制为归一化类型结构深度 256（叶节点为 1）、
Tuple 单元数 1024、其他类型节点参数数 4096。这些是编译期结构限制，不是实例
总量限制，也不使用 Wasm fuel。名义类型的成员布局不作为该名义类型的子参数递归
计算；布局自身的结构节点仍受检查。每个已解析类型在子类型之后进入数组，深度按
TypeId 增量记录，每个节点只计算一次。

这三个默认值通过 workspace 配置的 `compiler.maxTypeDepth`、`compiler.maxTupleItems`
和 `compiler.maxTypeArguments` 覆盖，没有对应 CLI 参数。Inventory 将配置传入核心
类型求解器，CLI 与 LSP 共用入口；配置不参与 package lock，依赖不能覆盖 session 设置。

检查覆盖首次类型归一化之后，以及 evidence、名义布局和函数实例队列继续展开之前。
一次对有限模板的替换仍可能先生成有限的一批新节点，检查在下一次展开前拦截，不是
逐次堆分配的硬限额。触限报告资源诊断，保留已有类型求解结果并停止后续展开，禁止
seal；它不证明程序无限展开，也不承诺严格的编译时间或内存上界。此阶段停止整个
后续展开，而不是按失败依赖分量继续处理的 best-effort 调度。evidence 因触限而未完成
时保留 Unresolved，不派生虚假的“缺少实现”诊断。

这个实现仍不声称已经完成所有静态分析路径的停机性证明；保护覆盖已解析类型的展开，
不能替代对前序约束生成、归一化和调度自身的审计。

`Mir::seal` 检查必需类型槽、泛型实例、成员选择、类型布局、构造检查、property 与 bound
证据是否完整。成功返回只读借用 `SealedMir` 和独立的 TypeImage；seal 不重新编号。
失败保留原 MIR 和诊断，供 query/LSP 使用。

返回 `Never` 的函数值可用于参数类型完全相同、返回类型不同的函数签名位置。
类型求解在使用节点记录目标签名和 `value_adjustments`，保留原函数的声明类型；
泛型实例物化时同步替换适配中的类型参数。seal 检查所需适配证据，Wasm 仅消费
已确定的签名来调整函数值的类型标记，无需返回值转换或后端重新推断。

入口执行另有 `Mir::seal_export` 发布的 `SealedExecutable`：它保留 TypeImage，
并封闭所选导出的值依赖、具体实例及元数据初始化集合。未实例化模板仅属于静态
声明图；进入执行集合的类型必须具体化。Wasm 入口和模块检查都消费这一发布
能力，分别由 `seal_export` 和 `seal_modules` 确定执行范围，不在 codegen 中重建
依赖闭包。

相同完整输入应产生确定的 MIR ID、TypeImage 和执行闭包，不受 inventory
枚举顺序影响。这是完整构建的确定性，不是跨版本或增量编辑的永久 ID 保证。

TypeImage 是扁平只读数组，保存类型、已应用布局和类型定义。其索引对应静态 Pass
分配的 TypeId。后端与 Host 安装该图后，TypeDesc、codec 与类型元数据操作查询已有类型
和布局；它们可以物化元数据值，但不能分配新的推导槽或求值生成类型骨架。

`T` 是静态类型，`T.type` 生成带精确见证的元数据值。普通函数返回的元数据不能反向
成为静态类型声明。Fn 和 tuple 的语法 lowering 与普通内置名称绑定保持区分；
`()` 复用空 Tuple，Unit 是其别名。

## 5. codegen、构造校验与运行时表示

codegen 的公开编译入口接受 SealedExecutable。表达式类型、泛型实例、模式构造器和成员选择
来自已完成的证据表；生成闭包、调用和构造代码不再启动类型推导。

`@check` 的静态阶段确定校验器签名与构造目标；校验函数在 WasmGC 运行时中执行。具名字段 struct
接收 Unchecked(T)，newtype/带载荷 enum variant 接收载荷，返回 Result((), BlameError)。
普通构造拒绝产生运行时失败，codec 解码拒绝返回 Err。读取或复制已完成的值不会重新
执行构造校验；新构造与 `<~` 更新会检查其结果。

### WasmGC 统一表示与 Host ABI（当前后端）

`crates/telora-wasm-gc` 将封闭类型表映射为强类型 WasmGC 类型，固定预留索引如下：
`TY_BYTES` (0)、`TY_INT` (1)、`TY_FLOAT` (2)、`TY_BOOL` (3)、`TY_UNIT` (4)、
`TY_STR` (5)、`TY_BYTES_VAL` (6)、`TY_META` (7)、`TY_HANDLE` (8)、`TY_ANY_ARR` (9)、
`TY_TEST` (10)、`TY_JSON_BUF` (11)，用户复合类型从 `REC_BASE` (12) 起分配在单个封闭递归类型组内。
每个装箱值首字段均为打包的 64 位源码位置 `loc: i64`，其后是由静态布局决定的类型化字段：
- `Int`/`Float`/`Bool`/`Unit`/`Meta`/`Handle` 直接使用对应固定 `final` struct；`Unchecked(T)` 复用 `T` 的 WasmGC 类型。
- `String`/`Bytes` 保存 `(loc, ref $Bytes, start, end)` 视图，切片共享底层 `$Bytes` 数组。
- 具名 `Struct`/`Record`/非空 `Tuple`/`Newtype` 映射为不可变 `final` struct；空 `Tuple` 复用 `TY_UNIT`。
- `Enum`/`Option`/`Result`/`FoldControl` 映射为非 `final` 基类 `(loc, tag)` 与各分支 `sub final` 子类，通过 `br_table` + `ref.cast` 派发。
- 函数值闭包为 `(loc, mut fn_ref, mut env_ref)`，可变字段支持局部互递归壳预分配；捕获环境为独立 `final` struct。
- `Array` 为 `(loc, backing, start, end, mut tail_used)` 视图，仅当 `tail_used == end` 时在 `push` 中安全复用尾部容量，其余分支分叉。
- `Dict`/`Map` 为按有序键排列的双平行数组 `(loc, keys, vals, len)`，通过二分查找访问。
- 对象生命周期完全由 Wasmtime（Cranelift JIT + `Collector::Copying`）与 Cranelift stack map 管理，无手工线性内存分配器、shadow frame 或 `frame_scratch`。

`host_abi.rs` 固定 `telora_host` 导入表（当前 `HOST_IMPORT_COUNT = 66`，slot 65 为 `sdk_staged_call`）。
已落地的纯 WasmGC 热路径包括：
- 标量拆箱与拆箱函数特化（`emit_unboxed.rs`）；
- Regex 字节 DFA 快路径（`emit_regex_dfa.rs`）；
- 纯 WasmGC UTF-8 `string::length` 码点计数（`emit_natives.rs`）；
- 单遍流式 JSON 解析与解码融合（`emit_json_parse.rs`、`emit_json_decode.rs`）；
- 模块化 JSON 编码子模块 `emit_json_encode/`：
  - `buffer.rs`（L1）：`TY_JSON_BUF` 可增长字节缓冲与紧凑 `json::stringify(Value)`（有限 `Float` 复用 `IMP_FLOAT_TO_STR`，零 Host ABI 变更）；
  - `direct.rs`（L2）：`std::json::encode` / `Special::JsonEncodeDirect(TypeId)` 直写编码，以及 `json::stringify(codec::encode(..))` 调用点融合（WasmGC 与 `telora-js` 均已支持）；
  - `sink.rs`（L3）：`Special::JsonSink` 出口特化，穿透 `TransformService` / `ServiceCollection`、`if`/`match`/`block` 与内联 `Value::Object`/`Value::Array` 直写字节缓冲（未按字典序书写的对象字段先按源码顺序求值到局部暂存变量，再按 canonical key 顺序写出以保留副作用顺序）；
- 外部 `sdk_staged_call` 直传 JSON 字节（`emit_staged.rs`、`sdk_host.rs`）：编译期将 `record.plan` 预序列化为 JSON 字节常量，参数直接流式写入 `TY_JSON_BUF`（跳过中间 `Value` 构造与宿主侧 `stringify_value_ref`），热 SDK 实例仍通过 `__telora_sdk_call` 消费解码后的 `Value`。

MIR 的 `value_materializations` 按表达式记录 enum/Bool 与 newtype 构造事实，类型来自该节点或封闭泛型实例，Loc 来自该节点。seal 检查身份别名边界、variant 与签名；codegen 不沿 def/let initializer 追溯构造器。类型域别名不作为初始化 demand。pattern 使用单独的 member selection 事实，不执行值物化。

生成函数采用 `(env, args..., call_loc: i64) -> (ref null $Ret)` 约定：非空引用表示成功结果，空引用表示语言失败并逐层快速返回；尾调用位置经 `plan_tail_calls` 识别并直接使用 Wasm 原生 `return_call` / `return_call_ref`（用户闭包入口维护 `GLOBAL_CALL_DEPTH <= 512`）。`Special::Unboxed` / `JsonEncodeDirect` / `JsonSink` 等私有特化采用多值或状态码返回约定。demand 根使用 `(value_global, state_global)` 双全局槽（`0=empty, 1=evaluating, 2=ready, 3=failed`）缓存初始化结果并检测初始化环。

Loc 标记值的产生处：字面量、类型域物化、计算和构造写入对应表达式的位置；绑定、字段/元素读取及返回已有值转发原来源。native 计算的新值使用调用处（通过隐藏 `call_loc: i64` 参数传入），不使用库中 native 声明处。内容不变的计算仍产生新来源，可共享底层 `$Bytes`/容器存储，不能覆盖原值的位置。解析和 codec 的输入来源传播契约保持不变。

全零 Loc 表示无来源；其余位置直接保存实际输入中的 UTF-8 字节范围 `[start,end)`。静态源码的来源名称和行索引随 `telora.gc.manifest` 生成，CRLF、LF、CR 都计作一次换行。`with_diagnostics` 在 Host 捕获诊断并回填行号与列号。动态解析使用来源 ID 0 及输入内字节跨度；`telora build` 在输入端归一化 EOL，使相同文本的 LF/CRLF/CR 构建得到相同制品；普通源码执行仍用实际输入的字节位置，不改变原文件。详细布局见 [RFC 0300](../../rfc/0300-host-guest-abi-and-location-ids.md) 与 [crates/telora-wasm-gc/src/types.rs](../../crates/telora-wasm-gc/src/types.rs)。

类型元数据复用静态 TypeId，不递归重建类型描述符。语言值和闭包留在 WasmGC 堆中，Host 通过 `AnyRef` / `OwnedRooted<AnyRef>` 持有根；仅输入、输出、资源句柄和诊断跨 Host 边界。typed equality 使用类型身份及对应值表示（由 `Special::Equal(T)` 生成），来源位置不参与相等。

### 不可变流水线 lowering

std/seq（准入模块 36）和 std/sink（37）以普通泛型 struct 保存处理图，compute 是唯一消费 native。`emit_seq.rs::native_sequence_compute` 为具体 plan 生成单个融合 WasmGC 循环（支持 `Map`/`Filter`/`FilterMap` 与 `Both` 扇出、`Collect`/`Count`/`Fold` 以及带 `done` 标志提前短路的 `Any`/`All`/`Find`），嵌套深度上限 128，不引入中间数组分配或运行时类型推断。

### 惰性 pipeline 与内部 builder

std/pipeline（准入模块 39）的公开组合函数使用普通 HIR／闭包实现。节点闭包捕获私有类型化 memo 槽；每次 run 分配独立 token，以 token 身份判定命中。memo 槽为 Empty／Pending／Ready，递归 Pending 报错，语言失败清除 Pending；显式 cache 使用独立槽及固定 token。所有引用由 WasmGC 准确 GC 追踪。

## 6. Property 与初始化/请求生命周期

静态 property 记录说明某个 owner/member 是否具有特定 carrier，以及 provider 的签名和来源。判断 HasProperty 不需要执行 provider。property 内容则是运行时值，不属于类型骨架。

SealedExecutable 确定全局值、具体函数实例与 property 初始化集合。生成代码访问 Wasm 全局需求槽（`0=empty, 1=evaluating, 2=ready, 3=failed`）：读取已完成值直接复用结果；再次请求 evaluating 节点报告依赖环，failed 传播已有失败。codegen 不与运行时共用可变推导状态。

数据注入后主动完成初始化根，顶层值与 property 的相互依赖由需求求值处理。初始化不调用普通函数体，除非某个初始化计算实际调用它。成功后，顶层 demand、property 与 service handler 保存在 WasmGC 全局槽中作为长期根；执行阶段复用这些初始化结果。

正常完成请求后，`__telora_service_reset` 清理请求状态，Host 重置请求级诊断、blame 尾部（保留初始化 `init_blames_len`）、调试事件与 fuel；动态对象由 Wasmtime `Collector::Copying` 自动回收。只有发生 Wasm trap/poison 或重置失败时，Host 才复用已编译的 `wasmtime::Module` 创建新 `Store`/实例并重放初始化。

## 7. 诊断、失败与发布

静态诊断由三个 Pass 和 seal 产生。无静态执行，所以 Unknown/Conflicted 不等于一次运行失败，也无需通过重建 VM 或重跑旧求解器恢复。存在静态错误时不进入初始化。类型统一冲突使用中立表述 `type mismatch between A and B`；两侧顺序不表示 actual/expected，也不为统一诊断文案而调整求解器的合并方向。

运行时失败保留规则位置和数据来源；`raise!` 产生 Never，`warn!` 产生值为 None 的 Option(T)。`blame!` 构造错误数据，规则归因由调用/构造边界与 Host 诊断逻辑共同保留。`@check` 的 Err 路径不会把失败候选发布成合法 T。

`check` 的初始化代码继续独立 demand，失败依赖读取缓存中的原错误，不重复诊断；所有 demand 完成后若存在错误则不发布。运行命令（`eval`/`run`）的初始化代码在首个失败 demand 返回，函数内部始终在失败结果处立即返回。资源、取消或一致性等终止错误仍中止 session。没有任何 error 才能把 session 当作成功对外输出。这个保证针对 session 结果，不是外部 Host 已执行 effect 的事务回滚。

源码名与字节范围保留在 `telora.gc.manifest` 和值来源中。fixture、eval/run 输入等来源由 Host 注册，物理文件定位不授予语言额外文件访问权限。`telora service-host` 支持带 `origins` 的结构化定位输入，通过 `GcTransformSession::transform_located` 附加字节跨度；独立 `telora-run --located-input` 在当前 WasmGC 运行时中暂缓支持。

## 8. 资源与 Host 边界

Wasmtime（Cranelift JIT + `Collector::Copying`）提供 fuel、GC 堆/线性内存上限与调用栈限制，`GcSession` / `GcTransformSession` 管理诊断和终止状态。静态类型求解不消耗执行 fuel；这不表示解析、求解或编辑器请求没有资源与取消约束。引擎 trap 和 fuel 耗尽终止当前会话（service 下一次请求会重建 Store 并重放初始化），不能伪装为可恢复语言失败。

目标是执行有边界、失控时能停机，不是精确计费或限制进程的实际资源占用。引擎直接扣减 fuel，Host 在昂贵导入操作中也会手动 `charge_fuel`；默认内存限制为 64 MiB，超过限制直接 trap。这些是私有实现阈值；Wasm 内存边界不是进程 RSS 上限。

构建期间计算独立采用 `runtime.buildtimeFuel`（默认 5000 百万 fuel）和 `runtime.buildtimeMemoryLimit`（默认 256 MiB）。`--buildtime-fuel` 与 `--buildtime-memory-limit` 覆盖这两个预算；它们用于构建期间求值，不写入运行期预算。初始化与请求共享 `runtime.memoryLimit` 总内存边界。

workspace 配置的 `runtime.initializationFuel` 与 `runtime.requestFuel` 默认分别为 5000 和 1000（单位：百万 fuel）。`telora` CLI 的 `--initialization-fuel N` 与 `--request-fuel N` 直接覆盖相应配置值；`telora build` 将最终预算写入 `telora.gc.build`（`PUBLICATION_VERSION = 6`），内存中的 Wasm 也采用同一规则。独立 `telora-run` 的同名参数覆盖制品预算。`runtime.memoryLimit` 默认 64 MiB（每 MiB 为 `1 << 20` 字节）。`--with-memory-limit N` 覆盖内存边界。N 必须为正整数，超出可表示范围的输入在配置或参数解析时拒绝。
参数适用于所有执行命令。`check`/`test` 的批量 roots、初始化与用例在同一会话内共享预算，不按模块数量放大，也不在用例之间重置；`run` 在每次请求前 reset，每个请求获得独立预算，初始化不占用请求预算。`check --only-types` 不创建执行会话，因此没有执行用量报告。
`--report-usage` 在执行会话结束时向 stderr 输出合法的 info 级 JSON 诊断（`schema: telora.execution/v1`、`record: diagnostic`、`code: execution-usage`）。`usage.fuel` 包含原始单位的 `limit`、`consumed`、`remaining`。已创建的会话即使执行失败也报告用量；实例创建前的失败没有可报告的会话。这不是精确计费信息，也不进入命令的结果流。

`TELORA_WASM_TIMINGS=1` 或 `build --report-usage` 可输出阶段耗时 JSONL 诊断，阶段与父子层级见 `crates/telora/src/wasm_cli/timing.rs`。

验收用持续尾递归与持续扩大数组的语言用例，验证分别因 fuel 和内存边界终止。测试使用较小内存边界，避免真实耗尽默认配额；不断言精确扣费次数。

数据入口单独使用 `DataLimits` 检查文件大小、节点数、深度、单容器成员数和 payload 大小。通过 admission 后才物化 `Value`。Wasm 内的 codec/parse 同受引擎终止边界约束。fixture 仅累计已接受的源文本字节作为粗略输入边界，保留展开次数和深度限制。错误消息和来源应保留，但配额的具体数值是 Host 配置，不是语言语法。

包管理继续使用私有 IMOS Host。应用不再创建 EES service。

内置 `std/_entry/collection` 与应用在同一 MIR 中求解，MainService 各字段的 init/transform 实例由静态 trait 证据选择。Plan 是内部 `(sources, initializer)`；initializer 构造集合并返回按静态路由选择字段服务的 handler，`with_diagnostics` 包装每次调用。Host 不解码服务状态。

正常完成请求后，`__telora_service_reset` 与 Host `reset()` 清理请求级状态，动态对象由 `Collector::Copying` 回收，Host 恢复请求级 fuel。只有 trap/poisoned 状态或清理失败时，才复用 Wasmtime `Module` 创建新 store/instance 并重放初始化。两条恢复路径都不重复 codegen 或数据模块解析。

## 9. CLI 与 LSP 的阶段边界

| 命令 | 消费边界 |
| --- | --- |
| query modules | package root 与已发现模块 |
| query exports / at、LSP 语义查询 | 三个静态 Pass 后的 MIR，可保留错误和未知事实 |
| check --only-types | 三个 Pass 与 seal，不读取数据内容或执行 Telora 代码 |
| check | seal、codegen、链接、数据注入及整图初始化 |
| eval | 初始化后取得选中 Value 导出 |
| test NAME | 初始化后执行该测试模块直接导出的 Test |
| run / serve | 初始化 MainService 集合，按 method 或 HTTP 路由调用字段服务，间隙 reset |

`check MODULE_ID` 选择一个根。`check --lib` 从当前 crate 的 `src/lib.telora` 发现并
选择整个可达模块树，包括私有模块和数据模块；`check --tests` 递归选择当前 crate 的
tests/ 模块。两个开关可以组合，与显式 selector 互斥。依赖按静态模块边加入同一张图；
不会对每个根重启编译器。空集合成功，未挂载文件不进入图。

批量 check 输出一份 `telora.check/v1` summary，roots 列出所选根。独立静态问题可
一起报告，但任一静态错误都会阻止整图初始化，不提供逐模块独立成功/失败 session。
`--tests` 不执行 Test thunk，也不因 Test 描述而读取 fixture。

summary 中 catalog_seconds 是清单准备时间，static_seconds 包含三个 Pass 与 seal，
execution_seconds 包含 codegen、链接与 VM 初始化；only-types、静态失败或空根集合时
execution_seconds 为零。check_seconds 是 static 与 execution 之和，不含 catalog。
这些是阶段观测，不自动构成不同版本的性能比较。

test 的每个 thunk/factory 在运行时检查自己的结果；可恢复预期失败由测试断言消费，
终止错误中止 runner。Host 负责 fixture 定位和限量读取，测试结果使用
`telora.test/v2`。成功的 check 不代表测试断言已运行。

LSP 的 `mir_workspace` 把文档覆盖内容和磁盘清单送入同一静态流水线，快照拥有 MIR。
查询通过 MirQuery 返回确定的信息与诊断，不从 CLI 文本反推语义，也不持有 VM。
取消或过期快照不能发布成最新结果。当前不承诺每次编辑只重算最小依赖子图。

## 10. 维护不变量与验证入口

- 名称解析只做一次，类型阶段接受其 Bound/Unresolved/Conflicted 结论。
- 类型推导只在静态阶段完成；codegen 与 VM 消费完整证据，不补猜类型。
- seal 不隐藏未知、冲突或遗漏的泛型/构造证据，也不重新编号。
- native 特殊身份来自声明的稳定标识，普通名称受 `use`、遮蔽和作用域规则约束。
- 类型骨架不依赖 property 值，数据内容不进入静态求解。
- 初始化所选执行图的根并统一发布；移动回收保留共享、封闭类型身份和来源。
- 构造校验覆盖新的合法值边界，不能用跳过检查换取性能。
- query/LSP 可观察失败图，执行入口只能接受成功 seal 的图。

验证入口包括三个 resolve 模块的单元测试、`crates/telora-wasm-gc/src/tests/` 与
`crates/telora-js/src/tests.rs` 的执行与编码测试，以及 `crates/telora/tests/cli/`、`tests/runtime/` 和
`tests/language/`。慢速压测/基准用例已标记为 `#[ignore]`，建议使用 `cargo test --release --workspace` 运行。

完整构建的确定性覆盖静态身份与所选执行闭包；WasmGC 测试覆盖生成代码、初始化、
数据来源、JSON 编解码与长期服务根。WasmGC 制品由 `telora build`（`telora.gc.*`）和
`telora build --sdk`（额外携带 `telora.sdk.meta` / `telora.sdk.stage0`）发布；
`telora-run` 使用 Wasmtime 独立加载并执行单次 stdin JSON 请求。
`--snapshot`、`--staged`、`--serve` 与 `--located-input` 在当前 WasmGC 运行时中暂缓支持；
常驻 stdio JSONL 宿主由 `telora service-host --artifact app.wasm` 和 `telora sdk-host --sdk sdk.wasm` 提供。


### 构建期双路产出与 SDK 制品

`std::build::stage(prepare, program)` 保留在标准库接口中，用于构建期计算与运行程序分离的实验性合同。在当前 WasmGC 后端中，普通 `telora build --staged` 与 `--snapshot` 暂缓支持；跨阶段预构建由 `telora build --sdk`（`crates/telora-wasm-gc/src/sdk_build.rs`）提供，输出携带 `telora.gc.*`、`telora.sdk.meta` 与 `telora.sdk.stage0` 的自包含制品，供 `telora compile-js` 与 `telora sdk-host` 复用：

- SDK 侧：`sdk_build.rs` 收集公开 `@meta::abi_export` 顶层函数与固有方法，在 `telora.sdk.meta` 中生成 `@__sdk_meta::abi_import("sdk:<op_name>")` 零源码存根（同时校验无私有 SDK 类型泄漏），并将公开 `@meta::auto_inherent` / `@meta::auto_impl` trait 宿主及其外部 Stage 0 插件编译打包进 `telora.sdk.stage0`（纯 Stage 0 插件 SDK 无需定义运行期操作）。WasmGC `codegen.rs` 为每个 `SdkOpKind::AbiExport` 生成 `Special::SdkAbiWrapper` 解码参数、调用实现并编码返回值，统一由 `__telora_sdk_call` 分派。
- 下游侧：`mir/executable.rs` 在执行闭包遍历时跳过 `mir.abi_imports` 存根体；WasmGC `emit_abi_import_call` 通过 `sdk_staged_call` 编码 JSON 参数并解码返回 `Value`；`telora-js` `emit_abi_import_fn` 通过 `__sdkCall`（`ctx.wasmModel.callOp`）完成同等调用与编解码（`Unit` 编码为 `[]` 并兼容解码 `null`/`[]`）。
- 宿主展开：`SdkHost::resolve_transient_mir` 接入 `expand_auto_impls`、`PluginResolver::Prebuilt`（对 `std/` 内置插件提供回退）与内存 `AutoImplCache`，保持 SDK 接口模块只读，仅向瞬态根模块追加生成代码。

## 有序 Map / Dict 表示

内置 `Map(K, V)` 在 MIR 中沿用 `[V, K]` 参数顺序，`Dict(V)` 透明展开为 `Map(String, V)`。WasmGC 后端将其表示为 `(loc: i64, keys: (ref $KeyArr), vals: (ref $ValArr), len: i32)` 的双平行有序数组，`emit_natives_coll.rs` 与 `emit_collections.rs` 直接基于有序键执行二分查找（`dict_binary_search_string` / `dict_binary_search_key`）、$O(m+n)$ 归并（`dict_merge_sorted`）及不可变插入/删除。JS 后端对 `String` 键 `Dict` 使用 `Object.defineProperty` 构造的普通对象，对非 `String` 键 `Map` 使用有序 `[key, value]` 对数组。
