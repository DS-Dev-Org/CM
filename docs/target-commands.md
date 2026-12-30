# 逐目标命令取证

在标准构建库的只读验证分支中固定 CM 和 Codex 的提交。用 [target_command.py](../xtask/src/ci/target_command.py) 建立无第三方依赖的临时 Cargo 包，复制锁定版的 `.cargo/config.toml` 和 `[profile.release]`，安装指定版本 Rust 与该目标标准库。仅运行工具链和本次生成的程序，不执行上游脚本。使用 `cargo rustc --locked --target <目标> --release --timings -vv --bin cm_probe -- --print=link-args` 核对最终 rustc 参数、链接指令和实际执行架构。仅适用于发行配置解析，Host 验收须独立记录程序、符号及加载行为。

- Linux 在对应架构的 Ubuntu 26.04 上选择 musl GCC。核对上游发行开关，只给 x64 加上脚本中的链接参数。根据进程的成功执行记录核对实际后端，保留工具名、数字版本和文件摘要。ARM64 不继承 x64 的 LLD、ICF 或紧凑重定位选项。
- Windows 保持 Cargo 的 MSVC 通用与目标专用配置。读取实际调用的 Visual Studio 链接器版本资源，记录栈参数出现次数、CRT、ARM64 专用标志和 PDB 是否存在。PDB 身份另按符号交付规则核对。
- macOS 使用工作流的 packed 设置。原生目标核对 Mach-O 中记录的链接器版本。x64 在 ARM64 上编译，通过兼容层执行。附加 `-Wl,-dependency_info,cm-ld.dat` 确认该次 ld 的依赖记录，核查默认驱动解析的 x64 链接器与 Xcode 选中的文件相同，并查询该文件版本。这个诊断选项只用于命令样本。两端均要求产出 dSYM。
- 工件仅保存已知参数、来源、版本、摘要和结论。原始环境、响应文件和工具输出均不上传。未知选项的脱敏有独立断言。拿不到实际命令或工具记录时中止核对。

运行 `python3 -I -B xtask/src/ci/target_command.py ../reference <目标>` 的工作流只用于隔离的托管验证。Windows 用 `python`。Linux 作业还安装 `musl-tools`、`lld` 和 `strace`。按运行、尝试、作业和工件摘要追溯每个目标，忽略没有启动的作业。
