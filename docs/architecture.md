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

## 包与运行计划

外部 mod 包采用 format 3 和 `.cmod` ZIP 归档。读取限制路径、文件数量和字节数，核对清单、平台声明、载荷摘要、资源摘要和二进制结构。托管存储把验证后的内容写入私有内容寻址目录，读取时对照对象地址、清单和文件身份。

计划根据绑定的 Host 身份、有效配置和所选包解析依赖、冲突与贡献顺序。`mod.lock` 记录计划的规范序列化，输入变化后要求显式重新生成。锁记录用于核对准备结果。托管状态与当前 generation 关联，更新前重新校验输入和对象标识。

## 验证

`tests/support` 提供临时 home、Host 身份夹具、Responses API mock 和测试库构建辅助。`tests/mods` 保存单测使用的测试库，M0 的样例动态库用于检查构建缓存。 [开发与验证](../CONTRIBUTING.md)
