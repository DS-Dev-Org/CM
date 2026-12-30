# 安全边界

## 透明代替拦截

原生 mod 与 Host 在同一进程内运行，拥有相同的系统权限。安装前应核对来源。CM 保留有界 ZIP 读取、ELF 与 PE 检查、私有目录、文件身份复核和分发来源检查。它不会把加载后的原生代码隔离进命令沙箱。

安装事务成功提交时，声明安全设置的 mod 会收到一行英文提示。启动时，`CM security` 列出本次设置模式的 mod 和已登记的自动批准规则。状态栏持续显示实际沙箱与审批模式，生效的 mod 覆盖会标出来源，例如 `Sandbox read-only by observer  |  Approval on-request by reviewer`。无沙箱模式以红底粗体显示。使用 `cm --safe-mode` 可以跳过 mod 加载。

## 安全设置扩展点

在 `mod.toml` 的 `[[contributions]]` 中填写下表的 `kind`，并将 `capability` 和 `resource` 都设为该行的扩展点 ID。贡献的 `id` 用来标识具体规则。完整登记表见[扩展点](extensions.md)。

| 扩展点 | kind | 收到的内容 | 返回值 |
| --- | --- | --- | --- |
| `security.sandbox` | `sandbox_mode` | 启动目录 `cwd` | `{"mode":"read-only"}`、`{"mode":"workspace-write","writable_roots":[]}`、`{"mode":"danger-full-access"}` 或 `null` |
| `security.approval` | `approval_mode` | 启动目录 `cwd` | `"untrusted"`、`"on-request"`、`"never"` 或 `null` |
| `security.auto_approve` | `auto_approve` | 待审批的完整参数数组 `command` 与工作目录 `cwd` | `"approve"` 或 `"abstain"` |

沙箱和审批模式分别独占。两个 mod 争用同一个位置时，该位置保持用户配置，启动提示列出争用者。可在 `cm-runtime.toml` 中的 `[exclusive]` 下写入 `"security.sandbox" = "observer"` 指定其中一个，重启后生效。无效回复和 `null` 都保留原模式。一个位置的冲突不影响另一个位置。

自动批准规则按扩展顺序叠加。第一条明确批准的规则生效，超时、无效回复和弃权都不会批准命令。没有规则批准时继续执行原审批流程。普通命令规则不能代替网络授权、额外权限审批或明确要求人工决定的请求。应核对整条命令及参数，例如只匹配完整的 `git status`。在持久化会话中，CM 会先写入并刷新 `CM auto-approval` 事件，再放行命令。事件只包含 `mod_id`、`rule`、`call_id` 和 `turn_id`，不会加入发给模型的工具输出。无法写入会话时继续原审批流程。临时会话只在本次运行中发送该事件，不创建持久记录。

## 共享工作进程的审批边界

[隔离原型](mod-host-approvals.md)把包装器、审批规则和原工具分开。包装器不能改变审批结果或释放受保护目录。来自另一条规则、另一轮次或旧代次的答复不生效。请求取消或连接中断时不自动重发。已经执行却丢失回执的操作，先核实实际结果，避免重复副作用。

测试只在空仓库中允许固定的只读命令。正式 Host 仍须经过原审批流程、审计和平台沙箱。共享进程不能隔离同权限原生代码，请只安装可信 mod。

## 命令沙箱的底线

使用 CM 管理的命令沙箱时，`$CODEX_HOME/cm`（默认 `~/.codex/cm`）、其中的 `mods` 目录和 `cm` 可执行文件所在目录始终禁止写入。即使工作区覆盖这些路径，或 mod 在 `workspace-write` 中又添加了这些目录和子目录，最终执行策略仍会收回相关写入授权。额外可写路径必须是绝对路径。普通工作区目录仍可按原策略写入。

`danger-full-access` 不启用命令沙箱，因此没有上述文件写入限制。`never` 只表示不向用户发起审批请求。命令能否执行仍取决于有效策略。

[架构](architecture.md)
