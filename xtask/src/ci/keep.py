"""仅核对只读保活的证据。不得由此派发、续期或产生测试结论。"""
from storage_inventory import POLICY, check, digest, load, number, utc
from warmup import selection

FIELDS = ("id", "key", "version", "ref", "bytes", "created")


def identity(obj):
    number(obj["id"], 1)
    number(obj["bytes"], 1)
    check(obj["ref"] == "refs/heads/main" and obj["key"] and obj["version"], "缓存身份不完整")
    return tuple(obj[field] for field in FIELDS)


def exclusive_visit(accessed, run, job, windows):
    """只接受唯一可归因的恢复。时间取库存与实际作业记录，不从恢复顺序推测。"""
    number(run, 1)
    number(job, 1)
    stamp = utc(accessed)
    selected = [w for w in windows if (w["run"], w["job"]) == (run, job)]
    check(len(selected) == 1, "缺少唯一的恢复作业")
    start, end = utc(selected[0]["started"]), utc(selected[0]["completed"])
    check(start <= stamp <= end, "访问时间不属于本次恢复")
    for other in windows:
        if other is selected[0]:
            continue
        first, last = utc(other["started"]), utc(other["completed"])
        check(first <= last and (last < start or first > end), "并发访问无法归因")
    return start, end


def access(before, after, receipt):
    """windows 须覆盖本物理库、该对象在前后盘点间的全部恢复。"""
    check(identity(before) == identity(after), "缓存对象已更换")
    check(receipt["key"] == before["key"] and receipt["status"] == "exact", "未精确恢复指定对象")
    check(receipt["verified"] is True, "内容核验失败")
    check(utc(before["accessed"]) < utc(after["accessed"]), "访问时间未推进")
    return exclusive_visit(after["accessed"], receipt["run"], receipt["job"], receipt["windows"])


def review(choice, before, after, trial, normal):
    """使用可信控制器核过来源的原件。没有后续恢复或完整计量时不计算收益。"""
    check(choice["action"] == "keep" and choice["platform"] == "linux-x64"
          and choice["repo"] == load(POLICY)["workers"]["linux-x64"]["standard"]
          and trial["event"] == "schedule" and trial["repo"] == normal["repo"] == choice["repo"],
          "不是试点库的定时保活")
    check(trial["run"] != normal["run"] and normal["trigger"] == "push", "缺少后续正常构建")
    check(choice.get("selection") == selection(choice) and set(choice["protected"]) == set(before),
          "试点选择与原始库存不一致")
    baseline = trial["baseline"]
    check(baseline["repo"] == choice["repo"] and baseline["inputs"] == trial["inputs"] == choice["inputs"]
          and number(baseline["run"], 1) not in (trial["run"], normal["run"]),
          "基线必须来自同库同输入的独立运行")
    check(trial["cache_write"] is False and trial["writes"] == [] and trial["target_commands"] == []
          and choice["upper"] == 0 and trial["reservation"] is None
          and trial["tests"] == "skipped" and trial["expiry_before"] == trial["expiry_after"]
          and trial["expiry_before"], "发生写入、目标编译、测试或证据期限变化")
    watched = {p: o["id"] for p, o in choice["statuses"].items() if o["state"] == "near"}
    check(watched and set(watched) == set(trial["restore"]), "保活对象与决定不符")
    check(set(before) == set(after), "保活期间库存变化")
    for key in before:
        check(identity(before[key]) == identity(after[key]), "保活期间库存变化")
    for part, key in watched.items():
        check(key in before and key in normal["before"] and key in normal["after"]
              and part in normal["restore"], "缺少同一对象的后续恢复")
        check(before[key]["id"] == key and key in choice["protected"], "保活对象未登记")
        selected = choice["statuses"][part]
        check(selected["object"] == digest(before[key]), "保活决定与原始库存不符")
        start, end = access(before[key], after[key],
                            dict(trial["restore"][part], run=trial["run"], job=trial["job"]))
        check(utc(selected["accessed"]) < start <= utc(after[key]["accessed"]) < utc(selected["estimate"]),
              "保活窗口不符")
        check(after[key] == normal["before"][key], "两次恢复之间对象或访问时间变化")
        followup, _ = access(normal["before"][key], normal["after"][key],
                             dict(normal["restore"][part], run=normal["run"], job=normal["job"]))
        check(end < followup, "后续恢复与保活重叠")
    for cost in (baseline, trial):
        for field in ("download_ms", "unpack_ms", "verify_ms", "bootstrap_ms"):
            check(number(cost[field]) <= number(cost["runner_ms"], 1), "计量范围不符")
    # 运行器计时已含下载、解压、核验和引导。只扣一次。
    net = baseline["runner_ms"] - trial["runner_ms"]
    check(net > 0, "无净收益")
    return net
