# CM 测试覆盖与移交样例

在[只读工作流](../.github/workflows/m1-15-test-handoff.yml)的 `test-handoff-运行号-尝试号` 工件中取 `sample.json` 与 `review.json`。这是供 dtask 读取的 CM 样例。生产调度、凭据、写入权和发版判断继续由 CM 持有。

1. 核对 `cm/test-handoff/1`、项目和固定提交。每个 `rows` 项分别以 `behavior`、`implementation` 和 `execution` 标识行为、实现与执行。多项行为可以共用一次 JUnit。以执行 ID 查 `evidence` 的仓库、提交、工作流、运行、尝试号、作业、平台、选择、JUnit 和工件来源。
2. `entry` 是原始范围、测试目标和用例名。`group` 保留 nextest 资源组，`reason` 说明选中条件，`fault`、`stage` 和 `expect` 描述保护范围。`coverage` 只表示该次测试器终态，`release` 另列发布义务。样例只覆盖已登记的 Linux x64 工作区断言，`unregistered` 保留未登记实现键，须回原始关联清单补足。
3. 新增的 `cm.author.missing-receipt` 检查缺环境与零匹配。相同行为、故障、阶段、期望与平台出现多个实现时，`duplicates` 只建议审阅。审阅人核对故障和副作用再决定，未获批准时保留原件。
4. `review.json` 的 `protection` 列出有记录的布局检查及交换偏移故障。每个样本按实际执行 UUID 列出，未把继承算入。历史成功不推断其他时段无失败。替代检查漏掉了原检查能捕获的故障，因此保留原检查。
5. `replay` 使用隔离的改名、重复和丢失证据样例。改名只迁移行为映射，新的实现需获得独立实跑。当前比较要求完整重建结果一致。格式不识别、原件丢失、必需断言缺项或实现变化时，恢复经核验的 CM 原件和完整计划。原件也不可用时停止复用并补验。

正式接管另审。dtask 与 CM 须分别固定提交、协议与权限，逐项对照所选行为、失败、取消、历史来源和成本，演练回退后再决定是否切换。此处未连接 dtask 或 dtask-infra。
