# 共同 CI 用例的旁路对照

[逐项审阅表](../xtask/src/ci/common_ci/review.json)以 `xtask::bin/xtask` 和完整用例名定位原断言。[只读工作流](../.github/workflows/m1-15-common-ci.yml)只响应主仓 `validation/m1-15-common-ci` 分支的推送。它在 Linux x64 上对 59 项各执行一次，用于核对以下建议。现有快检和十二库选择保持原样。

| 建议 | 项数 | 集中条件或保留原因 |
| --- | ---: | --- |
| `main` | 38 | 同一份受信源码、断言、夹具、工具链和执行参数。只比较内存数据、Git 路径字节、静态配置或生成文本，主仓检查所有适用平台与流水线的输入。 |
| `retain` | 21 | 路径解析、命令环境、文件读写、进程退出、Git 仓库或脚本启动参与测试。Linux、Windows、macOS 各保留 x64 和 ARM64。 |

例如，`macos_builds_get_the_longer_timeout_and_all_standard_targets_share` 对照十二库两分支的超时和交付文本，可以集中。`every_test_entry_executes_its_own_guard_before_checkout` 会运行生成的 Python 校验、读写临时目录，并在 Linux 用 Bash 检查冷启动。`test_plans_roundtrip_on_all_twelve_workers` 还要从临时 Git 树读取锁文件。这两项保留整条测试，十二库文本检查集中后仍须验证真实平台行为。macOS x64 单列 ARM64 宿主上的 Rosetta 执行。

## 从原始样本到本次执行

1. [原六端 mbx](https://github.com/DS-Dev-Org/CM/actions/runs/50491940455/attempts/1)的源码为 `40322a9`。[对照脚本](../xtask/src/ci/common_ci.py)从 [#81](https://github.com/DS-Dev-Org/CM/pull/81) 只读取 `execution-baseline.json`，核对 Git 对象 `3d5c171a84a98b5a4ce2c21722f1d9c10236c770`。从终态还原每端全量选择，匹配各自的 nextest 发现摘要，再取六端实跑交集中的 `ci::` 用例。快检、标准库继承和实施参照 `ed8d578` 的 76 项均不计入。
2. `history.runs` 保留每端的来源、架构、选择摘要、JUnit、运行、作业和工件。`cases` 给出断言文件及其本次 Git 对象、分类、依据和建议保留的构建平台。每项的 `historical` 按 [关联表 17462376458](https://github.com/DS-Dev-Org/CM/actions/runs/50855858305/artifacts/17462376458) 的 `cm/test-links/1` 规则重建六个旧实现键，与原执行 UUID 配对。可按 UUID 在关联表的 `executions` 中查对应实现键的 `passed` 结果。作业只读冻结记录，未重下载关联表或旧程序。
3. 主仓只构建固定基线 `1f1f0380daebc8901b8837dc86149bad4a9f9072` 的 xtask，使用基线锁定的 nextest。对照提交只提供按 Git 对象固定的脚本和审阅表。新实现键使用 `common-ci` 范围、基线源码、Linux x64、实际测试程序摘要和空显式特性列表。历史键与本次键分开，即使用例同名也不能转移执行结果。例如 `scheduler_events_and_evidence` 在两个版本中调用的 Python 脚本集合不同。
4. `main` 仅代表旁路建议。混合用例、新增入口或无法证明独立的输入维持原范围。各端仍需按同一候选核实相应的标准和 mbx 执行、工具、Shell、文件系统及实际架构。两路独立判断证据资格。缺项、失败、取消、输入变化或新旧选择差异未解释时，维持完整选择。此处没有接入生产、改变发布门槛或测算节省。

## 模板反例和验收

从基线登记的十二个物理仓库分别渲染 `main` 和 `ci-test`，按仓库、分支记录 24 份摘要。临时目录中的 `gh` 只向基线 `xtask ci workers check` 返回离线查询夹具。正例要求 24 项均为 `ok`。随后只把 Windows ARM64 mbx 的 `ci-test` 副本中 `contents: read` 改为 `contents: write`。要求检查器退出码为 1、错误明确指向一个入口不符，且仅该分支为 `drift`。渲染文本和故障副本都不作为工作流执行。夹具中的分支提交是占位值，线上模板状态须独立核实。

工件 `m1-15-common-ci-<运行号>-<尝试号>` 保留 14 天。验收时核对以下记录。

- 对照提交、工作流提交、作业编号及结论与 `report.json` 的来源、逻辑作业、架构和 `exit = 0` 一致。由托管记录另核上传工件 ID、摘要和有效期。
- `result.json` 与 `junit.xml` 的 UUID、选择、终态和摘要相符。一个 nextest 范围启动一次，原 59 项各通过一次，零重试、零漏跑。其他用例仅在本次定向对照中过滤。计数单位为外层 Rust 用例，内部平台循环和 Python 子用例不另计。
- `templates.before`、`templates.after` 与上述预期一致。正反对照各自保留检查器输出。单模板反例证明离线入口漂移可定位。其余平台的现实行为仍以对应端托管记录为准。
