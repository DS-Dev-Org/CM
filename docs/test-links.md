# 从行为查到一次测试执行

主仓 Linux x64 快检在原始计划和 Rust 工件上传成功后生成 `cm-test-links-<运行号>-<尝试号>`。下载其中的 `test-links.json`，先核对 `schema = cm/test-links/1` 及 `source` 的仓库、候选、基线和运行。报告保留 14 天。[生成器](../xtask/src/ci/case_links.py)只读取现有发现与结果，补取各工作区的锁定 Cargo 元数据，不编译、不重复调用 nextest，也不改变现行测试范围。

## 读一条记录

1. 在 `behaviors` 找到 `g05-state-checkpoint-home`。沿 `implementations` 中的键查实现，从 `bindings` 对照断言文件、Git blob、故障、阶段、预期、覆盖层级、依赖、触发条件和发版义务。这个用例篡改检查点的 home 标识，要求恢复失败，事务候选和已发布状态保持不变。另四个标识分别追踪 Host、代次、配置和所有者变化。
2. 在 `executions` 中按该实现键查 `results`。五个行为共用一次测试，按实际 JUnit UUID 计启动。只认该执行的选中、忽略和过滤状态，`passed` 只表示测试器记录通过。辅助进程、模拟层及未到达的断言仍需单独审查。
3. 沿 `evidence` 找到运行、尝试号、工作流提交、作业、工件和 JUnit 摘要。对照 `rust-tests-linux-x64` 内同范围的 `result.json`、`junit.xml` 和根目录的 `commands.json`。本次上传回执只有工件 ID、摘要和配置的保留天数，作业为逻辑名，`expires` 留空。验收时再从托管记录核实作业编号和实际有效期。

## 字段与范围

| 字段 | 核对方式 |
| --- | --- |
| `history`、`behaviors` | [冻结表](test-inventory.md)保留 411 个 ID 及原判定，106 项另列缺失或已移动入口。六个冻结 ID 登记了直接断言，其余无明确映射的 ID 保持空列表。新增的 `cm.*` 行为单独登记，`frozen` 为空。 |
| `implementations` | 键为实现记录规范 JSON 的 SHA-256。本次 Linux x64 的两组 Rust 记录含范围、二进制 ID、完整用例名、源码、平台、显式特性参数、程序摘要、Cargo 入口及 nextest 资源组。未推导传递依赖的实际启用特性，也不从测试名称推断行为。 |
| `executions`、`campaigns` | [两组历史样本](test-baseline.md)共 36 个原始范围。本次另有工作区和示例两个范围。标准库继承保留生产方 UUID 和消费方源码，`new_starts` 为零。历史实现缺逐程序摘要和完整特性，独立存放，不能作为当前实现的执行凭据。 |
| `cargo`、`commands` | 根工作区、示例、全部 `tests/mods/*/Cargo.toml` 和 fuzz 的目标、入口文件、声明依赖及所需特性。文档测试按可测目标登记，命令级退出码与示例打包记录保留在 `commands`，不外推逐条通过。SDK、ABI、作者工具和短时并发的样本见[断言登记](../xtask/src/ci/fixtures/test-links.json)。 |
| `diagnostics.discovered_only` | 按类型列出仅发现的文档、示例、mod、基准、fuzz、快照、工作流及 Python 测试文件与函数。作者项目的模板测试 `tests::greets` 单独登记，模板改动后只记录文件。Host 按十二库计划展开，`artifact-probe` 单列为手动 test 阶段故障注入。未执行动态发现或 Host，也未确认独立长期压力入口。 |
| `helpers`、`diagnostics` | `invoke_native` 在常规枚举中忽略，关联 `cm.author.update` 的父测试。缺少回执的拒绝用例单列为 `cm.author.missing-receipt`，按[作者测试规则](test-author-receipts.md)计数。`unregistered` 列当前无登记的 Rust 实现，`cargo_unmatched` 列未匹配到目标的实现，`unmapped_frozen` 包含所有未关联的冻结项，含已退役项。 |

## 改动与缺口

换包或改名时保留行为 ID，在新登记的 `previous` 中列实施基线的旧三元组（范围、二进制 ID、用例全名）。拆分时每个新实现分别登记。同名、同源或历史通过都不转移结果。`changes` 列出对应关系。旧入口仍在、旧来源不存在、登记入口消失、显式特性或断言文件变化时，停止该条关联并报告原因。删除旧入口但未指明替代关系会进入 `unmapped_removal`。

随报告执行的隔离检查覆盖换包改名、拆分、特性变化、断言变动、同名新入口未登记、错误旧来源和未映射删除，结果列在 `checks`。检查失败或实际来源、命令、选择摘要和 JUnit 不一致会阻断报告。未登记和仅发现的入口需复核 `diagnostics.pending_review` 列出的行为、适用平台、互斥资源、触发及发版条件，沿用原测试范围。报告不授予结果复用、删测、退役或发布权限。

`mod_discovery` 检查同级测试 mod 的发现范围。`command_receipts` 核对文档退出码、逐示例打包状态、工作区提供的工具摘要、发现目标和程序摘要集合，并用记录副本检查缺项与矛盾。空测试目标允许没有选中用例。历史终态按原计划算法重新核对，十二库逐一匹配登记的物理 ID、名称、平台和后端。
