# 核对 Host 构建与复用

在主仓[手动 Host 测试](ci-performance.md#手动选择构建库)中使用同一源码 SHA、平台、阶段和复用模式，分别取标准库和 mbx 的运行。核对派发记录中构建库、工作流、运行、尝试、作业与请求来源，再核对 `cm-test-report-运行号-尝试号` 的摘要和其中的 `cache-report.json`。标准和 mbx 的记录只在所属流水线有效。

## 从来源追到程序

1. `sha` 与 `host_release.cm` 是 CM 候选。上游锁定值为 `host_release.upstream`。按清单顺序应用补丁后，核对独立检出的 HEAD、同步引用、补丁回导和最终树。把该 HEAD 写入 `STABLE_GIT_COMMIT`。`tree` 是这次补丁树。修改采样开关或报告字段不应改变标记。
2. [上游提取](upstream-build.md)读取锁定版工具链、profile、平台配置和脚本。对照 [Host 配方](../xtask/src/ci/build/recipe/host.rs) 和 `host_release.command` 中的有效 profile、显式目标及 C 编译环境。遇到继承的发行或链接覆盖应追查注入源。不可用测试配置抵消发行设置。
3. 检查 `build_inputs.host.inputs` 下的 `upstream/command`、`upstream/link`、`upstream/STABLE_GIT_COMMIT`、`upstream/tree`、`upstream/.cargo/config.toml`。另对照编译器、Cargo、锁文件、源码与补丁的指纹。只在取证端比较允许的差异，禁止改写产物、指纹或跨流水线使用旧记录。
4. 在 `compiler_runs` 中查 `units = ["host"]`。要求单次启动、`host_command.status = recorded`、`status = passed`，并核对 `programs.host.action = compiled` 及程序 SHA-256。遇到 `restored` 必须追溯原生产者。只保留已知参数和工具字段，禁止复制凭据、响应文件或原始环境。
5. [命令样本](target-commands.md)可单独核验配置合并。实际程序须另核对同次链接产生的文件身份、架构、符号和工具。主机环境中的工具清单只说明可选工具，尤其在 GNU 上需区分系统 ld 和 Rust 工具链中的 rust-lld。

## 差异表

程序与独立符号的核对方法见[定位步骤和补发样例](release-symbols.md)。

| 范围 | 官方输入 | CM 的处理及原因 |
| --- | --- | --- |
| 共用 | `--release --target … --timings`，ThinLTO、行表、4 个代码生成单元、关闭提前 strip | 沿用上游 profile，额外用 `--locked -p codex-cli --bin cm` 固定锁文件与集成目标，减少无关程序 |
| Windows | MSVC 静态 CRT、8 MiB 栈，ARM64 保留专属链接选项 | Cargo 合并平台配置。两端设置 NTLM，x64 限定 SQLite 处理。额外传入 `/Brepro` 保持 PE 链接可重建 |
| macOS | packed，ARM64 原生和 x64 交叉目标 | 保留平台配置与独立 dSYM。系统 Git 用于获取锁定的子模块 |
| Linux | 官方目标为 musl，只有 x64 使用附加 LLD 选项 | 现役 GNU 入口保留主进程加载和固定的上游时间戳。musl 样本单独核对，M1-18 复验切换后的实包 |
| 包装器 | Cargo | 标准库通过 sccache 包装 rustc，mbx 使用独立命令和存储。Linux 标准库的资源宏使用方按下述规则保留时间输入。逐项比较相同的发行输入，保留各自的流水线、工具和产物来源 |

## 链接器证据

`host_link.flags` 与 `host_link.link` 来自本次构建的 rustc 调用和实际链接命令。核对工具身份、有效参数以及 `host_symbols.before` 和最终程序的同源标识。只保留白名单字段。Linux GNU x64 的 `host_release.tools.rust-lld` 必须由上游 Host 工具链查询，且与 `host_link.link.ld.sha256` 相同。原生 ARM64 使用系统 GNU ld。切换发行工具时重新核对版本、命令和配置来源。

## 依赖路径

Host 可能将依赖源码路径编入运行文件。对照 `host_release.cargo_home_sha256` 和 `build_inputs.host.inputs["upstream/cargo_home"]`。两者记录 Cargo 目录名的 SHA-256，不写入原始路径。相同目录的同一输入仍可匹配。冷构建使用独立目录，不能从常规目录的指纹继承程序或验收结果。目录变化只影响 Host 的这一项输入。

## 资源时间

[sccache 0.21.0](https://github.com/mozilla/sccache/blob/v0.21.0/src/cmdline.rs#L301-L318) 会从编译请求移除 `SOURCE_DATE_EPOCH`。通过 [Linux Host 包装脚本](../xtask/src/ci/build/recipe/host-sccache.sh)，收到 `--extern rust_embed=…` 的使用方直接调用同一 rustc，保留固定上游提交的时间。其余请求仍交给原 sccache。脚本摘要同时进入 `host_release.epoch_wrapper` 与 `build_inputs.host.inputs["upstream/epoch_wrapper"]`。脚本变化只影响对应 Host。

升级包装器时对照同一份资源的直接编译、原包装器和修正路径。先校验锁定依赖，再更换时间输入，核实嵌入的创建和修改时间均跟随输入。完整冷构建还须对照实际程序摘要、架构和符号标识。
