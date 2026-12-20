"""可信 CM 调度和现有串行协调器之间的存储预留。构建库只收到自己的计划。"""

import json
import os
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_inventory import CM, POLICY, api, check, digest, inventory, load, pages, registry
from storage_budget import reserve, settle

TARGET = Path("target")
GRANTS = TARGET / "storage-grants.json"
MESSAGE = TARGET / "storage-message.json"


def control(env):
    check(env["GITHUB_REPOSITORY"] == CM and env["GITHUB_REF"] == "refs/heads/main"
          and env["GITHUB_EVENT_NAME"] in ("push", "schedule", "workflow_dispatch")
          and env["GITHUB_WORKFLOW_REF"] == CM + "/.github/workflows/cm-build.yml@refs/heads/main"
          and env["GITHUB_RUN_ATTEMPT"] == "1" and env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"],
          "仅主仓默认分支首次正式调度可申请预留")
    return dict(sha=env["GITHUB_SHA"], run_id=int(env["GITHUB_RUN_ID"]), attempt=1)


def selected(policy, env):
    # 两路普通 main 均走共享编译。只有按库选中的受信预热可申请写入。
    if (env.get("GITHUB_REF") != "refs/heads/main" or env.get("GITHUB_RUN_ATTEMPT") != "1"
            or policy["writer"] != "cm" or env.get("CM_CI_TRIGGER") != "warmup"):
        return []
    return [repo for rid, repo in registry(policy).items()
            if rid in policy["enabled"]["cache_write"] and repo["backend"] == env["KIND"]]


def cache_inventory(policy, repo, read=api):
    path = "repos/" + repo["name"]
    info = read(path)
    check(info["full_name"] == repo["name"] and info["id"] == repo["id"]
          and info["owner"]["id"] == policy["owner_id"], "存储预留仓库不符")
    data = dict(policy=digest(policy), repos=[dict(repo=repo, owner=policy["owner_id"],
                                                  cache=pages(read, path, "cache"))])
    records, errors = inventory(policy, data, [repo["id"]])
    check(not errors, "未授权的存储范围")
    return next(row for row in records if row["ledger"] == "cache")


def acquire(policy, env):
    import warmup
    warm = load(warmup.OUTPUT)
    check(warm["caller"] == control(env), "预热计划来自其他批次")
    requests = []
    for repo in selected(policy, env):
        decision = warm["decisions"][repo["platform"]]
        if decision["action"] != "compile":
            continue
        plan = json.loads(subprocess.check_output(
            ["cargo", "xtask", "ci", "dispatch-plan", repo["platform"], repo["backend"],
             "--trigger", env.get("CM_CI_TRIGGER") or "push"]))
        ledger = cache_inventory(policy, repo)
        check(decision["plan"] == digest(plan) and decision["repo"] == repo["id"], "保活计划已变化")
        if not ledger["errors"]:
            requests.append(dict(plan=plan, ledger=ledger, warmup=decision))
    return requests


def observe(policy, env, read=api):
    """任何没有回查到完整作业和工件身份的更新都保留预留。"""
    grants, batch = load(GRANTS), load(TARGET / "ci-cache-results.json")
    result = []
    check(batch["sha"] == env["GITHUB_SHA"], "存储批次源码不同")
    for row in batch["runs"]:
        ticket = grants.get(row["platform"])
        if ticket is None or not row["id"]:
            continue
        repo = registry(policy)[ticket["repo"]]
        check(row["repo"] == repo["name"], "回查仓库不同")
        run = read(f"repos/{repo['name']}/actions/runs/{row['id']}")
        check(run["id"] == row["id"] and run["run_attempt"] == 1 and run["head_sha"] == row["worker_sha"]
              and run["head_branch"] == "main" and run["repository"]["id"] == repo["id"]
              and run["actor"]["id"] == 367684286 and run["path"] == ".github/workflows/build.yml"
              and run["event"] == "workflow_dispatch", "回查作业身份不同")
        if run["status"] != "completed":
            continue
        ledger = cache_inventory(policy, repo, read)
        report = row.get("report") or {}
        verdict = report.get("storage", {})
        writes = verdict.get("entries", {})
        complete = (not ledger["errors"] and verdict.get("generation") == ticket["generation"]
                    and report.get("sha") == batch["sha"] and verdict.get("policy") == digest(policy))
        verified = []
        for kind, expected in writes.items():
            item = report.get("save", {}).get(kind, {})
            matches = [o for o in ledger["objects"] if o["key_hash"] == expected["key_hash"]
                       and o["ref"] == "refs/heads/main"]
            if (len(matches) != 1 or matches[0]["bytes"] > expected["upper"]
                    or digest(item.get("key")) != expected["key_hash"] or item.get("status") != "saved"):
                complete = False
            else:
                verified.append(matches[0])
        outcome = "published" if verified else "skipped"
        if not complete:
            outcome = "cancelled" if run["conclusion"] == "cancelled" else "failed"
        result.append(dict(ticket=ticket, confirmed=complete, outcome=outcome, evidence=dict(
            run=row["id"], attempt=1, worker=row["worker_sha"], conclusion=run["conclusion"],
            smoke=report.get("steps", {}).get("smoke", {}).get("status"), bytes=ledger["bytes"],
            inventory=digest(ledger["objects"]), objects=verified)))
    return result


def apply(state, policy, msg):
    check(msg["policy"] == digest(policy), "授权版本已变化")
    caller = msg["caller"]
    scope = registry(policy)
    for item in msg["updates"]:
        if msg["action"] == "storage-reserve":
            row, plan = item["ledger"], item["plan"]
            rid = row["repo"]["id"]
            check(scope[rid] == row["repo"] and caller["sha"] == plan["sha"]
                  and row["bytes"] == sum(o["bytes"] for o in row["objects"])
                  and len({o["id"] for o in row["objects"]}) == row["count"] == row["reported"],
                  "预留请求与盘点不符")
            if plan.get("trigger") == "warmup":
                check("warmup" in item, "预热预留缺少已核验的保活选择")
                from datetime import datetime, timezone
                import warmup
                decision = warmup.assess(policy, row, plan, datetime.now(timezone.utc),
                                         load(warmup.SAMPLES).get(str(rid), {}))
                if decision != item["warmup"] or decision["action"] != "compile":
                    continue
                ticket = reserve(state, policy, row, plan, caller)
                if ticket:
                    ticket["ceiling"] = min(ticket["ceiling"], decision["upper"])
                    ticket["parts"] = ["sccache" if k == "compiler" else k for k in decision["parts"]]
            else:
                reserve(state, policy, row, plan, caller)
        else:
            check(msg["action"] == "storage-settle" and item["ticket"]["caller"] == caller, "非本批次预留")
            settle(state, **item)
    state["revision"] += 1


def run(action, env):
    policy = load(POLICY)
    if action == "enabled":
        if selected(policy, env):
            control(env)
            with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
                print("storage=true", file=out)
        return
    caller = control(env)
    TARGET.mkdir(exist_ok=True)
    if action in ("inspect", "observe"):
        updates = acquire(policy, env) if action == "inspect" else observe(policy, env)
        MESSAGE.write_text(json.dumps(updates), encoding="utf-8")
        return
    import reservation
    import monitor
    check(action in ("reserve", "settle"), "未知存储协调请求")
    updates = load(MESSAGE)
    state = {}
    if updates:
        state = reservation.exchange(monitor.api, caller, "storage-" + action,
                                     updates=updates, policy=digest(policy))["state"]
    if action == "reserve":
        tickets = {}
        for repo in selected(policy, env):
            slot = state.get("storage", {}).get(str(repo["id"]), {})
            if slot.get("owner", {}).get("caller") == caller and not slot.get("pending"):
                tickets[repo["platform"]] = slot["owner"]
        GRANTS.write_text(json.dumps(tickets), encoding="utf-8")
    print(f"CM storage {action} · {len(updates)} observations")


if __name__ == "__main__":
    run(sys.argv[1], os.environ)
