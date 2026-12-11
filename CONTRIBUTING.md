# 参与开发

在干净的 CM checkout 根目录运行以下命令。`rust-toolchain.toml` 固定了 workspace 使用的 Rust 版本，Cargo 使用仓库里的锁文件解析依赖。

```sh
cargo test --workspace --locked
cargo xtask lint
```

第一条命令验证 CM 自有 workspace。运行时测试从测试支持 crate 获得 Host 身份，测试用动态库由同一个辅助 crate 按需构建。第二条命令检查内部 crate 的依赖方向、禁用写法和许可证。

## CI

每个 PR 在 GitHub 托管 runner 上运行 workspace 快速检查，从 main 恢复 Cargo 下载和依赖的编译缓存。main 的推送运行同一组检查并更新缓存。可在装有 `rustfmt`、`clippy` 和 `cargo-deny` 的 checkout 里执行同一组命令。

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
cargo xtask lint
cargo xtask gen --check
cargo xtask upstream check
```

PR 修改 `upstream.toml`、`integration/`、`crates/cm-codex/` 或 `crates/cm-runtime/src/ui/` 时，追加 Linux x64 的 Host 构建与测试。在 Linux x64 上安装 Rust 和 Docker 后运行 `cargo xtask ci linux-x64`。命令进入 manylinux_2_28 容器，构建同版本的集成 Host，校验 glibc 符号、版本、CLI 与共享目录，打包到 `target/ci-output/`。其他平台在对应的 runner 或本机执行 `cargo xtask ci <平台>`。

在同一 checkout 中可以分开准备、编译、测试、打包和查看报告。测试与打包使用编译阶段产生的程序和测试夹具。

```sh
cargo xtask ci linux-x64 --stage setup,compile --cache sccache
cargo xtask ci linux-x64 --stage test --cache sccache
cargo xtask ci linux-x64 --stage package,report --cache sccache
```

`sccache` 模式由 setup 下载并校验固定版本的 sccache，编译阶段结束后在 `target/cache-report.json` 记录统计。`mbx` 模式使用构建环境 PATH 上的 mbx。`none` 模式沿用调用方的 Cargo 编译环境。

用 `cargo xtask ci dispatch-plan linux-x64 sccache --trigger push --ref refs/heads/main` 查看指定平台的计划，其中包含提交 SHA、缓存键、恢复顺序和写入许可。省略 `--trigger` 时生成只读手动计划。

把 `dispatch-plan` 换成 `dispatch` 即可派发当前提交。派发前设置 `GITHUB_REPOSITORY` 为主仓库的 `组织/仓库`，把组织 App 的安装令牌交给 `GH_TOKEN`。手动排查可加 `--write` 启用保存，或加 `--inject-failure test` 验证测试失败时的缓存行为。

### 维护构建库

在主仓库所属组织内安装 GitHub App，选择主仓库和构建库。App 需要 Actions 写权限来派发任务、内容读权限来核对工作流。mbx 升级需要主仓库的内容和 Pull requests 写权限。主仓库配置变量 `CM_BUILD_APP_CLIENT_ID` 与 secret `CM_BUILD_APP_PRIVATE_KEY`。有最新正式版维护分支时，将完整分支名如 `release/0.175` 填入变量 `CM_LATEST_MAINTENANCE_BRANCH`。

在主仓库启用自动合并，并将 PR 快速通道设为合入检查。同一大版本的 mbx 升级通过六平台对照后进入自动合并。

构建库的默认分支为 `main`。把下面的输出存为对应构建库的 `.github/workflows/build.yml`。mbx 库使用同一命令，末尾参数改为 `mbx`。

```sh
repository='实际组织/CM'
cargo xtask ci render-shell "$repository" linux-x64 standard
cargo xtask ci check-shells "$repository"
```

主仓库的 main、`release/*` 和 `v*` tag 触发六个标准库，main 同时运行 mbx。每次派发前核对构建库模板，构建库读取同一份派发计划。main 与配置的最新维护分支允许写缓存。标准构建产物保留 14 天，缓存报告保留 90 天。

在 Actions 里从 main 手动运行 **CM 六平台构建** 即可预热，也可以执行 `gh workflow run cm-build.yml --ref main`。预热只准备环境和编译。工作流每周一和周四 UTC 03:13 自动预热。

主仓库运行的 **summary** 作业按平台并排列出两条流水线的编译耗时、命中、恢复和保存结果、测试状态及构建库用量。超过 9 GB 的库会显示提示。每个构建库也上传自己的 `cache-report.json`。

用包含 Actions 权限的组织 App 安装令牌运行以下命令。设置 `GITHUB_REPOSITORY` 和 `GH_TOKEN` 的方法与手动派发相同。

```sh
cargo xtask ci cache list --platform linux-x64
cargo xtask ci cache usage
cargo xtask ci cache prune --platform linux-x64 --generation g1
cargo xtask ci cache compare --last 10
```

`prune` 默认列出匹配项和总大小，追加 `--yes` 才会删除。常规构建自动修剪前一份 sccache 快照，mbx 缓存按 GitHub 的规则淘汰。对照命令只统计 main push，预热不会计入热构建中位数。

升级 sccache 时更新 xtask 平台表中的版本和各归档的 SHA-256。升级 mbx 时改同一平台表读取的 `xtask/src/ci/mbx-version.txt`。构建库模板从派发计划读取这些版本。

## 更新 Codex 集成

在仓库根目录运行 `cargo xtask upstream sync`。它在 `target/upstream/codex` 建立 `upstream.toml` 指定的分支。Codex workspace 通过相对路径引用 CM crates，修改 CM 源码后可直接重建。

在集成分支编辑和提交钩子。从 CM 仓库根目录运行 `cargo xtask upstream export` 生成补丁，再用 `cargo xtask upstream check` 检查应用顺序、导出结果和钩子。无法写成钩子的上游改动在 `integration/codex/EXCEPTIONS.md` 登记原因。
