# CM

CM（Codex CLI Modloader）通过原生动态库为 Codex CLI 提供 mod 扩展。**非 OpenAI 官方项目。**

M0 正在重建 workspace、Codex 集成和构建流水线。新版 mod 加载从 M1 开始。

- [架构](docs/architecture.md)
- [用户指南](docs/user-guide.md)
- [作者指南](docs/author-guide.md)
- [开发与验证](CONTRIBUTING.md)
- [重构前的源码、文档和验收记录](https://github.com/DSLZL/CM/tree/pre-refactor)

Linux 目录枚举使用已打开的目录描述符。原生加载器仅为封存的 memfd 使用 `/proc/self/fd/<n>`，将已验证的字节交给动态链接器。

## 许可

| 范围 | 许可证 |
| --- | --- |
| Codex 源码、CM 对 Codex 的集成补丁、ABI、SDK、声明宏和测试支持 | [Apache-2.0](LICENSE-APACHE) |
| CM 运行时、命令、作者工具、集成层和 `xtask` | [MPL-2.0](LICENSE-MPL) |
| 作者模板和示例 | [MIT](LICENSE-MIT) |

[NOTICE](NOTICE) 保留项目和上游署名。
