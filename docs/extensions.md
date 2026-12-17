# 扩展点与模块表

由 `cargo xtask gen` 从运行时登记表生成。配置示例见[作者指南](author-guide.md)。

## 扩展点

| ID | 能力 | 贡献种类 | 事件 | 作用域 | 基数 | 资源 | 最低 cm_api | 稳定性 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `ui.theme` | `ui.theme` | `theme` | Service | Instance | Exclusive | Fixed | 1.0 | Stable |
| `ui.key` | `ui.key` | `key_binding` | Service | Instance | Exclusive | Key | 1.0 | Stable |
| `ui.slot.statusbar.right` | `ui.slot.statusbar.right` | `statusbar_right` | Canvas | Instance | Exclusive | Fixed | 1.0 | Stable |
| `ui.statusbar.replace` | `ui.statusbar.replace` | `statusbar_replace` | Canvas | Instance | Exclusive | Fixed | 1.0 | Stable |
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
| `security.sandbox` | `security.sandbox` | `sandbox_mode` | Service | Instance | Exclusive | Fixed | 1.0 | Stable |
| `security.approval` | `security.approval` | `approval_mode` | Service | Instance | Exclusive | Fixed | 1.0 | Stable |
| `security.auto_approve` | `security.auto_approve` | `auto_approve` | Service | Request | Stack | Fixed | 1.0 | Stable |
| `module.disable` | `module.disable` | `module_disable` | Service | Instance | Stack | Module | 1.0 | Stable |
| `service` | `service` | `service` | Service | Request | Exclusive | Service | 1.0 | Stable |
| `lifecycle` | `runtime.lifecycle.v1` | `lifecycle` | Service | Instance | Stack | Owned | 1.0 | Stable |
| `context.section` | `runtime.context_section.v1` | `context_section` | Service | Turn | Stack | Owned | 1.0 | Stable |
| `input.submit` | `input.submit` | `input_rewrite` | Service | Request | Stack | Fixed | 1.0 | Stable |
| `input.edit` | `input.edit` | `input_edit` | Service | Request | Stack | Key | 1.0 | Stable |
| `model.request` | `model.request` | `model_request` | Service | Turn | Stack | Fixed | 1.0 | Stable |
| `content.rewrite` | `content.rewrite` | `content_rewrite` | Service | Request | Stack | Message | 1.0 | Stable |
| `display.rewrite` | `display.rewrite` | `display_rewrite` | Service | Request | Stack | Message | 1.0 | Stable |
| `response.stream` | `core.response_stream_observe.v1` | `response_stream` | Service | Turn | Chain | Fixed | 1.0 | Experimental |
| `output.limit` | `core.exec_output_limit.v1` | `output_limit` | Service | Request | Stack | Fixed | 1.0 | Experimental |

## 内置模块

| 模块 | 说明 | 操作 | 生效时间 |
| --- | --- | --- | --- |
| `statusbar` | 状态栏与底部提示 | disable, replace, add_slot | 立即 |
| `commands` | 命令 | disable, replace, wrap | 立即 |
| `tools` | 工具 | disable, replace, wrap | 立即 |
| `tool.schedule` | 工具调度 | replace | 立即 |
| `model.request` | 发给模型的请求（系统指令、模型与推理参数） | wrap | 立即 |
| `mcp` | MCP 连接 |  | 下次启动 |
| `login` | 登录 |  | 下次启动 |
| `sandbox` | 沙箱 |  | 下次启动 |
| `updates` | 更新检查 | disable | 下次启动 |
| `banner` | 启动提示 | disable | 下次启动 |
| `telemetry` | 遥测 | disable | 下次启动 |
