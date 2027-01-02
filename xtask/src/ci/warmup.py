"""逐库决定是否需要保活。观察不续期、不释放旧代，也不授予保存权限。"""
from datetime import datetime, timedelta, timezone
from pathlib import Path
import json
import os
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_inventory import POLICY, check, digest, load, number, registry, utc
from storage_budget import authority, capacity

OUTPUT = Path("target/ci-warmup.json")
SAMPLES = Path(__file__).with_name("warmup-observations.json")
PARTS = ("deps", "compiler", "both")


def checkpoint(now):
    # 与 cm-build.yml 的周一、周四 03:13 UTC 一致，手动检查使用同一个下一检查点。
    date = now.astimezone(timezone.utc).replace(hour=3, minute=13, second=0, microsecond=0)
    while date <= now or date.weekday() not in (0, 3):
        date += timedelta(days=1)
    return date


def inputs(plan):
    return digest([plan["platform"], plan["pipeline"], plan["cache"]["deps"]["key"],
                   plan["cache"]["sccache"], plan["mbx"]])


def selection(choice):
    # 与主控 warmup_dispatch 一致。库存中还可能有同库的其他代次。
    return digest([choice["repo"], choice["plan"], choice["statuses"], choice["protected"]])


def compare(ledger, reserved, samples, *, compiler, inputs_digest, now):
    # 各组合各自实测，禁止把不同对照组的节省时间相加。所有成本单位为毫秒。
    variants = [dict(parts=[], reason="no-write", net_ms=0, **capacity(ledger, reserved, 0))]
    for name in PARTS:
        parts = [name] if name != "both" else ["deps", "compiler"]
        record = samples.get(name)
        row = dict(parts=parts, net_ms=None, reason="insufficient")
        variants.append(row)
        if "compiler" in parts and compiler == "mbx":
            row.update(reason="unbounded-post-save")
            continue
        if not record or record["repo"] != ledger["repo"]["id"] or record["inputs"] != inputs_digest:
            continue
        if not record["evidence"] or not utc(record["created"]) <= now < utc(record["expires"]):
            continue
        costs = sum(number(record[field]) for field in ("transfer", "unpack", "verify", "save"))
        row.update(net_ms=number(record["avoided"]) - costs, evidence=record["evidence"])
        if record.get("upper") is None:
            row.update(reason="unbounded")
            continue
        peak = capacity(ledger, reserved, number(record["upper"], 1))
        row.update(**peak, reason="budget" if not peak["admitted"] else
                   "no-benefit" if row["net_ms"] <= 0 else "eligible")
    return variants


def assess(policy, ledger, plan, now, samples, reserved=0):
    repo = ledger["repo"]
    platform = repo["platform"]
    expected = "sccache" if repo["backend"] == "standard" else "mbx"
    check(plan["platform"] == platform and plan["pipeline"] == expected and plan["trigger"] == "warmup"
          and plan["stages"] == ["setup", "compile"] and plan["line"] == "main", "预热来源或范围错误")
    next_check = checkpoint(now)
    key = inputs(plan)
    costs = compare(ledger, reserved, samples, compiler=expected, inputs_digest=key, now=now)
    statuses = {}
    cache = plan["cache"]
    for part, kind in (("deps", "dependencies"), ("compiler", expected)):
        rows = [o for o in ledger["objects"] if o["ref"] == "refs/heads/main" and o["kind"] == kind]
        # mbx 的原生键不能仅凭前缀确认工具、依赖和链接输入。
        def compatible(o):
            if part == "deps":
                return o["key"] == cache["deps"]["key"]
            if expected == "sccache":
                return o["key"].startswith(cache["sccache"]["key_prefix"])
            return False
        valid = [o for o in rows if compatible(o)]
        if not valid:
            statuses[part] = dict(state="unverified" if rows else "missing")
            continue
        latest = max(valid, key=lambda o:utc(o["created"]))
        last = utc(latest["accessed"] or latest["created"])
        check(utc(latest["created"]) <= last <= now, "缓存访问时间不符")
        # 七天是保守的风险估值。已知的更早失效时间优先，工件有效期独立。
        expiry = last + timedelta(days=7)
        if latest.get("expires"):
            expiry = min(expiry, utc(latest["expires"]))
        statuses[part] = dict(id=latest["id"], accessed=last.isoformat(), estimate=expiry.isoformat(),
                              state="expired" if expiry <= now else "near" if expiry <= next_check else "healthy")
        if statuses[part]["state"] == "near":
            statuses[part]["object"] = digest(latest)
    risks = {k for k,v in statuses.items() if v["state"] == "near"}
    needs = {k for k,v in statuses.items() if v["state"] not in ("near", "healthy")}
    options = [row for row in costs if row["reason"] == "eligible" and set(row["parts"]) <= needs]
    action, reason, parts, upper = "skip", "healthy", [], 0
    if ledger["errors"]:
        reason = "incomplete"
    elif options and authority(policy, repo["id"], plan):
        best = max(options, key=lambda row:(row["net_ms"], -row["upper"]))
        action, reason, parts, upper = "compile", "benefit", best["parts"], best["upper"]
    elif risks:
        action, reason = "keep", "expires-before-next-check"
    elif needs:
        reason = "read-only" if not authority(policy, repo["id"], plan) else "no-safe-benefit"
    choice = dict(repo=repo["id"], platform=platform, plan=digest(plan), inputs=key, action=action,
                  reason=reason, parts=parts, upper=upper, statuses=statuses, costs=costs,
                  protected=[o["id"] for o in ledger["objects"]], next_check=next_check.isoformat())
    if action == "keep":
        choice["selection"] = selection(choice)
    return choice


def inventory_replay():
    path = Path(__file__).with_name("fixtures") / "lane-cache-sizes.json"
    workers = registry(load(POLICY))
    results = []
    for rid, at, objects in load(path):
        repo = workers[rid]
        check(len(objects) == len({o[0] for o in objects}), "重复物理对象")
        ledger = dict(ledger="cache", repo=repo, bytes=sum(number(o[1]) for o in objects), errors=[])
        costs = compare(ledger, 0, {}, compiler=repo["backend"], inputs_digest=None, now=None)
        results.append(dict(repo=repo, observed=at, protected=[o[0] for o in objects], costs=costs))
    check(len(results) == len({v["repo"]["id"] for v in results}) == 12, "十二库预算缺失")
    return results


def main(env):
    from storage_control import cache_inventory, control
    policy, observations = load(POLICY), load(SAMPLES)
    caller = control(env)
    check(env["CM_CI_TRIGGER"] == "warmup" and env["GITHUB_EVENT_NAME"] in ("schedule","workflow_dispatch"),
          "保活只使用默认分支定时或手动入口")
    decisions = {}
    for repo in registry(policy).values():
        if repo["backend"] != env["KIND"]:
            continue
        plan = json.loads(subprocess.check_output(["cargo", "xtask", "ci", "dispatch-plan",
                          repo["platform"], repo["backend"], "--trigger", "warmup"]))
        check(plan["sha"] == caller["sha"], "保活提交漂移")
        ledger = cache_inventory(policy, repo)
        decisions[repo["platform"]] = assess(policy, ledger, plan, datetime.now(timezone.utc),
                                              observations.get(str(repo["id"]), {}))
    check(len(decisions) == 6, "保活目标不全")
    OUTPUT.parent.mkdir(exist_ok=True)
    OUTPUT.write_text(json.dumps(dict(caller=caller, decisions=decisions), indent=2), encoding="utf-8")
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print("## 保活检查", file=out)
        for name, row in decisions.items():
            print(f"* {name} · {env['KIND']} · {row['action']} · {row['reason']} · 上界 {row['upper']} B", file=out)


if __name__ == "__main__":
    main(os.environ)
