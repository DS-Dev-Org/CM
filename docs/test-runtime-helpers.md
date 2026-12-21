# 状态租约与崩溃恢复的子进程证据

核对同一提交、平台和运行尝试的 nextest 选择与 JUnit。下表四个父用例各计一次独立行为。七个 `#[ignore = "child"]` 入口在常规发现中保持忽略，父用例通过 `--exact` 和 `--ignored` 单独启动它们。完整执行一轮涉及七次助手调用，其中五次需正常完成并返回断言结果。父用例为管理身份启动的同名副本也只计入进程次数。

| 父用例 | 助手 | 父用例要求的证据 |
| --- | --- | --- |
| [state / restart_and_rollback](../crates/cm-runtime/tests/state.rs) | `read_after_restart` | 回滚后独立进程读到 `42`，真实 mod 回显 `restarted`，重复加载返回 `state_busy`。移除后仍读到原值。 |
| state / stdio_lease_and_interruption | `lease_holder` | 收到 `lease-held` 后检查点返回 `state_busy`，写入失败。父用例中断并回收持锁进程，随后检查点完成，值仍为 `42`。 |
| state / terminal_lease | `terminal_owner` → `busy_writer` | 终端输入输出均已连接。持锁时写入和检查点各返回 `state_busy`，值仍为 `42`。内外两份回执分别匹配，终端夹具看到 `terminal-checked`，释放后检查点完成。 |
| [crash / fault_then_two_restarts](../crates/cm-runtime/tests/crash.rs) | `run_fault` → `run_recovered` → `run_enabled` | 故障分派前出现 `trigger-test-fault`，Unix 核对 `SIGSEGV`，Windows 核对 `0xc0000005`。首次重启无活动绑定，状态和标准错误均有恢复提示，禁用记录核对所有者、模块、地址及指令。再次重启显式启用后回显 `recovered`。 |

[回执](../crates/cm-runtime/tests/fixture/receipt.rs)使用每次启动独立的临时目录。子进程完成断言后独占创建文件，写入本次目录标识、实际测试线程名和检查结果。调用方要求直接启动的进程成功退出，并逐项匹配回执。终端场景中直接启动的是 [Python 夹具](../crates/cm-runtime/tests/fixture/terminal.py)。Windows 的 ConPTY 以标记确认完成，未单独报告终端内进程的退出码。回执随临时目录清理，JUnit 保留父用例结论。

`state / rejects_skipped_or_incomplete_helper` 单独计为一项检查。它实际启动零匹配过滤和非法参数两种子进程，另用临时文件替换调用标识、用例名或删去最后一项结果，逐一核对拒绝原因。夹具生成的对照结果不计入真实重启次数。

父用例缺失、跳过、失败或取消时，不能按助手的发现记录补算通过。状态与崩溃涉及进程和原生库，须按各端记录核对。本文不覆盖 Windows 信任校验助手，也不调整测试选择。
