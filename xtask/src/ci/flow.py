"""受信任调度器。生产与消费分别持有可核对、可取消的运行身份。"""

from datetime import datetime, timezone
import json
import os
import re
import subprocess
import compatibility
import environment
import environment_audit
import lineage
import execution
import readiness
import time

from catalog import access
from contract import split_plan
from coordination import consumer, RETRY
from reservation import exchange
from review import digest, matches, require


def expected(plan, manifest):
    env = {k: plan[k] for k in ("toolchain", "platform", "pipeline", "environment", "sccache_version", "mbx")}
    return {
        key: digest([manifest["version"], env, row, plan["source"]["sha"] if row["unknown"] else None])
        for key, row in manifest["units"].items()
    }


def original_inputs(sha):
    """仅由受信调度器按完整提交读 Git 对象，不检出或执行旧候选。"""
    require(re.fullmatch(r"[0-9a-f]{40}", sha), "无效的生产提交")
    env = {k: v for k, v in os.environ.items() if k not in ("GH_TOKEN", "GITHUB_TOKEN", "CM_STATUS_TOKEN")}
    env.update(GIT_NO_REPLACE_OBJECTS="1", GIT_TERMINAL_PROMPT="0")
    if subprocess.run(["git", "cat-file", "-e", sha], env=env, timeout=30).returncode:
        subprocess.run(["git", "fetch", "--no-tags", "--no-write-fetch-head", "--no-recurse-submodules",
                        "https://github.com/DS-Dev-Org/CM.git", sha], env=env, timeout=120, check=True)
    kind = subprocess.check_output(["git", "cat-file", "-t", sha], env=env, timeout=30)
    require(kind.strip() == b"commit", "生产来源不是提交")
    return json.loads(subprocess.check_output(
        [env["CM_COORDINATOR_XTASK"], "ci", "source-inputs", sha], env=env, timeout=120))


def producer_manifest(plan, fingerprints, current):
    # 一次生产可包含当前订阅之外的程序。整批均须符合当时登记的输入。
    sha = plan["source"]["sha"]
    def matches_all(manifest):
        actual = expected(plan, manifest)
        return all(k in actual and actual[k] == fp for k, fp in fingerprints.items())

    inputs = dict(current, sha=sha)
    if not matches_all(inputs):
        require(current["sha"] != sha, "同一生产提交的清单发生变化")
        inputs = original_inputs(sha)
        require(inputs["sha"] == sha and matches_all(inputs), "生产提交与登记的整批输入不符")
    return inputs


def reserve(api, batch):
    registered = [p["worker"] for p in batch["plans"]]
    require(len({p["pipeline"] for p in batch["plans"]}) == 1
            and len({p["platform"] for p in batch["plans"]}) == len(registered),
            "每批只允许一条流水线且平台不得重复")
    _, rules = compatibility.trusted(batch["dispatch"]["sha"])
    tasks = []
    for plan in batch["plans"]:
        policy = access(plan, batch["candidate"], registered)
        if rules["enabled"]:
            policy["environment_format"] = environment.FORMAT
        consumed = {}
        tasks.append(
            dict(
                plan=plan,
                environment_policy=rules,
                policy=policy,
                units=expected(plan, batch["manifest"]),
                steps=readiness.steps(batch["manifest"]["units"]),
                author_validation=execution.author_validation(plan, batch.get("route", {})),
                candidate=batch["candidate"],
                scripts=execution.sources(plan, batch["manifest"], consumed),
                consumed=consumed,
                execution_template=batch.get("test_templates", {}).get(
                    plan["platform"], plan["worker"]["sha256"]
                ),
            )
        )
    require(tasks, "没有待调度范围")
    ack = exchange(api, batch["dispatch"], "reserve", tasks=tasks)
    flow = dict(
        tasks=tasks,
        environment_policy=rules,
        proposed_rules=compatibility.proposal(batch["manifest"]["sha"]),
        reservations=[ack["run"]],
        owners=[ack["ticket"]],
        pending=ack["state"],
        productions={},
        results=[],
        since=time.time(),
        fallback=[],
    )
    updates = []
    for task in tasks:
        sub = flow["pending"]["consumers"][consumer(task["plan"])]
        if sub["available"]:
            active = task["environment_policy"]["enabled"]
            derived = {}
            stale = execution.verify_locations(
                api, sub["available"].values(), datetime.now(timezone.utc), plan=task["plan"],
                derived=derived if active else None, manifest=batch["manifest"]
            )
            gaps = sorted(k for k, row in derived.items() if row is None)
            if derived:
                flow.setdefault("migrated", {})[consumer(task["plan"])] = derived
            if stale or gaps:
                updates.append(dict(task=task, ids=sorted(stale), units=gaps))
                flow["fallback"].append(
                    dict(platform=task["plan"]["platform"], reason="miss or expiry", ids=sorted(stale), units=gaps)
                )
    if updates:
        update(api, batch, flow, "expire", updates)
    return flow


def producer(info, scope):
    return split_plan(
        info["plan"], "produce", info["request"], info["generation"], scope, info["fingerprints"]
    )


def lookup(api, plan, actor):
    repo = plan["worker"]["repository"]
    path = f"repos/{repo}/actions/workflows/build.yml/runs?branch={plan['worker']['branch']}&event=workflow_dispatch"
    found = []
    for page in range(1, 11):
        rows = api(path + f"&per_page=100&page={page}")["workflow_runs"]
        found.extend(r for r in rows if matches(plan, r, actor))
        if len(rows) < 100 or found:
            break
    require(len(found) <= 1, "生产请求对应多个运行")
    if found:
        (row,) = found
        require(row["run_attempt"] == 1, "未登记的生产尝试")
        return dict(id=row["id"], attempt=1, url=row["html_url"])
    return None


def start(api, plan, actor, enqueue, owner):
    if owner:
        try:
            return enqueue(api, plan)
        except (subprocess.SubprocessError, TimeoutError, KeyError):
            # 先让所有就绪请求提交。观察阶段只按原计划找回，不再 POST。
            return None
    return lookup(api, plan, actor)


def binding(entry):
    plan = entry["plan"]
    attempt = entry["attempts"][-1]
    return dict(
        request=plan["request"],
        generation=plan["generation"],
        run=dict(
            id=attempt["id"],
            attempt=attempt["attempt"],
            repository=plan["worker"]["repository"],
            request=plan["request"],
            generation=plan["generation"],
        ),
    )


def update(api, batch, flow, action, updates):
    ack = exchange(api, batch["dispatch"], action, updates=updates)
    flow["pending"] = ack["state"]
    flow["owners"].append(ack["ticket"])
    flow["reservations"].append(ack["run"])


def launch(api, flow, actor, enqueue):
    # 先提交全部已持有的生产请求。查询某一运行暂时失败时，其他平台仍有确定的运行编号。
    for task in flow["tasks"]:
        sub = flow["pending"]["consumers"][consumer(task["plan"])]
        for request in sub["requests"]:
            record = flow["pending"]["producers"][request]
            if record["phase"] not in ("dispatched", "running") or request in flow["productions"]:
                continue
            wire = producer(record, task["policy"]["scope"])
            job = flow["productions"][request] = dict(plan=wire, attempts=[], created=time.time())
            if record["owner"] in flow["owners"] and record["run"] is None:
                initial = start(api, wire, actor, enqueue, True)
                if initial:
                    job["attempts"].append(initial)


def regroup(api, batch, flow, task, records, actual=None):
    plan = task["plan"]
    if not task["environment_policy"]["enabled"] or not task["policy"]["read"]:
        return False
    conflict = compatibility.conflict(plan, records, actual)
    if not conflict:
        return False
    update(api, batch, flow, "environment", [dict(task=task, records=records, actual=actual, conflict=conflict)])
    saved = flow["pending"]["consumers"][consumer(plan)]["environment_conflicts"][-1]
    if not any(row.get("marker") == saved["marker"] for row in flow["fallback"]):
        flow["fallback"].append(dict(saved, platform=plan["platform"], reason="environment"))
    return True


def submit_workspace(api, batch, flow, task, records, actor, enqueue):
    plan = task["plan"]
    key = consumer(plan)
    if task["environment_policy"]["enabled"] and compatibility.conflict(plan, records):
        return  # 整组环境补编需要所有生产者的真实来源。
    token = digest([key, "workspace", sorted(records)])
    update(api, batch, flow, "select", [dict(consumer=key, request=token, task=task,
                                               programs=records, workspace_only=True)])
    sub = flow["pending"]["consumers"][key]
    if "choice" not in sub:
        return  # 有合格历史记录，等 Host 到齐后按原流程再次核验来源。
    choice = sub["choice"]
    require(choice["missing"] == ["rust"] and not choice["hits"], "提前执行范围不符")
    selected = dict(task, units={k: task["units"][k] for k in records})
    wire = split_plan(dict(plan, stages=readiness.TEST, suites=[]), "accept", token, 1,
                      task["policy"]["scope"], compatibility.acceptance(selected, records), records.values())
    require(readiness.workspace(wire), "工作区计划不符")
    result = dict(plan=plan, wire=wire, attempts=[], choice=choice, programs=records, workspace_only=True)
    flow["results"].append(result)
    submit_accept(api, result, actor, enqueue)


def advance(api, batch, flow, actor, enqueue, collect):
    bases = batch["plans"]
    launch(api, flow, actor, enqueue)
    attach, publish, failed = [], [], []
    for task in flow["tasks"]:
        plan, scope = task["plan"], task["policy"]["scope"]
        sub = flow["pending"]["consumers"][consumer(plan)]
        for request in sub["requests"]:
            record = flow["pending"]["producers"][request]
            if record["phase"] in ("published", "partial", "failed", "cancelled"):
                continue
            wire = producer(record, scope)
            job = flow["productions"][request]
            require(job["plan"] == wire, "生产请求已变化")
            if not job["attempts"]:
                found = lookup(api, wire, actor)
                if not found:
                    require(time.time() - job["created"] < 300, "派发状态未确认，停止重复派发")
                    continue
                job["attempts"].append(found)
            # 只有仓库、平台、受信任策略和逐单元输入均相同时才核对跨来源生产。
            require(
                all(record["fingerprints"][k] == task["units"][k] for k in sub["requests"][request]),
                "共享任务的源码闭包已经变化",
            )
            original = record["plan"]
            require(
                (
                    original["worker"] == plan["worker"]
                    or (
                        original["worker"]["repository"] == plan["worker"]["repository"]
                        and {original["worker"]["branch"], plan["worker"]["branch"]} == {"main", "ci-test"}
                        and original["dispatch"]["sha"] == plan["dispatch"]["sha"]
                        and task["policy"]["read"]
                    )
                )
                and original["platform"] == plan["platform"]
                and original["pipeline"] == plan["pipeline"],
                "生产者版本变化",
            )
            if "verified" not in job:
                context = dict(
                    batch,
                    plans=[original],
                    candidate=record["candidate"],
                    manifest=producer_manifest(original, record["fingerprints"], batch["manifest"]),
                )
                collect(api, job, actor, context)
            info = binding(job)
            if job.get("verified"):
                publish.append(dict(info, records=job["productions"]))
            elif job.get("verified") is False:
                attempt = job["attempts"][-1]
                observation = dict(
                    id=attempt["id"],
                    attempt=attempt["attempt"],
                    status="completed",
                    conclusion=attempt.get("conclusion") or "failure",
                    step="ended",
                    cause=attempt.get("infrastructure"),
                )
                failed.append(dict(info, observation=observation))
            elif not record.get("run"):
                attach.append(info)
    for action, updates in (("attach", attach), ("publish", publish), ("failure", failed)):
        if updates:
            update(api, batch, flow, action, updates)

    for task in flow["tasks"]:
        plan = task["plan"]
        key = consumer(plan)
        state = flow["pending"]
        sub = state["consumers"][key]
        result = next((r for r in flow["results"] if r["plan"] == plan), None)
        if result is None:
            records = dict(sub["available"])
            for name, row in flow.get("migrated", {}).get(key, {}).items():
                if row and name in records and row["origin"] == records[name]["origin"]:
                    records[name] = row
            waiting = False
            for token, keys in sub["requests"].items():
                p = state["producers"][token]
                if p["phase"] in ("reserved", "dispatched", "running"):
                    waiting = True
                for r in p["records"]:
                    if r["key"] in keys:
                        records[r["key"]] = r
            if waiting:
                if readiness.ready(task, records, sub, batch["manifest"]):
                    submit_workspace(api, batch, flow, task, records, actor, enqueue)
                continue
            if records.keys() != task["units"].keys():
                failed_job = next(
                    (
                        flow["productions"][k]
                        for k in reversed(sub["requests"])
                        if k in flow["productions"] and not flow["productions"][k].get("verified")
                    ),
                    None,
                )
                attempts = failed_job["attempts"] if failed_job else []
                flow["results"].append(
                    dict(plan=plan, verified=False, error="生产输入不完整", attempts=attempts)
                )
                continue
            active = task["environment_policy"]["enabled"]
            observed = flow.get("workspace_conflicts", {}).pop(key, None)
            if regroup(api, batch, flow, task, records, observed):
                continue
            token = sub.get("recheck") or digest([key, "accept", sorted(records),
                                                 len(sub.get("environment_conflicts", []))])
            now = datetime.now(timezone.utc)
            update(
                api, batch, flow, "select", [dict(consumer=key, request=token, task=task, programs=records)]
            )
            choice = flow["pending"]["consumers"][key]["choice"]
            hits = choice["hits"]
            if hits:
                selected = list(hits.values())
                if hits.get("rust", {}).get("fixture") and any(
                    k not in ("rust", "cli") for k in choice["missing"]
                ):
                    selected.append(dict(origin=hits["rust"]["fixture"]))
                derived = {}
                stale = execution.verify_locations(api, selected, now, plan=plan,
                                                   derived=derived if active else None, manifest=batch["manifest"])
                gaps = sorted(name for name, row in derived.items() if row is None)
                affected = lineage.evaluate(api, flow, {k: v.get("references", []) for k, v in hits.items()},
                                            "select")
                gaps = sorted(set(gaps) | affected.keys())
                if stale or gaps or derived:
                    update(
                        api, batch, flow, "invalidate", [dict(consumer=key, request=token, ids=sorted(stale),
                                                              units=gaps, migrated=derived)]
                    )
                    choice = flow["pending"]["consumers"][key]["choice"]
                    hits = choice["hits"]
            stages, suites = execution.stages(plan, choice)
            if not stages:
                flow["results"].append(
                    dict(
                        plan=plan, verified=True, attempts=[], choice=choice, inherited=True, programs=records
                    )
                )
                continue
            actual = dict(plan, stages=stages, suites=suites)
            carry = None
            if "rust" in hits:
                prior = hits["rust"]
                carry = dict(report=prior["origin"]["id"], fingerprint=prior["fingerprint"], fixture=None)
                if any(name != "cli" for name in suites):
                    ref = prior["fixture"]
                    carry["fixture"] = {k: ref[k] for k in ("id", "run", "attempt", "digest")}
            wire = split_plan(
                actual,
                "accept",
                token,
                1,
                task["policy"]["scope"],
                compatibility.acceptance(task, records),
                records.values(),
                carry=carry,
            )
            require(not lineage.evaluate(api, flow, {k: v.get("references", []) for k, v in hits.items()},
                                         "restore"), "恢复前执行资格已撤销")
            result = dict(plan=plan, wire=wire, attempts=[], choice=choice, programs=records)
            flow["results"].append(result)
            submit_accept(api, result, actor, enqueue)

    # 任何一项运行首次不可见时，同一轮的其他验收已提交。
    for task in flow["tasks"]:
        plan = task["plan"]
        key = consumer(plan)
        result = next((r for r in flow["results"] if r["plan"] == plan), None)
        if result is None:
            continue
        if "verified" not in result:
            if "unconfirmed" in result:
                found = lookup(api, result["wire"], actor)
                if not found:
                    require(time.time()-result["unconfirmed"] < 300, "验收派发未确认，禁止重复提交")
                    continue
                result["attempts"].append(found)
                result.pop("unconfirmed")
            current = dict(result, plan=result["wire"])
            workspace = result.get("workspace_only", False)
            collect(api, current, actor, dict(batch, choice=result["choice"], selected=result["programs"],
                                             workspace_only=workspace,
                                             consumed=task["consumed"]))
            result.update(current, plan=plan)
            if current.get("verified") is False and current.get("environment_conflict"):
                if workspace:
                    flow.setdefault("workspace_conflicts", {})[key] = current["environment_conflict"]
                if workspace or regroup(api, batch, flow, task, result["programs"], current["environment_conflict"]):
                    flow.setdefault("previous_accepts", []).append(result)
                    flow["results"].remove(result)
                    continue
            if current.get("verified") is False and len(result["attempts"]) == 1:
                failed = result["attempts"][-1]
                if (plan["pipeline"] == "standard" and failed.get("conclusion") == "failure"
                        and failed.get("infrastructure") in RETRY):
                    prior = current["plan"]["request"]
                    detail = {k: failed[k] for k in ("id", "attempt", "conclusion", "infrastructure")}
                    update(
                        api, batch, flow, "retry-accept", [dict(consumer=key, request=prior, failure=detail)]
                    )
                    recorded = flow["pending"]["consumers"][key]
                    if recorded.get("retry_of") == failed["id"]:
                        require(
                            recorded["execution"] == digest([prior, "retry", failed["id"]]), "重试身份不同"
                        )
                        wire = dict(result["wire"], request=recorded["execution"], generation=2)
                        result["wire"] = wire
                        result.pop("verified")
                        result.pop("error", None)
                        submit_accept(api, result, actor, enqueue)
            if current.get("verified"):
                if lineage.evaluate(api, flow, {"accept": lineage.summary(result)}, "conclude"):
                    result.update(verified=False, error="核验时规则已撤销")
                    continue
                snapshots = current.get("report", {}).get("environments", {})
                changes = execution.recheck(task, result["choice"]["hits"], snapshots) if snapshots else {}
                result["execution_checks"] = changes
                gaps = sorted(k for k, row in changes.items() if row["missing"])
                if gaps and task["environment_policy"]["enabled"]:
                    # 已执行的范围按本轮原运行登记。仅向独立验收补派本机条件不符的历史断言。
                    update(api, batch, flow, "recheck", [
                        dict(consumer=key, request=current["plan"]["request"], proofs=current["proofs"],
                             gaps=gaps, changes=changes)])
                    flow.setdefault("previous_accepts", []).append(result)
                    flow["results"].remove(result)
                    continue
                update(
                    api,
                    batch,
                    flow,
                    "conclude",
                    [dict(consumer=key, request=current["plan"]["request"], proofs=current["proofs"],
                          workspace_only=workspace, transfer=current.get("transfer"))],
                )
                if workspace:
                    flow.setdefault("previous_accepts", []).append(result)
                    flow["results"].remove(result)
    done = len(flow["results"]) == len(bases) and all("verified" in r for r in flow["results"])
    if done:
        lineage.finalize(api, flow)
        flow["environment_report"] = environment_audit.document(flow)
    return done


def submit_accept(api, result, actor, enqueue):
    result["unconfirmed"] = time.time()
    initial = start(api, result["wire"], actor, enqueue, True)
    if initial:
        result["attempts"].append(initial)
        result.pop("unconfirmed")


def withdraw(api, actor, caller, control, *, finish=False, pause=time.sleep, pipeline=None):
    # 退订的控制端可以被中断。默认分支 cleanup 仍会重新检查并执行延迟取消。
    ack = exchange(api, caller, "leave", control=control, pipeline=pipeline)
    if not finish:
        return
    pending = {
        token: p
        for token, p in ack["state"]["producers"].items()
        if p["phase"] in ("dispatched", "running") and p["idle"] is not None
        and (pipeline is None or p["plan"]["pipeline"] == pipeline)
    }
    if not pending:
        return
    until = max(p["idle"] for p in pending.values()) + 300
    pause(max(0, until - time.time()))
    updates = []
    for key, p in pending.items():
        wire = producer(p, p["scope"])
        if p["run"] is None:
            found = lookup(api, wire, actor)
            if not found:
                continue
            rid = found["id"]
        else:
            rid = p["run"]
        repo = wire["worker"]["repository"]
        run = api(f"repos/{repo}/actions/runs/{rid}")
        require(matches(wire, run, actor) and run["run_attempt"] == 1 and run["id"] == rid, "清理生产身份")
        if run["status"] != "completed":
            updates.append(
                dict(
                    request=key,
                    generation=p["generation"],
                    run=dict(id=rid, attempt=1, request=key, generation=p["generation"], repository=repo),
                    observation=dict(id=rid, attempt=1, status=run["status"]),
                )
            )
    if updates:
        state = exchange(api, caller, "cancel", updates=updates)["state"]
        for item in updates:
            p = state["producers"][item["request"]]
            if p["phase"] == "cancelled" and p["run"] == item["run"]["id"]:
                repo = p["plan"]["worker"]["repository"]
                path = f"repos/{repo}/actions/runs/{p['run']}"
                latest = api(path)
                require(
                    matches(producer(p, p["scope"]), latest, actor) and latest["run_attempt"] == 1,
                    "取消前核对失败",
                )
                if latest["status"] != "completed":
                    api(path + "/cancel", {})
