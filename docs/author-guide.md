# 作者指南

mod 使用 `codex-modloader` SDK，在 `mod.toml` 中声明贡献，并在 `cm_mod_entry` 返回前向 `cm/register` 发送同一份贡献数组。CM 在加载前校验清单，进入原生代码后逐项核对注册内容。原生 mod 在宿主进程内执行，只安装可信代码。

[扩展点和模块表](extensions.md) · [ABI 参考](abi.md) · [清单参考](manifest.md) · [测试 mod](../tests/mods/example-tool/src/lib.rs)

## 扩展点

在生成的表中选择 `kind` 和 `capability`，将能力加入 `compat.required_capabilities`。每条贡献有自己的 `id` 和目标 `resource`。mod 声明的 `cm_api` 下限必须覆盖用到的每个扩展点的 `since`。实验性接口在 `cm mod list` 中标为 `experimental`。

### 命令

```toml
[[contributions]]
id = "choose"
kind = "command_alias"
capability = "command.edit"
resource = "/model"
name = "choose"

[[contributions]]
id = "template"
kind = "tui_command"
capability = "tui.command.v1"
resource = "/template"
description = "Insert a review template"
```

输入 `/choose` 会调用 `/model`。新增 CLI 子命令使用 `cli_command` 和不带斜杠的资源名。新增同名命令会被拒绝。要接管已有命令，声明 `command_replace`。隐藏用 `command_hide`，改名用 `command_rename`，执行前后分别用 `command_before` 和 `command_after`。管理入口 `cm mod` 和 `cm self` 受保护。

宿主把 `command`、`args` 和 `phase` 作为 JSON 传给处理器。返回对象可含 `text`、`input`、`notice` 和 `confirm`。例如，处理 `/template review` 时返回下列对象，确认后用户可以在输入框中继续编辑。

```json
{"confirm":"Insert review template?","input":"Review the following changes","notice":"Template ready"}
```

只有执行前拦截可返回 `{"cancel":"work in progress"}`。CM 显示取消者和原因，并停止本次调用。界面通过事件接收异步结果。若 mod 命令影响正常使用，用 `cm --safe-mode` 跳过加载。

### 工具

```toml
[[contributions]]
id = "greet"
kind = "tool"
resource = "greet"
capability = "runtime.tool.v1"
description = "Say hello to someone."
parameters = {type="object", properties={name={type="string"}}, required=["name"], additionalProperties=false}
output_schema = {type="object", properties={message={type="string"}}}
```

用 `codex_modloader::Tool::registration` 构造注册项，用 `codex_modloader::registration` 序列化数组。工具必须提供模型可见的描述和对象参数 schema，可省略输出 schema。新增工具的请求带 `phase = "call"`、`tool` 和 `arguments`，结果是 JSON 值。

用 `tool_disable` 从模型列表关闭工具，用 `tool_replacement` 接管调用，用 `tool_around` 包装调用。这三种贡献的能力都是 `tool.edit`。未知目标在计划阶段报错。包装器按顺序处理 `before`，已进入的外层包装器按反序处理 `after`。结果阶段还包含 `result`。

| 返回值 | 效果 |
| --- | --- |
| `{"action":"continue"}` | 保留当前参数或结果 |
| `{"action":"rewrite","arguments":{"name":"Sam"}}` | 在执行前把新参数交给下一层。自由文本工具如 `apply_patch` 使用字符串 |
| `{"action":"replace","result":{"message":"hello"}}` | 执行前直接返回结果，或在结果阶段改写结果 |
| `{"action":"cancel","reason":"missing input"}` | 中止并报告原因 |

`web_search` 默认沿用 Codex 的搜索方式。关闭时，托管搜索和内置 `web.run` 都会从模型请求中移除。只有选用一个生效的搜索替代 mod 后，其他 mod 才能用 `tool_around` 改写搜索参数和结果。没有生效的替代者时，启用检查会提示需要 `tool.replace:web_search`。启动时该包装不生效，原搜索保持不变。CM 不会为了包装切换搜索方式。

调度策略使用 `kind = "tool_schedule"`，能力和资源均为 `tool.schedule`。收到工具名 `tool` 和上游判断 `parallel` 后，返回 JSON 布尔值决定本次是否允许并行，返回 `null` 沿用上游行为。未安装策略时直接使用上游判断。

## 排序与冲突

同一位置的叠加与包装先满足依赖，再按贡献的 `before`、`after` 排序。引用可写 mod ID 或 `mod::贡献ID`。无约束时按安装顺序。环上的贡献只在成环的位置停用。多个 mod 争用同一个独占位置时，默认都不生效。启动提示和 `cm mod list` 给出冲突位置与归属。

在 `$CODEX_HOME/cm/cm-runtime.toml` 中可显式指定选择和顺序。下面的配置让 `editor` 接管 `/status`，让 `audit` 先看到补丁参数，并关闭启动横幅。

```toml
format_version = 2
enabled = ["editor", "audit", "review"]

[exclusive]
"command.replace:/status" = "editor"

[order]
"tool.wrap:apply_patch" = ["audit", "review"]

[modules]
banner = false
"tools.web_search" = false
```

也可直接使用扩展点 ID 作为配置键。具体位置优先。未锁定的运行时在命令或模型步骤边界更新选择，已开始的请求保留原选择。受管配置和 `mod.lock` 继续由原有流程校验。更新检查、横幅和遥测开关在下次启动生效。查看 `mods.<id>.extensions` 可核对贡献者、目标与生效状态，`disabled` 列出关闭来源，`user` 表示用户配置。

## 服务总线

提供方 `translate-core` 在清单中声明服务。

```toml
[[contributions]]
id = "translate"
kind = "service"
capability = "service"
resource = "translate-core/translate"
```

调用方在清单中列出依赖，根字段 `conflicts` 要写在表头之前。

```toml
conflicts = ["other-translator"]

[dependencies]
translate-core = "^1"
```

CM 先加载提供方。依赖缺失或版本不符时停用调用方。启用冲突 mod 时计划校验失败，启动时已同时启用的冲突双方都会停用。

调用方通过 `HostApi.request` 发送 `Event_Service`，目标为 `translate-core/translate`，数据为双方约定的字节。提供方使用自身的请求句柄完成调用，宿主将结果按调用方原句柄送回 `Event_Complete`。未声明依赖或服务不存在时立即返回 `Status_Unavailable`。双方各自管理缓冲区，跨 ABI 只传字节。
