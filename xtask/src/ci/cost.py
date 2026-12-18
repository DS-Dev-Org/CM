"""按构建库、运行和尝试号计算实际消耗。候选各自记录等待。"""

from collections import Counter

from timeline import job_times, path, timestamp, intervals


def entries(state):
    flow = state.get("flow", {})
    yield from state.get("controller_jobs", [])
    yield from flow.get("productions", {}).values()
    yield from flow.get("previous_accepts", [])
    yield from state.get("results", [])


def identity(repo, item):
    return repo, item["id"], item["attempt"]


def register(index, key, value):
    if index.setdefault(key, value) != value:
        raise ValueError(f"相同运行出现矛盾计量 {key}")


def subscriptions(state):
    """只读取本批次的订阅，不能把快照中其他平台的共享时间记到本候选。"""
    from coordination import consumer
    flow = state.get("flow", {})
    pending = flow.get("pending", {})
    audit = pending.get("audit", [])
    ends = {e["request"]: e["at"] for e in audit
            if e.get("operation") in ("published", "partial", "cancelled", "failed")}
    joins = {e["request"] for e in audit if e.get("operation") == "join"}
    for task in flow.get("tasks", []):
        cid = consumer(task["plan"])
        data = pending.get("consumers", {}).get(cid, {})
        for token in data.get("requests", {}):
            rec = pending["producers"][token]
            if token not in joins and len(rec["subscribers"]) < 2:
                continue
            start = rec["subscribers"].get(cid)
            if start is None:
                start = next((e["at"] for e in audit if e.get("request") == token
                              and e.get("subscriber") == cid and e["operation"] == "join"), data.get("since"))
            times = [timestamp(t) for t in (data.get("until"), ends.get(token), state.get("concluded_at"))]
            end = min((v for v in times if v is not None), default=None)
            yield dict(request=token, subscriber=cid, start=timestamp(start), end=end,
                       run=rec["run"], status=state.get("decision"))


def timeline(state, records):
    source = state["batch"]["candidate"]["source"]
    trigger = timestamp(state.get("trigger_at"))
    finish = timestamp(state.get("concluded_at"))
    nodes, links, missing = {}, {}, []
    records = [r for r in records if r["plan"].get("role") != "controller"]
    for item in records:
        plan = item["plan"]
        repo = plan["worker"]["repository"]
        for attempt in item["attempts"]:
            run = identity(repo, attempt)
            if not attempt.get("seconds", {}).get("jobs"):
                missing.append("missing-jobs:" + "/".join(map(str, run)))
            for job in attempt.get("seconds", {}).get("jobs", []):
                key = "/".join(map(str, (*run, job["id"])))
                links[run] = key
    for item in records:
        plan = item["plan"]
        repo = plan["worker"]["repository"]
        parents = set()
        for program in item.get("programs", {}).values():
            origin = program.get("origin", {})
            producer = links.get((origin.get("repository"), origin.get("run"), origin.get("attempt")))
            if producer:
                parents.add(producer)
        for attempt in item["attempts"]:
            run = identity(repo, attempt)
            for job in attempt.get("seconds", {}).get("jobs", []):
                key = "/".join(map(str, (*run, job["id"])))
                node = dict(job, key=key, platform=plan.get("platform"), pipeline=plan.get("pipeline"),
                            workflow=plan["worker"].get("sha"), role=item.get("wire", plan).get("role"),
                            needs=sorted(parents - {key}))
                # 缺少输入时验收结果也会引用已失败的生产作业。
                nodes.setdefault(key, node)
                parents = {key}
    result = path(nodes, trigger, finish, state.get("controller_interval"))
    result["issues"].extend(missing)
    if missing:
        result.update(critical_path=[], segments=[], queue=None, summary_seconds=None)
    result["controller"] = state.get("controller_interval")
    result["quick"] = state["batch"].get("quick")
    result["clock"] = state.get("clock", "observed")
    result.update(source=source.get("sha"), base=source.get("base_sha"),
                  dispatch=state["batch"].get("dispatch"), status=state.get("decision"))
    if state.get("decision") not in (None, "success"):
        result["issues"].append(state["decision"])
    return result


def summarize(candidates):
    """旧快照只有运行小计。新版以物理作业去重，传输和实际启动仍按运行计一次。"""
    attempts, jobs, usage, waits, totals = {}, {}, {}, {}, Counter()
    seen = {}
    for state in candidates:
        records = list(entries(state))
        touched = set()
        for entry in records:
            repo = entry["plan"]["worker"]["repository"]
            for item in entry["attempts"]:
                key = identity(repo, item)
                touched.add(key)
                if "usage" in item:
                    register(usage, key, item["usage"])
                sample = item.get("seconds")
                if not sample:
                    continue
                if "jobs" in sample:
                    for job in sample["jobs"]:
                        register(jobs, (*key, job["id"]), job)
                else:
                    register(attempts, key, sample)
        name = state["batch"]["candidate"]["source"]["sha"]
        dispatch = state["batch"].get("dispatch", {})
        occurrence = (name, dispatch.get("run_id"), dispatch.get("attempt"))
        if occurrence in seen:
            name = seen[occurrence]
        elif name in waits:
            name = f"{name}/{dispatch.get('run_id')}/{dispatch.get('attempt')}"
        seen[occurrence] = name
        trace = timeline(state, records)
        shared = list(subscriptions(state))
        valid = [(t["start"], t["end"]) for t in shared
                 if None not in (t["start"], t["end"]) and t["end"] >= t["start"]]
        if len(valid) != len(shared):
            trace["issues"].append("invalid-subscription-time")
        waiting = intervals(valid)["seconds"] if len(valid) == len(shared) else None
        workers = {identity(r["plan"]["worker"]["repository"], item)
                   for r in records if r["plan"].get("role") not in ("quick","controller")
                   for item in r["attempts"]}
        waits[name] = dict(worker_runs=len(workers), shared=waiting if shared else state.get("shared_wait", 0),
                           subscriptions=shared, elapsed=trace["elapsed"] if "trigger_at" in state else state.get("elapsed"),
                           timeline=trace, _touched=touched)
    measured = {k[:-1] for k in jobs}
    unassigned = sum("unassigned" in job["gaps"] for job in jobs.values())
    available = set(attempts) | measured
    for wait in waits.values():
        wait["unmeasured"] = len(wait.pop("_touched") - available)
    # 混合回放优先保留更细的作业记录，不能同时累加旧运行小计。
    rows = list(jobs.values()) + [dict(queue=v["queue"], runner=v["job"])
                                  for k, v in attempts.items() if k not in measured]
    for row in rows:
        for k in ("queue", "runner"):
            if row[k] is not None:
                totals[k] += row[k]
    for row in usage.values():
        for key in ("upload_bytes", "download_bytes", "cache_download_bytes", "host_starts", "tests"):
            if row.get(key) is not None:
                totals[key] += row[key]
    return dict(runs=len(available), jobs=len(jobs), unassigned=unassigned,
                missing_runner=sum(r["runner"] is None for r in rows),
                totals=dict(totals), candidates=waits)


def replay(state, read, published):
    """用已完成的 attempts/{n} 与对应 jobs 补齐主仓作业。不会请求派发或写回旧报告。"""
    from copy import deepcopy
    from monitor import execution_jobs, verify_quick_jobs

    state = deepcopy(state)
    batch = state["batch"]
    source = batch["candidate"]["source"]
    repo, control, quick = source["repository"], batch["dispatch"], batch["quick"]

    def read_attempt(repository, rid, attempt, sha):
        run, listing = read(repository, rid, attempt)
        if (run["repository"]["full_name"], run["id"], run["run_attempt"], run["head_sha"]) != (
                repository, rid, attempt, sha):
            raise ValueError("尝试来源不符")
        jobs = listing["jobs"]
        if (len({j["id"] for j in jobs}) != len(jobs) or len(jobs) != listing["total_count"]
                or any((j["run_id"], j["run_attempt"]) != (rid, attempt) for j in jobs)):
            raise ValueError("作业清单缺失、重复或来源错误")
        return dict(run, queued_at=run["created_at"]), jobs

    main, controls = read_attempt(repo, control["run_id"], control["attempt"], control["sha"])
    fast, checks = read_attempt(repo, quick["id"], quick["attempt"], source["head_sha"])
    url = f"https://github.com/{repo}/actions/runs/{main['id']}/attempts/{main['run_attempt']}"
    if (main["path"] != ".github/workflows/cm-acceptance.yml" or fast["path"] != ".github/workflows/cm-pr.yml"
            or published["target_url"] != url or published["state"] != state["decision"]):
        raise ValueError("汇总结论来源不符")
    bound = any(pr["number"] == source["pr"] and pr["head"]["sha"] == source["head_sha"]
                and pr["base"]["sha"] == source["base_sha"] for pr in fast["pull_requests"])
    if not bound:
        state["decision"] = "stale"
    rows = [*state.get("flow", {}).get("productions", {}).values(),
            *state.get("flow", {}).get("previous_accepts", []), *state["results"]]
    for entry in rows:
        plan = entry.get("wire", entry["plan"])
        worker = plan["worker"]
        for attempt in entry["attempts"]:
            run, jobs = read_attempt(worker["repository"], attempt["id"], attempt["attempt"], worker["sha"])
            if jobs:
                attempt["seconds"] = job_times(run, execution_jobs(plan, run, jobs))
            else:
                attempt.pop("seconds", None)
    if not verify_quick_jobs(lambda _: dict(jobs=checks), fast, state) and state["decision"] == "success":
        state["decision"] = "missing-quick"
    state.update(trigger_at=fast["created_at"], concluded_at=published["created_at"], clock="github")
    for job in controls:
        seconds = job_times(main, [job])
        state["controller_jobs"].append(dict(plan=dict(worker=dict(repository=repo, sha=control["sha"]),
                                                      role="controller"),
                                             attempts=[dict(id=main["id"], attempt=main["run_attempt"], seconds=seconds)]))
        if job["name"] == "accept":
            state["controller_interval"] = seconds["jobs"][0]
    return summarize([state])


def consumption(report, artifacts, downloads):
    """ZIP 传输量与解包后的文件长度分别报告。"""
    return dict(
        upload_bytes=sum(a["size_in_bytes"] for a in artifacts),
        download_bytes=sum(downloads.values()),
        host_starts=report["compile_counts"].get("host", 0),
        tests=sum(r.get("starts", 0) for r in report.get("rust_tests", []))
        + sum(r.get("starts", 0) for r in report.get("suites", {}).values()),
    )
