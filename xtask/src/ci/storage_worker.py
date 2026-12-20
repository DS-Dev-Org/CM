"""正式构建库只核对本库的写入资格。调用前 xtask 已逐件校验编译产物。"""

import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import author_warmup
from storage_budget import admission
from storage_inventory import POLICY, check, digest, exact, load, registry


def bound(paths, checkout):
    """按恢复动作的固定路径上界计费。链接、特殊文件和未约束的名称不参与保存。"""
    total, count = 0, 0
    for value in paths.splitlines():
        base = Path(value).expanduser()
        directory = base if base.is_absolute() else checkout.parent / base
        if not directory.is_dir() or directory.is_symlink():
            return None
        stack = [directory]
        while stack:
            folder = stack.pop()
            with os.scandir(folder) as entries:
                for entry in entries:
                    if entry.is_symlink() or len(os.fsencode(entry.path)) > 1024:
                        return None
                    if entry.is_dir(follow_symlinks=False):
                        stack.append(entry.path)
                    elif entry.is_file(follow_symlinks=False):
                        total += entry.stat(follow_symlinks=False).st_size
                        count += 1
                    else:
                        return None
                    # 含目录、路径扩展、tar 头和块对齐。再留整包压缩膨胀和尾块空间。
                    total += 8192
    return total + (total + 15) // 16 + 2**20 if count else None


def prepare(policy, payload, env, checkout):
    plan = dict(payload["plan"])
    ticket = plan.pop("storage", {})
    repo_id = int(env["GITHUB_REPOSITORY_ID"])
    repo = registry(policy)[repo_id]
    check(repo["name"] == env["GITHUB_REPOSITORY"] and repo["platform"] == plan["platform"]
          and env["GITHUB_REF"] == "refs/heads/main" and env["GITHUB_RUN_ATTEMPT"] == "1"
          and env["GITHUB_EVENT_NAME"] == "workflow_dispatch" and env["GITHUB_ACTOR_ID"] == "367684286"
          and env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"], "非受信任的正式入口")
    report = payload["report"]
    check(report["sha"] == plan["sha"] and report["platform"] == plan["platform"]
          and report["pipeline"] == plan["pipeline"], "编译记录与计划不符")
    keys = {(o["ref"], o["key"]) for o in payload["entries"]}
    ledger = dict(ledger="cache", repo=repo, errors=[], bytes=sum(o["size_in_bytes"] for o in payload["entries"]))

    def decide(proposals, upper, changed):
        decision = admission(policy, ledger, plan, ticket, output=dict(report, verified=True),
                             changed=changed, cancelled=False, upper=upper, latest=ticket.get("latest"))
        decision["entries"] = proposals if decision["save"] else {}
        decision["policy"] = digest(policy)
        if plan["pipeline"] == "mbx":
            decision["compiler"] = "disabled-unbounded-post-save"
        return decision

    def evaluate(snapshot):
        proposals, upper = measure(plan, report, env, keys, checkout, snapshot, ticket.get("parts"))
        return decide(proposals, upper, bool(proposals) or upper is None)

    if plan["trigger"] == "warmup":
        check(not plan.get("reuse") and env.get("CM_TEST_COLD", "").lower() != "true", "预热模式不符")
    # 先验证资格和编译记录。没有有效预留时不扫描计划中的目录。
    eligibility = decide({}, 0, True)
    if not eligibility["save"]:
        return eligibility
    if (plan["trigger"] != "warmup" or plan["pipeline"] != "sccache"
            or plan["platform"] not in ("linux-x64", "macos-x64")
            or env.get("CM_CI_AUTHOR_DEPS") == "off"):
        return evaluate(False)

    # 在触碰本地快照前，先按整套拟保存内容核对预留。不能将本次的新增键当作缓存未命中。
    author_warmup.validate(plan, ticket, report, env)
    before = evaluate(True)
    if "sccache" not in before["entries"]:
        return before
    record = author_warmup.prepare(checkout, report, env, plan["cache"]["sccache"]["size"])
    # 服务停止后重新计量。即使只增长了一个条目，也要重新核对总上界和同一份预留。
    after = evaluate(record["misses"] > 0)
    after["author_warmup"] = dict(record, upper_before=before["upper"], peak_before=before["peak"])
    return after


def measure(plan, report, env, keys, checkout, snapshot, parts=None):
    cache = plan["cache"]
    proposals, upper = {}, 0
    for part in ("sccache", "deps"):
        if not cache.get(part) or (parts is not None and part not in parts):
            continue
        if part == "sccache":
            path = cache[part]["dir"]
            key = cache[part]["key_prefix"] + env["GITHUB_RUN_ID"] + "-" + env["GITHUB_RUN_ATTEMPT"]
            # 全量恢复且没有新编译时不滚动快照。新键本身不能证明内容变化。
            stats = report.get("sccache", {}).get("stats", {})
            misses = sum(stats.get("cache_misses", {}).get("counts", {}).values())
            if not snapshot and not misses and (env.get("CM_SCCACHE_MATCHED") or plan["trigger"] == "warmup"):
                continue
        else:
            key, path = cache[part]["key"], cache[part]["paths"]
            if env.get("CM_DEPS_MATCHED") == key:
                continue
        if (env["GITHUB_REF"], key) in keys:
            continue
        size = bound(path, checkout)
        if size is None:
            upper = None
            break
        proposals[part] = dict(upper=size, key_hash=digest(key))
        upper += size
    return proposals, upper


if __name__ == "__main__":
    result = prepare(load(POLICY), json.load(sys.stdin, object_pairs_hook=exact), os.environ, Path.cwd())
    print(json.dumps(result))
