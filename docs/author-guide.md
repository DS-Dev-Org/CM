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

### 内容层与显示层

下面用 [翻译测试 mod](../tests/mods/example-tool/src/translation.rs) 演示三个步骤。示例使用固定词表，运行时按 `id` 将请求送给对应的处理函数。

1. 在 `mod.toml` 登记下面的贡献，在 `compat.required_capabilities` 中列出 `input.edit`、`input.submit`、`display.rewrite`。加载时用 `cm/register` 提交相同的条目。

```toml
[[contributions]]
id = "edit"
kind = "input_edit"
capability = "input.edit"
resource = "alt+u"

[[contributions]]
id = "translate"
kind = "input_rewrite"
capability = "input.submit"
resource = "input.submit"

[[contributions]]
id = "translate-display"
kind = "display_rewrite"
capability = "display.rewrite"
resource = "assistant"
stream = "placeholder"
```

2. 处理输入。按 Alt+U 时，`edit` 收到草稿 `draft`，返回 `{"text":"Revised"}`，光标移到末尾。只有按下提交键后才触发 `translate`。用户提交「你好世界」，处理函数返回 `{"text":"Hello world"}`。界面保留中文并显示 `input.submit · translator`，模型收到英文。多个处理函数依次读取上一步的结果，返回 `{}` 表示保持原样。
3. 处理回复。接收 `phase = "batch"` 的文本批次时返回 `{}`。收到 `phase = "final"` 的完整英文 `English answer` 后返回 `{"text":"中文回复"}`。这条译文只在界面显示，标记为 `display.rewrite · translator`。按 Ctrl+T 打开转录视图，再按小写 O 在原文和改写结果间切换。历史和下一次请求仍保留英文。

`content_rewrite` 使用 `content.rewrite` 能力，在提交改写之后、历史写入之前运行。它和 `display_rewrite` 都用资源名选择 `user`、`assistant`、`tool_call` 或 `tool_result`。请求里有 `id`（线程、轮次和条目）、`kind`、`text` 和可选的工具名 `tool`。改写工具历史不改变已经执行的操作。内容层会把结果、原文和每位改写者的 `mod_id`、`layer` 一起保存。恢复会话时直接读取，禁用 mod 也不会重新翻译旧内容。原文会保存在本地会话记录中。

处理 `assistant` 时必须指定流式模式。`original-then-replace` 先显示原文，完成后替换。`placeholder` 先显示 `Processing…`，完成后一次显示。若两种模式同时启用，优先显示占位文字。运行时按时间或大小合并增量，批次异步送达，最终结果以完整文本为准。

### 模型请求与采样预算

登记 `kind = "model_request"`，能力和资源均为 `model.request`。处理函数可按工作目录 `cwd` 选项目，返回 `model`、`reasoning_effort`、`reasoning_summary`、追加的 `system` 文本或 `context` 字符串数组。修改只作用于本次请求。多个包装依次处理，界面会标明改动模型的 mod。

`sample` 是本轮从 1 开始的逻辑采样编号。限制为每轮一次的 mod 在 `sample > 1` 时返回 `{"cancel":"Turn budget exhausted"}`。同一步骤的传输重试复用改写结果，工具调用后的下一次采样会增加编号，新一轮从 1 重新开始。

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

## 状态交接与重载

每轮对话使用同一组实例。切换时 CM 按依赖顺序的反序执行 `on_unload`，旧实例保存状态并交还写租约，CM 再做 checkpoint，按依赖顺序加载新实例并调用 `on_load`。旧库留到进程结束，不再接收请求。全局变量、线程局部变量和其他内存数据不会自动传给新实例。后台工作用 `cm/background` 或 `cm/timer` 请求，避免自行创建线程。

需要跨重载保存数据时，在托管安装中声明 `state.files.v1`，并让 `state.owner` 等于自己的 mod ID。把下面的字段合并到现有清单，保留其他兼容性要求。

```toml
[compat]
required_capabilities = ["runtime.tool.v1", "state.files.v1"]

[state]
owner = "example"
schema = "notes"
version = 1
preserve = true
```

`Init.state_dir` 是只属于该实例的状态目录。Linux 传入本机路径字节，Windows 传入小端 UTF-16 字节。请在入口返回前复制所需信息。示例 mod 在 `on_unload` 中使用同一请求句柄向 `cm/state/write/count` 发送计数字节，在收到 `Event::Complete` 后完成卸载请求。CM 在私有目录内原子发布文件。下一次 `on_load` 从 `count` 读回计数。并发写入者会收到 `state_busy`。回滚时会恢复对应 checkpoint，保留最近五次切换的历史以及最近一次显式 checkpoint。

如果实例依赖只能初始化一次的资源，在 `mod.toml` 顶层、任何表之前写入 `reload = "restart"`。用户会看到重启提示，手动重载也会遵守该声明。

## 保护 ABI 入口

在导出的 `cm_mod_entry` 内调用 SDK 的 `guard_entry`，在 `dispatch`、`on_load`、`on_unload` 内调用 `guard_callback`。把业务代码放进传入的闭包中，保持 Rust 的 panic 展开模式。SDK 捕获的 panic 以 `Failed` 和保留载荷 `cm.panic.v1` 通知宿主。普通业务错误不要使用这个载荷。参考[可执行的测试 mod](../tests/mods/example-tool/src/lib.rs)。进程中止、访问冲突等硬故障只能在下次启动时处理。
