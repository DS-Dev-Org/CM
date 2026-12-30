# 用户指南

## 选择平台

按正在运行的 `cm` 的架构选择原生 mod。文件名以平台名和 `.cmod` 结尾。[清单支持表](manifest.md#原生包与贡献)列出了对应的编译目标。

| 系统 | x86-64 | ARM64 |
| --- | --- | --- |
| Linux（按 CM 版本核对 GNU 或 musl） | `linux-x64` | `linux-arm64` |
| Windows（MSVC） | `windows-x64` | `windows-arm64` |
| macOS | `macos-x64` | `macos-arm64` |

### Linux 升级前

GNU 旧版与 musl 候选的文件名后缀相同。先向发布方核对完整目标，再按架构取一个匹配的包。使用旧版时继续配套使用旧版的包和目录。遇到 `binary.target` 不匹配时索取对应架构的重建包，保留旧安装和数据。无需另装 libc、修改系统加载器或自行编译。见 [Linux 迁移指南](linux-migration.md)。

### macOS 安装与已知限制

Apple 芯片上优先使用 ARM64 版。运行 x64 版需要 Rosetta 2，并须搭配 x64 mod。可用 `file "$(command -v cm)"` 查看可执行文件包含的架构。例如安装 Apple 芯片原生包时，运行 `cm mod install ./translate-0.1.0-macos-arm64.cmod`。

- 仅加载包含当前架构的 Mach-O 动态库。带有 `LC_RPATH`、依赖第三方库或声明错误架构的包会在加载前被拒绝。请作者按对应平台重新打包。
- 每次加载都在 CM home 的 `snapshots` 中写入独占临时副本，校验后加载。请确保目录可写且有足够空间。支持自动重载的 mod 在对话轮次之间更新。
- 本阶段未提供 Apple 公证。若系统拒绝打开下载的程序或动态库，先核对来源和签名，保留系统保护并向发布方索取合适的构建。用 `cm --safe-mode` 排查第三方 mod 的问题。
- 钥匙串锁定或不可用时，使用 `cm mod doctor` 确认密钥的实际存储位置。日志和反馈中请勿附带密钥文件。

## 用本地包开始

先核对作者、下载地址和目标平台，再安装原生代码。第一次安装时，CM 校验包结构、清单、文件摘要、动态库、依赖关系和兼容范围。命令会提示本地包属于未收录档（`unlisted`），来源未经验证。校验成功只说明文件符合声明。共享工作进程候选中的原生 mod 在同一个 `cm-mod-host` 内运行，仍拥有当前用户的权限。缺少同版工作进程时，请重新安装完整程序包。

```sh
cm mod install ./translate-0.1.0-linux-x64.cmod
cm mod list
cm mod list --json
cm mod doctor
cm mod doctor --json
```

`list` 给出当前 generation 和每个 mod 的版本、信任档位、启用状态、占用位置及停用原因。标有 `inactive` 的位置当前不生效。JSON 中的 `extensions`、`replaces` 和 `disables` 可用于核对替换与关闭的内置功能。若依赖缺失，按 `doctor` 给出的 ID 和版本范围查找兼容的包。清单自报的来源、静态兼容性和平台实测分别核对。

托管 TUI 在当前进程内运行，默认不连接已有的共享后台服务。远程 app-server、daemon 和外部执行服务不能继承本进程的原生 mod。使用本地会话验证 mod 的效果。

## 切换和回滚

先从 `cm mod list --json` 记下 `generation`。下面的 `GENERATION` 换成这串完整摘要。

```sh
cm mod disable translate
cm mod enable translate
cm mod disable translate
cm mod rollback GENERATION
cm mod remove translate
```

安装、启停和删除都先准备新的不可变清单，再原子切换 `current`。如果复制时磁盘写满或在切换前中断，原来的 generation 仍然有效。切换后同步失败时，先用 `list` 查看实际状态。不要同时运行两条写命令。回滚会重新核对旧包，并在需要时恢复关联的状态检查点。缺少所需检查点时会拒绝回滚。删除 mod 会保留用户设置和状态。

升级 Host 前，请先退出使用该目录的进程，保留旧 Host、托管目录和状态副本。在独立的空目录核对新 Host、相同版本的目标平台包和作者提供的精确匹配变体。旧版的资格记录只对应当时的构建。新旧可执行文件、目标架构、接口版本、平台依赖或补丁映射发生变化后，重新核对诊断并实际运行一次，再决定是否切换。不要把旧版描述符手工改成新格式。

## 托管目录

默认路径为 `~/.codex/cm/`。设置 `CODEX_HOME` 后使用该目录下的 `cm/`。首次安装会创建私有目录，也能接管空的私有目录或仅含有效 `cm-runtime.toml` 的私有目录。Windows 下已有目录必须仅允许当前用户访问。使用旧托管格式或开发目录时，先退出程序并保留原目录，另用空的 `cm/` 安装。

| 相对路径 | 用途 |
| --- | --- |
| `current`、`generations/<摘要>/manifest.json` | 当前指针、已安装的版本和启用集合、验证缓存 |
| `store/<摘要>/` | 按内容寻址的包文件，多个 generation 可共用 |
| `cm-runtime.toml` | CM 模块开关、排序和独占选择 |
| `config/<id>.toml`、`secrets/<id>.toml` | 普通设置、钥匙串条目引用或私有回退文件 |
| `state/`、`crash/` | 运行状态、检查点与崩溃记录 |
| `mods/`、`dev/` | 包收件目录和未托管的开发目录 |

启动时核对已验证文件的身份、大小和时间戳。若文件变化，CM 会重算摘要。核对失败的 mod 会停用，请检查来源并恢复原包。不要直接修改 `store/`。退出后移走整个 `cm/` 可以从无 mod 的状态启动。官方配置和会话仍在原处。需要保留设置和用户数据时请保管好移走的目录。

## 修改设置

在 TUI 输入 `/cm config` 查看面板，用 `/cm config translate backend=offline` 编辑普通字段。面板由作者在 `mod.toml` 中声明的类型、默认值、说明和密钥标记生成。命令行也可以查看和修改。

```sh
cm mod config translate
cm mod config translate backend=offline
```

字符串值直接填写，整数、数字和布尔值按声明输入。类型不匹配时会指出字段。设置从下一轮对话起生效。

密钥请通过管道发送给 `cm mod config translate --stdin api_key`。输入一行空值可以清除该字段。不要把密钥写进命令参数、TUI 或配置文件。CM 在 macOS 使用钥匙串，在 Windows 使用凭据管理器，在 Linux 使用 Secret Service（需要 `secret-tool` 和可用的会话总线）。不可用时使用私有文件，Unix 权限为 `0600`，Windows 仅授予当前用户访问权限。用 `cm mod doctor` 核对实际位置，避免将回退文件同步到公开仓库。面板与 JSON 隐去密钥值。同进程的原生 mod 之间没有密钥隔离。

## 调整模块和执行顺序

先应用内置默认值，再读取 `cm-runtime.toml`，最后应用根命令的 `--cm-set`。例如下面的文件关闭启动提示，在叠加位置调整顺序，并为独占位置选择已安装的替换者。

```toml
[modules.startup]
banner = "off"

[order]
"tool.wrap:shell" = ["first", "second"]

[exclusive]
"tool.replace:shell" = "first"
```

用 `cm --cm-set modules.startup.banner=on` 临时打开提示。选项放在命令之前，可以多次使用。最后一个同名选项生效，磁盘配置保持原样。依赖约束优先于自定义顺序。多个替换者冲突时，请在 `[exclusive]` 中选择一个所有者。官方 `config.toml` 和 CM 的配置分别管理。

## 在对话之间切换 mod

从文件安装、启用、禁用和删除会在下一轮对话开始前生效。比如在回复生成中更新翻译 mod，当前回复仍用旧版本，下一条消息才用新版本。多个对话同时进行时，等它们都结束后切换。状态栏中的 `2 old version(s) resident` 表示仍有两个已停用的旧库驻留在进程内，重启后释放。

正在写状态的 mod 需要先保存数据。管理结果中的 `queued: true` 表示变更正在等待轮次边界。在它完成前，请勿重复提交。若进程提前结束，下一次启动会重新核对待切换的计划。声明了 `reload = "restart"` 的 mod 和只能在启动时初始化的设置会提示 `restart required`，例如沙箱配置。此时请重启 CM。

开发时可将测试用 `.cmod` 放入私有的 `$CODEX_HOME/cm/dev/` 目录，并在 `cm-runtime.toml` 的 `enabled` 中明确列出它的 ID。这个目录用于未托管的本地配置。重编译后替换测试包，看到更新提示后检查来源，再输入 `/cm reload`。正在运行的会话会等到下一轮再加载。

## 排查崩溃

- 状态栏出现 `panic in tool.wrap` 等提示时，CM 会停用该 mod 到本次会话结束。出错的工具包装会被跳过。重启后可再试。
- 如果原生代码导致进程崩溃，重新启动 CM。定位到 mod 时，CM 会自动停用它并显示回调名。修好或换掉出错版本后，执行 `cm mod enable example`，把 `example` 换成提示里的 ID，再启动 CM。
- 执行 `cm --safe-mode`，以 `Safe mode` 启动。把该选项放在第一个参数位置。此次启动不加载任何 mod，也不会清除停用记录。

可用 `cm mod list --json` 查看包清单。只安装可信的原生代码。硬崩溃会终止当前进程，未保存的内存状态可能丢失。

### 独立工作进程的诊断

以下行为适用于 `cm-mod-host` 验证版。正式版仍按上面的步骤排查。

- 出现 `disabled: panic in` 时，只有对应的 mod 在本次会话停用。其他 mod 仍可使用。
- 出现 `Worker … exited` 或 `Worker … timed out` 时，`Affected mods` 列出同一进程内受影响的实例，`Failed calls` 是未完成的请求数。父会话保留，工作进程内尚未保存的更改可能丢失。重试前先核对文件和工具的执行结果，CM 不会自动重发这些请求。
- 下次启动若显示 `disabled after crash`，请先更换故障版本，再按提示执行 `cm mod enable <id>` 并重启。若提示 `Unattributed worker crash`，或只有超时和退出记录，CM 不会据此停用任何 mod。可用 `cm --safe-mode` 排查，受影响列表中的其他 mod 也可能只是同时中断。

[架构](architecture.md) · [重构前的用户指南](https://github.com/DSLZL/CM/blob/pre-refactor/docs/mod-user-guide.md)
