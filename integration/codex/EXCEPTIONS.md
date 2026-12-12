# 补丁例外

每行登记一个例外。记录补丁名、上游文件路径、hunk 新文件的起始行，以及保留该改动的原因。没有文本 hunk 的文件改动使用行号 0。

Cargo 生成的 `codex-rs/Cargo.lock` 可以用 `*` 登记指定补丁中的整个文件。

| 补丁 | 文件 | 起始行 | 原因 |
| --- | --- | --- | --- |
| 0001-Connect-the-CM-host-hooks.patch | codex-rs/cli/Cargo.toml | 7 | 更新 Cargo 默认可执行文件名 |
| 0001-Connect-the-CM-host-hooks.patch | codex-rs/cli/Cargo.toml | 10 | 生成名为 cm 的产品二进制 |
| 0001-Connect-the-CM-host-hooks.patch | codex-rs/cli/Cargo.toml | 55 | 同一文件加入 CM 集成 crate 依赖 |
| 0001-Connect-the-CM-host-hooks.patch | codex-rs/cli/src/main.rs | 144 | 把 cm-cli 的管理命令接入上游 Clap 命令表 |
| 0002-Resolve-the-Windows-CODEX_HOME-drive-path.patch | codex-rs/utils/home-dir/Cargo.toml | 14 | Windows 目录句柄路径查询需要对应的 Windows API |
| 0002-Resolve-the-Windows-CODEX_HOME-drive-path.patch | codex-rs/utils/home-dir/src/lib.rs | 43 | 处理 Windows 目录已打开时的 DOS 路径规范化失败，对应上游问题 #45871 |
| 0002-Resolve-the-Windows-CODEX_HOME-drive-path.patch | codex-rs/utils/home-dir/src/lib.rs | 76 | 从已打开的目录句柄读取路径，并验证它所在的本地卷 |
| 0004-Refresh-the-upstream-Cargo-lock.patch | codex-rs/Cargo.lock | * | Linux x64 托管作业使用 Cargo 生成的集成依赖锁 |
| 0005-Connect-CM-extension-points.patch | codex-rs/Cargo.lock | * | 由 Cargo 为 CM Host 与 TUI 重新生成依赖锁 |
| 0005-Connect-CM-extension-points.patch | codex-rs/core/src/tools/parallel.rs | 385 | 删除旧的空分发调用，实际调度移到取得并行锁之前 |
| 0005-Connect-CM-extension-points.patch | codex-rs/tui/src/app_event.rs | 367 | 在 AppEvent 枚举中承载异步命令回调 |
| 0005-Connect-CM-extension-points.patch | codex-rs/tui/src/chatwidget/slash_dispatch.rs | 694 | 为内置命令穷尽匹配提供无法解析的扩展命令诊断 |
| 0005-Connect-CM-extension-points.patch | codex-rs/tui/src/chatwidget/slash_dispatch.rs | 1434 | 为队列穷尽匹配补齐扩展命令分支 |
| 0005-Connect-CM-extension-points.patch | codex-rs/tui/src/slash_command.rs | 91 | 在 SlashCommand 枚举中承载运行时名称并排除静态枚举 |
| 0005-Connect-CM-extension-points.patch | codex-rs/tui/src/slash_command.rs | 174 | 从扩展命令变体读取注册的名称 |
