# tool-concurrency

接管 `tool.schedule`。串行运行 `exec_command` 和 `write_stdin`，允许 `view_image` 并行，其他工具沿用上游判断。同一位置只能启用一种策略。

在本目录执行 `cargo cm test` 和 `cargo cm pack`。在 Linux x64 上用 `cargo cm check tool-concurrency-0.1.0-linux-x64.cmod` 核对生成的包。ARM64 使用 `linux-arm64` 后缀。这个版本的作者工具生成 musl 包，旧 GNU 版 CM 用户请先阅读[迁移指南](../../../docs/linux-migration.md)。

其他平台的安装方法见[作者指南](../../../docs/author-guide.md)。本示例采用 MIT 许可，并非 OpenAI 官方项目。
