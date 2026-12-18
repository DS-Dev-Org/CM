"""CM 默认分支专用维护入口。事件仅触发重查，不携带可删除对象清单。"""

import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import storage
from storage_inventory import CM, POLICY, api, check, load, registry

SOURCES = {".github/workflows/" + name + ".yml"
           for name in ("cm-build", "cm-acceptance", "cm-cleanup", "cm-test")}


def event(env, body):
    kind = env["GITHUB_EVENT_NAME"]
    check(env["GITHUB_REPOSITORY"] == CM and env["GITHUB_REF"] == "refs/heads/main"
          and env["GITHUB_WORKFLOW_REF"] == storage.storage_actions.WORKFLOW
          and env["GITHUB_SHA"] == env["GITHUB_WORKFLOW_SHA"]
          and env["GITHUB_RUN_ATTEMPT"] == "1" and env["GITHUB_JOB"] == "maintain",
          "未受信的维护来源")
    if kind == "workflow_run":
        run = body["workflow_run"]
        check(body["action"] == "completed" and run["path"] in SOURCES
              and run["status"] == "completed" and run["repository"]["full_name"] == CM,
              "维护事件来源不符")
        return dict(event=kind, run=run["id"], attempt=run["run_attempt"], status=run["conclusion"])
    check(kind in ("workflow_dispatch", "schedule"), "未知维护事件")
    return dict(event=kind)


def choices(policy, env):
    enabled = {f"{kind}:{rid}" for kind in ("cache", "artifact")
               for rid in policy["enabled"][kind + "_delete"]}
    if env["GITHUB_EVENT_NAME"] == "workflow_dispatch":
        platform, ledger = env["CM_PLATFORM"], env["CM_LEDGER"]
        check(platform in storage.PLATFORMS and ledger in ("cache", "artifact"), "无效的维护范围")
        return [(platform, ledger)]
    return sorted({(r["platform"], kind) for r in registry(policy).values()
                   for kind in ("cache", "artifact") if r["platform"] and f"{kind}:{r['id']}" in enabled})


def sweep(policy, env, source):
    manual = source["event"] == "workflow_dispatch"
    mutate = env.get("CM_STORAGE_WRITE") == "true"
    check(not mutate or policy["writer"] == "cm", "维护已暂停")
    check(manual or not mutate or env.get("CM_AUTOMATIC") == "true", "未授权的自动维护")
    if mutate:
        # 上次动作结局未知时只允许重新盘点。单次失败不能自动改为另一批目标。
        previous = api(f"repos/{CM}/actions/workflows/cm-storage.yml/runs?branch=main&per_page=100")
        previous = sorted((r for r in previous["workflow_runs"] if r["id"] != int(env["GITHUB_RUN_ID"])
                           and r["status"] == "completed"), key=lambda x: x["run_number"], reverse=True)
        check(not previous or previous[0]["conclusion"] == "success", "上次维护未完成，请先只读复核")
    for platform, ledger in choices(policy, env):
        args = storage.arguments(["prune", "--platform", platform, "--ledger", ledger])
        report = storage.read_scope(args, policy)
        print(json.dumps(dict(source=source, plan=report["plan"], preview=report["preview"]), ensure_ascii=False))
        if not mutate or not report["plan"]["candidates"] and not manual:
            continue
        if manual:
            check(env["CM_CONFIRM"] == "yes" and env["CM_PREVIEW"], "需要预览及明确确认")
        args.yes = True
        args.preview = env["CM_PREVIEW"] if manual else report["preview"]
        result = storage.commit(args, policy)
        storage.journal(dict(source=source, policy=result["policy"], operation="completed",
                             deleted=result["deleted"], totals=result["totals"]))


def main():
    policy = load(POLICY)
    env = os.environ
    source = event(env, load(env["GITHUB_EVENT_PATH"]))
    if sys.argv[1] == "scope":
        manual = source["event"] == "workflow_dispatch"
        requested = (env.get("CM_CONFIRM") == "yes" if manual else env.get("CM_AUTOMATIC") == "true")
        scope = choices(policy, env)
        writes = [repo["name"].split("/")[1] for repo in registry(policy).values()
                  if any(repo["platform"] == platform
                         and repo["id"] in policy["enabled"][ledger + "_delete"] for platform, ledger in scope)]
        enabled = bool(writes)
        if manual and requested:
            check(env.get("CM_PREVIEW") and enabled and policy["writer"] == "cm", "缺少预览或开关已暂停")
        write = requested and enabled and policy["writer"] == "cm"
        repos = ",".join(r["name"].split("/")[1] for r in registry(policy).values())
        with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"names={repos}", file=output)
            print("writers=" + ",".join(writes), file=output)
            print(f"write={'true' if write else 'false'}", file=output)
        return
    check(sys.argv[1] == "sweep", "未知运行模式")
    storage.journal(dict(source=source, operation="observe", run=env["GITHUB_RUN_ID"]))
    sweep(policy, env, source)
    report = storage.read_scope(storage.arguments(["report"]), policy)
    storage.emit(report, "report", env)
    Path("target/storage-report.json").write_text(json.dumps(report), encoding="utf-8")


if __name__ == "__main__":
    main()
