# CM 架构

CM 将宿主集成、mod 接口与包管理放在不同 crate 中。根 Cargo workspace 可以独立构建和运行测试。Codex 集成工作区由 M0-03 接入，原生 mod 执行接口由 M1 引入。

## Crate 依赖

```mermaid
graph LR
    codex["cm-codex"] --> cli["cm-cli"]
    cli --> runtime["cm-runtime"]
    author["cargo-cm"] --> runtime
    runtime --> abi["codex-modloader-abi"]
    sdk["codex-modloader"] --> abi
    runtime -. dev-dependencies .-> support["cm-test-support"]
```

`cm-runtime` 负责 Host 身份、mod 清单、运行计划、托管对象与状态，以及分发记录校验。 `cm-cli` 承接 CM 命令，`cargo-cm` 承接 mod 作者工具。ABI 和 SDK crate 已有独立的包边界，声明宏 crate 为作者侧代码保留。

集成层 `cm-codex` 在 Codex 工作区构建，路径从根 workspace 排除。上游接缝调用集成层，再由它把安装包提供的 Host 身份传给 `cm-runtime::host::bind`。绑定按进程生效，相同身份可以重复绑定，冲突身份会被拒绝。读取时重新核对可执行文件摘要。

`cargo xtask lint` 校验依赖允许表。测试支持 crate 只允许从 `cm-runtime` 的 `dev-dependencies` 进入。

## 文件系统与输入快照

`cm-runtime::fs::Directory` 持有目录句柄。相对打开、枚举和发布以它为锚点，路径重新打开后要与原身份一致。GNU Linux 和 macOS 通过 `fdopendir` 枚举。musl x64 和 ARM64 使用 `rustix` 的 Linux 原生后端，基于原句柄独立打开目录，保留枚举位置和禁止覆盖语义。macOS 通过 `renameatx_np` 的 `RENAME_EXCL` 实现无覆盖发布。Windows 检查文件身份和私有权限。文件系统的系统调用封装在 `fs::sys`。

`Pin` 保存文件身份、大小、时间戳和首次读取的 SHA-256。再次检查时元数据一致就复用摘要，元数据变化时核对身份和字节。托管状态另有目录和权限记录。锁文件、配置、索引和状态通过 `atomic_publish` 发布，区分无覆盖创建和替换预期目标。Linux 无覆盖创建使用 `renameat2(RENAME_NOREPLACE)`。测试通过 `fault-injection` 在指定次数的重命名前注入失败。

## 包与运行计划

[清单规范](manifest.md)定义 format 4 的包结构。宿主在内存中读入有界 ZIP，核对条目、摘要与平台。安装、索引和信任校验共享快照中已解析的清单和已检查的原生依赖。托管存储把验证后的内容写入私有内容寻址目录，后续读取核对对象地址、清单和文件身份。

计划根据 Host 身份、配置和所选包解析依赖、冲突与贡献顺序。停用的 mod 不参与初始化。`mod.lock` 记录计划的规范序列化。启用前核对当前 generation、锁和输入身份，输入变化后要求显式重新生成。

## 加载与请求

候选分支的 `cm-codex` 经 `cm-cli` 启用 `cm-runtime/shared-host`。[入口](../crates/cm-codex/src/commands.rs)先处理安全模式与管理命令，常规启动才创建 `Hub`。主程序准备计划，检查私有目录、加载环境和原生包。仅启用原生 mod 时才从同一程序包启动一个 [`cm-mod-host`](mod-host.md)。工作进程按依赖顺序初始化，工具执行、用户审批和最终安全检查由主程序负责。缺件或握手失败时停止加载，禁止退回主进程直接加载。

加载器用 `object` 校验 ELF、Mach-O 或 PE，核对目标架构、动态依赖和系统版本。Linux 拒绝 RPATH 与 RUNPATH，将通过验证的字节写入封存的 memfd。仅 `loader::dl::linux` 用 `/proc/self/fd/<n>` 交给动态加载器。macOS 验证本机切片、依赖与加载路径。macOS 和 Windows 在 CM home 的 `snapshots` 下为每次加载创建单独的副本，安装目录中的原文件可以替换。

工作进程核对 `cm_mod_entry` 返回的函数表和实际注册，再调用可选的 `on_load`。同一会话的原生代码共享工作进程和用户权限，仍须信任代码来源。已加载的库保留到进程退出，退出实例后的回调通过弱引用失效。macOS 的原生回调在线程备用信号栈上记录故障。仅在证据能定位具体 mod 时才自动停用它。

```mermaid
sequenceDiagram
    participant UI as 调用方
    participant Hub as 请求中枢
    participant Mod as cm-mod-host 与实例队列
    UI->>Hub: Turn.dispatch
    Hub-->>UI: Request
    Hub->>Mod: Service
    alt 正常完成
        Mod-->>Hub: complete
        Hub-->>UI: 结果
    else 父作用域结束或超过期限
        Hub-->>UI: Cancelled 或 Timeout
        Hub->>Mod: Cancel（已开始的请求）
    end
```

同一实例默认等待前一个请求完成后才派发下一个请求。显式允许重入后，最多同时执行四个回调。每个实例最多接受 1024 个未完成请求。所有实例共享一个 Tokio runtime、两个异步工作线程和至多四个阻塞工作线程。定时回调与超时共用 Tokio 计时器。原生回调不占用界面线程，调用方可在等待结果时继续处理事件。

取消或丢弃 Thread、Turn、Request 会终止对应的未完成请求。中枢只接收一次结果，忽略迟到或重复的完成。取消不会强制中止正在执行的原生代码。后台和定时服务也遵守实例并发限制，协议见 [ABI](abi.md#requests)。

## 验证

快速检查与构建库共用 `xtask/src/ci/rust_tests.rs` 的执行与报告检查。前者按原有包和特性分组，在主仓库单独执行文档测试。后者在 compile 绑定包身份、二进制和辅助文件，test 只接受已核验的 nextest 预构建清单。主仓库 CI 检查同样拒绝通过 nextest 间接编译 Codex CLI。测试报告、程序复用和 Host 冒烟分别记录，详见 [测试证据](../CONTRIBUTING.md#测试证据和程序复用)。

`tests/support` 提供临时 home、Host 身份、Responses API mock 和示例库构建辅助。`cargo nextest run --locked -p cm-runtime --test runtime` 实际打包、加载并调用 `tests/mods/example-tool`。安全回归集放在 `security` 模块，`cargo xtask lint` 检查禁用测试的标记。

`cargo bench -p cm-runtime --bench runtime` 先预热，再测量七次实例加载与七组各 200 次串行 echo 往返。报告分别取加载耗时和每组平均往返耗时的中位数，单位为纳秒，排除编译和打包时间。PR 的 Linux x64 检查生成 `runtime-benchmark-linux-x64`，其中的 `change_percent` 按当前值除以[托管基线](../benchmarks/runtime-linux-x64.json)再减一计算百分比。正数表示耗时增加。基线保留工作流链接、候选提交和实际测试的合并提交。单次运行可能受共享 runner 负载影响。

[开发与验证](../CONTRIBUTING.md)
