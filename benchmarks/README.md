# 原生 mod 基准

主仓 Linux x64 快检用 `cargo xtask ci runtime-bench` 执行[运行时基准](../crates/cm-runtime/benches/runtime.rs)。在 `runtime-benchmark-linux-x64` 工件内读取 `runtime-benchmark.json`。原有七组加载与 echo 往返仍按[原口径](../docs/architecture.md)计算 `change_percent`，新增的输入改写数据单列在 `current.native_inputs`。

## 输入改写

所有包使用同一份 [example-tool](../tests/mods/example-tool/src/translation.rs) 原生库。每个包有独立 ID、清单和注册数据。按 `bench-00` 起的编号显式启用，用默认消息 ID 提交同一句「你好世界」。每个 mod 初始只注册工具结果改写，随后逐组将指定 mod 切换为输入监听者。每组重新加载，核对注册数量。每次请求都断言原文、结果、改写层和有序的 mod ID。

| mod 总数 | 输入监听者 | 改写顺序 | 期望结果 |
|---|---:|---|---|
| 0、1、10、50 | 0 | 无 | 你好世界 |
| 1、10、50 | 1 | 第 0 号翻译 | Hello world |
| 10、50 | 3 | 第 0 号翻译，第 5、9 号或第 25、49 号各追加一个感叹号 | Hello world!! |

当前直载入口每个 Hub 最多接受 32 个包，解包快照最多 256 MiB。50 个 mod 在同一进程内分组加载，每组最多 25 个，按库大小为每份清单及注册数据各预留 64 KiB。各组的 Hub 同时存活，前组输出传给后组。以 `mods_per_hub` 为准，只有分组相同的样本才可直接比较。分组结果不能作为单 Hub 50 个 mod、共享工作进程或 IPC 的验收依据。

## 读数

- `current.commit` 为实际检出提交。`native_inputs` 中的 `run_id`、`attempt`、`job` 标明运行来源，`binary` 记录库的目标、大小、摘要和平台条件。每个 `rows` 条目保留经断言的 `revision` 和原始纳秒读数。
- `load_ns` 计各组顺序加载新 Hub 的总耗时，排除编译、打包和创建会话。进程已执行 echo 基准，文件缓存和已加载的动态库保留。
- `first_ns` 计本组新实例第一次提交，`warm_ns` 依次记录同一轮次随后 100 次串行提交。每次取各 Hub 的 `submit_input` 耗时之和，断言和跨组传值在计时区间外。这里的冷暖仅指首次请求与复用实例，未测冷进程启动。
