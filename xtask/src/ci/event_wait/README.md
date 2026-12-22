# CM 调度等待

协调者用 `wait_for_event` 跟进已登记的 CI。这个 stdio MCP 工具接受空参数，从协调者控制的本地计划取得目标。先用 `cm-schedule summary` 与 `check` 核对就绪工作及占用，处理可推进的轻量任务、交接和待用户决定的事项。只剩外部运行时登记等待计划。计划、可信事件文件和调度程序应由协调者控制，候选 CI 使用只读权限。

## 计划与期限

在专用 Codex app-server stdio 会话使用 `qualified_clients.json` 已通过的版本、协议和架构。该组合声明的外层工具期限为 1900 秒，计划内期限最多 1835 秒。实际外层包装也要容许整个区间。资格核对依赖已测启动方式和 MCP 握手。配置示例如下，仅适用于协调者已授权的专用入口。[Codex app-server](https://learn.chatgpt.com/docs/app-server) [Codex 配置](https://learn.chatgpt.com/docs/config-file/config-reference)

```toml
[mcp_servers.cm_wait]
command = "/absolute/path/to/python3"
args = ["-B", "-u", "/absolute/path/to/server.py", "/absolute/path/to/observation.json"]
tool_timeout_sec = 1900
required = true

[mcp_servers.cm_wait.tools.wait_for_event]
approval_mode = "approve"
```

| 观察计划字段 | 值 |
| --- | --- |
| `transport` | `{"wrapper":"codex app-server stdio","tool_timeout_sec":1900}` |
| `deadline_sec` | 本次最大等待秒数，须为正数且不超过 1835 |
| `source` | `{"kind":"github"}` 或包含 `kind: "local"`、`snapshot` 和 `events` 路径的对象 |
| `targets` | 每项含 `repo`、`candidate`、`tested`、`workflow`、`run`、`attempt`、`job` 和 `release` |
| `cursor` | 上次交付的游标数组。首次等待用空数组 |
| `schedule` | `root`、`program`、`coordinator`、`revision`、`handoffs_pending`、`user_decisions` 和 `checks`。后者是就绪候选的 `cm-schedule check` 请求文件路径 |

`candidate` 和 `tested` 均为完整 SHA。`workflow` 使用仓库内路径。预期成功终态释放批次时设置 `release: true`。接入调度写入口的目标还应含 `operation`、已登记的完整 `intent`、`platform` 和 `arch`。工具在正式写入前用 `reconcile` 试算，再用所有者和修订校验的 `record` 提交回执。调度者收到容量变化后按原有规则核对并完成批次。

## 观察来源

- `push` 使用已有可信来源的 JSON 快照和追加 JSONL 通知。记录含目标身份、`status`、`conclusion`、`started` 与 `run_complete`。生产者先原子更新快照，再追加通知。工具在订阅后复核快照，将通知用作线索。迟到的旧尝试保留在 `prior_attempts`。
- `query` 按仓库、运行和尝试分组，只读查询 GitHub 的运行和作业。排队间隔依次为 120、240、300 秒，按限流反馈延后。若使用私有仓库凭据，只在专用服务环境传入 Actions 只读权限的 `CM_EVENT_WAIT_READ_TOKEN`。计划与事件中无需凭据。

结果中的 `network_queries` 统计远端 GET 次数。工具没有主模型计数权限，`main_model_requests` 保持空值。托管客户端验收从独立回环模型的请求时间线测量采样次数。GitHub 查询轮次与该轮的 HTTP 请求数可以不同。

## 暂停与恢复

- 等待中有用户输入需要立即处理时，客户端显式中断当前轮次。关闭客户端也应解除等待，远端运行及未交接占用继续保留。
- 收到 `decision` 后读取 `changes`，核对证据引用并保存游标。`work_ready` 交还调度者处理可推进工作。收到 `settled` 时核对已有回执。
- 发现提前返回的句柄、外层超时、`transport_limit` 或 `unqualified_transport` 时，停止自动等待。保留原计划、游标、调度修订以及仓库、SHA、运行、尝试和作业 ID。按原运行走只读核对。
- 重开或收到 `ownership_changed`、`reconcile_required`、`source_unavailable` 时，先运行 `cm-schedule --root <规划根> summary <修订>` 和 `cm-schedule --root <规划根> reconcile`。用已核实的目标身份补查回执，核对占用和当前所有者，再由协调者更新计划。原计划超时后保持人工对账，直至恢复条件得到确认。

实际启用由协调者使用已验证的独立配置完成。该适配器随 MCP 会话运行。退出后的恢复从持久记录开始。
