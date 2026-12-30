# 共享进程原型的服务与取消用例

## 独立工作进程

[进程用例](../crates/cm-runtime/tests/mod_host/native.rs)的 `native::services_continue_during_native_block` 在独立 `cm-mod-host` 中加载四个原生包。父进程按顺序号提交请求，以原请求编号等待、轮询或取消。工作进程只对仍在等待且归属相符的调用结算一次。已完成的编号再次查询会得到 `expired`。

`fast/echo` 的三个定时器通过原生 `HostApi.request` 发起。工作进程用有界队列提交计时请求。父进程核对本次调用、计时器编号和时间，等待后发回应答。子进程核对原请求与计时器编号，沿 `Event::Complete` 完成。这个通道只在显式启用原型的独立程序中登记。跨 mod 的嵌套服务在同一工作进程内按依赖表调用。

阻塞测试从父进程发出 1022 个待取消写入和一个会超时的请求，核对队列满、拒绝额外写入、逐项取消和重复结算。父进程还在 10 秒阻塞期间发出按键并取得更新后的状态栏格。正式终端的交互与重绘仍需接入实际 Host 后另验。

## 既有运行时回归

在托管快检的 `cm-runtime::ext_tools` 中核对 [`services::native_service_lifecycle`](../crates/cm-runtime/tests/checks/services.rs)。分别检查 Linux x64 和 Windows x64 的 JUnit，确认这个用例和复用状态栏读取逻辑的 `status_region_accepts_worker_frames_without_waiting_for_a_key` 都实际执行。

父进程准备四个独立的 `example-tool` 原生包，启动同一测试程序的单个用例。子进程绑定自身身份，加载一个 `Hub`。管道仅传测试输入和回执，每条最多 32 字节。父进程最多读取 4096 字节的标准输出，独立计时 60 秒，超时终止并回收子进程。

## 在同一次阻塞中检查

1. 串行的 `slow` 执行 10 秒的 `sleep`。另一个轮次提交 1023 个 `increment`，连同正在执行的请求占满 1024 个位置。下一次提交必须返回 `Busy`，其中一个已排队请求在 3 秒后得到 `Timeout`。
2. `client` 和显式设置 `reentrant=true` 的 `fast` 各有一个已返回但未完成的 `hold`。父进程发来的首个服务调用必须在 `client` 中等待。取消它前面的 `hold` 后，原生 `client` 通过 `HostApi.request` 调用声明的依赖 `fast/echo`，由 `Event::Complete` 收回结果。父进程须收到 `00 ff 01`。此时 `fast` 的 `hold` 仍在等待。访问未声明的 `slow/echo` 应得到 `unavailable`，`fast` 的宿主定时器应连续回调三次。
3. 父进程发送 `ctrl+g`，子进程经 `Hub::ui` 的按键路由和状态栏绘制读取原生 `meter` 回传的 `Meter key received`。随后取消排队轮次和 `fast` 的请求，检查剩余 1022 项均为 `Cancelled`，旧轮次不能再提交。兄弟轮次须能在 `sleep` 返回前重新接单。
4. 从提交 `sleep` 到重新接单须不足 10 秒，到收到 `sleep` 结果须至少 10 秒。从解除 `client` 的等待到收到该结果也须不足 10 秒。这两个时间界限将服务回复和按键反馈限定在阻塞期间。
5. 恢复接单时提交的 `duplicate` 连续回复两次，父进程只应收到 `first`。随后读取 `slow` 的计数器须为 `0/0`，确认排队的写入未生效。`fast` 的取消回调会故意迟到回复成功，取消计数须为 1。

## 验收范围

既有测试器自启用例跨进程传递测试输入和结果。原生函数表、嵌套服务、定时器和状态栏都在子进程内。正式接入仍需验证完整服务集合、跨代取消、重载后迟到回复及异常断连。完整 Codex 终端的键盘交互和重绘需在真实 Host 上另验。
