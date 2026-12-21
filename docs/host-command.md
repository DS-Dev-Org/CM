# 核对 Host 构建命令

在主仓[手动 Host 测试](ci-performance.md#手动选择构建库)中固定源码 SHA 和平台，选择 `compile` 与 `rebuild`。标准和 mbx 分别取证。按调度结果找到构建库的运行、尝试和作业，核对 `cm-test-report-运行号-尝试号` 工件摘要，打开其中的 `cache-report.json`。

在 `compiler_runs` 找到 `units = ["host"]` 的记录。[编译计数入口](../xtask/src/ci/build/meter.rs)在进程启动成功后写入 `host_command`。外层 `status` 区分运行中、成功和失败。要核对成功产物，还应确认 `status = passed`、`programs.host.action = compiled` 和 `programs.host.sha256`。若为 `restored`，应追溯生产该程序的原始运行。启动失败不会新增记录。

## 记录内容

`host_command.status = recorded` 表示[命令解析](../xtask/src/ci/build/meter/host_command.rs)识别了以下输入。

| 字段 | 取值与来源 |
| --- | --- |
| `program`、`action`、`locked`、`profile`、`package`、`bin` | [Host 配方](../xtask/src/ci/build/recipe/host.rs)生成的 `cargo` 或 `mbx`，以及 `build --locked --release -p codex-cli --bin cm` |
| `explicit_target` | 实参 `--target` 的值。当前只有 macOS x64 显式指定 `x86_64-apple-darwin`。其余为 `null`，不能据此推定 rustc 的实际目标 |
| `timings` | [计时入口](../xtask/src/ci/build/timings.rs)是否在启动前追加了 `--timings` |
| `rustup_channel` | 命令请求的三段数字工具链版本，当前上游锁定 `1.99.1`。未设置时为 `null`。工具探测结果另见 `build_inputs.host.inputs` 下的 `upstream/rustc` 和 `upstream/cargo` |
| `release_overrides` | 命令明确设置的 release 覆盖项，未设置的字段省略。当前为 `debug="0"`、`lto="false"`、`strip="symbols"` |

新增字段仅保留已识别的值。遇到未知程序、参数组合、工具链格式或 release 覆盖值，只输出 `{"status":"unrecognized"}`，不影响命令执行。原始参数列表、路径、凭据和其他环境值均不写入 `host_command`。

## Linux x64 的手动链接取证

从主仓 `main` 的手动入口指定已审查的完整源码 SHA，选择 `linux-x64`、`standard`、`compile`、`rebuild`，套件留空。仅在对应的只读 `ci-test` 作业中，为 Rust 1.99.1 的 Host 调用启用[采样](../xtask/src/ci/build/meter/host_link.py)。复用原有 250 毫秒的链接采样，不修改编译命令、环境覆盖或编译缓存。手动运行仍会编译其他单元。

对照调度记录、工作流提交、运行号、尝试号和报告工件摘要，检查同次 `compiler_runs` 的 `host_link`。

- `status = observed` 表示在本次 Cargo 子树观测到唯一的 `cm` 链接。采样前后核对父子关系、启动时间和程序文件身份，允许 GCC 通过 `collect2` 启动后端。驱动和后端的 `-o` 须指向该 rustc 调用的目标文件。初始无旧产物，结束时目标文件与最终 `cm` 须为同一文件，且 `output_sha256` 与 `programs.host.sha256` 一致。
- `output_seen = true` 表示在采样期间见过目标文件，所见设备号和 inode 均与结束时一致。若文件直到链接结束才出现，`output_seen = false`，只能核对输出参数与结束时的文件。两种情况都无法排除两次检查之间的替换或再次写入，不能据此证明最终字节完全来自该次链接或判定已对齐。
- `rustc`、`driver`、`backend` 各自记录名称、数字版本和 SHA-256。采样结束后，仅对固定工具链和系统目录中与采样映像匹配的工具独立查询版本。探测前后按设备号、inode、大小和时间戳核对身份。进程参数不参与版本探测。未显式传入目标时，`target` 取已匹配的 rustc 本机目标 `x86_64-unknown-linux-gnu`。
- `target_explicit`、`opt_level_3`、`codegen_units_4`、`strip_symbols`、`lto_off`、`fuse_ld_lld`、`icf_safe`、`pack_relative_relocs` 仅表示对应参数是否出现。最后一项识别后端的 `-z pack-relative-relocs` 和 `-zpack-relative-relocs` 两种写法。缺少显式参数时不推断默认值。两层过滤只输出固定字段，不读取响应文件。
- `status = unverified` 表示证据不足。按 `reason` 区分缺少后代链、匹配不唯一、工具未匹配、参数无法确认、输出不符或采样不可用。短时进程、分离的缓存服务和文件复制都可能导致缺测。字段缺失或未核实时，不能据此判断对齐。采样结果不决定编译退出状态。

## 还需核对的证据

锁定上游 [e238de1 的 release 配置](https://github.com/openai/codex/blob/e238de1bcd1053af0d24da373a37391f5dd4df63/codex-rs/Cargo.toml)指定行表、ThinLTO、4 个代码生成单元和 `strip=false`。当前 Host 配方仍传入上表的三项覆盖。最终编译设置还需核对 Cargo 合并配置后的 rustc 参数。

`compiler_runs[].driver` 只区分 Cargo 和 mbx。上述观测只覆盖手动 Linux x64 GNU 构建。仍须按目标核对 MSVC 条件配置、macOS 的 `packed`、Linux musl x64 附加的 LLD 参数及 ARM64 的差异。仅凭 PATH 探测、缓存命中或上游脚本无法完成这项核验。
