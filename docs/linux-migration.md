# Linux 原生 mod 从 GNU 迁移到 musl

本分支独立验证共享工作进程、作者重建和旧安装的只读检查。正式 Host 尚未切换。普通 `cm` 在另一版 Host 的托管目录上会拒绝绑定。请保留完整的旧程序包和原目录。

## 先核对两种目标

| 包名后缀 | 旧安装声明的目标 | 需要重建的目标 |
| --- | --- | --- |
| `linux-x64.cmod` | `x86_64-unknown-linux-gnu` | `x86_64-unknown-linux-musl` |
| `linux-arm64.cmod` | `aarch64-unknown-linux-gnu` | `aarch64-unknown-linux-musl` |

同一版本重建后文件名可以完全相同。分目录保存并核对完整目标和 SHA-256。只含数据的 `-any.cmod` 不需要重编，仍须核对版本和 API。不要把原生包改名为 `-any.cmod`。

## 使用旧版的用户

1. 在原安装下使用配套的 `cm mod list` 和 `cm mod list --json` 核对代次、启用状态及 `mods.<id>.metadata.binary.target`。记录要保留的 mod 版本。退出使用该目录的全部会话。
2. 私下保管完整的旧程序包和托管目录副本，包括 `current`、`generations/`、`store/`、`config/`、`secrets/` 和 `state/`。系统密钥服务中的值不在副本里。不要把这些文件贴到问题报告里。
3. 读取重建提示时，`actual` 对应已装包，`expected` 对应所需目标。把 mod ID、这两个目标和版本交给作者。在配套的 musl 版正式可用前继续使用旧版。用户无需安装编译器、兼容层或修改系统加载器。
4. 正式切换时，用独立的新目录和完整的同版程序包核对安装。以 x64 为例，执行 `cm mod install ./translate-0.1.0-linux-x64.cmod`，再用 `cm mod list --json`、`cm mod doctor` 和 `cm mod config translate` 核对结果。状态恢复须按对应版本的迁移步骤另验。回退时整套恢复旧版本和原数据，避免混用程序、工作进程及加载器。

## 整版回退

关闭使用新目录的所有会话，确认工作进程已退出。单独保存新版本产生的数据。恢复旧版安装时，选回同一版本的完整程序目录和切换前配套的数据目录。保持已登记的绝对路径，核对清单摘要、可执行文件及 `current` 的 Host 身份。旧版没有工作进程时也不要从新版复制单个组件。程序、设置、密钥或状态有一项无法核实，就停止切换并保留两份目录。

用旧版程序执行 `cm mod list --json`，核对代次、目标、启用状态和版本。通过 `cm mod config translate` 检查非敏感设置及密钥遮盖，再通过 mod 的正常功能确认原状态。不要把新目录直接覆盖到旧目录。`cm mod rollback` 用于同一安装中的代次恢复，不能切换整版程序。

[独立演练](../xtask/src/ci/whole_rollback.py)只在临时目录选择已核验的两套安装，检查被替换的成员、跨版目录和整组回退。正式发行包仍需单独验证，包括与系统密钥服务的配对。

## 作者重建

在目标架构的工具链环境准备对应的 Rust musl 目标和匹配的动态 musl 链接器。使用与本分支匹配的 SDK 和 `cargo-cm`。原生库由作者工具按目标动态链接。请勿用 GNU 版 `.so` 代替，或手改生成的 `[binary]`。保持原有 ID、版本、设置及状态声明，涉及状态格式变更时另行提供迁移方案。

以下命令适用 [translate 示例](../examples/mods/translate/README.md) 的 x64 构建。ARM64 在对应机器上改用 `linux-arm64` 文件。每个目标单独打包，作者可只提供实际支持的目标。

```sh
cargo cm test
cargo cm pack
cargo cm check translate-0.1.0-linux-x64.cmod
```

检查生成的 `mod.toml`，确认 `binary.target` 与上表一致，没有 `glibc_min`。即使目标字符串正确，依赖 `libc.so.6` 的旧载荷也会被拒绝。

## 识别只读检查的结果

独立验收程序在单独绑定的 musl 管理进程中使用原安装和独立指定的旧程序路径。它只允许 `cm mod list` 及其 JSON 形式。普通绑定、安装和启停不会进入这条路径。程序包身份、代次或已装对象不匹配时先排查完整性，切勿编辑 `current` 或替换 `store/` 下的文件。

- 文本列出 mod、相对路径、`binary.target` 和目标工具链。JSON 中的 `mods.<id>` 给出 `rebuild_required`、`file`、`actual`、`expected` 和 `next_action`。非标准载荷名只显示声明文件。
- 纯数据包显示 `rebuild_required = false`。这项检查不加载原生代码，不读取设置值和状态内容，也不会替用户迁移这些数据。
- 若直接用新程序打开旧目录看到 `host_identity`，应回到配套的旧程序检查。正式版没有开放上述跨版本诊断入口。
