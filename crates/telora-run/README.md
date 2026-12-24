# 独立 WasmGC Runner（实验）

`telora build` 生成基于 WasmGC 的 `.wasm` 制品（携带 `telora.gc.manifest`、`telora.gc.data` 和 `telora.gc.build` 自定义段），`telora-run` 通过 `telora-wasm-gc`（Wasmtime Cranelift JIT + `Collector::Copying`）独立执行。
运行库和 binary 不依赖 Telora 编译器、MIR、codegen 或包管理。制品格式为实验版本，不承诺跨版本兼容。

```sh
cargo build --release -p telora -p telora-run
telora -C project build @src/main -o app.wasm
telora-run app.wasm --source model=model.json < request.json
```

`build` 选择导出 `@service::ServiceCollection` MainService struct 的源码模块。在输入端把源码（包含 builtin）和静态数据模块的 CRLF/CR 归一化为 LF，不改写原文件，反斜杠转义不受影响。制品携带打包后的静态数据段，不执行初始化；失败构建不会覆盖最终输出。

Runner 注入打包静态数据和 `--source` 后初始化服务。单次运行从 stdin 读取一个 JSON 请求，向 stdout 输出成功的 JSON 值，诊断写到 stderr，失败退出码为 1。

制品保存初始化和请求 fuel 预算。`--initialization-fuel N` 和 `--request-fuel N` 分别覆盖两个阶段，N 的单位为百万 fuel；fuel 用于停机保护，不换算为时间。`--with-memory-limit N`（MiB）覆盖共享的初始化/请求内存预算。

`--report-usage` 输出 JSON 使用量诊断；`--report-timings` 分别记录文件读取、metadata、实例化、初始化、reset 和请求耗时，不含进程创建时间。

当前 WasmGC 运行时中，以下参数暂缓支持（传入会报错退出）：

- `--serve URI`（HTTP / stdio JSONL 服务监听）：如需常驻 stdio JSONL 服务宿主，请使用 `telora service-host --artifact app.wasm`（支持可选的 `origins` 字节范围来源）；
- `--located-input`（TLI1 结构化输入）；
- `telora build --snapshot` 与 `--staged`（初始化快照嵌入）。

早期基于 `wasmi` / Wizer snapshot 的实验记录保留在 [WASMTIME.md](WASMTIME.md) 和 [EXPERIMENT.md](EXPERIMENT.md)，仅作历史参考。
