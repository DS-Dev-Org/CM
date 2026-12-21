# 作者测试的原生调用回执

[作者测试](../crates/cargo-cm/tests/author.rs)的 `new_test_pack_update_and_rejections` 在同一个私有 home 先安装再更新包。两次由父测试显式启动 `--exact invoke_native --ignored`。每次新建私有目录，以目录名标识本次请求，并记录实际启动的进程号。子测试在真实 `greet` 调用返回并完成结果断言后才创建 `receipt.json`。父测试核对退出状态、请求标识、进程号、实际用例名、调用次数、预期值和断言结果。

| 阶段 | 原生结果 | 调用计数 |
| --- | --- | --- |
| 首次安装 | `hello, cm` | 1 |
| 更新后 | `hi, cm` | 1 |

生成项目在每次进入 `greet` 时追加一个标记字节。子测试回传字节数，父测试另读标记，要求内容恰好为一个 `1`，随后清除。回执和标记只留在测试临时目录。JUnit 中父测试计一项，原生函数实际调用两次，`invoke_native` 独立列为忽略，辅助进程不增加独立通过数。

## 拒绝条件

- `native_helper_rejects_missing_home_and_zero_matches` 单独计一个验证用例。缺少 home 时须命中 `missing CM_AUTHOR_TEST_HOME` 且测试器退出码为 101。故意指定不存在的名称时须见零项匹配及成功退出。两者均须由父测试的同一读取逻辑确认缺少回执。
- 父测试保留两个已退出子进程的句柄和两份有效回执。对安装回执只换成更新请求标识，要求报陈旧回执。对更新回执只换成安装时的子进程号，要求报进程不符。再从更新回执逐次只改一项，验证错误用例名、两次调用、旧输出和缺少断言结果的拒绝原因。回执变体只在内存中使用，不再编译或调用 mod。

## 托管核对

[原验证提交](https://github.com/DS-Dev-Org/CM/commit/61be802b7adf2b32c1529eaa57bd8737cd985a57)在基线 `1f1f038`、受测合并 `a643f0d` 上显式移除 `CM_AUTHOR_TEST_HOME` 和 `CM_AUTHOR_EXPECT`。旧助手仍匹配一项并成功退出，未到达读取期望值的断言。第 1 次尝试的 [Linux x64 工作区](https://github.com/DS-Dev-Org/CM/actions/runs/50857879067/job/156971560662)和 [Windows x64 SDK](https://github.com/DS-Dev-Org/CM/actions/runs/50857879067/job/156971561127) 原工件分别为 `17461623378`、`17463725041`。旧行为复现用例随修复撤下。

修复版需在相同两端分别核对 `rust-tests-<平台>` 的 `workspace` 或 `sdk` 目录。对照 `result.json` 的选择、排除原因及 `junit.xml`，确认父测试与拒绝用例各实跑一次，助手按原因忽略，无重试、失败或漏测。保留历史选择和计量。

在 [Linux 关联表](test-links.md)中，按本次断言文件的 Git blob 核对 `cm.author.update` 和 `cm.author.missing-receipt` 的实现。前者的助手应关联到父测试，后者单独核对缺少 home 和零匹配。重新检查当前执行 UUID 和 JUnit 摘要，Windows 的 SDK 结果另行核对。
