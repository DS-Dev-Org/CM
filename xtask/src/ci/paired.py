"""主仓配对任务。锁定父提交，先登记意图，永不重发已领取的请求。"""
import base64
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import flow
import monitor
import pair_ledger as ledger
import pair_metrics
import reservation
from review import digest, require
from storage_inventory import CM, POLICY, load, registry, utc

RESULT = Path("target/ci-paired.json")


def control(env, kind):
    path = ledger.BUILD if kind == "count" else ledger.PAIR
    require(env["GITHUB_REPOSITORY"] == CM and env["GITHUB_REF"] == ledger.MAIN
            and env["GITHUB_WORKFLOW_REF"] == f"{CM}/{path}@{ledger.MAIN}"
            and env["GITHUB_WORKFLOW_SHA"] == env["GITHUB_SHA"], "对照只能读取主仓固定的可信入口")
    return dict(sha=env["GITHUB_WORKFLOW_SHA"], run_id=int(env["GITHUB_RUN_ID"]),
                attempt=int(env["GITHUB_RUN_ATTEMPT"]))


def metadata(env, caller, api):
    trigger = env["GITHUB_EVENT_NAME"]
    payload = load(env["GITHUB_EVENT_PATH"])
    sha = caller["sha"]
    if trigger == "workflow_run":
        old = payload["workflow_run"]
        require(old["repository"]["full_name"] == old["head_repository"]["full_name"] == CM
                and old["head_branch"] == "main" and old["event"] == "push" and old["status"] == "completed"
                and old["path"] == ledger.BUILD, "对照没有原始主仓推送")
        return dict(kind="push", origin=old["id"], sha=old["head_sha"])
    parent = api(f"repos/{CM}/git/commits/{sha}")["parents"][0]["sha"]
    if trigger == "push":
        require(payload["ref"] == ledger.MAIN and payload["after"] == sha and not payload.get("deleted"),
                "推送引用不符")
        previous = api(f"repos/{CM}/contents/{ledger.BUILD}?ref={payload['before']}")
        require(previous["encoding"] == "base64" and previous["path"] == ledger.BUILD, "缺少前版计数入口")
        initial = b"xtask/src/ci/paired.py count" not in base64.b64decode(previous["content"])
        return dict(kind="push", origin=caller["run_id"], sha=sha, before=payload["before"],
                    parent=parent, initial=initial)
    require(trigger in ("workflow_dispatch","schedule"), "未知周期入口")
    if trigger == "schedule":
        start = api(f"repos/{CM}/actions/runs/{caller['run_id']}")["created_at"]
        origin, kind, mode = utc(start).strftime("%Y-%m"), "monthly", "cold"
    else:
        origin, kind, mode = caller["run_id"], "manual", payload["inputs"]["mode"]
    return dict(kind=kind, origin=origin, sha=sha, before=parent, parent=parent, mode=mode)


def plans(api, item, caller):
    sha = item["sha"]
    require(api(f"repos/{CM}/git/commits/{sha}")["parents"][0]["sha"] == item["parent"], "父提交不同")
    if sha != caller["sha"]:
        subprocess.run(["git","fetch","--no-tags","--depth=1","https://github.com/"+CM+".git",sha],check=True)
    request = dict(purpose="compare", reuse=item["mode"], dispatch=caller, suites=["cli","extensions","model-io"],
                   stages=["setup","compile","test","smoke","report"],
                   source=dict(repository=CM,sha=sha,pr=None,head_sha=None,base_ref=None,base_sha=None))
    policy = load(POLICY)
    workers = registry(policy)
    result = {}
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "plan.json"
        for key in item["targets"]:
            platform, lane = key.split("/")
            repo = workers[policy["workers"][platform][lane]]
            base = "repos/" + repo["name"]
            info = api(base)
            require(info["id"] == repo["id"] and info["full_name"] == repo["name"]
                    and info["owner"]["id"] == policy["owner_id"], "对照目标身份变化")
            head = api(base + "/git/ref/heads/ci-test")["object"]["sha"]
            files = api(base + "/contents/.github/workflows?ref=" + head)
            require([(r["name"],r["type"]) for r in files] == [("build.yml","file")], "测试入口不唯一")
            content = api(base + "/contents/.github/workflows/build.yml?ref=" + head)
            raw = base64.b64decode(content["content"])
            path.write_text(json.dumps(dict(request, worker_sha=head)),encoding="utf-8")
            cmd = ["cargo","xtask","ci","dispatch-plan",platform,lane,"--test",str(path)]
            plan = json.loads(subprocess.check_output(cmd))
            require(plan["worker"]["sha256"] == hashlib.sha256(raw).hexdigest()
                    and plan["worker"]["repository"] == repo["name"] and plan["cache"]["write"] is False
                    and plan["worker"]["branch"] == "ci-test" and plan["purpose"] == "compare"
                    and plan["source"] == request["source"] and plan["reuse"] == item["mode"]
                    and plan["stages"] == request["stages"] and plan["suites"] == request["suites"],
                    "对照入口或范围发生变化 " + key)
            result[key] = plan
    return result


def available(api):
    for workflow in ("cm-build.yml", "cm-acceptance.yml"):
        for status in ("queued","in_progress","waiting","requested","pending"):
            page = api(f"repos/{CM}/actions/workflows/{workflow}/runs?status={status}&per_page=1")
            if page["total_count"]:
                return False
    return True


def dispatch(item, resolved, claim, bind, api, *, nonce):
    require(set(resolved) == set(item["targets"]) == set(ledger.TARGETS), "需要完整的六对目标")
    hashes = {k:digest(v) for k,v in resolved.items()}
    claimed = claim(hashes, nonce)
    require(claimed["plans"] == hashes, "旧对照的已锁定输入发生变化")
    runs = dict(claimed["runs"])
    for key in ledger.TARGETS:
        if key in runs:
            continue
        plan = resolved[key]
        if claimed["claim"] == nonce:
            try:
                details = monitor.enqueue(api, plan)
            except (subprocess.SubprocessError, TimeoutError, KeyError):
                # 不重发不确定的 POST，其他独立目标仍可提交。
                continue
        else:
            details = flow.lookup(api, plan, reservation.ACTOR)
        if details:
            runs[key] = details["id"]
    linked = bind(hashes, claimed["claim"], runs)
    require(linked["phase"] == "dispatched", "对照缺少回执，保留现场并停止补派")
    return {k:dict(plan=resolved[k], attempts=[dict(id=rid,attempt=1,
                    url=f"https://github.com/{resolved[k]['worker']['repository']}/actions/runs/{rid}")])
            for k,rid in linked["runs"].items()}


def persist(state):
    RESULT.parent.mkdir(exist_ok=True)
    tmp = RESULT.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, separators=(",", ":")), encoding="utf-8")
    tmp.replace(RESULT)


def run(action, env):
    api = monitor.api
    caller = control(env, action)
    event = metadata(env, caller, api)
    key = ledger.event(event["kind"], event["origin"])
    def change(command, **args):
        result = reservation.exchange(api, caller, "pair-" + command, **args)
        return result["state"]["pairs"]["events"][key]
    if action == "count":
        item = change("count", **event)
        print("main push", item["sequence"], item["phase"], item["sha"])
        return
    require(action == "measure", "对照用途错误")
    state = load(RESULT) if RESULT.is_file() else None
    if not state:
        item = change("open", **event)
        if item["phase"] in ("counted", "completed"):
            print("本次无新增对照", key, item["phase"])
            return
        state = dict(key=key, caller=caller, event=item, results={})
        persist(state)
    require(state["key"] == key and state["caller"] == caller, "对照恢复批次不同")
    item = state["event"]
    def update(command, **kwargs):
        return change(command, key=key, sha=item["sha"], **kwargs)
    deadline = time.monotonic() + 40*60
    if not state["results"]:
        if item["phase"] == "pending":
            while not available(api):
                if time.monotonic() >= deadline:
                    return pending(env)
                time.sleep(90)
        resolved = plans(api, item, item["owner"] or caller)
        state["manifest"] = json.loads(subprocess.check_output(
            ["cargo","xtask","ci","source-inputs",item["sha"]]))
        require(state["manifest"]["sha"] == item["sha"], "强制样本源码清单不符")
        state["results"] = dispatch(item, resolved,
            lambda plans, nonce:update("claim", plans=plans, nonce=nonce),
            lambda plans, nonce, runs:update("bind", plans=plans, nonce=nonce, runs=runs),
            api, nonce=secrets.token_hex(16))
        persist(state)
    while True:
        for row in state["results"].values():
            if "verified" not in row:
                monitor.collect(api, row, reservation.ACTOR,
                                dict(plans=[row["plan"]], manifest=state["manifest"]))
                require(len(row["attempts"]) == 1 and row["attempts"][0]["attempt"] == 1,
                        "强制样本必须独立且只执行一次")
        persist(state)
        if all("verified" in row for row in state["results"].values()):
            break
        if time.monotonic() >= deadline:
            return pending(env)
        time.sleep(60)
    runs = {k:v["attempts"][0]["id"] for k,v in state["results"].items()}
    status = {k:dict(pair_metrics.row(item, v), verified=v["verified"]) for k,v in state["results"].items()}
    state["event"] = update("finish", runs=runs, results=status)
    persist(state)
    saved = reservation.latest(api).get("pairs", {}).get("events", {})
    require(saved.get(key) == state["event"], "对照回执尚未核实，禁止推算历史")
    history = [sample for event_id, source in saved.items() if source["phase"] == "completed"
               for sample in pair_metrics.pairs(event_id, source, source["results"])]
    report = pair_metrics.summarize(history)
    RESULT.with_name("ci-pair-comparison.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        pair_metrics.render(report, out)
    require(all(r["verified"] for r in status.values()), "对照有缺项或失败，禁止自动重跑")


def pending(env):
    with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("pending=true",file=output)


if __name__ == "__main__":
    run(sys.argv[1], os.environ)
