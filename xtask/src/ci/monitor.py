"""默认分支的调度循环。只接收 xtask 预检的计划，候选报告始终按数据处理。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from proof import verify_results, failed_environment
import flow
import queries
from coordination import PROBES
from cost import summarize
from timeline import job_times
import performance
import retention
import measurements
from contract import contract
from review import awaiting_title, binding, cancel_target, decision, infrastructure, matches, require, resource_failure, retry_allowed

CM = "DS-Dev-Org/CM"
CONTROL = ".github/workflows/cm-acceptance.yml"
LEDGER = Path("target/ci-test-runs.json")


def api(path, body=None, *, binary=False, status=False):
    command = ["gh", "api", path]
    if binary and body is None and path.endswith("/logs"):
        # 编译日志可能带 ANSI 序列，只在捕获的字节流中解析，不能回显到终端。
        command.append("--allow-escape-sequences")
    if body is not None:
        command += ["--method", "POST", "--input", "-"]
    env = os.environ.copy()
    token = env.pop("CM_STATUS_TOKEN", None)
    if status:
        env["GH_TOKEN"] = token
    def send():
        return subprocess.run(command, env=env, capture_output=True, check=True, timeout=60,
                              input=json.dumps(body).encode() if body is not None else None)
    result = send() if body is not None else queries.read(path, send)
    return result.stdout if binary else json.loads(result.stdout or b"{}")


def cancel(api, repo, rid, actor, number, control, attempt, older=False):
    path = f"repos/{repo}/actions/runs/{rid}"
    run = api(path)
    if run["id"] != rid or not cancel_target(run, repo, actor, number, control, attempt, older):
        return
    try:
        api(path + "/cancel", {})
    except subprocess.CalledProcessError:
        if api(path)["status"] != "completed":
            raise
    print(f"cancelled {repo} {rid}", flush=True)


def sweep(api, repositories, actor, number, control, attempt, *, older=False):
    # 响应可能在上一次调度取消后才到达。用实际运行身份找回，不能按分支批量取消。
    for repo in repositories:
        page = 1
        ids = []
        while True:
            path = f"repos/{repo}/actions/workflows/build.yml/runs?branch=ci-test&event=workflow_dispatch"
            rows = api(path + f"&per_page=100&page={page}")["workflow_runs"]
            for row in rows:
                if not cancel_target(row, repo, actor, number, control, attempt, older):
                    continue
                _, parent, _, _ = binding(row, repo, actor)
                if older and parent == control and binding(row, repo, actor)[2] == attempt:
                    continue
                owner = api(f"repos/{CM}/actions/runs/{parent}")
                if (owner["id"] == parent and owner["repository"]["full_name"] == CM
                        and owner["path"] == CONTROL and owner["head_branch"] == "main"):
                    ids.append(row["id"])
            if len(rows) < 100:
                break
            page += 1
        for rid in ids:
            cancel(api, repo, rid, actor, number, control, attempt, older)


def enqueue(api, plan):
    worker = plan["worker"]
    repo = worker["repository"]
    branch = worker["branch"]
    if branch == "main":
        require(plan["schema"] == 3 and plan["purpose"] == "push" and plan["pipeline"] in ("standard", "mbx")
                and plan["source"]["pr"] is None and plan["source"]["sha"] == plan["dispatch"]["sha"]
                and plan["line"] == "main" and plan["reuse"] == "auto", "禁止使用正式入口")
    else:
        require(branch == "ci-test" and plan["purpose"] != "push", "未知派发范围")
    if plan.get("schema") == 3:
        if plan["stages"] == ["package","report"]:
            import delivery
            delivery.check(plan,delivery.policy(plan),contract)
        else:
            contract(plan)
    head = api(f"repos/{repo}/git/ref/heads/{branch}")
    require(head["object"]["sha"] == worker["sha"], "派发前入口变化")
    body = {"ref": branch, "return_run_details": True,
            "inputs": {"plan": json.dumps(plan, separators=(",", ":"))}}
    rid = api(f"repos/{repo}/actions/workflows/build.yml/dispatches", body)["workflow_run_id"]
    require(type(rid) is int and rid > 0, "运行编号")
    return dict(id=rid, url=f"https://github.com/{repo}/actions/runs/{rid}", attempt=1)


def execution_jobs(plan, run, jobs):
    """按作业名和本次运行核对。没有冒烟的计划不能执行第二个作业。"""
    if plan.get("purpose") == "push" and plan.get("schema") == 3:
        require(all(j["conclusion"] == "skipped" for j in jobs
                    if j["name"] in ("build","native-smoke","delivery")), "正式任务越过选中阶段")
        jobs = [dict(j, name="native-smoke" if j["name"]=="verify-native" else j["name"])
                for j in jobs if j["name"] not in ("build","native-smoke","delivery")]
    by_name = {job["name"]: job for job in jobs}
    linux = plan["platform"].startswith("linux-")
    native = linux and "smoke" in plan["stages"]
    allowed = {"verify", "native-smoke"} if linux else {"verify"}
    require(len(by_name) == len(jobs) and "verify" in by_name and by_name.keys() <= allowed
            and all(j["run_id"] == run["id"] and j["run_attempt"] == run["run_attempt"]
                    for j in jobs), "作业与运行不符")
    build = by_name["verify"]
    second = by_name.get("native-smoke")
    if not native:
        require(not second or second["conclusion"] == "skipped" or
                (run.get("conclusion") == "cancelled" and second["conclusion"] == "cancelled"
                 and not any(s["conclusion"] == "success" for s in second["steps"])), "计划未包含原生冒烟")
        return [build]
    if build["conclusion"] != "success":
        require(not second or second["conclusion"] in ("skipped", "cancelled"), "编译未通过却执行冒烟")
        return [build]
    require(second and second["conclusion"] != "skipped"
            and plan["environment"]["runner"] in second["labels"], "缺少同架构原生冒烟")
    return [build, second]


def observe(api, path, run, attempt, platform, now):
    # 单次查询中断不能撤销生产资格。沉默超限时查步骤，只有终态及失败注释可触发接管。
    period, threshold = PROBES[platform]
    require(run["run_attempt"] == attempt["attempt"], "不得接管未登记的尝试")
    stamp = [run["status"], run.get("updated_at")]
    probe = attempt.setdefault("observation",dict(progress=now,inspections=0))
    if probe.get("stamp") != stamp:
        probe.update(stamp=stamp,progress=now)
    probe.update(checked=now,next=now+period)
    if now-probe["progress"] < threshold:
        return
    listing = api(path+f"/attempts/{attempt['attempt']}/jobs")
    steps=[]
    for job in listing["jobs"]:
        require(job["run_id"] == run["id"] and job["run_attempt"] == run["run_attempt"],"进度查询身份不同")
        steps.append([job["id"], job["status"], [s["number"] for s in job["steps"] if s["status"]=="completed"]])
    if steps != probe.get("steps"):
        probe.update(steps=steps,progress=now)
    probe["inspections"] += 1


def collect(api, entry, actor, batch=None):
    plan = entry["plan"]
    attempt = entry["attempts"][-1]
    rid = attempt["id"]
    repo = plan["worker"]["repository"]
    path = f"repos/{repo}/actions/runs/{rid}"
    producing = plan.get("role") == "produce"
    if producing and time.time() < attempt.get("observation",{}).get("next",0):
        return
    run = api(path)
    require(run["id"] == rid, "派发返回的运行编号不同")
    require(run["run_attempt"] == attempt["attempt"], "构建库尝试号已变化")
    if not matches(plan, run, actor):
        # 首次响应未能证明身份时只能继续读同一编号，不重新派发或提前取消。
        fields = (("workflow", run.get("path") != plan["worker"]["path"]),
                  ("event", run.get("event") != "workflow_dispatch"),
                  ("branch", run.get("head_branch") != plan["worker"]["branch"]),
                  ("commit", run.get("head_sha") != plan["worker"]["sha"]),
                  ("actor", run.get("actor", {}).get("id") != actor),
                  ("repository", run.get("repository", {}).get("full_name") != repo),
                  ("head_repository", run.get("head_repository", {}).get("full_name") != repo),
                  ("batch", binding(run, repo, actor) != (plan["source"]["pr"],plan["dispatch"]["run_id"],
                                                         plan["dispatch"]["attempt"],plan["source"]["sha"])))
        invalid = [key for key, changed in fields if changed]
        attempts = attempt.setdefault("identity_checks", [])
        attempts.append(invalid)
        if invalid == ["batch"] and awaiting_title(plan, attempt, run, time.time()):
            return
        raise ValueError("构建库运行身份不匹配 " + ", ".join(invalid))
    attempt["title_confirmed"] = True
    if run["status"] != "completed":
        if producing:
            observe(api,path,run,attempt,plan["platform"],time.time())
        return
    jobs = api(path + f"/attempts/{run['run_attempt']}/jobs")["jobs"]
    if not jobs and run["conclusion"] != "success":
        attempt.update(attempt=run["run_attempt"], conclusion=run["conclusion"])
        entry["verified"] = False
        return
    executed = execution_jobs(plan, run, jobs)
    job = executed[-1]
    times = job_times(run, executed)
    if len(executed) == 2:
        attempt["build_job"] = executed[0]["html_url"]
    attempt.update(attempt=run["run_attempt"], conclusion=run["conclusion"], job=job["html_url"],
                   seconds=times)
    if run["conclusion"] != "success" or any(j["conclusion"] != "success" for j in executed):
        # 仅使用 GitHub 标记的失败注释。没有明确证据时停止。
        try:
            annotations = api(f"repos/{repo}/check-runs/{job['id']}/annotations")
        except subprocess.CalledProcessError:
            annotations = []
        messages = [r["message"] for r in annotations if r.get("annotation_level") == "failure"]
        message = "\n".join(messages)
        resource = resource_failure(message, unassigned="unassigned" in times["jobs"][-1]["gaps"])
        if resource:
            attempt["resource_failure"] = resource
        attempt["infrastructure"] = None if resource else infrastructure(run["conclusion"], message)
        if (plan.get("role") == "accept" and run["conclusion"] == "failure"
                and "unassigned" not in times["jobs"][-1]["gaps"]
                and not attempt["infrastructure"] and batch and batch.get("selected")):
            try:
                entry["environment_conflict"] = failed_environment(api, plan, run, batch["selected"], attempt)
            except (KeyError, ValueError, TypeError, OverflowError, RecursionError, OSError,
                    zipfile.BadZipFile, subprocess.SubprocessError):
                # 本平台仍失败，不得据此补编、重试或取消其他平台。
                entry["error"] = "失败报告或来源核验失败"
        if (plan.get("schema") != 3 and plan["pipeline"] == "standard"
                and plan["purpose"] not in ("compare", "mbx-upgrade")
                and run["run_attempt"] == 1 and retry_allowed(entry["attempts"])):
            entry["attempts"].append(enqueue(api, plan))
            return
        entry["verified"] = False
        return
    try:
        # 容器来源与缓存传输共用一次日志读取。正文仅在本次核验内存活。
        logs = {}
        def read(path, *args, **kwargs):
            if path.endswith("/logs") and kwargs.get("binary"):
                if path not in logs:
                    try:
                        logs[path] = api(path, *args, **kwargs)
                    except (subprocess.SubprocessError, TimeoutError) as error:
                        if plan["purpose"] != "compare":
                            raise
                        attempt["log_unavailable"] = True
                        raise ValueError("独立对照缺少作业日志") from error
                return logs[path]
            return api(path, *args, **kwargs)
        entry.update(verify_results(read, plan, run, actor, executed, batch))
        attempt["usage"] = entry.pop("usage")
        report = entry.get("report", {})
        if plan["purpose"] == "compare":
            import pair_metrics
            entry["pair_spans"] = pair_metrics.phases(executed[0]["steps"])
            entry["pair_cache"] = pair_metrics.cache_origin(read, plan, report, executed[0], actor)
            backend = "local_mbx" if plan["pipeline"] == "mbx" else "local_sccache"
            entry[backend] = pair_metrics.cold_start(read, plan, executed[0])
        if report.get("measurements"):
            require(report["platform"] == plan["platform"], "计量目标不符")
            steps = [s for j in executed for s in j["steps"]]
            entry["performance"] = performance.document(report, "worker", steps)
            # Linux 的原生冒烟另有作业，Rust 计量归属先执行的 verify。
            entry["performance"].update(job=executed[0]["id"], artifact=entry["artifact_id"])
            attempt["usage"]["cache_download_bytes"] = measurements.downloads(read, plan, executed[0], report)
            entry["performance"]["transfers"] = {
                k:attempt["usage"].get(k) for k in ("upload_bytes","download_bytes","cache_download_bytes")}
        require(api(f"repos/{repo}/git/ref/heads/{plan['worker']['branch']}")["object"]["sha"] == run["head_sha"], "测试入口变化")
        entry["verified"] = True
    except (KeyError, ValueError, TypeError) as error:
        entry.update(verified=False, error=str(error))


def persist(state):
    LEDGER.parent.mkdir(exist_ok=True)
    temp = LEDGER.with_suffix(".tmp")
    temp.write_text(json.dumps(state, indent=2), encoding="utf-8")
    temp.replace(LEDGER)


def host_reason(plan, report):
    host = report["programs"]["host"]
    if host["action"] == "restored":
        return "来源、输入和程序摘要均已核对"
    if plan["purpose"] != "pr" or plan["reuse"] != "auto":
        return "本次计划要求实编"
    if host.get("unknown"):
        return "存在无法确定的编译输入"
    reason = report.get("binary_restore", {}).get("reason")
    if isinstance(reason, str) and reason.startswith("artifact service unavailable"):
        return "工件服务暂不可用"
    return "没有匹配当前输入的合格程序"


def outcome(entry):
    if entry.get("verified"):
        return "通过"
    if not entry["attempts"] or entry["attempts"][-1].get("conclusion") != "success":
        return "未取得成功作业"
    # 只报告校验器的固定诊断，避免把原始异常或候选内容直接写入 Markdown。
    error = entry.get("error")
    if error in ("实际测试失败", "阶段未通过", "必需套件不完整", "套件失败或指纹不符", "测试入口变化"):
        return error
    return "报告或来源核验失败"


def describe(entry, output):
    for name, record in sorted(entry.get("programs", {}).items()):
        origin = record["origin"]
        number, attempt = origin["run"], origin["attempt"]
        link = f"https://github.com/{origin['repository']}/actions/runs/{number}/attempts/{attempt}"
        print(f"* {name} · [原始生产 {number}/{attempt}]({link}) · {origin['source']['sha']} · "
              f"工件 {origin['id']} {origin['digest']} · SHA-256 {record['sha256']}", file=output)
    for name, prior in entry.get("choice", {}).get("hits", {}).items():
        source = prior["origin"]
        url = f"https://github.com/{source['repository']}/actions/runs/{source['run']}/attempts/{source['attempt']}"
        print(f"* {name} 继承通过 · [原始运行 {source['run']}/{source['attempt']}]({url}) · "
              f"{source['source']['sha']} · 工件 {source['id']} {source['digest']} · "
              f"{prior['fingerprint']}", file=output)
    if not entry.get("verified"):
        return
    if entry.get("inherited"):
        print("* 已核对全部必需证据，未派发构建库", file=output)
        return

    report = entry["report"]
    host = report["programs"]["host"]
    plan = entry.get("wire", entry["plan"])
    print(f"* Host 编译 {report['compile_counts']['host']} 次 · {host_reason(plan, report)}", file=output)
    print(f"* 报告 {entry['artifact_id']} {entry['digest']}", file=output)
    if "test" in plan["stages"] and not plan.get("carry"):
        print("* 工作区测试通过", file=output)
    print(f"* Host SHA-256 {host['sha256']} · 输入 {host['fingerprint']}", file=output)
    for name, row in [("Host", host), *report.get("suites", {}).items()]:
        source = row.get("source")
        note = ""
        if source:
            run, attempt = source["run"], source["attempt"]
            link = f"https://github.com/{plan['worker']['repository']}/actions/runs/{run}/attempts/{attempt}"
            note = f" · [{run}/{attempt}]({link}) · {source['sha']} · 工件 {source['id']} {source['digest']}"
        print(f"* {name} {row['action']} {row['fingerprint']}{note}", file=output)
    for phase in plan["stages"]:
        print(f"* {phase} {float(report['steps'][phase]['seconds']):.2f} s", file=output)
    for key in ("deps", "sccache"):
        result = report.get("restore", {}).get(key, {}).get("status")
        if result in ("exact", "prefix", "miss"):
            print(f"* {key} {result}", file=output)
    if entry.get("performance"):
        performance.emit([entry["performance"]], output)


def verify_quick_jobs(api, run, state=None):
    path = f"repos/{CM}/actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs"
    jobs = api(path)["jobs"]
    required = {"quick / quick", "quick / abi-layout-windows"}
    if state is not None:
        rows = []
        for job in jobs:
            if job["name"] not in required or not {"run_id", "run_attempt", "id"} <= job.keys():
                continue
            worker = dict(repository=CM, sha=run.get("head_sha"))
            platform = "linux-x64" if job["name"] == "quick / quick" else "windows-x64"
            item = dict(id=run["id"], attempt=run["run_attempt"], seconds=job_times(run, [job]))
            rows.append(dict(plan=dict(worker=worker, platform=platform, pipeline="quick", role="quick"),
                             attempts=[item]))
        state["controller_jobs"] = rows
        if "created_at" in run and "batch" in state and run.get("conclusion") == "success":
            for row in rows:
                platform = row["plan"]["platform"]
                job_id = row["attempts"][0]["seconds"]["jobs"][0]["id"]
                try:
                    job, = [j for j in jobs if j["id"] == job_id]
                    base = f"repos/{CM}/actions/"
                    items = api(base + f"runs/{run['id']}/artifacts?per_page=100")
                    require(len(items["artifacts"]) == items["total_count"], "快检工件清单不完整")
                    item, = [a for a in items["artifacts"] if a["name"] == "rust-tests-" + platform]
                    require(type(item["id"]) is int and 0 < item["size_in_bytes"] <= 8 << 20, "快检报告大小")
                    data = api(base + f"artifacts/{item['id']}/zip",binary=True)
                    row["performance"] = performance.quick_report(data, item, run, state["batch"], job, platform)
                except (KeyError, ValueError, TypeError, OSError, zipfile.BadZipFile,
                        subprocess.SubprocessError, OverflowError, RuntimeError, RecursionError):
                    row["missing_metrics"] = "unavailable-or-incompatible"
    return required <= {j["name"] for j in jobs if j["conclusion"] == "success"}


def seconds(value):
    return "缺测" if value is None else f"{value:.1f} s"


def final_summary(state, result):
    retention.controller(state)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as output:
        print(f"## CM Acceptance · {result}", file=output)
        flow.environment_audit.emit(state.get("flow", {}), output)
        for job in state.get("controller_jobs", []):
            if job.get("performance"):
                performance.emit([job["performance"]],output)
            elif job.get("missing_metrics"):
                print(f"快检 {job['plan']['platform']} 计量缺失或版本不兼容", file=output)
        if "cost" in state:
            total = state["cost"]["totals"]
            measured = state["cost"]
            print(f"实测运行 {measured['runs']}，作业 {measured['jobs']}，未获运行器 {measured['unassigned']}，"
                  f"已测 runner 用时 {seconds(total.get('runner'))}，累计排队 {seconds(total.get('queue'))}，"
                  f"候选等待 {seconds(state.get('elapsed'))}。", file=output)
            for sample in measured["candidates"].values():
                trace = sample["timeline"]
                print(f"共享等待 {seconds(sample['shared'])}，关键路径 "
                      f"{' → '.join(trace['critical_path']) or '缺测'}，"
                      f"路径排队 {seconds(trace['queue'])}，缺测作业 {measured['missing_runner']}。", file=output)
        batch = state["batch"]
        source = batch["candidate"]["source"]
        print(f"PR #{source['pr']} · head {source['head_sha']} · base {source['base_sha']}", file=output)
        print(f"合并候选 {source['sha']} · 调度提交 {batch['dispatch']['sha']}", file=output)
        quick = batch["quick"]
        link = f"https://github.com/{CM}/actions/runs/{quick['id']}/attempts/{quick['attempt']}"
        print(f"[Quick {quick['id']}/{quick['attempt']}]({link}) · {state['quick_result']}", file=output)
        if batch["route"]["targets"] and not batch["candidate"]["authorized"]:
            print("* 等待维护者批准当前来源提交和目标分支", file=output)
        for platform,reasons in batch["route"].get("excluded",{}).items():
            print(f"* {platform} 无影响，未派发 · {', '.join(reasons)}",file=output)
        for target in batch["route"]["targets"]:
            if target["blocked_by"]:
                print(f"* {target['platform']} 等待 {target['blocked_by']}", file=output)
        for entry in state["results"]:
            plan = entry["plan"]
            worker = plan["worker"]
            print(f"### {plan['platform']} · {plan['pipeline']} · {plan['purpose']} · {outcome(entry)}", file=output)
            print(f"{worker['repository']} · ci-test · {worker['sha']}", file=output)
            for item in entry["attempts"]:
                print(f"* [{item['id']}/{item['attempt']}]({item.get('job', item['url'])}) "
                      f"{item.get('conclusion', 'pending')} · {item.get('infrastructure') or ''}", file=output)
                if item.get("resource_failure"):
                    print(f"  * 资源诊断 {item['resource_failure']}", file=output)
                if "seconds" in item:
                    if item.get("build_job"):
                        print(f"  * [manylinux 编译和工作区测试]({item['build_job']}) · "
                              f"[原生 Ubuntu 冒烟]({item['job']})", file=output)
                    times = item["seconds"]
                    print(f"  * 排队 {seconds(times['queue'])} · 作业 {seconds(times['job'])} · "
                          f"总计 {seconds(times['total'])}", file=output)
            for change in state.get("flow", {}).get("fallback", []):
                if change["platform"] == plan["platform"]:
                    print(f"* 重新准备 · {change['reason']} · 工件 {change.get('ids', [])}", file=output)
            describe(entry, output)
        for task in state.get("flow",{}).get("productions",{}).values():
            p = task["plan"]
            for item in task["attempts"]:
                print(f"* {p['platform']} 生产代次 {p['generation']} [{item['id']}]({item['url']}) · "
                      f"{item.get('conclusion','pending')} · Host 启动 {item.get('usage',{}).get('host_starts','待核对')}",file=output)


def supervise(batch, actor, repositories, current, api=api, save=persist, pause=time.sleep,
              *, previous=None, interval=45 * 60):
    deadline = time.monotonic() + interval
    number = batch["candidate"]["source"]["pr"]
    control = batch["dispatch"]
    key = (number, control["run_id"], control["attempt"])
    if previous is None:
        state = {"batch": batch, "results": []}
        pending = list(batch["plans"])
        save(state)
    else:
        initial = previous["batch"]
        require(previous.get("decision") == "renew" and initial["dispatch"] == control
                and initial["candidate"] == batch["candidate"]
                and initial.get("manifest") == batch.get("manifest")
                and all(initial["quick"][k] == batch["quick"][k] for k in ("id", "attempt"))
                and (all(r["plan"] in initial["plans"] for r in previous["results"]) if "flow" in previous
                     else [r["plan"] for r in previous["results"]] == initial["plans"]),
                "不能跨候选或批次恢复调度")
        state, batch, pending = previous, initial, []

    def stop():
        if "flow" in state:
            flow.withdraw(api,actor,control,control)
        for entry in state["results"]:
            if "verified" not in entry and entry["attempts"] and "unconfirmed" not in entry:
                repo = entry["plan"]["worker"]["repository"]
                cancel(api, repo, entry["attempts"][-1]["id"], actor, *key)

    def quick():
        run = api(f"repos/{CM}/actions/runs/{batch['quick']['id']}")
        state["quick_result"] = run["conclusion"] or run["status"]
        return run

    try:
        require(current() == batch["candidate"], "候选已变化")
        if previous is None:
            sweep(api, repositories, actor, *key, older=True)
        while True:
            candidate = current()
            run = quick()
            result = decision(batch, candidate, run, state["results"])
            if (result == "stale" or run["conclusion"] not in (None, "success")
                    or (not candidate["authorized"] and batch["route"]["targets"])):
                stop()
                break
            if pending and batch.get("manifest"):
                state["flow"]=flow.reserve(api,batch)
                pending.clear()
                save(state)
            if "flow" in state:
                work=state["flow"]
                ready=flow.advance(api,batch,work,actor,enqueue,collect)
                state["results"]=work["results"]
                save(state)
            else:
                for plan in pending:
                    item = enqueue(api, plan)
                    state["results"].append(dict(plan=plan, attempts=[item]))
                    save(state)
                pending.clear()
                for entry in state["results"]:
                    if "verified" not in entry:
                        collect(api, entry, actor, batch)
                        save(state)
                ready=all("verified" in r for r in state["results"])
            if run["status"] == "completed" and ready:
                final = quick()
                result = decision(batch, current(), final, state["results"])
                if result in ("success","pending") and not verify_quick_jobs(api, final, state):
                    state["quick_result"] = "缺少已通过的必需快速检查作业"
                    result = "failure"
                break
            if time.monotonic() >= deadline:
                result = "renew"
                break
            pause(25)
    except Exception:
        stop()
        raise
    state["decision"] = result
    state["clock"] = "controller-observation"
    state.setdefault("trigger_at", run.get("created_at"))
    state["concluded_at"] = time.time() if result != "renew" else None
    state["cost"] = summarize([state])
    state["elapsed"] = next(iter(state["cost"]["candidates"].values()))["timeline"]["elapsed"]
    save(state)
    return state


def current_experiment(batch):
    number = batch["candidate"]["source"]["pr"]
    if number is None:
        return True
    require(all(plan["pipeline"] == "mbx" and plan["purpose"] == "pr" for plan in batch["plans"]),
            "追加验收不能进入标准检查")
    actual = subprocess.check_output([os.environ["CM_COORDINATOR_XTASK"], "ci", "preflight", str(number)])
    return json.loads(actual) == batch["candidate"]


def manual(data):
    batch=data["batch"]
    actor=data["actor"]
    deadline=time.monotonic()+45*60
    if os.getenv("CM_RESUME")=="true":
        state=json.loads(LEDGER.read_text(encoding="utf-8"))
        require(state["batch"]==batch,"手动验收来源已变化")
    else:
        state=dict(batch=batch,flow=flow.reserve(api,batch))
        persist(state)
    work=state["flow"]
    try:
        while True:
            if not current_experiment(batch):
                state.update(decision="stale", results=work["results"])
                persist(state)
                raise ValueError("追加实验已过时，保留原批次")
            ready=flow.advance(api,batch,work,actor,enqueue,collect)
            state["results"]=work["results"]
            persist(state)
            if ready:
                if not current_experiment(batch):
                    state.update(decision="stale")
                    persist(state)
                    raise ValueError("实验完成时 PR 基线或批准已变更")
                break
            if time.monotonic()>=deadline:
                with open(os.environ["GITHUB_OUTPUT"],"a",encoding="utf-8") as output:
                    print("pending=true",file=output)
                return 0
            time.sleep(25)
    except Exception:
        flow.withdraw(api,actor,batch["dispatch"],batch["dispatch"])
        raise
    flow.withdraw(api,actor,batch["dispatch"],batch["dispatch"])
    failed = any(not r.get("verified") for r in state["results"])
    state.update(decision="failure" if failed else "success", concluded_at=time.time(), clock="controller-observation")
    state["cost"] = summarize([state])
    persist(state)
    retention.controller(state)
    with open(os.environ["GITHUB_STEP_SUMMARY"],"a",encoding="utf-8") as output:
        flow.environment_audit.emit(work, output)
        for entry in state["results"]:
            print(f"### {entry['plan']['platform']} · {entry['plan']['reuse']} · {outcome(entry)}",file=output)
            for row in entry["attempts"]:
                print(f"* [{row['id']}]({row['url']})",file=output)
            if entry["verified"]:
                describe(entry, output)
    return int(failed)


def main(data):
    if data.get("manual"):
        return manual(data)
    actor = data["actor"]
    repositories = data["repositories"]
    if "cancel" in data:
        sweep(api, repositories, actor, *data["cancel"])
        _,rid,attempt=data["cancel"]
        parent=api(f"repos/{CM}/actions/runs/{rid}/attempts/{attempt}")
        require(parent["id"]==rid and parent["path"]==CONTROL and parent["run_attempt"]==attempt,"清理批次身份")
        caller=dict(sha=os.environ["GITHUB_WORKFLOW_SHA"],run_id=int(os.environ["GITHUB_RUN_ID"]),
                    attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]))
        flow.withdraw(api,actor,caller,dict(sha=parent["head_sha"],run_id=rid,attempt=attempt),finish=True)
        if data["interrupted"]:
            # 派发请求可能已被服务接收，但首次清理时实际运行还没有列出。
            time.sleep(60)
            sweep(api, repositories, actor, *data["cancel"])
        return 0
    batch = data["batch"]
    source = batch["candidate"]["source"]
    control = batch["dispatch"]

    def current():
        raw = subprocess.check_output([data["xtask"], "ci", "preflight", str(source["pr"])])
        return json.loads(raw)

    def publish(result):
        if result == "stale" or current() != batch["candidate"]:
            return
        run = api(f"repos/{CM}/actions/runs/{batch['quick']['id']}")
        if run["run_attempt"] != batch["quick"]["attempt"]:
            return
        return api(f"repos/{CM}/statuses/{source['head_sha']}", dict(
            context="CM Acceptance", state=result,
            target_url=f"https://github.com/{CM}/actions/runs/{control['run_id']}/attempts/{control['attempt']}",
            description=f"PR #{source['pr']} · {source['sha'][:12]} · {result}"), status=True)

    previous = None
    if os.getenv("CM_RESUME") == "true":
        previous = json.loads(LEDGER.read_text(encoding="utf-8"))
    else:
        publish("pending")
    try:
        state = supervise(batch, actor, repositories, current, previous=previous)
    except Exception:
        publish("failure")
        raise
    result = state["decision"]
    if result == "renew":
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print("pending=true", file=output)
        return 0
    published = publish(result)
    if published and published.get("created_at"):
        state["clock"] = "github"
        state["concluded_at"] = published["created_at"]
        state["cost"] = summarize([state])
        state["elapsed"] = next(iter(state["cost"]["candidates"].values()))["timeline"]["elapsed"]
        persist(state)
    final_summary(state, result)
    return int(result == "failure")


if __name__ == "__main__":
    sys.exit(main(json.load(sys.stdin)))
