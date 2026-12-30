# turn-budget

每轮允许两次模型采样。超过 `max_samples` 时取消下一次请求。宿主维护采样编号，传输重试不增加次数，新一轮自动从 1 开始。修改 `mod.toml` 的默认值即可调整预算，配置 schema 由 `Limits` 生成。

在本目录执行 `cargo cm test` 和 `cargo cm pack`。在 Linux x64 上用 `cargo cm check turn-budget-0.1.0-linux-x64.cmod` 核对生成的包。ARM64 使用 `linux-arm64` 后缀。这个版本的作者工具生成 musl 包，旧 GNU 版 CM 用户请先阅读[迁移指南](../../../docs/linux-migration.md)。

其他平台的安装方法见[作者指南](../../../docs/author-guide.md)。本示例采用 MIT 许可，并非 OpenAI 官方项目。
