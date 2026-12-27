# 构建库存储维护

## 保活与收益

周一和周四 UTC 03:13 及从 main 手动发起的保活先盘点十二库。查看每路的 `ci-warmup.json`。用最近访问后七天作为保守风险估值，已知的更早失效时间优先。这个估值只用于规划，不能延长原始证据有效期。依赖按完整键、sccache 按目标工具链和分支前缀确认。仅凭 mbx 键前缀不能确认兼容性。健康库跳过，只有匹配且临期的库才只读保活，缺失或失效项仅在有安全保存收益时安排编译。未获预留的编译不派发。保活只含准备和编译，不产生测试结论。

按物理库比较不写、只写依赖、只写编译缓存和合写。净收益用同一输入下避免的 runner 毫秒扣除传输、解压、验证和保存成本。合写需要独立样本。获准的观察记录存于 `warmup-observations.json`，由受信任分支审阅，键为物理库编号和 `deps`、`compiler` 或 `both`。记录须保留输入摘要、源运行、有效区间、各项成本及新增字节上界。空表表示没有可据以保存的样本。

保活摘要按库并列四种选择。核对 `ci-warmup.json` 的 `costs` 时，`times_ms` 记录避免的耗时与四项成本，`net_ms` 保留负值和零值。缺少任一计时或合写沿用单项证据时净收益留空。mbx 的编译快照即使有可计算的收益，也因后置写入缺少可核验的上界而保留 `unbounded-post-save`。是否派发以该库最终的 `action` 和预留回执为准。

先把全部现存对象计入当前容量，保留旧代，再加库存未覆盖的并发预留和本轮新增上界。超过 9,000,000,000 字节、清单不全、后置写入无可靠上界或没有正收益时跳过保存。协调器再次核对新库存和选择，构建库只允许已获批的类别并重新计量。撤回时保持写入开关关闭，等待已有预留结清。未确认的写入保留原记录，核实后再恢复。

## 只读核对

在可信 CM 检出中使用有 Actions 读取权限的 GitHub CLI 身份。授权范围固定在 `xtask/src/ci/storage-policy.json`。先核对组织 ID、库 ID 和全名，再逐页读取。缓存只统计获批构建库，工件另含主仓库。即使限定展示平台，总量也按完整授权清单计算。

```sh
cargo xtask ci storage status
cargo xtask ci storage list --platform linux-x64
cargo xtask ci storage usage
cargo xtask ci storage analyze --observations target/ci-cache-results.json
cargo xtask ci storage reconcile
cargo xtask ci storage report
cargo xtask ci storage prune --platform linux-x64
```

`status` 显示策略摘要、写入方和分开的开关。`list` 按库、账目和物理 ID 列出对象，未知键只输出摘要。`usage` 使用十进制字节，每库缓存上限 9 GB，工件合计 40 GB 告警，50 GB 起限制可选上传。`analyze` 可重复指定已有推送的汇总文件，分开记录命中、编译与传输耗时，单独样本不能用于判定收益。`reconcile` 只读列出缺页、同 ID 冲突与授权漂移。工件缺页时只报告下界，不能抵扣缓存。`report` 输出 JSON，并在 Actions 中写入同一组汇总数。

`--inventory <文件>` 只供离线回放。文件包含策略摘要、观测时间及仓库列表。每库记录不可变身份和两套分页，各页保留声明数量与原始对象。不要把完整清单上传到公开分支。普通 `prune` 仅预览，未知归属、活跃引用、未完成核验及缺页均需先复核。

## 手动预览与恢复

先执行 `cargo xtask ci storage prune --platform linux-x64 --ledger artifact`，审阅 `plan` 中的策略版本、范围、引用摘要、物理 ID、原因和字节。预览有效期 15 分钟。执行命令须在默认分支的专用维护作业中沿用相同参数并添加 `--preview <编号> --yes`，且该库已获对应删除授权。默认所有写入和删除开关均关闭。旧 `ci cache list|usage|prune` 沿用参数并限定缓存账目。不能凭一次 `--yes` 或离线样本执行删除。

维护作业在操作前重新读取受信任的协调记录和实际清单。授权、代次、订阅者、对象或到期条件变化时，原预览作废。检查 `target/storage-operations.jsonl` 中的操作意图和回查结果。结果未知时暂停对应开关，执行 `reconcile`，核对原库和原 ID 后再预览。已删除对象只能从受保护的生产物或重新编译恢复。旧组合工件和缺少控制器确认的临时包保持保护，订阅退出沿用 300 秒宽限。

## 保存边界

只有受信任的正式调度可在对应物理库已启用时申请预留。普通 main 的共享路径按原协议交付。标签、手动排查、升级、PR 和 ci-test 都不能保存缓存。策略允许最新维护线的正式推送，缺少可信默认分支预留时保持只读。编译失败、取消、程序清单或文件摘要不符、清单缺页、空间不足及上界未知均不保存。后续测试失败单列，不覆盖编译结论。

[锁定的 mr-boxington-action](https://github.com/jdx/mr-boxington-action/blob/3f106fb3da31d787c9c05b5b3fdb3f9b4ffca0b6/action.yml) 在作业结束后决定保存，调用方无法在其上传前证明实际峰值和预留仍有效。mbx 2.0.1 继续恢复，显式关闭 `save-on-workflow-dispatch`，报告 `disabled-unbounded-post-save`。不把此路径计作成功写入。独立依赖和 sccache 使用相同的编译核验和容量判断。

采用 GitHub [缓存](https://docs.github.com/en/rest/actions/cache)及[工件](https://docs.github.com/en/rest/actions/artifacts)的分页接口。所有读数均按实际库 ID 和对象 ID 计量。名义相同的可选后端没有自动授权。

## 事件核对

`cm-storage.yml` 只使用默认分支的可信代码和固定清单。部署审阅后，`CM_STORAGE_OBSERVE=true` 启用完成与取消事件及每日盘点。事件不提供删除清单。仅打开观察不会执行删除。自动操作还需 `CM_STORAGE_AUTOMATIC=true` 并逐库启用相应策略。动作前使用与编译订阅相同的协调队列复核。暂停任一类操作时移除 `enabled` 中对应的物理 ID。全局暂停将 `writer` 设为 `paused` 并核对仍在运行的任务，读取保持可用。

正式入口先核验编译产物，再按可核算上界判断依赖与快照是否可同时提交。只有新的代次能取得本库独占预留。另一构建仍可恢复和编译。未确认的回执保留预留。结束时回查运行与实际键、物理 ID 和大小。只允许有可核验替代物的冗余缓存及已完成交接的临时包进入回收计划。正式包、原始证据、可用旧格式、在途和未知归属分别保留。出现无法确认的结果时，核对 `cm-storage-evidence`、库 ID、对象 ID、前后字节和保留原因。先恢复只读核对，再决定是否重新启用。
