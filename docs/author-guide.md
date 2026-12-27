# 作者指南

修改 SDK、宏、模板、作者工具或依赖时，CI 会为 Linux x64 选中 CLI 验收。它在全新 Rust 容器里从候选源码安装 `cargo-cm`，生成 hello，先运行成功用例，再改错期望值并检查测试确实失败。恢复源码并打包后，才引入校验过的 Host 安装该包并核对工具列表。容器不挂载工作区编译缓存。改动命中多个平台时，原有平台检查也保留。

有 nextest 和无 nextest 的案例各用独立源码、编译目录、临时 home 和归档。日常测试可以复用通过核验的依赖。手动选择 `cold` 时从空目录开始，选择 `clean` 时可以恢复依赖源码。这两种模式均禁用作者预编译副本。详见[作者验收与缓存](ci-performance.md#作者冷验收)。

使用 `codex-modloader` SDK 在 Rust 代码中声明贡献。`cargo cm pack` 生成清单，SDK 在加载时自动向 `cm/register` 发送同一份贡献数组。CM 在加载前校验清单，进入原生代码后逐项核对注册内容。原生 mod 在宿主进程内执行，只安装可信代码。

[扩展点和模块表](extensions.md) · [ABI 参考](abi.md) · [清单参考](manifest.md) · [测试 mod](../tests/mods/example-tool/src/lib.rs)

## 作者测试分层对照

[旁路工作流](../.github/workflows/m1-15-author-tiers.yml)保留现行快检和调度。Linux x64 和 Windows x64 均要核对 SDK 的 `testing` 特性、MockHost、两条生成项目流程、文档测试及全部示例的测试和打包记录。Windows 另核 C 布局与重命名前写入失败的故障注入。两端分别核对 nextest 原始 JUnit，`invoke_native` 只在[父测中计入](test-author-receipts.md)。

| 旁路范围 | 必需行为 |
| --- | --- |
| 六端各自执行 | 模板用 Cargo 路径实编打包。另一路经 nextest 打包、安装、更新和拒绝，核对真实原生调用及缺回执负例。 |
| Linux x64 | 全新容器安装工具、生成、正反测试、打包，最后引入真实 Host。 |
| Windows x64 和 ARM64 | 两端保留路径限制、工具退出码、动态库占用、进程树及释放检查。 |
| macOS ARM64 和 x64 | 各自保留签名、切片、加载和翻译。x64 记录 ARM64 宿主和 Rosetta 执行。 |
| 系统通用 | 可移植资源包与工具报错由 Linux x64、Windows x64、macOS ARM64 作代表。Windows ARM64 保留平台差异检查。其他两端暂不缩减实跑。 |

在 `author-tiers.json` 按 `replays[].input` 对照 SDK、模板和依赖缓存规则。模板原路由只派 Linux x64 CLI，旁路列出还需原生验证的五端。改缓存规则同时要求 auto 和独立 cold。冷验收和发版保留全部作者入口，禁用预编译依赖副本，发版另需本次发行来源的冷验收。十二个目标各自记录计划，计划行不计作平台执行。发现遗漏时继续使用原始全量检查。

## 从零写一个工具

正式发布后用 `cargo install cargo-cm` 安装。预发布阶段请在本次 CM 源码根目录运行下面两条命令，让模板指向相同版本的本地 SDK。无需构建 Codex。

```sh
cargo install --locked --path crates/cargo-cm
export CM_SDK_PATH="$PWD/crates/codex-modloader"
```

PowerShell 把第二行换成 `$env:CM_SDK_PATH = "$PWD/crates/codex-modloader"`。请在仅包含可信源码的工作目录运行 Cargo。

```sh
cargo cm new hello
cd hello
cargo cm test
cargo cm pack
```

生成、测试和打包均无需 Host。`cargo cm test` 优先运行 PATH 中的 `cargo-nextest`，并单独执行适用的文档测试。模板只生成 cdylib，没有可运行的文档测试。未安装 nextest 时直接使用 `cargo test`，无需为生成项目安装额外工具。若可执行文件无法启动、配置损坏或断言失败，先查看原始诊断并修复问题，命令会返回失败。

打开生成的 `src/lib.rs`。函数上的文档注释会成为模型看到的工具描述。SDK 负责处理事件、参数解码、完成通知和注册。测试启用 SDK 的 `testing` 特性，经 MockHost 调用导出的同一入口。

```rust
use codex_modloader::prelude::*;

#[derive(Deserialize, JsonSchema)]
#[serde(crate = "codex_modloader::serde", deny_unknown_fields)]
struct GreetArgs {
    name: String,
}

/// Say hello to someone.
#[codex_modloader::tool]
fn greet(_cx: &Context, args: GreetArgs) -> Result<String> {
    Ok(format!("hello, {}", args.name))
}

codex_modloader::export_mod!(tools = [greet]);

#[cfg(test)]
mod tests {
    use super::*;
    use codex_modloader::testing::MockHost;

    #[test]
    fn greets() {
        let host = MockHost::new();
        assert_eq!(
            host.call_tool("greet", json!({"name": "cm"})).unwrap(),
            json!("hello, cm")
        );
    }
}
```

修改返回值时也要修改测试断言。重新运行 `cargo cm test` 和 `cargo cm pack` 后，Linux x64 用户可用以下命令检查和安装本机包。其他平台使用打包输出的实际文件名。

```sh
cargo cm check hello-0.1.0-linux-x64.cmod
cm mod install ./hello-0.1.0-linux-x64.cmod
cm mod list --json
```

`cargo cm check` 也可以在项目目录直接运行。它检查清单、ABI、`cm_api`、系统库和 glibc 发布基线。本机生成的包可能要求新版 glibc。若报告高于 2.28，请在 manylinux_2_28 容器重建并复查，再分发给其他 Linux 用户。Windows MSVC 请保留模板的 `.cargo/config.toml`。

macOS 使用 `__DATA,__cm_meta` 保存声明。只允许系统库路径 `/usr/lib/` 和 `/System/Library/`，不要添加 `LC_RPATH` 或相对加载路径。用目标架构的作者工具分别构建并运行 `cargo cm check`。通用动态库会提取本机切片，两个架构分别发布 `macos-arm64` 和 `macos-x64` 包。

### 声明与打包

在 `mod.toml` 中维护身份、版本、兼容范围、依赖和来源。发布自己的包前，替换模板的仓库、全零修订号及发布说明。属性宏用扩展点表的 `kind` 命名，支持 `id`、`resource`、`before`、`after`、命令别名 `name` 和流式策略 `stream`。用 `export_mod!(handlers = [foo, bar])` 导出多个处理器。同步和异步函数均可，异步函数可以等待 `cx.service(...)`、`cx.sleep(...)`，宿主取消请求时会丢弃未完成的 future。

工具参数和配置使用 SDK 的 `JsonSchema` 派生宏。它在编译时用 schemars 生成具名结构体的字段 schema，支持字符串、布尔、整数、浮点、`Option<T>` 和 `Vec<T>`，不支持的形态会在编译时报错。配置类型用 `export_mod!(handlers = [budget], config = Limits)` 关联，在 `[config.defaults]` 填默认值。需要钥匙串时使用独立的 `[settings]` 声明，不能同时提供 `[config]`。

打包器读取动态库的 `.cm_meta` 段，自动填写贡献、能力、二进制和资源摘要。它不加载动态库，也拒绝 mod 自带的构建脚本。Cargo 构建依赖时仍可能执行依赖的过程宏和构建脚本。无代码项目省略 `Cargo.toml`，只需清单和按 `[[resources]]` 声明的文件路径，生成 `-any.cmod`。每个包都附带模板的 MIT 许可和 SDK 的 NOTICE。

参阅[轮次预算](../examples/mods/turn-budget/)、[工具调度](../examples/mods/tool-concurrency/)和[翻译](../examples/mods/translate/)。下文中的贡献 TOML 展示打包后的字段。使用 SDK 时只在代码中声明贡献，勿将生成的 `[[contributions]]` 或 `[binary]` 复制到源清单。

## 扩展点

在生成的表中选择扩展点。打包器把对应的能力加入 `compat.required_capabilities`。每条贡献有自己的 `id` 和目标 `resource`。mod 声明的 `cm_api` 下限必须覆盖用到的每个扩展点的 `since`。实验性接口在 `cm mod list` 中标为 `experimental`。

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

使用 `#[codex_modloader::tool]` 声明工具。工具必须提供模型可见的描述和对象参数 schema，可省略输出 schema。新增工具的请求带 `phase = "call"`、`tool` 和 `arguments`，结果是 JSON 值。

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

### 主题和键位

主题和键位可以放在同一个无代码包中。用 `cargo cm new dawn` 生成清单，在单独的空目录里只放生成的 `mod.toml`，在文件末尾追加下列内容，运行 `cargo cm check` 和 `cargo cm pack`。生成的 `dawn-0.1.0-any.cmod` 不包含动态库。

```toml
[[contributions]]
id = "colors"
kind = "theme"
capability = "ui.theme"
resource = "ui.theme"

[contributions.styles."diff.added"]
fg = "#008866"

[[contributions]]
id = "toggle"
kind = "key_binding"
capability = "ui.key"
resource = "ctrl+g"
name = "meter"
```

样式名目前有 `diff.added`、`diff.removed`、`composer.background` 和 `composer.border`。颜色字段 `fg`、`bg` 使用 `#RRGGBB`，`bold`、`italic`、`underline` 接受布尔值。未声明的字段沿用 Codex 的样式。主题不改变原有文本，CM 添加的界面文字保持英文。

安装并启用后，在 `$CODEX_HOME/cm/cm-runtime.toml` 的 `[exclusive]` 下写入 `"ui.theme" = "dawn"` 选择一个主题。键位的 `name` 指向接收事件的状态栏 mod，例如已启用的 `meter`。两个包登记同一个键时都不会接管它，按提示写入 `"ui.key:ctrl+g" = "dawn"` 选择键位提供者。键名使用小写组合，保留键 `Ctrl+]` 不可登记。只有输入框获得焦点且没有弹窗时才向槽位投递按键。

### 状态栏和底部提示

在原生 mod 里用 `#[codex_modloader::statusbar_right]` 声明右侧槽位。示例中的 `meter` 是 mod ID。用 `cargo cm pack` 打包后，通过 `cm mod list` 查看 `ui.slot.statusbar.right` 的占用者。

```rust
use codex_modloader::{CanvasEvent, prelude::*};

#[codex_modloader::statusbar_right]
async fn indicator(cx: &Context, event: CanvasEvent) -> Result<Value> {
    let text = match &event {
        CanvasEvent::Resize { .. } => "Meter ready",
        CanvasEvent::Key { .. } => "Meter key received",
    };
    cx.push_status(event.columns(), text)?;
    Ok(Value::Null)
}

codex_modloader::export_mod!(handlers = [indicator]);
```

用 `push_styled_status` 可附带 ABI 的 `CellStyle`。每帧是一整行，SDK 按显示宽度裁掉放不下的字形并补齐空格。状态变化后可主动推送新帧，参考 [translate 示例](../examples/mods/translate/src/lib.rs)。同一个原生实例只登记一个画布区域，使用 `#[codex_modloader::statusbar_replace]` 可替换默认状态栏。两个 mod 争用右侧时，在 `[exclusive]` 下指定 `"ui.slot.statusbar.right" = "meter"`。替换项用 `"ui.statusbar.replace"`。

要关掉底部提示，可声明 `kind = "module_disable"`、`capability = "module.disable"`、`resource = "footer.hints"`，并指定唯一贡献 ID。资源 `statusbar` 关闭整条状态栏。安全模式标识始终单独显示。尺寸改变后，槽位约 50 毫秒未收到新帧时显示裁剪或补空的旧帧，500 毫秒后显示 `<mod> not responding`，再次推送后自动恢复。其他区域照常刷新。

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

`Init.state_dir` 是只属于该实例的状态目录。Linux 和 macOS 传入本机路径字节，Windows 传入小端 UTF-16 字节。请在入口返回前复制所需信息。示例 mod 在 `on_unload` 中使用同一请求句柄向 `cm/state/write/count` 发送计数字节，在收到 `Event::Complete` 后完成卸载请求。CM 在私有目录内原子发布文件。下一次 `on_load` 从 `count` 读回计数。并发写入者会收到 `state_busy`。回滚时会恢复对应 checkpoint，保留最近五次切换的历史以及最近一次显式 checkpoint。

如果实例依赖只能初始化一次的资源，在 `mod.toml` 顶层、任何表之前写入 `reload = "restart"`。用户会看到重启提示，手动重载也会遵守该声明。

## 保护 ABI 入口

使用 `export_mod!` 时，SDK 会在 ABI 边界捕获 panic。手写 ABI 入口时，在导出的 `cm_mod_entry` 内调用 SDK 的 `guard_entry`，在 `dispatch`、`on_load`、`on_unload` 内调用 `guard_callback`。把业务代码放进传入的闭包中，保持 Rust 的 panic 展开模式。SDK 捕获的 panic 以 `Failed` 和保留载荷 `cm.panic.v1` 通知宿主。普通业务错误不要使用这个载荷。参考[可执行的测试 mod](../tests/mods/example-tool/src/lib.rs)。进程中止、访问冲突等硬故障只能在下次启动时处理。
