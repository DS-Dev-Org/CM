# 运行时测试的子进程证据

## 状态租约与崩溃恢复

核对同一提交、平台和运行尝试的 nextest 选择与 JUnit。下表四个父用例各计一次独立行为。完整执行一轮另有三次管理副本启动和七次助手调用，两类进程均不增加独立通过数。

- 三个状态用例各自通过 `--exact` 启动同名管理副本。入口核对测试线程名，要求 `CM_FIXTURE_HOME` 与 `CM_RUNTIME_TEST_RECEIPT` 成对出现。副本绑定管理身份，执行完最后一个断言才返回各自的回执。
- 七个 `#[ignore = "child"]` 助手入口在常规发现中保持忽略，调用时使用 `--exact` 和 `--ignored`。其中五个正常完成的助手各有独立回执。`lease_holder` 预期被中断，`run_fault` 预期触发原生故障。

| 父用例 | 助手 | 父用例要求的证据 |
| --- | --- | --- |
| [state / restart_and_rollback](../crates/cm-runtime/tests/state.rs) | `read_after_restart` | 回滚后独立进程读到 `42`，真实 mod 回显 `restarted`，重复加载返回 `state_busy`。移除后仍读到原值，确认名称不符时清理必须返回 `state_ownership`。 |
| state / stdio_lease_and_interruption | `lease_holder` | 收到 `lease-held` 后检查点和写入各返回 `state_busy`。管理副本中断并回收持锁进程，随后检查点完成，值仍为 `42`。 |
| state / terminal_lease | `terminal_owner` → `busy_writer` | 终端输入输出均已连接。持锁时写入和检查点各返回 `state_busy`，值仍为 `42`。两份助手回执分别匹配，终端夹具看到 `terminal-checked`，管理副本在释放后确认检查点完成。 |
| [crash / fault_then_two_restarts](../crates/cm-runtime/tests/crash.rs) | `run_fault` → `run_recovered` → `run_enabled` | 故障分派前出现 `trigger-test-fault`，Unix 核对 `SIGSEGV`，Windows 核对 `0xc0000005`。首次重启无活动绑定，状态和标准错误均有恢复提示，禁用记录核对所有者、模块、地址及指令。再次重启显式启用后回显 `recovered`。 |

[回执](../crates/cm-runtime/tests/fixture/receipt.rs)使用每次启动独立的临时目录。子进程完成断言后独占创建文件，写入本次目录标识、实际测试线程名和检查结果。调用方要求直接启动的进程成功退出，并逐项匹配回执。终端场景中直接启动的是 [Python 夹具](../crates/cm-runtime/tests/fixture/terminal.py)。Windows 的 ConPTY 以标记确认完成，未单独报告终端内进程的退出码。回执随临时目录清理，JUnit 保留父用例结论。

`state / rejects_skipped_or_incomplete_helper` 单独计为一项检查。零匹配进程须正常退出且标准输出含 `running 0 tests`，非法参数进程须失败且标准错误含 `invalid-test-option`。另用临时文件替换调用标识、用例名或删去最后一项结果，逐一核对拒绝原因。夹具生成的对照结果不计入真实重启次数。

## Windows 校验器的 Job

Windows x64 和 ARM64 分别核对 [`trust::windows::tests::verifier_native_job_preserves_arguments_and_bounds_process_tree`](../crates/cm-runtime/src/trust/windows.rs) 的实际执行。它依赖同一测试程序内故意忽略的 `trust::windows::tests::controlled_child`。父用例完整执行一次，启动六个直接子进程和一个孙进程，只计一个独立通过。Linux 和 macOS 没有 Windows Job，这一项记为不适用。该用例验证进程管理，签名和发布来源仍需独立核验。

助手先核对实际用例名、带引号和反斜线的 Unicode 参数及环境值。正常分支必须返回 `verified bytes`。测试版[收集器](../crates/cm-runtime/src/trust/mod.rs)依据同次 Job 的标准错误标记、退出状态和实际读取长度区分以下拒绝原因，每轮清空观测。轮询、读取或启动失败均不能抵扣预期拒绝。

| 标记 | 同轮条件 |
| --- | --- |
| `fail` | 输出未超限，退出码为 3。另一次同标记对照必须读到 4。 |
| `sleep` | 输出未超限，等待达到两秒期限时进程仍未退出。 |
| `large` | 进程退出码为 0，标准输出实际读到 2 MiB 加 1 字节。 |

进程树场景中，直接子进程从独立管道收到孙进程的 `sleep` 标记，确认它仍存活后才回传进程号并退出。父用例在 Job 回收后核对孙进程已经消失或在等待期内退出。试图覆盖 `SYSTEMROOT` 或使用相对程序路径的请求须在启动前返回 `InvalidInput`。

## 必需项核对

[两端快检](../.github/workflows/cm-quick.yml)在 Linux x64 的 workspace 和 Windows x64 的 runtime 运行后，用[固定清单](../xtask/src/ci/runtime_helpers.py)核对选择与原始 JUnit。[受信控制端](../xtask/src/ci/witness.py)对构建库完整实跑的 Rust 报告逐端核对同一清单。作者搬迁、单独 SDK 或示例等子集沿用各自的范围。继承的结果须另核原始执行和指纹。

除上述四个父用例外，[状态单元测试](../crates/cm-runtime/src/state/tests.rs)还有两对父子。`helper_exec_does_not_inherit_the_state_lease` 等待 `state_unrelated_child` 就绪，在子进程仍存活时重取独占租约。`state_live_process_lease_is_released_by_sigkill` 等待 `state_lease_child` 持锁，核对互斥与共享行为，终止子进程后重新取得独占租约。

Linux 和 macOS 每端核对 6 个父用例、9 个独立忽略的助手和 1 个必跑负例。Windows 每端增加 1 个父用例与 1 个助手。发现缺项、父用例误忽略、助手被独立选中和 JUnit 漏报或跳过必需项都会失败。即使发现和 JUnit 同时漏掉一个父用例，固定清单也能指出该项。

控制端从 Git 树重建清单。仅在 `tests/state.rs` 与 `1f1f038` 的 SHA-256 完全一致，且未引入 `fixture/receipt.rs` 和 `runtime_helpers.py` 时，免除新增的 `rejects_skipped_or_incomplete_helper` 负例。原父用例和助手仍须逐项匹配。
