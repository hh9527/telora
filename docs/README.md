# Telora 设计文档

本目录是 Telora 当前设计的单一事实来源（SSOT）。阅读者应从这里理解当前设计，
而不需要按顺序重放全部 RFC。

## 文档地图

当前设计基线由四份文档组成：

- [`MOTIVATION.md`](MOTIVATION.md)：定义 MRT 问题域、项目动机、语言定位与价值
  主张，回答“为什么”。
- [`design/CONCEPT.md`](design/CONCEPT.md)：定义核心术语、所有权与依赖方向，回答
  “我们讨论的概念分别是什么”。
- [`design/LANGUAGE.md`](design/LANGUAGE.md)：描述当前语言的整体机制与语义边界，
  回答“语言整体如何工作”。
- [`design/IMPLEMENTATION.md`](design/IMPLEMENTATION.md)：描述上述语义当前如何落到
  frontend、模块图、类型身份、Wasm、初始化/请求堆和 Host，回答“当前实现由什么组成”。

未来按实际需要增加专题设计文档，例如 type system、evaluation、module、diagnostic、
Host 和 tooling。专题文档细化 `LANGUAGE.md` 或 `IMPLEMENTATION.md`，不能建立一套与其
竞争的总设计。

## 文档职责

不同文档承担不同职责：

| 文档 | 职责 | 是否描述当前设计 |
| --- | --- | --- |
| `docs/MOTIVATION.md` | 稳定动机、价值主张与功能准入原则 | 是 |
| `docs/design/` | 当前概念、语义、边界与专题设计 | 是，设计 SSOT |
| `guide/TELORA.md` | 当前公开语言表面的使用方法 | 是，面向使用者 |
| `guide/WORKSPACE.md` | workspace、crate、模块清单与依赖锁定 | 是，面向使用者 |
| `guide/LIBSTD.md` | 当前公开标准库的模块定位与接口发现 | 是，面向使用者 |
| `guide/PARSER-DSL.md` | 声明式 `std::lexer`/`std::parser` 与 CST 工具链用法 | 是，面向使用者 |
| `guide/TESTING.md` | 行为契约、失败断言、fixtures 与测试组织 | 是，面向使用者 |
| `guide/EXEC-MODE.md` | eval、run、serve、build 与独立 runner 的执行契约 | 是，面向使用者 |
| `guide/TELORA-CLI.md` | CLI、工作区解析和 JSONL 契约 | 是，面向使用者 |
| `README.md` | 项目导览、快速开始与能力概述 | 仅作概述 |
| `VISION.md` | 项目愿景与设计方向 | 不覆盖当前设计文档 |
| `rfc/` | 单项决策的动机、方案、演进与验收证据 | 否，属于历史记录 |
| 源码与测试 | 当前实现行为及其可执行证据 | 是，实现事实 |

当前模型的共同前提：

- 类型由 MIR 静态求解；.type 只把已确定类型投影为值，不反向推导类型。
- 类型族和泛型函数模板是静态声明；执行图中的实例必须具体化。
- `Value` 是明确的 enum，不是 Unknown；运行时反射已移除，元编程由编译期 Stage 0 `std/meta` 完成。
- `@meta::auto_impl`、`@meta::type_fn`、`@meta::staged_fn` 在编译期 Stage 0 执行；顶层值在初始化阶段计算。
- 来源指向值产生处或转发的原值；报告规则位置属于实际报告宏。
- 当前主执行后端为 WasmGC + Wasmtime（`Collector::Copying`），并支持通过 `telora-js` 编译为 ES Module；运行期堆生命周期与源码类型语义分别描述。

“SSOT”不表示一份文件包含所有细节，而是每类事实只有一个明确的权威入口。总览与
专题文档可以形成层次，但不能互相给出不兼容的定义。

推荐阅读顺序是 `MOTIVATION.md` -> `CONCEPT.md` -> `LANGUAGE.md`。只使用或设计语言时
到此已经足够；需要修改实现、判断实现风险或定位可执行证据时，再读
`IMPLEMENTATION.md`。RFC 只用于理解某项决策当时的取舍。

## 权威与冲突

当前已接受的设计以 `docs/` 为准；当前可执行行为以源码和测试为准。二者应当一致。

发现以下冲突时，不能通过自行选择其中一方来掩盖问题：

- 设计文档与实现行为不一致；
- `LANGUAGE.md` 与专题设计不一致；
- tutorial 的公开用法与当前设计不一致；
- 新 RFC 的前提与当前概念或依赖方向不一致。

这种冲突本身就是需要修复的设计或实现缺陷。修复时应判断究竟是文档过期、实现
偏离，还是设计需要正式变更，并在同一项工作中恢复一致。

RFC 不会仅凭编号较新就覆盖设计 SSOT。它必须完成相应的接受、实现与文档同步
过程。历史 RFC 保留当时上下文，不回写成当前结论。

## 变更流程

### 修改现有行为

改变语言、通用标准库、Host 协议或工具语义时：

1. 先阅读相关当前设计文档，确定现有基线和所属层次；
2. 用 RFC 描述相对当前基线的变化、代价、非目标与验收条件；
3. 实现并验证该变化；
4. 在实现落地的同一项工作中更新对应设计文档；
5. 如果公开写法改变，同时更新 tutorial 和必要的入口说明。

Proposed RFC 不改变设计 SSOT。尚未落地的设想不能写成已经存在的语言行为。纯粹的
概念或文档决策可以直接更新 SSOT；涉及可执行语义的决策应在实现和验收完成时同步。

### 增加领域库或应用

新增领域库、eDSL 或应用时，默认不修改语言设计。只有当它产生了中性、可
复现且现有层次无法忠实表达的问题，才进入语言或通用标准库 RFC。

依赖方向始终是：

```text
language core
  -> generic standard library
  -> domain/method library 与 eDSL
  -> application model 与 authored intent
```

应用证据不能把领域 vocabulary 反向带入无关标准库或语言核心。

## 编写规则

设计文档应：

- 描述当前成立的设计，不按时间顺序叙述探索过程；
- 先说明语义和所有权，再说明实现结构；
- 明确 invariant、边界、非目标和依赖方向；
- 使用 `CONCEPT.md` 中已经定义的术语；
- 用中性案例陈述通用机制，不依赖单个实验才能成立；
- 区分已实现行为、当前限制和未来可能性；
- 让人和 Agent 不阅读 RFC 历史也能建立一致的当前模型。

RFC 应引用相关设计基线，并只解释变化量。被替代的设计从 SSOT 中移除或改写，但
仍完整保留在 RFC 历史中。
