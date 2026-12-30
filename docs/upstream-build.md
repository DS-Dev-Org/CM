# 核对 Codex 发行输入

Linux x64 快检的 `cargo xtask upstream check` 核实 `upstream.toml` 指定的标签与提交，应用并复查补丁，再从该次临时检出的 Git 对象读取发行输入。作业日志中的 JSON 记录上游 `commit`、补丁后 `patched_commit` 和六个目标的 `targets`。保留报告时同时记录 CM 的基线与候选、快检运行号、尝试号和作业。

| 来源 | 报告内容 |
| --- | --- |
| `codex-rs/rust-toolchain.toml` | `toolchain.channel` 和文件名 |
| `codex-rs/Cargo.toml` | `release` 保留原始表，`profile_diff` 按字段列出补丁前后的值和文件名。出现差异时检查失败 |
| `codex-rs/.cargo/config.toml` | 分列 MSVC 的通用和目标专用 Rust 参数、对应 C 编译参数及全局分配器配置 |
| `.github/workflows/rust-release.yml` | macOS 与 Linux 的 Cargo 目标、主包命令、提交标记表达式与调试信息覆盖。Linux 的 `platform.workflow_inputs` 还记录工作流指定的 Zig 版本、全局与目标专用的 AWS-LC 环境变量、bwrap 预编译和精简命令及 `CODEX_BWRAP_SHA256` 的计算来源 |
| `.github/workflows/rust-release-windows.yml` | Windows 的目标、主包命令、提交标记表达式与 x64 SQLite 选项 |
| `.github/scripts/install-musl-build-tools.sh` | 按目标记录 musl GCC 驱动候选、C 和 C++ 参数，以及目标和发行开关共同选中的 Rust 链接参数。`platform.native` 分列 Zig 包装命令、目标变量、CMake 输入、OpenSSL 与 libcap 的 C 编译器以及 Cargo 链接器 |

Linux 发行工作流声明安装 Zig，并安排先编译和精简 bwrap，再对精简后的字节计算摘要并传给主程序。下表按 [锁定的 musl 脚本](https://github.com/openai/codex/blob/e238de1bcd1053af0d24da373a37391f5dd4df63/.github/scripts/install-musl-build-tools.sh) 解释 `platform.native` 的静态输入。

| 字段 | 条件与来源 |
| --- | --- |
| `zig_when`、`zig_includes` | `command -v zig` 成功时才使用报告中的 Zig C 与 C++ 包装命令。两份包装脚本把指向 `/usr/include` 或其子目录的 `-I path` 和 `-Ipath` 改为 `-idirafter`，让目标头文件优先。缺少 Zig 时脚本另走 GCC 分支 |
| `dependencies.libcap` | 锁定脚本指定 libcap 2.75 和源码包的预期 SHA-256。仅在目标前缀下缺少 `lib/libcap.a` 时下载、校验和构建，指定 `AR=ar`、`RANLIB=ranlib`。OpenSSL、libcap 的 C 编译器和 Rust 链接驱动均引用 `${musl_linker}`，候选顺序见 `platform.linker_candidates` |
| `dependencies.PKG_CONFIG_*` | 脚本设置 `PKG_CONFIG_ALLOW_CROSS=1`。全局 `PKG_CONFIG_PATH` 先放 libcap 的 pkg-config 目录，原路径非空时追加到末尾。带目标后缀的 `PKG_CONFIG_PATH` 和 `PKG_CONFIG_LIBDIR` 只引用该目录。目录表达式随 `tool_root` 区分 x64 与 ARM64 |
| `dependencies.sysroot_probe` | `sysroot` 初始为空。Zig 分支按目标调用 `-print-sysroot`。只有结果非空且不等于 `/` 时，脚本才分别导出 `BORING_BSSL_SYSROOT` 和 `PKG_CONFIG_SYSROOT_DIR` 的全局及目标专用值。两处判断各自保存在对应字段的 `when` 中 |

在 `rust-v0.175.0` 上，两个 macOS 目标的 `profile.split-debuginfo` 为 `packed`，两个 Linux 目标为 `off`。只有 Linux x64 的 `platform.rustflags` 追加 LLD、ICF 和相对重定位选项。快检用例 `reports_pinned_release_inputs_and_profile_drift` 在隔离仓库中将 LTO 从 `thin` 改为 `false`，要求报告指出 `codex-rs/Cargo.toml` 的 `profile.release.lto` 并拒绝该差异。

提取器只读取锁定版本的 Cargo 主包入口和已识别的脚本片段，不执行上游脚本。升级时须复核条件、目标和命令。空差异表只说明补丁保留了清单中的发行配置。CM 现役 Host 仍沿用自身的环境覆盖和 Linux GNU 目标。编译器实际收到的参数、链接驱动与后端版本须由对应构建库另行取证。

## 升级时如何复核

1. 保存旧版快检的 JSON 和来源，逐文件比较上表六个输入在旧、新锁定提交中的差异。检查工作流是否仍调用原来的 musl 脚本。六端的 `primary.binaries` 依次为 `codex`、`codex-code-mode-host`、`codex-exec-server`、`codex-responses-api-proxy`。只有 Linux 两端还在末尾列出单独编译的 `bwrap`。
2. 在 GitHub Actions 的 Linux x64 快检核对 `cargo xtask upstream check`。下列变化会阻断对齐，错误给出锁定提交、来源文件和失败项。按来源查看原始变更，避免把未知参数值带入诊断。

| 变化 | 核对内容 |
| --- | --- |
| 脚本缺失 | 两份工作流、musl 脚本能从新提交读取，Linux 安装步骤仍引用该脚本 |
| 目标丢失 | 两份矩阵分别核对 macOS、Linux musl 及 Windows MSVC 的 x64 和 ARM64 三元组。重复或额外目标按矩阵位置报告，等量替换时指出缺少的已知目标 |
| 未知参数 | 主包的 `build_args`、Cargo 命令、bwrap 编译命令、MSVC 两层 `rustflags` 和 Linux 的 `link_flags` 及其导出 |
| 工具替换 | musl GCC 的探测、赋值及向 Cargo 导出的变量，Zig 可执行文件的赋值，x64 的 LLD 选项和 MSVC 的链接器覆盖 |

3. 识别出合法改动后，同步更新[提取逻辑](../xtask/src/upstream/release.rs)、[升级核对规则](../xtask/src/upstream/release/upgrade.rs)和[隔离用例](../xtask/src/upstream/tests/upgrade.rs)。用例在临时上游仓库中创建新提交和标签，保留原检出，断言检查拒绝新输入并指出来源。即使是等效的脚本改写，也要先核对匹配到的片段。
4. 复查同一候选的 `rust-tests-linux-x64` 工件，确认 JUnit 中 `upstream::tests::upgrade` 下六项和原有 profile 差异用例均已执行并通过。再检查真实上游报告的提交、六个目标与 `profile_diff`，保存作业链接和工件摘要。按目标另行复验实际构建命令和工具版本。
