# 参与开发

在干净的 CM checkout 根目录运行以下命令。`rust-toolchain.toml` 固定了 workspace 使用的 Rust 版本，Cargo 使用仓库里的锁文件解析依赖。

```sh
cargo test --workspace --locked
cargo xtask lint
```

第一条命令验证 CM 自有 workspace。运行时测试从测试支持 crate 获得 Host 身份，测试用动态库由同一个辅助 crate 按需构建。第二条命令检查内部 crate 的依赖方向、禁用写法和许可证。

项目验收使用 GitHub 托管 Linux x64 runner。包含真实 Codex 的构建与平台验收通过独立的构建流程运行。 [CI 说明](ci/README.md)
