# tool-concurrency

接管 `tool.schedule`。串行运行 `exec_command` 和 `write_stdin`，允许 `view_image` 并行，其他工具沿用上游判断。同一位置只能启用一种策略。

在本目录运行 `cargo cm test` 和 `cargo cm pack`。安装方法见[作者指南](../../../docs/author-guide.md)。本示例采用 MIT 许可，并非 OpenAI 官方项目。
