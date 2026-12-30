# translate

默认用离线词表示范内容与显示分层。输入「你好世界」，模型收到 `Hello world`。助手回复 `English answer` 时，界面显示「中文回复」，历史仍保存英文。未命中的短语保持原样，流式批次不发送给翻译服务。

要翻译其他文本，可安装自己信任的 `translation-backend` 1.x 服务 mod。服务 `translation-backend/translate` 接收 JSON 对象，字段为 `text`、`target`（`en` 或 `zh`）和 `api_key`，返回一个 JSON 字符串。服务实现由作者选择。设置 `cm mod config translate backend=service` 后，只有该服务会收到待译文本和密钥。服务缺失时返回不可用。

通过标准输入运行 `cm mod config translate --stdin api_key` 交给 CM 存储。请先用 `cm mod doctor` 确认系统钥匙串可用，参阅[设置存储说明](../../../docs/user-guide.md)。切回 `backend=offline` 即停止服务调用。

在本目录执行 `cargo cm test` 和 `cargo cm pack`。在 Linux x64 上用 `cargo cm check translate-0.1.0-linux-x64.cmod` 核对生成的包。ARM64 使用 `linux-arm64` 后缀。这个版本的作者工具生成 musl 包，旧 GNU 版 CM 用户请先阅读[迁移指南](../../../docs/linux-migration.md)。

其他平台的安装方法见[作者指南](../../../docs/author-guide.md)。本示例采用 MIT 许可，并非 OpenAI 官方项目。
