# {{name}}

这是一个 MIT 许可的 CM mod 示例，提供 `greet` 工具。本项目并非 OpenAI 官方项目。

运行 `cargo cm test` 用 MockHost 验证工具，再用 `cargo cm pack` 生成本机的 `.cmod`。这两步都无需安装 Host。
Linux 上请为本机架构安装 Rust 的 `x86_64-unknown-linux-musl` 或 `aarch64-unknown-linux-musl` 目标并配置对应的 musl 链接器。打包器会为动态库关闭静态 CRT。请用 `cargo cm check` 核对实际依赖，旧 GNU 包需要用源码重新构建。
命令优先使用 PATH 中的 `cargo-nextest`，仅在找不到它时调用 `cargo test`。可用的文档测试也会单独运行。
发布前请把 `mod.toml` 中的仓库、修订号和发布说明改为自己的真实来源，运行 `cargo cm check` 检查发布兼容性。

[作者指南](https://github.com/DS-Dev-Org/CM/blob/main/docs/author-guide.md)
