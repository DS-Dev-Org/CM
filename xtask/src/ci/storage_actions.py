"""手动操作在 CM 默认分支的互斥维护作业中执行。只使用重新读取的可信数据。"""

import os
import re
import subprocess
import time

from storage_inventory import CM, LEDGERS, api, check, digest, number

TTL = 900
WORKFLOW = CM + "/.github/workflows/cm-storage.yml@refs/heads/main"
DELETE_TOKEN = os.environ.pop("CM_STORAGE_DELETE_TOKEN", "")


def trusted(env, policy, read=api):
    event = env.get("GITHUB_EVENT_NAME")
    automatic = event in ("workflow_run", "schedule") and env.get("CM_AUTOMATIC") == "true"
    check(env.get("GITHUB_ACTIONS") == "true" and env.get("GITHUB_REPOSITORY") == CM
          and env.get("GITHUB_REPOSITORY_ID") == str(policy["controller_id"])
          and env.get("GITHUB_REF") == "refs/heads/main" and env.get("GITHUB_RUN_ATTEMPT") == "1"
          and (event == "workflow_dispatch" or automatic) and "CM_PLAN" not in env
          and env.get("GITHUB_WORKFLOW_REF") == WORKFLOW and env.get("GITHUB_JOB") == "maintain"
          and policy["writer"] == "cm", "未获准的维护作业")
    sha = read(f"repos/{CM}/git/ref/heads/main")["object"]["sha"]
    check(env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"] == sha, "默认分支已前移")


def stamp(report, args, now):
    scope = dict(platform=args.platform, generation=args.generation, line=args.line, ledger=args.ledger)
    candidates = []
    for row in report["ledgers"]:
        kind, repo = row["ledger"], row["repo"]
        if (args.ledger and kind != args.ledger) or row["errors"] or not report["totals"][kind]["complete"]:
            continue
        for item in row["objects"]:
            if item["protected"] or not item.get("reason") or item.get("expired"):
                continue
            if args.generation and item.get("generation") != args.generation:
                continue
            if args.line and item.get("line") != args.line.replace("/", "-"):
                continue
            candidates.append(dict(repo=repo["id"], ledger=kind, id=item["id"], bytes=item["bytes"],
                                   reason=item["reason"], identity=digest(item)))
    plan = dict(scope=scope, revision=report["revision"], policy=report["policy"],
                references=report["coordination"], inventory=digest(report["ledgers"]), candidates=candidates)
    issued = int(now)
    if args.preview:
        check(re.fullmatch(r"[0-9]{1,12}\.[a-f0-9]{64}", args.preview), "无效预览")
        issued = int(args.preview.split(".")[0])
        check(0 <= now - issued < TTL, "预览已过期")
    plan.update(issued=issued, expires=issued + TTL)
    report.update(plan=plan, preview=f"{issued}.{digest(plan)}", deleted=[])


def authorize(report, args, policy, now):
    plan = report["plan"]
    check(args.platform and args.preview and args.yes and not args.inventory and not args.coordination
          and report["source"] == "github", "需要明确平台、可信实时预览编号和 --yes")
    check(report["policy"] == digest(policy) and report["writer"] == "cm" and report["coordination"]
          and plan["issued"] <= now < plan["expires"] and report["preview"] == args.preview
          and f"{plan['issued']}.{digest(plan)}" == args.preview, "预览已失效，策略、代次、对象或引用变化")
    for row in plan["candidates"]:
        check(row["repo"] in policy["enabled"][row["ledger"] + "_delete"], "该库的删除开关已暂停")


def delete_once(repo, kind, ident):
    check(DELETE_TOKEN, "缺少限定到目标物理库的维护凭据")
    identity = api("repos/" + repo["name"])
    check(identity["id"] == repo["id"] and identity["full_name"] == repo["name"], "库已迁移")
    if kind == "cache":
        for status in ("in_progress", "queued", "waiting", "pending", "requested"):
            page = api(f"repos/{repo['name']}/actions/runs?status={status}&per_page=1")
            check(page["total_count"] == 0 and not page["workflow_runs"], "构建库仍有待恢复或在用对象")
    path = f"repos/{repo['name']}/actions/{LEDGERS[kind][0]}/{number(ident, 1)}"
    # 不重发 DELETE。即使返回成功，仍须在同一物理库回查 ID。
    subprocess.run(["gh", "api", "--hostname", "github.com", "-X", "DELETE", path],
                   timeout=45, check=True, capture_output=True, env=dict(os.environ, GH_TOKEN=DELETE_TOKEN))


def execute(args, policy, refresh, inspect, journal, *, delete=delete_once, clock=time.time,
            verify=trusted, env=os.environ):
    verify(env, policy)
    current = refresh()
    authorize(current, args, policy, clock())
    expected = current["plan"]
    # 每个已确认对象只从当前预览中扣除一次。任何其他变化终止该计划。
    pending = list(expected["candidates"])
    for index, target in enumerate(pending):
        verify(env, policy)
        if index:
            actual = refresh()
            check(actual["plan"]["references"] == expected["references"]
                  and actual["plan"]["candidates"] == pending[index:]
                  and actual["ledgers"] == current["ledgers"] and clock() < expected["expires"],
                  "执行期间对象、引用或授权发生变化")
        row = next(r for r in current["ledgers"] if r["ledger"] == target["ledger"]
                   and r["repo"]["id"] == target["repo"])
        check(not row["errors"] and current["totals"][row["ledger"]]["complete"], "当前清单不完整")
        obj = next(o for o in row["objects"] if o["id"] == target["id"])
        check(digest(obj) == target["identity"] and not obj["protected"], "对象已被引用或发生变化")
        action = dict(target, preview=args.preview, before=row["bytes"], at=clock())
        journal(dict(action, status="requested"))
        uncertain = False
        try:
            delete(row["repo"], row["ledger"], obj["id"])
        except (OSError, subprocess.SubprocessError):
            uncertain = True
        after = inspect(row["repo"], row["ledger"])
        missing = not after["errors"] and all(x["id"] != obj["id"] for x in after["objects"])
        journal(dict(action, status="confirmed" if missing else "unknown", response_lost=uncertain,
                     after=after["bytes"], released=obj["bytes"] if missing else 0))
        check(missing, "删除结果不确定，停止后续操作并重新盘点")
        current["deleted"].append(target)
        row["objects"].remove(obj)
        row.update(bytes=row["bytes"] - obj["bytes"], count=row["count"] - 1, reported=row["reported"] - 1)
        row["categories"][obj["kind"]] -= 1
        if not row["categories"][obj["kind"]]:
            del row["categories"][obj["kind"]]
        if row["ledger"] == "cache":
            row["peak"] = row["bytes"] + row.get("reserved", 0)
            row.update(available=max(0, row["limit"] - row["peak"]), debt=max(0, row["bytes"] - row["limit"]))
    if pending:
        final = refresh()
        final["deleted"] = current["deleted"]
        return final
    return current
