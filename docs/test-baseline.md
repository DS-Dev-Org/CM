# Rust 执行基线

主仓 Linux x64 快检在 `cargo xtask ci lanes` 中读取[冻结执行记录](../xtask/src/ci/fixtures/execution-baseline.json)，把对照写入 `cm-lane-plans-<运行号>-<尝试号>` 的 `ci-lanes.json` 中的 `execution_baseline`。这份历史报告只用于核对原始计数，不参与派发或测试选择。

| 样本 | 双快检 | 六端推送 | 标准库的原始测试 |
|---|---|---|---|
| `40322a9` 原样本 | [50491940444 第 2 次](https://github.com/DS-Dev-Org/CM/actions/runs/50491940444/attempts/2) | [50491940455 第 1 次](https://github.com/DS-Dev-Org/CM/actions/runs/50491940455/attempts/1) | [PR 42](https://github.com/DS-Dev-Org/CM/pull/42) 合并候选 `6f0e8e7` |
| `ed8d578` 实施基线 | [50729073941 第 1 次](https://github.com/DS-Dev-Org/CM/actions/runs/50729073941/attempts/1) | [50729074061 第 1 次](https://github.com/DS-Dev-Org/CM/actions/runs/50729074061/attempts/1) | [PR 64](https://github.com/DS-Dev-Org/CM/pull/64) 合并候选 `dd600d4` |

每套记录含 18 个范围。快检由 `cm-quick.yml` 在 Linux x64 运行工作区和示例，在 Windows x64 运行 ABI、SDK、运行时与示例。工作区和 SDK 启用 `codex-modloader/testing`，Windows 运行时启用故障注入。六个标准库与六个 mbx 库各用 `build.yml` 和该端的 Cargo 及二进制清单执行 worker 范围。macOS x64 在 ARM64 上通过 Rosetta 2 执行。

## 怎样核对

1. 从主仓 `cm-build.yml` 的两份 `cm-cache-*` 工件追溯每一端。标准库从 `ci-main-results.json` 的 `flow.results[].choice.hits.rust.origin` 找到既有来源。原样本 mbx 取 `ci-cache-results.json` 的六个构建，实施基线 mbx 取 `flow.results[].attempts` 的六次验收。打包或交付作业不计作测试。
2. 对照主仓和构建库的 ZIP 摘要、工作流提交、运行、尝试号与作业。快检取 `rust-tests-*` 中每个范围的 `result.json` 与 `junit.xml`。构建库取 `cache-report.json` 中的 `rust_tests`。保留原始 JUnit 摘要和 UUID，实际源码与执行工作流的提交分列。过期时间仅供追溯，快照不授予复用资格。
3. `cases` 每行以二进制 ID 和完整用例名为键。最后一列逐字符对应 `runs` 中同位置的原始 JUnit，`p` 表示通过，`i` 表示已忽略，`-` 表示未出现在该范围。用这些终态重建排序后的选择，与 nextest 发现时保存的 `inputs.selection` 摘要及通过和忽略数分别对照。出现未完成、额外跳过或失败时不能沿用成功样本的计数。

一次实际 nextest 调用计一次启动。两次推送的标准库各继承六份测试记录，原作业中的启动与通过数保留在 `runs`，本次推送的新增计数均为零。原样本只计 mbx 的六次实跑，共通过 1,394 次，忽略 56 次。按二进制和全名去重后有 243 项通过，六端共同通过 225 项，其中 59 项属于 xtask 的 CI 模块。共同名称不能证明故障覆盖相同。辅助进程、文档测试、示例打包、Python、Host 冒烟和性能测量不会额外增加这些 nextest 计数。
