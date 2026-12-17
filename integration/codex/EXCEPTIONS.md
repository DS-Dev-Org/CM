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
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/Cargo.lock | * | 由 Cargo 记录集成层使用的历史、协议、按键和序列化依赖 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/core/src/session/turn.rs | 3259 | 将包装后的模型配置传给已有模型客户端 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/core/src/session/turn.rs | 3262 | 将本次采样的推理配置传给已有模型客户端 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/core/src/session/turn.rs | 3514 | 在完整条目到达时结束该条目的异步分批投递 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/core/src/session/turn.rs | 3947 | 仅向当前条目的观察者投递文本增量 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/history/src/lib.rs | 81 | 给仅供历史使用的元数据添加可选的改写记录，兼容旧会话 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/tui/src/chatwidget/streaming.rs | 692 | 异步显示结果返回前为无增量的条目创建可替换的单元格 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/tui/src/chatwidget/streaming.rs | 718 | 保留等待替换的条目身份，避免重复追加回复 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/tui/src/history_cell/messages.rs | 610 | 转录单元格保存只用于显示的另一版本 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/tui/src/history_cell/messages.rs | 665 | 普通单元格默认没有其他版本 |
| 0007-Connect-CM-model-IO-layers.patch | codex-rs/tui/src/history_cell/messages.rs | 678 | 切换转录视图的文本版本并保留条目标识和渲染上下文 |
| 0009-Record-the-Linux-OpenSSL-dependency-for-cm-codex.patch | codex-rs/Cargo.lock | * | Cargo 为 cm-codex 记录 Linux 所用的 openssl-sys 依赖，沿用上游锁定版本 |
| 0010-Connect-CM-security-settings-and-protect-runtime-pat.patch | codex-rs/rollout/src/policy.rs | 138 | 仅持久化字段完整的 CM 自动批准事件。rollout 直接调用 cm-codex 会形成循环依赖，普通警告仍按上游策略处理 |
| 0012-Connect-CM-theme-styles.patch | codex-rs/Cargo.lock | * | Cargo 为 cm-runtime 登记固定版本的帧交换、字符格和 Unicode 依赖 |
| 0014-Record-CM-macOS-Keychain-dependency.patch | codex-rs/Cargo.lock | * | Cargo 为 cm-runtime 记录 macOS 钥匙串依赖，沿用上游锁定的 security-framework 版本 |
