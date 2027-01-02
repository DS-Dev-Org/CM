# M1-15 编译前的测试分流

这是[路径分流说明](test-route-audit.md)的补充。范围锁定为 [`c2814a9`](https://github.com/DS-Dev-Org/CM/tree/c2814a93527add2a45bce8b3f07f26730bffe93e)。正式快检、工作区全量构建和 Host 验收均沿用原计划。只在标准 Linux x64 构建库的独立分支试省一个空的 libtest 程序。

## 两端完整发现

主仓 [Linux x64](https://github.com/DS-Dev-Org/CM/actions/runs/53332716001/job/165166773299) 和 [Windows x64](https://github.com/DS-Dev-Org/CM/actions/runs/53332716001/job/165166773000) 使用同一棵源码树、Rust 1.95.0 和 nextest 0.9.152。两端都把 Cargo 声明与未加过滤的完整清单逐项配对，包括架构、包、目标种类、构建平台、特性、条件编译、入口文件、非测试程序和摘要。历史的 16 个零测试程序只用于定位，这次默认配置各有两个。

| 范围 | Linux x64 | Windows x64 |
| --- | --- | --- |
| 默认工作区，23 个测试目标 | 259 选中，10 忽略 | 254 选中，11 忽略 |
| 工作区启用 SDK `testing` | 263 选中，10 忽略 | 258 选中，11 忽略 |
| 工作区启用运行时 `fault-injection` | 快检未要求 | 256 选中，11 忽略 |
| 示例独立工作区 | 5 选中 | 5 选中 |

各行单独发现，范围有重叠。[Linux 原冷验收](https://github.com/DS-Dev-Org/CM-build-linux-x64/actions/runs/52189666045/job/161386151556) 和 [Windows 原冷验收](https://github.com/DS-Dev-Org/CM-build-windows-x64/actions/runs/52189670473/job/161386165550) 的默认目标、用例和状态已分别与这两份清单核对，逐条一致。Windows 的全工作区特性对照覆盖快检关心的包，实际快检仍按 ABI、SDK 和运行时分开。表内数量描述发现结果，只有有执行终态的用例才计通过。

## 逐目标处置

下表列默认发现总数，括号内是其中的忽略数。横线表示 Cargo 不将其列为测试目标。末三行属于示例工作区。除第二行的隔离试验外全部保留。

| 目标 | Linux | Windows | 责任与消费者 |
| --- | --- | --- | --- |
| `cargo-cm` | 2 | 2 | 元数据异常、原生目录检查。库还嵌入作者模板、许可和 NOTICE，驱动普通命令行。 |
| `cargo-cm::bin/cargo-cm` | 0 | 0 | 仅试省 `--test` 生成的空外壳。`main.rs` 只转发参数和退出状态，没有 `cfg(test)` 分支、模块引用或生成入口。同源普通程序仍编译、核验并运行。 |
| `cargo-cm::author` | 6（1） | 6（1） | 五个作者用例运行新项目、打包、更新和工具失败路径。保留父进程调用的 `invoke_native` 和 `aux-cargo-cm`。 |
| `cm-cli` | 2 | 2 | 注册和参数边界。`cm-codex` 在独立工作区调用 CLI。 |
| `cm-runtime` | 101（2） | 98（3） | 核心库供 CLI 和作者工具使用。保留 ELF、Windows 目录句柄、信任校验、状态子进程及平台锁差异。 |
| `cm-runtime::bin/cm-manifest-schema` | — | — | `schema` 特性下的生成命令。`xtask gen` 需要它输出清单和文档。 |
| `cm-runtime::crash` | 5（3） | 5（3） | 故障与两次重启、panic 回退。三个忽略入口由父进程启动。 |
| `cm-runtime::ext_commands` | 2 | 2 | 命令所有权、拦截和受保护的管理入口。 |
| `cm-runtime::ext_model_io` | 3 | 3 | 翻译、历史、分批输出与 Host 夹具。 |
| `cm-runtime::ext_model_request` | 4 | 4 | 请求计数、取消、重入和预算夹具。 |
| `cm-runtime::ext_tools` | 12 | 12 | 工具注册、调度、权限与状态栏，生成三 mod 的 Host 夹具。 |
| `cm-runtime::reload` | 5 | 5 | 整轮交接、版本切换和安装锁。 |
| `cm-runtime::runtime` | 8 | 7 | 原生分发、ABI、时限与队列取消。Linux 另有并行拒绝后保留原生基目录的检查。 |
| `cm-runtime::settings` | 2 | 2 | 声明校验、轮次边界和敏感值隔离。 |
| `cm-runtime::state` | 9（4） | 9（4） | 租约与回滚。四个忽略入口由父用例运行。Windows 故障特性另加改名前写失败。 |
| `cm-runtime::store` | 2 | 2 | 安装替换与损坏隔离。Windows 故障特性再验中断安装。 |
| `cm-runtime::upgrade` | 2 | 2 | 升级提交故障、来源漂移和变体检查。 |
| `cm-runtime::bench/runtime` | — | — | 独立运行时基准，保留基准的编译责任。 |
| `cm-runtime::bench/statusbar` | — | — | 独立状态栏基准，保留基准的编译责任。 |
| `cm-runtime::custom-build/build-script-build` | — | — | Windows 构建脚本编译原生加载器并链接 `bcrypt`，保留 C 源码和头文件。 |
| `cm-test-support` | 4 | 4 | 临时目录、响应和夹具身份，运行时测试借此准备原生库。 |
| `codex-modloader` | 1 | 1 | 检查头部和视图边界。SDK、示例、文档测试各自保留。 |
| `codex-modloader::author` | 0 | 0 | 受 `#![cfg(feature = "testing")]` 控制。两端各增加四项，默认空也保留。 |
| `codex-modloader-abi` | 5 | 5 | 前缀、句柄、限额和协议值。运行时、SDK 与代码生成均依赖布局。 |
| `codex-modloader-abi::c_layout` | 1 | 1 | 编译 C 探针逐项对照头文件。仅适用 Linux、Windows x64。 |
| `codex-modloader-macros` | 1 | 1 | 过程宏单独为宿主编译，验证 Rust 类型及 serde 字段名。 |
| `xtask::bin/xtask` | 92 | 92 | 计划、打包及验收逻辑本身的回归。普通 xtask 另作编排和测量工具。 |
| `tool-concurrency` | 1 | 1 | 覆盖并发与回退的动态库示例，另验 `cargo cm pack`。 |
| `translate` | 3 | 3 | 验证显示分层、服务隔离和宽度的动态库示例，另验打包。 |
| `turn-budget` | 1 | 1 | 验证下一轮预算恢复的动态库示例，另验打包。 |

## 省略边界

- `cargo-cm::bin/cargo-cm` 对应 `debug/deps/cargo_cm-*` 形式的测试可执行文件。作者用例实际读取 [`CM_AUTHOR_BIN` 或 `CARGO_BIN_EXE_cargo-cm`](../crates/cargo-cm/tests/author.rs)，指向 `debug/cargo-cm`，Windows 带 `.exe`。两者路径、用途和摘要均独立。示例打包也使用普通程序。只试省前者，保留 `cargo-cm::author` 对普通程序的生成、配对及摘要校验。
- [构建计划](../xtask/src/ci/build/batches.rs)只接受同次实跑全量通过的记录和精确匹配的编译输入。核对固定提交、干净检出、目标集合、完整用例状态摘要、清单摘要、nextest 与配置，以及全部单元的源码、锁文件、生成输入、工具链、环境和特性指纹。未识别输入、新目标、新用例、不同特性或不同架构都不能沿用这个结论。[独立驱动](../xtask/src/ci/build/precompile.rs)在调用 `programs::assemble` 和 `batches::plan` 前决定，执行后不删清单。
- 无用例只指完整发现成功且该程序的原始用例表为空。过滤后为空和全忽略都有原始用例，照常保留。父进程负责执行的忽略入口保留原因，未独立增加成功数。缺项、无可运行用例、配套文件丢失或发现失败都阻止通过。若旧对照资料缺失或不匹配，就重新完整构建并重新发现。
- `tests/mods/example-tool` 是单独编译的原生动态库。打包、文档测试、清单生成、基准、C ABI、Host、模糊测试及其他平台的编译责任独立保留。普通库有下游依赖时，未把它的测试程序当作下游使用的库文件。

## 标准 Linux x64 对照

[作业 165170441331](https://github.com/DS-Dev-Org/CM-build-linux-x64/actions/runs/53333859501/job/165170441331) 在 Ubuntu 26.04 上使用项目的 manylinux 2.28 x64 环境，实测 4 个编译名额。[只读工作流](https://github.com/DS-Dev-Org/CM-build-linux-x64/blob/71be84b8d518e6b65070a54f3b6f741917ef074b/.github/workflows/m1-15-precompile-linux.yml)分别固定[独立驱动](https://github.com/DS-Dev-Org/CM/tree/c8d0d1aec0115d4007885a1cfa1188020ee315c4)和被测源码。先运行全部工作区程序，再把输出目录移开，只复制已核对的 nextest。各轮在相同路径重新构建，沿用进程环境与本次下载的依赖源码，未恢复程序，也未读写远端缓存。原冷验收已有独立 Host 和冒烟结果。本次只测工作区，未重编 Host。

| 实测 | 全量 | 编译前选择 |
| --- | --- | --- |
| 编译批次 | 14 | 13 |
| 主包 rustc 编译请求 | 28 | 27 |
| 依赖 rustc 编译请求 | 260 | 260 |
| rustc 含 `--emit=link` 的请求 | 265 | 264 |
| 链接器在工作区 `debug/deps` 成功输出的文件 | 35 | 34 |
| 其中与清单逐个配对的测试程序 | 23 | 22 |
| 含作者工具和原生夹具的程序总数 | 25 | 24 |
| 编译批次累计 | 97.134 秒 | 97.626 秒 |
| 单轮驱动耗时，含测试 | 246.181 秒 | 245.854 秒 |

实际少生成 `cargo_cm-040326f37ec8a68e`，大小 6,880,264 字节。原空目标批次有两个主包编译请求，省略后作者批次的请求数从两个增加到三个，净减少一次。其余 24 份程序的指纹、大小和 SHA-256 全部一致。两轮各启动一次，零重试，259 通过、10 忽略，逐条状态与原冷验收相同。作者测试五条实跑，包括临时新项目和打包更新。编译累计增加 0.492 秒，单轮总耗时减少 0.327 秒。只有一对样本，无法据此认定提速。

## 漏检检查与回退

[故障对照](../xtask/src/ci/test_precompile.py)只改隔离检出，逐项恢复原内容。工件 `precompile-worker`（18480654354）保留四轮报告和两侧的八份拒绝记录。

| 输入变化 | 实际结果 |
| --- | --- |
| 在 `main.rs` 添加首条测试 `first_failure` | 恢复全部 23 个测试程序，原 259 条通过，10 条忽略，新增一条失败，nextest 退出 100 |
| 在 SDK 清单中把 `testing` 加入默认特性 | 恢复 23 个程序，四条作者用例全部实跑，263 通过、10 忽略，退出 0 |
| 将 C 头文件的 `Status_InvalidArgument` 从 1 改成 137 | 全量和选择两侧的原断言 `c_header_matches_each_rust_field` 均失败，退出 100 |
| 过滤表达式 `none()` | 两侧发现命令退出 0，但清单中有未列出用例的程序，核验拒绝，零次启动，驱动退出 1 |
| 移开普通 `debug/cargo-cm` | 两侧都在程序核验时发现文件丢失，返回 `ENOENT`，驱动退出 1 |
| 损坏发现所用的二进制清单 | 两侧发现命令均退出 96，零次启动，驱动退出 1 |

出现漏检、配套丢失、清单不完整或丢掉独立编译责任时，停用候选并以完整计划重新取证。保留原失败。正式入口没有启用这项省略。
