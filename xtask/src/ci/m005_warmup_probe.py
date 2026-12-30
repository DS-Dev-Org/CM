"""M0-05 5.3 只读回放。工作目录是固定主线，库存和历史报告与生产配置分开。"""
from collections import Counter
from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path.cwd() / "xtask/src/ci"))
import storage_budget as budget
import storage_control as control
import storage_inventory as inv
import warmup


def snapshot(policy, repo, raw):
    # 对原盘点器仅提供所选物理库的两条 GET 回执，缺页或跨库立即失败。
    path = "repos/" + raw["name"]
    replies = {
        path: dict(id=raw["repo"], full_name=raw["name"], owner=dict(id=raw["owner"])),
        path + "/actions/caches?per_page=100&page=1":
            dict(total_count=raw["reported"], actions_caches=raw["objects"]),
    }
    ledger = control.cache_inventory(policy, repo, replies.__getitem__)
    inv.check(not ledger["errors"] and [o["id"] for o in ledger["objects"]] == raw["protected"],
              "与正式预热保护清单不符")
    return ledger


def probe(policy, repo, raw, fixture, now):
    rid = repo["id"]
    lane = repo["backend"]
    platform = repo["platform"]
    ledger = snapshot(policy, repo, raw)
    plan = json.loads(subprocess.check_output([
        "target/debug/xtask", "ci", "dispatch-plan", platform, lane,
        "--trigger", "warmup", "--ref", "refs/heads/main",
    ]))
    inv.check(plan["sha"] == fixture["base"] and inv.digest(plan) == raw["plan"]
              and warmup.inputs(plan) == raw["inputs"], "与正式计划或缓存输入不符")
    current = warmup.assess(policy, ledger, plan, now, inv.load(warmup.SAMPLES).get(str(rid), {}))
    caller = dict(sha=plan["sha"], run_id=int(os.environ["GITHUB_RUN_ID"]), attempt=1)
    inv.check(not budget.authority(policy, rid, plan) and current["action"] == "skip"
              and not current["parts"] and current["upper"] == 0
              and budget.reserve({}, policy, ledger, plan, caller) is None, "实际策略意外允许预留")
    room = budget.capacity(ledger, 0, 0)
    free = room["available"]
    # 以下只在内存副本测试准入边界，1 ms 是正收益边界，不能写入正式收益表。
    hypothetical = deepcopy(policy)
    hypothetical["enabled"]["cache_write"] = [rid]

    def evaluate(part, upper, reserved=0, gain=1):
        sample = dict(repo=rid, inputs=current["inputs"], upper=upper, evidence=["fixture-only"],
                      created=now.isoformat(), expires=warmup.checkpoint(now).isoformat(),
                      avoided=4 + gain, transfer=1, unpack=1, verify=1, save=1)
        return warmup.assess(hypothetical, ledger, plan, now, {part: sample}, reserved)

    inv.check(warmup.assess(hypothetical, ledger, plan, now, {})["action"] == "skip",
              "仅放开授权不能产生保存收益")
    examples = [o for o in ledger["objects"] if o["kind"] == "dependencies"]
    if examples:
        old = max(examples, key=lambda o: o["created"])
        example = dict(kind="deps", object_id=old["id"], bytes=old["bytes"])
    else:
        mac = next(m for m in fixture["mac_archive_examples"] if m["platform"] == platform)
        inv.check(lane == "standard", "只允许标准库使用自身的快照记录")
        example = dict(kind="both", report=mac["report"], bytes=mac["deps"] + mac["compiler"])
    # 旧压缩包只作同规模容量对照，不是本次上传上界或成本观测。
    example["capacity"] = budget.capacity(ledger, 0, example["bytes"])
    example["choice"] = evaluate(example["kind"], example["bytes"])["action"]
    limits = {}
    for part in warmup.PARTS:
        at_limit = evaluate(part, max(1, free))
        cost = next(row for row in at_limit["costs"] if row["parts"] == (
            ["deps", "compiler"] if part == "both" else [part]))
        if lane == "mbx" and part != "deps":
            inv.check(cost["reason"] == "unbounded-post-save" and at_limit["action"] == "skip",
                      "mbx 后置写入未被阻断")
        inv.check(evaluate(part, free + 1)["action"] == "skip"
                  and evaluate(part, max(1, free), reserved=1)["action"] == "skip"
                  and evaluate(part, 1, gain=0)["action"] == "skip", "预算、并发预留或净收益未阻断")
        limits[part] = dict(action=at_limit["action"], cost=cost["reason"])
    ticket = budget.reserve({}, hypothetical, ledger, plan, caller)
    inv.check(bool(ticket) == bool(free), "预留与实际剩余容量不符")
    if ticket:
        inv.check(ticket["ceiling"] == free, "预留超界")
        args = dict(output=dict(sha=plan["sha"], verified=True, steps=dict(compile=dict(status="passed"))),
                    changed=True, cancelled=False, upper=free)
        def admit(**changes):
            return budget.admission(hypothetical, ledger, plan, ticket, **(args | changes))["save"]
        inv.check(admit() and not any((admit(changed=False), admit(cancelled=True), admit(upper=None),
                  admit(upper=free + 1), admit(output=dict(steps=dict(compile=dict(status="failed")))))),
                  "取消、未变化、编译失败或无界输出不应发布")
    return dict(repo=repo, current=current, stages=plan["stages"], inventory=inv.digest(ledger["objects"]),
                room=room, hypothetical_only=dict(boundary=limits, historical_size=example))


def main():
    fixture = inv.load(Path(__file__).parent / "fixtures/m005-warmup.json")
    policy = inv.load(inv.POLICY)
    inv.check(not any(policy["enabled"].values()) and not inv.load(warmup.SAMPLES),
              "写入策略或实测收益已变化，重新盘点")
    try:
        control.control(os.environ)
    except ValueError:
        pass
    else:
        raise ValueError("验证分支不能成为正式调度入口")
    repos = {k: v for k, v in inv.registry(policy).items() if v["backend"] in ("standard", "mbx")}
    inv.check(len(repos) == len(fixture["workers"]) == 12, "物理库数不符")
    rows = [probe(policy, repos.pop(x["repo"]), x, fixture, inv.utc(fixture["at"]))
            for x in fixture["workers"]]
    counts = Counter(r["current"]["reason"] for r in rows)
    inv.check(counts == {"healthy": 4, "read-only": 8} and sum(r["room"]["deficit"] > 0 for r in rows) == 5,
              "实际预热决策或超额库数有变化")
    report = dict(base=fixture["base"], candidate=os.environ["GITHUB_SHA"], run=int(os.environ["GITHUB_RUN_ID"]),
                  attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]), as_of=fixture["at"], fixture=inv.digest(fixture),
                  reference=fixture["reference"], policy=inv.digest(policy), observed_reasons=counts,
                  mode="offline-no-dispatch", workers=rows)
    Path("target/m005-probe.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    for row in rows:
        print(row["repo"]["name"], row["current"]["reason"], row["room"]["before"],
              row["hypothetical_only"]["historical_size"]["choice"])


if __name__ == "__main__":
    main()
