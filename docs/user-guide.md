# 用户指南

## 在对话之间切换 mod

文件或索引安装、启用、禁用和更新会在下一轮对话开始前生效。比如在回复生成中更新翻译 mod，当前回复仍用旧版本，下一条消息才用新版本。多个对话同时进行时，等它们都结束后切换。状态栏中的 `2 old version(s) resident` 表示仍有两个已停用的旧库驻留在进程内，重启后释放。

正在写状态的 mod 需要先保存数据。管理结果中的 `queued: true` 表示变更正在等待轮次边界。在它完成前，请勿重复提交。若进程提前结束，下一次启动会重新核对待切换的计划。声明了 `reload = "restart"` 的 mod 和只能在启动时初始化的设置会提示 `restart required`，例如沙箱配置。此时请重启 CM。

开发时可将测试用 `.cmod` 放入私有的 `$CODEX_HOME/cm/dev/` 目录，并在 `cm-runtime.toml` 的 `enabled` 中明确列出它的 ID。这个目录用于未托管的本地配置。重编译后替换测试包，看到更新提示后检查来源，再输入 `/cm reload`。正在运行的会话会等到下一轮再加载。

## 排查崩溃

- 状态栏出现 `panic in tool.wrap` 等提示时，CM 会停用该 mod 到本次会话结束。出错的工具包装会被跳过。重启后可再试。
- 如果原生代码导致进程崩溃，重新启动 CM。定位到 mod 时，CM 会自动停用它并显示回调名。修好或换掉出错版本后，执行 `cm mod enable example`，把 `example` 换成提示里的 ID，再启动 CM。
- 执行 `cm --safe-mode`，以 `Safe mode` 启动。把该选项放在第一个参数位置。此次启动不加载任何 mod，也不会清除停用记录。

可用 `cm mod list --json` 查看包清单。只安装可信的原生代码。硬崩溃会终止当前进程，未保存的内存状态可能丢失。

[架构](architecture.md) · [重构前的用户指南](https://github.com/DSLZL/CM/blob/pre-refactor/docs/mod-user-guide.md)
