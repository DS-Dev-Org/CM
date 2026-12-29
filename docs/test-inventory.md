# 冻结用例迁移对照

[冻结清单](../xtask/src/ci/fixtures/case-inventory.json) 逐项列出 411 个历史行为 ID，保留它们在 `ed8d578f1449e8f6ab86d9231ad72e091c34f1ee` 对照时的迁移判定。原始登记来自 `pre-refactor`（`9e10997e0910bca47dcfcd6a30fac4931a39ebbc`）的 [分组用例](https://github.com/DS-Dev-Org/CM/blob/9e10997e0910bca47dcfcd6a30fac4931a39ebbc/ci/scripts/runtime_cases.py) 和 [独立入口](https://github.com/DS-Dev-Org/CM/blob/9e10997e0910bca47dcfcd6a30fac4931a39ebbc/ci/scripts/retry.py)。[检查点](https://github.com/DS-Dev-Org/CM/blob/9e10997e0910bca47dcfcd6a30fac4931a39ebbc/ci/program/acceptance.json) 的 393 个 ID 包含 372 个分组用例和 21 个独立入口，后续另增 18 个 [组合用例](https://github.com/DS-Dev-Org/CM/blob/9e10997e0910bca47dcfcd6a30fac4931a39ebbc/ci/program/cases.json)。

| 冻结状态 | ID 数 | 迁移说明 |
| --- | ---: | --- |
| `pending` | 238 | P04 6、M01 63、M02 2、G01 32、G05 28、G06 34、S01 16、S03 31、Program 18、consumer 2、review 6。逐项保留，等待对应行为及执行证据。 |
| `partial` | 8 | P04 的启停和两项错误视图、M02 嵌入入口、M03 进程、旧安装、后端及 G05 目录替换仍有缺口。 |
| `migrated` | 141 | 仅保留历史迁移结论。当前平台、实现和运行结果独立核对。 |
| `removed_abi` | 20 | P04 的 7 项旧数组或描述符检查和 5 项旧输出或错误缓冲区检查，M02 的 7 项旧注册接口检查和独立 release 错误。ABI v1 改用贡献列表、带大小的函数表和统一请求事件。 |
| `inapplicable` | 4 | `g06-tool-next-twice` 的旧续接句柄已由一次性调用替代。`concurrency-steer`、`concurrency-leaf-bound` 和 `concurrency-backend-scope` 依赖旧并发数输入、上限和后端协商。 |

## 缺少对应入口的项目

以下项目和待迁移状态重叠。缺入口只标明调查方向，继续保留原 ID 和验收义务。

| 涉及的 ID | 对照结果 |
| --- | --- |
| `g01-*` 32 项、`review-*` 6 项 | 原记录仅提议随旧钩子或 `tui_review` 删除，未指明替代入口。需先核对兼容消费者和退役依据。 |
| `program-*` 18 项 | [命令表](../xtask/src/main.rs) 中没有原定的 `cargo xtask smoke`。现有 [Host 冒烟](../integration/codex/tests/host_smoke.py) 需逐行为核实组合场景。 |
| `s03-*` 31 项 | 缺原定的 `crates/cm-runtime/tests/index.rs`。[索引单测](../crates/cm-runtime/src/index/mod.rs) 和 [二进制索引样本](../fixtures/binary-index/cases.json) 尚未逐项关联。 |
| `m01-zip-*` 19 项 | 原定的 `package` ZIP 单测需转查 [loader 安全测试](../crates/cm-runtime/src/loader/security.rs)。现有路径和解包上限检查仍需与各历史故障对照。 |

另有几处入口已移动或由其他测试调用。G05 的 5 个 `g05-state-checkpoint-*` 用例在 [state/tests.rs](../crates/cm-runtime/src/state/tests.rs) 保留原测试名。`g06-tool-reserved-name` 的断言位于 [ext_commands.rs](../crates/cm-runtime/tests/ext_commands.rs)。P03 组合驱动、C 布局子夹具和 Windows 命令沙箱子夹具没有独立的冻结 ID，不增补虚构编号。

旧版 `invoke_native` 在缺少 `CM_AUTHOR_TEST_HOME` 时直接返回。现在由[作者测试](../crates/cargo-cm/tests/author.rs)显式启动并核对[两次原生调用回执](test-author-receipts.md)。另有[状态](../crates/cm-runtime/tests/state.rs)、[租约](../crates/cm-runtime/src/state/tests.rs)、[崩溃恢复](../crates/cm-runtime/tests/crash.rs)和 [Windows 校验](../crates/cm-runtime/src/trust/windows.rs)的子进程入口。保留这些入口，按父用例核对实际调用和结果，独立空跑不增加覆盖。

## 托管核对

主仓 Linux x64 快检的工作区 nextest 执行 [`ci::inventory`](../xtask/src/ci/inventory.rs)。每组按冻结原表顺序取 ID，使用单个 LF 分隔、末尾不追加换行，对 UTF-8 字节计算 SHA-256。分别核对唯一性、总数、各组数量和摘要。负例删掉一个 ID、等量交换待迁移与旧 ABI 条目、跨组重用同名 ID。核验时在 `rust-tests-linux-x64` 的工作区 JUnit 中检查四个用例各自的执行结果。

后续迁移保留这份冻结对照，另按原 ID 关联替代入口、行为差异、适用平台和实跑记录。本表不参与测试选择，也不授权清理。
