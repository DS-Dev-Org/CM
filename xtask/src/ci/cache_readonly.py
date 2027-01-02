"""只读复核 M1-14 的运行摘录。结果不能写回保活样本或授予保存权限。"""
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_budget import capacity, replacement
from storage_inventory import POLICY, check, load, utc
from timeline import intervals
import warmup


def recovery(events, count):
    # 并行恢复的完成顺序与键顺序可能不同。只计算整组时间，不给单个键分摊。
    groups = {name: [] for name in ("hit", "size", "unpack", "done")}
    for name, stamp in events:
        groups[name].append(utc(stamp).timestamp())
    check(all(len(times) == count for times in groups.values()), "恢复记录不全")
    if not count:
        return None

    def span(start, end):
        return round(intervals(zip(groups[start], groups[end]))["seconds"], 3)

    return dict(download_s=span("hit", "size"), unpack_s=span("unpack", "done"),
                restore_s=span("hit", "done"))


def sample(item, sizes):
    if not item or "excluded" in item:
        return dict(reason=item["excluded"] if item else "no-snapshot", seconds=None)
    keys = item["objects"]
    check(len(set(keys)) == len(keys) and sum(sizes[k] for k in keys) == item["bytes"], "恢复来源或大小不符")
    start, end = map(utc, item["window"])
    seconds = (end - start).total_seconds()
    check(seconds > 0 and 0 < item["compile_s"] <= seconds + 1, "编译窗口错误")
    return dict(run=item["run"], attempt=item["attempt"], seconds=seconds, compile_s=item["compile_s"],
                bytes=item["bytes"], recovery=recovery(item["events"], len(keys)))


def review(ledger, source, sizes):
    repo, costs = ledger["repo"], ledger["costs"]
    before, trials = costs[0]["before"], source["trials"]
    check(before == source["bytes"] and source["reserved"] == costs[0]["reserved"] == 0, "库存或预留漂移")
    check(not any(row["reason"] == "eligible" for row in costs), "意外保存资格")
    cold = sample(trials["cold"], sizes)
    check(not trials["cold"].get("objects"), "冷对照不为空")
    choices = {}
    for name, cost in zip(warmup.PARTS, costs[1:], strict=True):
        item = trials.get(name)
        row = choices[name] = sample(item, sizes)
        row.update(net_ms=cost["net_ms"], reason_to_refuse=cost["reason"], break_even_s=None)
        if row["seconds"] is None:
            continue
        check(item["isolated"] == (name == "compiler"), "编译隔离组标记不符")
        if item["isolated"]:
            check(name == "compiler" and item["compiler"] and item["dependency"] != "miss"
                  and set(item["objects"]) == set(trials["both"]["objects"]), "隔离组不是同库同代")
            row["reason"] = "deps-downloaded-before-isolation"
            if cold["seconds"] is not None:
                row["diagnostic_delta_s"] = cold["seconds"] - row["seconds"]
        elif item["dependency"] == "miss" or item["compiler"] != (name == "both"):
            row["reason"] = "cache-miss"
        elif cold["seconds"] is None:
            row["reason"] = "no-cold-control"
        else:
            # 从源码核对完成到编译完成已包含传输、解压和准备，不能再次扣减。
            row["break_even_s"] = cold["seconds"] - row["seconds"]
            row["reason"] = "verify-and-save-unmeasured"
    return dict(repository=repo["name"], inventory_at=source["at"], protected=len(sizes),
                decision=costs[0]["reason"], authorized_bytes=costs[0]["upper"], baseline=costs[0], cold=cold, choices=choices)


def pressure():
    ledger = dict(ledger="cache", errors=[], objects=[], bytes=0)
    result = {"combined": capacity(ledger, 0, 2_840_000_000 + 7_050_000_000)}
    ledger.update(bytes=8_000_000_000, objects=[dict(id=1, bytes=8_000_000_000, protected=["reader"])])
    result["concurrent"] = capacity(ledger, 600_000_000, 500_000_000)
    result["protected"] = replacement(ledger, 0, 2_840_000_000, removable=[1], local_verified=True,
                                      allow_before=True, rebuildable={1})
    check(not any(r["admitted"] for r in result.values()) and not result["protected"]["before_delete"]
          and result["combined"]["deficit"] == 890_000_000
          and result["concurrent"]["deficit"] == 100_000_000, "预算或受保护旧代误放行")
    return result


def main():
    fixtures = Path(__file__).with_name("fixtures")
    data = load(fixtures / "cache-readonly.json")
    check(not any(load(POLICY)["enabled"].values()) and not load(warmup.SAMPLES), "仅适用本次禁写基线")
    sizes = {rid: {key: size for key, size, _ in items}
             for rid, _, items in load(fixtures / "lane-cache-sizes.json")}
    sources = data["repositories"]
    check(set(map(str, sizes)) == sources.keys(), "物理库范围不符")
    rows = {}
    seen = set()
    for ledger in warmup.inventory_replay():
        rid = ledger["repo"]["id"]
        source = sources[str(rid)]
        for item in source["trials"].values():
            identity = (rid, item["run"], item["attempt"])
            check(identity not in seen, "复用同一作业")
            seen.add(identity)
        rows[rid] = review(ledger, source, sizes[rid])
    check(sum(len(v) for v in sizes.values()) == 48 and len(rows) == 12, "库存数量变化")
    output = dict(sha=os.environ["GITHUB_SHA"], run=int(os.environ["GITHUB_RUN_ID"]),
                  attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]), pressure=pressure(), rows=rows)
    Path("target").mkdir(exist_ok=True)
    Path("target/cache-readonly.json").write_text(json.dumps(output, indent=2), encoding="utf-8")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print("## 十二库只读决策\n\n单位为秒。临界值是冷测窗口减实测窗口。实际净收益未知。", file=out)
        print("\n| 仓库 | 已占用 B | 冷测 | 仅依赖临界值 | 编译隔离窗口 | 组合临界值 | 新增 B |", file=out)
        print("|---|---:|---:|---:|---:|---:|---:|", file=out)
        for row in rows.values():
            options = row["choices"]
            values = [row["repository"], row["baseline"]["before"], row["cold"]["seconds"],
                      options["deps"]["break_even_s"], options["compiler"]["seconds"],
                      options["both"]["break_even_s"], row["authorized_bytes"]]
            print("| " + " | ".join("—" if v is None else str(v) for v in values) + " |", file=out)


if __name__ == "__main__":
    main()
