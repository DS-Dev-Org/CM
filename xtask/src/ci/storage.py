"""CM 的过渡存储入口。只读盘点与显式维护分开处理。"""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_inventory import BUDGET, PLATFORMS, POLICY, api, check, collect, digest, inventory, load, registry, totals, utc
import storage_refs
import storage_actions

COMMANDS = ("status", "list", "usage", "analyze", "prune", "reconcile", "report")


def analyze(paths, policy):
    """只累计同一运行的实际观测，不把仅补包、预热或重复报告当成收益。"""
    approved = {r["name"]: r for r in registry(policy).values()}
    rows, seen = {}, set()
    for path in paths:
        batch = load(path)
        if batch["trigger"] != "push":
            continue
        for item in batch["runs"]:
            report = item.get("report") or {}
            repo = approved.get(item["repo"])
            key = item["repo"], item["id"]
            if not repo or not repo["platform"] or key in seen or not item["id"]:
                continue
            stages = report.get("steps", {})
            compile_step = stages.get("compile", {})
            if compile_step.get("status") != "passed" or report.get("sha") != batch["sha"]:
                continue
            check(report["platform"] == repo["platform"] and report["pipeline"] ==
                  {"standard": "sccache"}.get(repo["backend"], repo["backend"]), "成本样本来源不符")
            seen.add(key)
            row = rows.setdefault(repo["name"], Counter())
            row["runs"] += 1
            row["compile_seconds"] += compile_step["seconds"]
            row["failed"] += int(report["tests"] != "passed" or stages.get("smoke", {}).get("status") != "passed")
            counts = report.get("mbx", {}).get("compilations") or {}
            stats = report.get("sccache", {}).get("stats") or {}
            for k in ("hits", "misses"):
                row[k] += counts.get(k, sum(stats.get("cache_" + k, {}).get("counts", {}).values()))
            for step in report.get("job_steps", []):
                if step["name"].startswith(("恢复", "保存")) and step["conclusion"] == "success":
                    row["transfer_seconds"] += (utc(step["completed_at"]) - utc(step["started_at"])).total_seconds()
    return dict(samples=rows, conclusion="unpaired" if rows else "insufficient-data")


def describe_scope(args, policy, snapshot, *, state=None, controller_done=None):
    records, warnings = inventory(policy, snapshot)
    summary = totals(records, warnings)
    scoped = [r for r in records if (not args.platform or r["repo"]["platform"] == args.platform)
              and (not args.ledger or r["ledger"] == args.ledger)]
    for row in records:
        if row["ledger"] == "cache":
            row.update(limit=BUDGET, available=max(0, BUDGET - row["bytes"]), debt=max(0, row["bytes"] - BUDGET))
        row["categories"] = dict(Counter(o["kind"] for o in row["objects"]))
        for item in row["objects"]:
            item["protected"] = ["unverified-origin" if item["kind"] == "unknown" else "pending-verification"]
    revision = None
    if state is not None:
        revision = storage_refs.project(records, state, utc(snapshot["time"]), controller_done or (lambda _: False))
    for row in scoped:
        row["held"] = sum(item["bytes"] for item in row["objects"] if item["protected"])
        if args.command not in ("list", "prune"):
            del row["objects"]
    result = dict(revision=policy["revision"], policy=digest(policy), writer=policy["writer"],
                  enabled=policy["enabled"], dynamic_allocation=False, automatic_downgrade=False,
                  snapshot=snapshot["time"], source="replay" if args.inventory else "github",
                  scope=args.platform, coordination=revision, totals=summary, issues=warnings, ledgers=scoped)
    if args.command == "prune":
        storage_actions.stamp(result, args, time.time())
    if args.command in ("report", "analyze"):
        result["analysis"] = analyze(args.observations, policy)
    return result


def emit(result, command, env):
    if command == "report" and env.get("GITHUB_STEP_SUMMARY"):
        with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            print("### CM storage\n\n| Ledger | Repositories | Seen / reported | Bytes | Complete |", file=stream)
            print("|---|---:|---:|---:|---|", file=stream)
            for kind, row in result["totals"].items():
                print(f"| {kind} | {row['repositories']} | {row['count']} / {row['reported']} | "
                      f"{row['bytes']} | {row['complete']} |", file=stream)
            print(f"\nPolicy `{result['policy']}` · {len(result['issues'])} scope issues", file=stream)
    print(json.dumps(result, ensure_ascii=False, allow_nan=False, sort_keys=True))


def arguments(argv):
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("command", choices=COMMANDS)
    parser.add_argument("--platform", choices=sorted(PLATFORMS))
    parser.add_argument("--inventory", type=Path)
    parser.add_argument("--coordination", type=Path)
    parser.add_argument("--observations", type=Path, action="append", default=[])
    parser.add_argument("--ledger", choices=["cache", "artifact"])
    parser.add_argument("--generation")
    parser.add_argument("--line")
    parser.add_argument("--preview")
    parser.add_argument("--yes", action="store_true")
    args = parser.parse_args(argv)
    check(not (args.yes or args.preview or args.line or args.generation) or args.command == "prune",
          "清理参数仅限 prune")
    check(not args.yes or (args.platform and args.preview and not args.inventory and not args.coordination),
          "执行需要实时 --platform 和 --preview")
    return args


def read_scope(args, policy):
    snapshot = load(args.inventory) if args.inventory else collect(policy)
    state = done = None
    if args.coordination:
        check(args.inventory, "协调样本只能与离线清单配合")
        import reservation
        row = load(args.coordination)
        check(row["format"] == 2 and row["digest"] == reservation.digest(row["state"]), "协调记录摘要不同")
        state = row["state"]
    elif not args.inventory:
        import reservation
        state = reservation.latest(reservation.read)
        done = lambda caller: storage_refs.completed(api, caller)
    return describe_scope(args, policy, snapshot, state=state, controller_done=done)


def journal(row):
    path = Path("target/storage-operations.jsonl")
    path.parent.mkdir(exist_ok=True)
    with path.open("a", encoding="utf-8") as stream:
        print(json.dumps(row, sort_keys=True), file=stream, flush=True)
        os.fsync(stream.fileno())


def commit(args, policy):
    def inspect(repo, ledger):
        ids = [repo["id"]]
        records, errors = inventory(policy, collect(policy, selected=ids), ids)
        check(not errors, "回查时仓库已变化")
        return next(r for r in records if r["ledger"] == ledger)
    return storage_actions.execute(args, policy, lambda: read_scope(args, policy), inspect, journal)


def main(argv):
    args = arguments(argv)
    policy = load(POLICY)
    result = commit(args, policy) if args.yes else read_scope(args, policy)
    emit(result, args.command, os.environ)


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (ValueError, TypeError, KeyError, OSError, subprocess.SubprocessError) as error:
        reason = str(error) if type(error) is ValueError else type(error).__name__
        sys.exit("存储核对未完成，停止相关操作 " + reason)
