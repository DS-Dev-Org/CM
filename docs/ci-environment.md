# CI 环境维护

Rust 验收会通过 xtask 启动 Python 测试。这些测试还读取同目录的模块、策略和回放数据。调度器从锁定的 Git 提交提取 `xtask/src/ci/` 下的 Python 和 JSON 文件，按路径及内容核对 Rust 执行输入。新增、修改和删除都会使旧 Rust 通过记录失效。未改变编译输入时仍可恢复原程序。各 Host 套件继续按自己的输入核验。

例如 #48 仅调整了两份回放脚本和文档。Linux x64 的 [50517022124](https://github.com/DS-Dev-Org/CM-build-linux-x64/actions/runs/50517022124) 实跑了 CLI，Rust 沿用上一批的报告 17320074960。迁移时保留这份报告及原计划。核对脚本摘要后，应在新批次执行 Rust 用例并登记新的来源。

作业准备好工具链后，`cargo xtask ci` 在 `cache-report.json` 中保存一次 `environments.worker`。Linux 的 Ubuntu 冒烟另存 `environments.native-smoke`。同一个作业的程序和套件共用一份，不用另一台机器的探测值填空。

| 目标 | runner 与执行方式 | 选择字段和单次探测成本 |
| --- | --- | --- |
| Windows x64 | windows-2025，原生 x64 | cl、link 各一次，核对 x64 SDK 头文件和库，读三个运行库摘要 |
| Windows ARM64 | windows-11-arm，原生 ARM64 | 同上，要求 ARM64 cl 与 kernel32.lib |
| Linux x64 | ubuntu-26.04，原生 x64 | manylinux_2_28 内查 cc、ld、glibc、ldconfig，最多读三个库及 bwrap。Ubuntu 作业独立采集 |
| Linux ARM64 | ubuntu-26.04-arm，原生 ARM64 | 同上，只用本架构容器及原生库 |
| macOS ARM64 | macos-26，ARM64 原生 | xcodebuild、Apple Clang、ld、SDK、系统系列各一次，部署目标未指定时查 rustc |
| macOS x64 | macos-26，ARM64 交叉编译，Rosetta 2 执行 | 同上，部署目标取 x86_64-apple-darwin |

Windows 环境变量缺失时按需查 vswhere、Kits 注册表及 Include 下一级版本名。只检查目标头文件和导入库。不要打包环境、递归散列 SDK 或打印凭据。
macOS 链接器的文本版本不可读时，另查结构化版本，必要时用所选 ld 文件的 SHA-256 严格比对。文件摘要不参与版本区间匹配。Linux 若没有注入容器摘要，调度器从本次编译作业的 Docker 拉取记录核对标签和摘要，不使用原生冒烟作业的值。
`metrics.collections` 应为 1。`elapsed_us` 是探测耗时，`process_us` 包含 Python 启动。本地 Windows x64 一次探测为 89,983 微秒。各架构的真实耗时以各自的作业报告为准。

例如下列 v1 快照节选中，`identity` 固定平台条件，`tools` 按单元选择，`audit` 供追溯。工具缺测时保留 `value=null`、来源和原因。容器摘要只有入口提供时才可记录。

```json
{
  "format": 1,
  "identity": {"platform":"windows-x64","runner":"windows-2025","arch":"x86_64","execution":"native"},
  "tools": {"windows_sdk":{"value":"10.0.26100.0","via":"Windows Kits+target library","unknown":null}},
  "audit": {"ImageVersion":"20261213.340.1"}
}
```

## 复现历史失败

运行 `cargo test --locked -p xtask`。脱敏样本 [windows-25-1.json](../xtask/src/ci/fixtures/windows-25-1.json) 对应[调度 49983333743 第一次尝试](https://github.com/DS-Dev-Org/CM/actions/runs/49983333743/attempts/1)。
运行 49984318553 与 49984314660 在 20261207.335.1 生产 Host 和其他 24 个程序。49983564532 在 20261213.340.1 生产 xtask 测试程序。旧流程在已补过一次的情况下又按工件创建时间选中前一镜像，排除工件 17083278849，在测试前停止。回放不修改这次失败记录。

## 版本规则与证据

调度端从默认分支检出 [environment-rules.json](../xtask/src/ci/environment-rules.json)，将版本、提交及内容 SHA-256 写入 `environment_policy`。候选 Git 对象只用于对照，不执行其中的代码。下面是测试用例中的单向规则，示例证据不能用于线上批准。

```json
{
  "id": "msvc-1", "stage": "compile", "tool": "msvc", "platform": "windows-x64",
  "arch": "x86_64", "from": ["19.41.1","19.41.1"], "to": ["19.41.2","19.41.2"],
  "evidence": "fixture-1", "status": "active"
}
```

区间两端包含在内。只有阶段、工具、平台、架构和方向均匹配的唯一有效规则才可使用。反向、传递、重叠条目与跨架构均不授予资格。版本相同无需例外。项目锁定的 Rust、Cargo、上游依赖、编译后端、参数、代码与产物摘要必须精确匹配。动态输入无法确认时不共享。未知 SDK 仅阻止依赖它的编译复用，未知的执行依赖仅要求复验相应范围。

`programs`、`build_inputs` 与执行记录的 `fingerprint` 保留原始证据。`environment_checks` 另列生产、请求指纹、实测差异、规则和缺项。验收输入绑定可信规则摘要及原始记录。脚本实际嵌入的 `embedded/ImageVersion` 始终参与比对。Rust 执行的 `effective` 保留 nextest、选择、忽略原因、参数、程序和动态库。Python 解释器版本只影响用到它的套件。作者测试与辅助程序保持同次生产。工件来源、绑定、文件摘要或流水线冲突直接拒绝。

系统运行库通过程序的导入表关联。Windows 使用链接器的 `/dump /dependents`，Linux 使用 `readelf -d`，macOS 使用 `otool -L`。只读取文件，不启动工件。核对 `program_libraries`、`import_us` 和相应套件的输入。导入表不可读时，该程序涉及的执行结论需要重验。只读取其他测试程序的 DLL 不影响 CLI。实际读取镜像号的测试按其源码范围核对该字段。

### Host 冒烟使用的 Python

规则第 3 版为六个平台分别登记 `python-patch-<平台>`。`host-smoke` 只覆盖该平台实际支持的 CLI、扩展和展开后的模型交互套件。两个版本都必须是完整的正式版 `X.Y.Z`，并且 `X.Y` 相同。来源和目标各自核对区间，双向直接匹配。旧调度器不把这个组名当作具体套件。可以单独撤销一个平台的条目。

| 实测版本 | 其他输入均通过时的处理 |
| --- | --- |
| `3.15.2` 与 `3.15.3` | 任一方向可沿用合格冒烟结果。保留两端完整版本、差异、规则摘要和原始运行编号 |
| `3.14.9` 与 `3.15.0` | 重新执行受影响的冒烟套件 |
| 缺测、`3.15`、`3.15.0rc1` | 不继承该套件，即使两端字符串相同 |

原始[首次作业](https://github.com/DS-Dev-Org/CM-build-macos-arm64/actions/runs/50468665202)与[补验作业](https://github.com/DS-Dev-Org/CM-build-macos-arm64/actions/runs/50469781675)的环境节选保存在[回放样本](../xtask/src/ci/fixtures/macos-python-patches.json)。`test_execution.py` 逐方向核对两个环境及六平台适用套件，`test_flow.py` 核对派发次数。原汇总保持失败。版本兼容只适用于原本可继承的冒烟结果，不改变编译、Rust 测试、动态库、强制重测和发布的规则。

## 迁移与冲突

构建库的候选规则与计划绑定的版本不同时，匿名读取调度提交中固定路径的公开原文件。只接受完整提交号、原始地址和不超过 64 KiB 的规则文件。恢复前逐程序核验计划绑定的规则版本、摘要、来源和指纹。下载失败或文件不符时不能用候选规则代替。撤销检查仍实时查询默认分支和该分支当前的规则。

按原格式核验运行、工作流、尝试、有效期、压缩包、清单及文件摘要。旧记录可从同一可信运行的报告按需补读。缺少必要字段只令对应程序或断言未命中，不使用今天的版本补写旧报告。重新计算不刷新工件期限。程序与其配套文件始终由同次生产提供。

调度未分配机器时先核对现有可信快照。实际恢复前再次核实本机相关输入。已派发的作业发现执行条件变化时，对应继承项重新执行。若已证实编译工具不兼容，先只生产缺项。分散补编成功后仍有冲突，协调器在原批次的同一平台登记一次整批生产。续等、并发订阅和接管沿用登记的请求、代次与运行。整批生产后仍冲突则停止。验收作业禁止编译。日期差异、来源错误、测试失败、编译报错、运行器故障都不能触发整批生产。基础设施故障仍使用原有共享重试额度。

| 计划 | 程序与测试 | 缓存与交付 |
| --- | --- | --- |
| `auto` | 选择合格程序和已有结论，按缺口运行 | 测试入口只读，全命中 PR 仅跑快速通道 |
| `retest` | 可恢复程序，所选套件全部实跑 | 测试入口只读 |
| `rebuild` | 实编实测 | 可读编译及依赖缓存 |
| `clean` | 实编实测 | 只读依赖缓存 |
| `cold` | 空目录实编实测 | 不恢复缓存 |
| 普通 main | 仅缺正式包时核验 Host、结论和许可证后补包 | 沿用正式缓存权限，必交包不可省 |
| mbx 对照与升级 | 独立样本，单独核对测试和冒烟 | 禁止从标准库借程序或通过记录 |
| 标签与补发 | 在原标签对应的隔离计划中独立执行 | 沿用各自的正式入口、只读限制和授权来源 |

运行 `cargo test --locked -p xtask` 核对调度回放、固定入口及交付边界。用 `cargo xtask ci verify-preparation windows-x64` 复核临时项目的恢复、损坏文件和独立测试行为。

## 生效、停用和撤销

1. 在独立候选里保留 `enabled: false`，用历史样本和固定入口实测。对照 `environment_report` 的 `decisions`、`comparison`、`unexplained` 和作业摘要。新增命中必须能由审计字段、直接规则或完整的旧证据解释。任何一项无法解释都应停止启用。
2. 只有默认分支审核通过并启用的规则才可生效。增加例外前写明实际平台、工具、阶段和单向闭区间，用能追到原始运行、对照执行和工件的验证记录替换示例。每次变更递增 `version`。首次启用可保留空例外表。
3. 定向撤销时保留条目与证据，把对应 `status` 改为 `revoked`。紧急停用全部例外可撤销全部活动条目，保留已证明相同的输入。不得通过修改 PR 自报结果、旧报告或工件延长资格。
4. 按 `revoked` 中的来源、阶段、`gaps` 和引用路径定位受影响的程序、夹具、执行及汇总。重新选择、恢复和汇总都核对当前撤销状态。已运行的任务若失去依据，停止通过并用新计划复验缺口。独立平台和无关程序原样保留。恢复规则前使用新验证记录重新审核，已撤销的旧摘要不自动获得资格。

运行 `cargo test --locked -p xtask` 可复现 `test_environment.py` 中的定向撤销与 `test_flow.py` 中的局部重测。确认原运行、旧判定和失败记录保持不变，重测成功记录不引用旧规则，不新增缓存写权限。
