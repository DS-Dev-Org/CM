# 核对 Codex 发行输入

Linux x64 快检的 `cargo xtask upstream check` 核实 `upstream.toml` 指定的标签与提交，应用并复查补丁，再从该次临时检出的 Git 对象读取发行输入。作业日志中的 JSON 记录上游 `commit`、补丁后 `patched_commit` 和六个目标的 `targets`。保留报告时同时记录 CM 的基线与候选、快检运行号、尝试号和作业。

| 来源 | 报告内容 |
| --- | --- |
| `codex-rs/rust-toolchain.toml` | `toolchain.channel` 和文件名 |
| `codex-rs/Cargo.toml` | `release` 保留原始表，`profile_diff` 按字段列出补丁前后的值和文件名。出现差异时检查失败 |
| `codex-rs/.cargo/config.toml` | 分列 MSVC 的通用和目标专用 Rust 参数、对应 C 编译参数及全局分配器配置 |
| `.github/workflows/rust-release.yml` | macOS 与 Linux 的 Cargo 目标、主包命令、提交标记表达式与调试信息覆盖。Linux 的 bwrap 在主包命令前单独定稿 |
| `.github/workflows/rust-release-windows.yml` | Windows 的目标、主包命令、提交标记表达式与 x64 SQLite 选项 |
| `.github/scripts/install-musl-build-tools.sh` | 按目标记录 musl GCC 驱动候选、C 和 C++ 参数，以及目标和发行开关共同选中的 Rust 链接参数 |

在 `rust-v0.175.0` 上，两个 macOS 目标的 `profile.split-debuginfo` 为 `packed`，两个 Linux 目标为 `off`。只有 Linux x64 的 `platform.rustflags` 追加 LLD、ICF 和相对重定位选项。快检用例 `reports_pinned_release_inputs_and_profile_drift` 在隔离仓库中将 LTO 从 `thin` 改为 `false`，要求报告指出 `codex-rs/Cargo.toml` 的 `profile.release.lto` 并拒绝该差异。

提取器只读取锁定版本的 Cargo 主包入口和已识别的脚本片段，不执行上游脚本。升级时须复核条件、目标和命令。空差异表只说明补丁保留了清单中的发行配置。CM 现役 Host 仍沿用自身的环境覆盖和 Linux GNU 目标。编译器实际收到的参数、链接驱动与后端版本须由对应构建库另行取证。
