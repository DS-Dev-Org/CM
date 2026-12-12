# 扩展点与模块表

由 `cargo xtask gen` 从运行时登记表生成。配置示例见[作者指南](author-guide.md)。

## 扩展点

| ID | 能力 | 贡献种类 | 事件 | 作用域 | 基数 | 资源 | 最低 cm_api | 稳定性 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `command.cli.add` | `cli.command.v1` | `cli_command` | Service | Instance | Exclusive | Cli | 1.0 | Stable |
| `command.slash.add` | `tui.command.v1` | `tui_command` | Service | Instance | Exclusive | Slash | 1.0 | Stable |
| `command.hide` | `command.edit` | `command_hide` | Service | Instance | Stack | Command | 1.0 | Stable |
| `command.alias` | `command.edit` | `command_alias` | Service | Instance | Stack | Command | 1.0 | Stable |
| `command.rename` | `command.edit` | `command_rename` | Service | Instance | Exclusive | Command | 1.0 | Stable |
| `command.before` | `command.edit` | `command_before` | Service | Request | Stack | Command | 1.0 | Stable |
| `command.after` | `command.edit` | `command_after` | Service | Request | Stack | Command | 1.0 | Stable |
| `command.replace` | `command.edit` | `command_replace` | Service | Request | Exclusive | Command | 1.0 | Stable |
| `tool.add` | `runtime.tool.v1` | `tool` | Service | Request | Exclusive | ToolName | 1.0 | Stable |
| `tool.disable` | `tool.edit` | `tool_disable` | Service | Instance | Stack | ToolTarget | 1.0 | Stable |
| `tool.wrap` | `tool.edit` | `tool_around` | Service | Request | Chain | ToolTarget | 1.0 | Stable |
| `tool.replace` | `tool.edit` | `tool_replacement` | Service | Request | Exclusive | ToolTarget | 1.0 | Stable |
| `tool.schedule` | `tool.schedule` | `tool_schedule` | Service | Turn | Exclusive | Fixed | 1.0 | Experimental |
| `module.disable` | `module.disable` | `module_disable` | Service | Instance | Stack | Module | 1.0 | Stable |
| `service` | `service` | `service` | Service | Request | Exclusive | Service | 1.0 | Stable |
| `lifecycle` | `runtime.lifecycle.v1` | `lifecycle` | Service | Instance | Stack | Owned | 1.0 | Stable |
| `context.section` | `runtime.context_section.v1` | `context_section` | Service | Turn | Stack | Owned | 1.0 | Stable |
| `sampling.budget` | `core.turn_sampling_budget.v1` | `sampling_budget` | Service | Turn | Exclusive | Fixed | 1.0 | Experimental |
| `response.stream` | `core.response_stream_observe.v1` | `response_stream` | Service | Turn | Chain | Fixed | 1.0 | Experimental |
| `output.limit` | `core.exec_output_limit.v1` | `output_limit` | Service | Request | Stack | Fixed | 1.0 | Experimental |

## 内置模块

| 模块 | 操作 | 生效时间 |
| --- | --- | --- |
| `commands` | disable, replace, wrap | 立即 |
| `tools` | disable, replace, wrap | 立即 |
| `tool.schedule` | replace | 立即 |
| `updates` | disable | 下次启动 |
| `banner` | disable | 下次启动 |
| `telemetry` | disable | 下次启动 |
