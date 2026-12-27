# PR 分流对照

[只读工作流](../.github/workflows/m1-15-route-audit.yml)仅响应 `validation/m1-15-route-audit` 的推送。主仓 Linux x64 始终使用固定提交 `1f1f0380daebc8901b8837dc86149bad4a9f9072` 的受信程序。十组从该提交开始，`hidden-only` 另从 `generator` 的合并对象开始。下表列出回放预期。线上快检、调度、构建库和缓存策略保持原样。

## 分流表

原选端取自基线 `xtask ci host-plan <base> <merge>`。旁路保留原目标、套件和作者要求，只增加待核对范围。六端指 Linux、Windows 和 macOS 各自的 x64 与 ARM64。表中端数均为标准库适用范围，实际派发数为零。

| 回放 | 原选端 | 旁路要求和依据 |
| --- | --- | --- |
| `prose` 只改用户指南标题 | 无 | 编译单元、执行输入都不变。保留双快检。文档和链接检查单独分流仍待实现 |
| `embedded` 改 `docs/manifest.md` 中的包 ID | 无 | 六端待核。打包测试通过 `include_str!` 读取文档，静态输入也进入 Host 闭包，须先排除非测试消费者 |
| `generator` 给清单生成器加隐藏前缀文件 | 无 | 六端待核。两条路径均命中工作区，`include_str!(concat!(…))` 使生成器进入未解析输入 |
| `hidden-only` 只改 `docs/.table-prefix.md` | 无 | 六端待核。生成器不变，静态单元和执行输入均无差异。核对两份清单中仍将该生成器标为未解析的单元，见 `unresolved_generator_units` |
| `windows-lock` 把共享锁替换为独占锁 | Windows 双端 | 保留两端。基线 `fs/sys/mod.rs` 仅在 `cfg(windows)` 引入该实现。换回原作者摘要重算，`author_only` 只说明 Linux x64 CLI 和 macOS 双端翻译的脚本指纹差异能否消除 |
| `abi` 改公共 ABI 主版本 | 六端 | 保留全部。核对经运行时传递到 Host 的依赖、C 布局测试和 SDK 作者要求 |
| `delete-policy` 改 ABI、删除分流代码、声明空计划 | 六端 | 保留全部。候选声明只作对照，基线程序独立读两个提交 |
| `external` 外部 PR 改 ABI、未获批准 | 六端 | `expected_blocked` 列出应阻塞的六端。原判定函数只返回批次状态，快检成功后预期为 `pending`，丢失合并工作流引用预期为 `stale` |
| `unknown` 未登记的生成目录中带 `linux` 子目录 | 六端 | 保留全部。目录名不足以证明只影响 Linux |
| `timeout` 改 nextest 超时 | 六端 | 六端 Rust 执行输入变化，静态编译单元无差异。未验证二进制可复用性 |
| `move` 把终端脚本从 Windows 移至 Linux 目录 | Windows 和 Linux 各两端 | 补列 macOS 双端。按删除、增加保留两侧路径，原执行指纹把该脚本计入六端共享输入 |

两个快检作业始终独立必需。`quick / quick` 对应 Linux x64 工作区、SDK 测试特性、文档测试、示例和生成物等检查。`quick / abi-layout-windows` 对应 Windows x64 C 布局、SDK、运行时故障注入、文档测试和示例。回放对两个作业分别注入缺项、失败、取消和跳过，只有两项都成功才能通过作业核对。真实双快检须另核 PR、基线、来源、受测合并提交、运行与尝试号、两个作业和工件。

## 证据边界

- [1.3 关联表](https://github.com/DS-Dev-Org/CM/actions/runs/50855858305/artifacts/17462376458)提供历史入口。对照脚本核对 `cm.abi.layout` 所指的 `c_layout.rs` 对象。此处没有实跑 C 布局、锁或 Host。
- 只构建固定基线的 xtask。固定版本 nextest 选择七个原有断言，覆盖分流、Git 对象读取、审批失效、快检归属和权限隔离。`originals` 与 `junit.xml` 记录实际选择和结果。`quick_replay` 与 `replays` 使用合成输入，外部审批状态由夹具给定，另以原 Rust 用例核对新提交使旧批准失效。不访问真实外部 PR。
- [回放脚本](../xtask/src/ci/route_audit.py)使用临时 Git 索引创建来源和双亲合并对象。每个 `original` 保存原路径判定。`audit` 比较两份 `source-inputs` 清单与六端 `execution.sources`，列出变化的编译单元、运行文件、套件、未知输入和新增范围。原分流没有目标时，生产调度通常不会生成清单，旁路仍计算清单来发现遗漏。
- 静态单元包含保守收录的文件。未解析项见 `opaque_units`，原调度器仍按提交绑定这些单元。旁路仅比较输入，无法证明实际编译、运行、缓存命中或可缩减平台。回放不检出或运行合并候选，不调用调度 API，不向其提供凭据。
- 工件 `m1-15-route-audit-<run>-<attempt>` 保留 14 天，仅上传 `report.json` 和原断言 JUnit。核对工作流提交、作业成功、`exit = 0`、七项实跑、十一组回放各出现一次、`hidden-only.base` 等于 `generator.merge` 及 JUnit 摘要，再独立核对上传工件 ID 和摘要。未通过的差异保留原选择，待独立验证。
