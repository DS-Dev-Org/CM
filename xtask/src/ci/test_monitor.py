"""用可控的 GitHub 响应核对替换、清理、失败预算和准入条件。"""
from copy import deepcopy
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from monitor import CONTROL, CM, collect, describe, execution_jobs, final_summary, supervise, sweep, verify_quick_jobs
from proof import artifact, check_upload, decode
from review import decision, digest, infrastructure, matches, retry_allowed, validate_report

actor = 77
repo = CM + "-build-linux-x64"
worker = dict(repository=repo, sha="a"*40, branch="ci-test", path=".github/workflows/build.yml")
source = dict(repository=CM, pr=13, sha="b"*40, head_sha="c"*40, base_sha="e"*40, base_ref="stacked")
control = dict(sha="d"*40, run_id=103, attempt=1)
plan = dict(schema=2, source=source, dispatch=control, worker=worker, pipeline="standard",
            platform="linux-x64", environment=dict(runner="ubuntu-26.04"), purpose="pr", reuse="auto", stages=["setup","compile","test","smoke","report"],
            suites=["cli"])
candidate = dict(source=source, authorized=True)
route = dict(targets=[dict(platform=plan["platform"], suites=plan["suites"], blocked_by=None)],
             reasons=["linux-x64"])
quick = dict(id=5, run_attempt=1, status="completed", conclusion="success")
batch = dict(candidate=candidate, dispatch=control, plans=[plan], quick=dict(id=5,attempt=1), route=route)


def run(rid, parent, number=13, **changes):
    row = dict(id=rid, actor=dict(id=actor), path=worker["path"], event="workflow_dispatch",
               head_branch="ci-test", head_sha=worker["sha"], status="in_progress",
               run_attempt=1, repository=dict(full_name=repo), head_repository=dict(full_name=repo),
               display_title=f"CM test linux-x64 {parent}-1 {source['sha']} PR{number}")
    return {**row, **changes}


def reject(call):
    try:
        call()
    except ValueError:
        return
    raise AssertionError("错误接受证据")


def simulate():
    calls = []
    pending = {2:run(2,102),3:run(3,103),4:run(4,101,9),5:run(5,101,head_branch="main"),
               6:run(6,101,actor=dict(id=9)),7:run(7,99),8:run(8,99,display_title="manual")}

    def api(path, body=None):
        if "workflows/build.yml/runs?" in path:
            return dict(workflow_runs=list(pending.values()))
        if path.startswith(f"repos/{CM}/actions/runs/"):
            rid = int(path.split("/")[-1])
            return dict(id=rid, path=CONTROL if rid != 99 else "manual.yml",
                        repository=dict(full_name=CM),head_branch="main")
        if path.endswith("/cancel"):
            rid = int(path.split("/")[-2])
            calls.append(rid)
            pending[rid]["status"] = "completed"
            return {}
        return pending[int(path.split("/")[-1])]

    sweep(api,[repo],actor,13,103,1,older=True)
    assert calls == [2]
    pending[1] = run(1,101)
    sweep(api,[repo],actor,13,101,1)
    assert calls == [2,1]
    assert pending[3]["status"] == "in_progress"
    sweep(api,[repo],actor,13,103,1)
    assert calls == [2,1,3]
    assert all(pending[k]["status"] == "in_progress" for k in (4,5,6,7,8))


def failed_quick():
    calls, saved = [], []
    polls = [dict(quick, status="in_progress", conclusion=None), dict(quick, conclusion="failure")]

    def api(path, body=None):
        if path.endswith("/runs/5"):
            return polls.pop(0)
        if path.endswith("ci-test"):
            return {"object":{"sha":worker["sha"]}}
        if "workflows/build.yml/runs?" in path:
            return dict(workflow_runs=[])
        if path.endswith("/dispatches"):
            calls.append("dispatch")
            assert json.loads(body["inputs"]["plan"]) == plan and body["ref"] == "ci-test"
            return dict(workflow_run_id=15)
        if path.endswith("/runs/15/cancel"):
            calls.append("cancel")
            return {}
        assert path.endswith("/runs/15")
        return run(15,103)

    result = supervise(batch,actor,[repo],lambda:candidate,api,lambda state:saved.append(deepcopy(state)),lambda _:None)
    assert result["decision"] == "failure" and calls == ["dispatch","cancel"]
    assert saved[1]["results"][0]["attempts"][0]["id"] == 15
    calls.clear()
    polls.extend([dict(quick, status="in_progress", conclusion=None), dict(quick, conclusion="failure")])
    state = supervise(batch,actor,[repo],lambda:candidate,api,lambda _:None,interval=0)
    assert state["decision"] == "renew" and calls == ["dispatch"]
    reject(lambda:supervise(dict(batch,dispatch=dict(control,attempt=2)),
                            actor,[repo],lambda:candidate,api,lambda _:None,previous=state))
    resumed = supervise(batch,actor,[repo],lambda:candidate,api,lambda _:None,previous=state)
    assert resumed["decision"] == "failure" and calls == ["dispatch","cancel"]
    docs = dict(batch,plans=[],route=dict(targets=[],reasons=["workspace"]))
    unapproved = dict(batch, plans=[], candidate=dict(candidate, authorized=False))
    jobs = [{"name": name, "conclusion": "success"} for name in ("quick / quick", "quick / abi-layout-windows")]

    def no_dispatch(path, body=None):
        assert body is None
        if path.endswith("/jobs"):
            return dict(jobs=jobs)
        return api(path, body)

    calls.clear()
    for request, expected in ((docs, "success"), (unapproved, "pending")):
        polls.extend([dict(quick, status="in_progress", conclusion=None), quick, quick])
        state = supervise(request, actor, [repo], lambda: request["candidate"], no_dispatch,
                          lambda _: None, lambda _: None)
        assert state["decision"] == expected and not calls and not state["results"]
        polls.clear()
    assert decision(docs,candidate,quick,[]) == "success"
    assert verify_quick_jobs(lambda path:dict(jobs=jobs),quick)
    assert not verify_quick_jobs(lambda path:dict(jobs=jobs[:1]),quick)
    assert decision(docs,candidate,dict(quick,conclusion="failure"),[]) == "failure"


def windows_arm64_queue():
    # 50632926406 的派发身份和最终标题。临时标题、等待区间与错配均为受控输入。
    rid = 50632926406
    sha = "b12eb2029d65d5519ee8de7ff3c461153f2fda8f"
    key = "f1a68e2550d7b31e08ffa5ab559bb57905a21f546c0fa14b25740cb982c9ddf1"
    name = CM + "-build-windows-arm64"
    target = dict(worker,repository=name,sha="951d72b96d0bca4e24dbdd2a96109db536adb8aa")
    actual = dict(plan,schema=3,platform="windows-arm64",worker=target,
                  dispatch=dict(control,run_id=50630815104),source=dict(source,pr=56,sha=sha),
                  role="accept",request=key,generation=1)
    pending = run(rid,50630815104,actor=dict(id=367684286),status="queued",head_sha=target["sha"],
                  repository=dict(full_name=name),head_repository=dict(full_name=name),
                  display_title="CM test windows-arm64 standard")
    entry = dict(plan=actual,attempts=[dict(id=rid,attempt=1)])
    def poll(row, record, now):
        def read(path):
            assert path == f"repos/{name}/actions/runs/{rid}"
            return row
        with patch("monitor.time.time",return_value=now):
            collect(read,record,367684286)
        assert len(record["attempts"]) == 1 and "verified" not in record
    for now in (0,30,82,210,261):
        poll(pending, entry, now)
    poll(pending, deepcopy(entry), 2699)
    reject(lambda:poll(pending,deepcopy(entry),2700))
    title = f"CM test windows-arm64 50630815104-1 {sha} PR56 accept {key} 1"
    for bad in (dict(run_attempt=2),dict(id=rid+1),dict(status="completed"),dict(actor=dict(id=1)),
                dict(display_title=title.replace("PR56","PR55")),dict(display_title=title[:-1]+"2")):
        reject(lambda:poll(dict(pending,**bad),deepcopy(entry),262))
    running = dict(pending,status="in_progress")
    poll(running,entry,263)
    poll(running,entry,301)
    reject(lambda:poll(running,deepcopy(entry),330))
    poll(dict(running,display_title=title),entry,330)
    assert entry["attempts"][0]["title_confirmed"]
    reject(lambda:poll(pending,entry,331))


def retry():
    from review import resource_failure
    for text, expected in [
        ("signal: 9 (SIGKILL)\nProcess completed with exit code 137.", "sigkill"),
        ("Process completed with exit code 137.", "exit-137"),
        ("No space left on device (os error 28)", "disk-full"),
        ("There is not enough space on the disk", "disk-full"),
        ("Out of memory", "memory-error"),
    ]:
        assert resource_failure(text) == expected
        assert infrastructure("failure",text + " runner lost communication") is None
    assert resource_failure("test timeout") is None
    for error, result in (("Runner has lost communication", "runner"),
                          ("Temporary failure in name resolution","network"),
                          ("GitHub service unavailable","github"), ("assertion failed",None),
                          ("could not compile",None),("unknown",None),
                          ("out of memory; runner lost communication",None),("SIGKILL",None)):
        category = infrastructure("failure",error)
        assert category == result and not infrastructure("cancelled",error)
        item = dict(infrastructure=category)
        assert retry_allowed([item]) == bool(result)
        assert not retry_allowed([item,item])
    stamp = "2026-12-13T06:00:00Z"

    def api(path,body=None):
        if path.endswith("/jobs"):
            rid = int(path.split("/")[-4])
            return dict(jobs=[dict(run_id=rid,run_attempt=1,id=66,name="verify",conclusion="failure",
                                   html_url="job",started_at=stamp,completed_at=stamp,steps=[])])
        if path.endswith("/annotations"):
            return [dict(annotation_level="failure",message="runner has lost communication")]
        if path.endswith("/ci-test"):
            return {"object":{"sha":worker["sha"]}}
        if path.endswith("/dispatches"):
            assert json.loads(body["inputs"]["plan"])["reuse"] == "auto"
            return dict(workflow_run_id=72)
        return run(int(path.split("/")[-1]),103,status="completed",conclusion="failure",created_at=stamp)

    entry = dict(plan=plan,attempts=[dict(id=71,attempt=1,url="first")])
    collect(lambda path:run(71,103,display_title="CM test"),entry,actor)
    assert "verified" not in entry and len(entry["attempts"]) == 1
    wrong = deepcopy(entry)
    reject(lambda:collect(lambda path:run(71,103,head_sha="0"*40),wrong,actor))
    reject(lambda:collect(lambda path:run(71,103,display_title="CM test",status="completed"),wrong,actor))
    collect(api,entry,actor)
    collect(api,entry,actor)
    assert [x["id"] for x in entry["attempts"]] == [71,72]
    assert not entry["verified"] and entry["attempts"][0]["url"] == "first"

    def not_assigned(path, body=None):
        if path.endswith("/annotations"):
            return [dict(annotation_level="failure", message="The job was not acquired by Runner")]
        data = api(path,body)
        if path.endswith("/jobs"):
            data["jobs"][0].update(runner_id=0,conclusion="cancelled")
        return data

    item = dict(plan=dict(plan,role="accept"),attempts=[dict(id=71,attempt=1,url="first")])
    collect(not_assigned,item,actor,dict(selected={"host":True}))
    assert not item["verified"] and len(item["attempts"]) == 1
    assert item["attempts"][0]["seconds"]["job"] is None
    assert item["attempts"][0]["resource_failure"] == "no-runner"

    def assigned(path, body=None):
        if path.endswith("/annotations"):
            return []
        return api(path, body)

    failed = dict(plan=dict(plan, role="accept", request="f"*64), attempts=[dict(id=71,attempt=1)])
    missing = deepcopy(failed)
    with patch("monitor.failed_environment", side_effect=ValueError("no receipt")):
        collect(assigned, missing, actor, dict(selected={"host": True}))
    assert not missing["verified"] and missing["error"] == "失败报告或来源核验失败"
    assert len(missing["attempts"]) == 1 and not missing.get("environment_conflict")
    row = dict(inputs=dict(binaries={"pkg::abi":"c"*64}), failures=[["pkg::abi","case","failed"]])
    report = dict(run_id=71, attempt=1, source=source, dispatch=control, worker=worker,
                  request="f"*64, rust_tests=[row])
    with patch("proof.compatibility.trusted", return_value=({},dict(enabled=True))), \
         patch("proof.checked", return_value=(failed["plan"],report,dict(id=81,digest="sha256:"+"e"*64),[])):
        collect(assigned, failed, actor, dict(selected={"host":True}))
    attempt, = failed["attempts"]
    assert not failed["verified"] and attempt["artifact_id"] == 81 and not failed["environment_conflict"]
    assert attempt["failed_cases"] == [dict(target="pkg::abi",case="case",status="failed",sha256="c"*64)]


def native_jobs():
    result = run(80, 103, status="completed", conclusion="success")
    build = dict(name="verify", run_id=80, run_attempt=1, conclusion="success")
    native = dict(build, name="native-smoke", labels=["ubuntu-26.04"])
    assert execution_jobs(plan, result, [native, build]) == [build, native]
    for rows in ([build], [build, native, native], [build, dict(native, run_id=81)],
                 [build, dict(native, run_attempt=2)], [build, dict(native, conclusion="skipped")],
                 [build, dict(native, labels=["ubuntu-26.04-arm"])]):
        reject(lambda: execution_jobs(plan, result, rows))
    warm = dict(plan, stages=["setup", "compile", "report"])
    assert execution_jobs(warm, result, [build, dict(native, conclusion="skipped")]) == [build]
    reject(lambda: execution_jobs(warm, result, [build, native]))
    windows = dict(plan, platform="windows-x64")
    assert execution_jobs(windows, result, [build]) == [build]
    reject(lambda: execution_jobs(windows, result, [build, native]))

    # API 返回顺序和最后一个冒烟作业都不能改变 Rust 计量的作业归属。
    def api(path):
        if path.endswith("/jobs"):
            return dict(jobs=[dict(native, id=82, html_url="smoke", steps=[]),
                              dict(build, id=81, html_url="build", steps=[])])
        if path.endswith("/ci-test"):
            return dict(object=dict(sha=worker["sha"]))
        return result

    report = dict(platform=plan["platform"], pipeline="sccache", run_id=80, attempt=1, sha=source["sha"],
                  measurements=dict(test=dict(started_ms=0, seconds=1)), job=1, artifact=2)
    entry = dict(plan=plan, attempts=[dict(id=80, attempt=1)])
    with patch("monitor.verify_results", return_value=dict(report=report, artifact_id=83, usage={})):
        collect(api, entry, actor)
    assert entry["verified"] and entry["attempts"][0]["job"] == "smoke"
    assert (entry["performance"]["job"], entry["performance"]["artifact"]) == (81, 83)

    # 成功的构建仍可能读不到冷测证据，不能中断其余目标或自动重派。
    result = run(80, 103, "", status="completed", conclusion="success")
    cold = dict(plan, purpose="compare", reuse="cold", source=dict(source, pr=None))
    entry = dict(plan=cold, attempts=[dict(id=80, attempt=1)])
    def unavailable(path, *, binary=False):
        if path.endswith("/logs"):
            assert binary
            raise subprocess.CalledProcessError(1, ["gh", "api", path], stderr=b"private")
        return api(path)
    def verify(read, *args):
        read(f"repos/{repo}/actions/jobs/81/logs", binary=True)
    with patch("monitor.verify_results", side_effect=verify):
        collect(unavailable, entry, actor)
    attempt, = entry["attempts"]
    assert attempt["log_unavailable"] and not entry["verified"]
    assert entry["error"] == "独立对照缺少作业日志"


def evidence():
    record = dict(case="cli", binaries=dict(host="5"*64))
    report = dict(run_id=40,attempt=1,sha=source["sha"],trigger="pr",source=source,worker=worker,dispatch=control,
                  reuse="auto",platform=plan["platform"],cache_write=False,cache_policy=dict(write=False),
                  pipeline="sccache",manifest_sha256="1"*64,tests="passed",required_stages_passed=True,
                  programs=dict(host=dict(sha256="5"*64,fingerprint="3"*64,action="compiled")),
                  suites=dict(cli=dict(action="executed",fingerprint=digest(record),inputs=record,status="passed")),
                  compile_counts=dict(host=1),steps={s:dict(status="passed",seconds=1.5) for s in plan["stages"]})
    report["native_smoke"] = dict(runner="ubuntu-26.04", artifact_id=55)
    current = run(40,103)
    reject(lambda: validate_report(plan, current, dict(report, native_smoke={})))
    manual = dict(plan,purpose="manual",source=dict(source,pr=None))
    dispatched = dict(current,display_title=current["display_title"][:-2])
    assert matches(manual,dispatched,actor)
    assert not matches(plan,dispatched,actor) and not matches(manual,current,actor)
    assert not matches(manual,dispatched,actor+1)
    validate_report(plan,current,report)
    reject(lambda:validate_report(plan,current,dict(report,compile_counts={"host":True})))
    misleading = dict(report, programs=dict(host=dict(report["programs"]["host"], source=dict(run=9))))
    reject(lambda:validate_report(plan,current,misleading))
    summary(report)
    for key, value in (("attempt",2),("worker",{}),("suites",{}),("tests","failed"),("compile_counts",{})):
        reject(lambda:validate_report(plan,current,{**report,key:value}))
    other = dict(plan, pipeline="mbx",purpose="mbx-upgrade",reuse="rebuild")
    reject(lambda:validate_report(other,current,dict(report, trigger="mbx-upgrade",pipeline="mbx",
                                                    reuse="rebuild",tests="failed")))
    good = dict(plan=plan,verified=True)
    assert decision(batch,candidate,quick,[good]) == "success"
    assert decision(batch,candidate,quick,[]) == "failure"
    assert decision(batch,candidate,quick,[dict(good, verified=False)]) == "failure"
    blocked = dict(platform="macos-arm64",suites=["cli"],blocked_by="m1-13-add-macos-support")
    partial = dict(batch, route=dict(route,targets=[*route["targets"],blocked]))
    assert decision(partial,candidate,quick,[good]) == "pending"
    assert decision(partial,candidate,quick,[dict(good, verified=False)]) == "failure"
    assert decision(batch,candidate,dict(quick,run_attempt=2),[good]) == "stale"
    denied = dict(candidate, authorized=False)
    assert decision(dict(batch,candidate=denied),denied,quick,[good]) == "pending"
    assert decision(batch,dict(candidate,source=dict(source,sha="e"*40)),quick,[good]) == "stale"
    assert decision(batch,candidate,quick,[dict(good,plan=dict(plan,dispatch={}))]) == "stale"
    assert decision(batch,candidate,quick,[good,dict(plan=other,verified=False)]) == "failure"
    assert decision(batch,candidate,quick,[good,dict(plan=dict(other,purpose="compare"),verified=False)]) == "success"

    raw = io.BytesIO()
    with zipfile.ZipFile(raw,"w") as archive:
        archive.writestr("cache-report.json", json.dumps(report))
    data = raw.getvalue()
    item = dict(id=7,name="cm-test-report-40-1",size_in_bytes=len(data),expired=False,
                digest="sha256:"+hashlib.sha256(data).hexdigest(),created_at="2026-12-12T00:00:00Z",
                expires_at="2026-12-19T00:00:00Z",workflow_run=dict(id=40,head_sha=worker["sha"],head_branch="ci-test"))
    now = datetime(2026,12,13,tzinfo=timezone.utc)
    assert artifact([item],current,"test-report",now) == item
    assert decode(data,item,"cache-report.json") == report
    unit = dict(item,name="cm-units-40-1",id=9)
    upload = dict(id=9,name=unit["name"],status="success",reusable=True,
                  sha256=unit["digest"].split(":")[1],retention_days=7)
    check_upload(dict(artifact=upload),[unit],current,now)
    reject(lambda:check_upload(dict(artifact=upload),[dict(unit,id=10)],current,now))
    reject(lambda:check_upload(dict(artifact=dict(upload,status="failure")),[unit],current,now))
    check_upload(dict(artifact=dict(upload,status="failure",reusable=False)),[],current,now)
    reject(lambda:decode(data+b"x",item,"cache-report.json"))
    reject(lambda:artifact([item,item],current,"test-report",now))
    reject(lambda:artifact([dict(item,expired=True)],current,"test-report",now))


def summary(report):
    attempt = dict(id=40, attempt=1, url="worker", conclusion="success")
    item = dict(plan=plan, attempts=[attempt], verified=True, report=report,
                digest="sha256:"+"4"*64, artifact_id=7)
    state = dict(batch=batch, results=[item], quick_result="success")
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "summary.md"

        def render(result):
            path.write_text("", encoding="utf-8")
            with patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(path)):
                final_summary(state, result)
            return path.read_text(encoding="utf-8")

        text = render("success")
        assert source["base_sha"] in text and control["sha"] in text
        assert "工作区测试通过" in text and "cli executed" in text and "没有匹配" in text
        assert "40/1" in text and item["digest"] in text
        original = dict(repository=repo, run=39, attempt=1, id=413, digest="sha256:"+"9"*64,
                        source=dict(sha="a"*40))
        inherited = dict(plan=plan, verified=True, attempts=[], inherited=True,
                         programs={"host":dict(origin=original,sha256="7"*64)},
                         choice=dict(hits={"cli":dict(origin=dict(original,run=38,id=305),
                                                       fingerprint="6"*64)}))
        state["results"] = [inherited]
        state["flow"] = {"fallback":[dict(platform=plan["platform"], reason="ImageVersion", ids=[77])]}
        text = render("success")
        assert "未派发构建库" in text and "工作区测试通过" not in text
        assert "原始生产 39/1" in text and "工件 413" in text and "7"*64 in text
        assert "原始运行 38/1" in text and "工件 305" in text and "6"*64 in text
        assert "ImageVersion" in text and original["source"]["sha"] in text and source["sha"] in text
        for lane in ("standard", "mbx"):
            manual = dict(plan, purpose="manual", pipeline=lane)
            output = io.StringIO()
            describe(dict(inherited, plan=manual), output)
            text = output.getvalue()
            assert "未派发构建库" in text and "原始运行 38/1" in text and "原始生产 39/1" in text
            assert "工作区测试通过" not in text and "Host 编译" not in text
        output = io.StringIO()
        describe(dict(item, wire=dict(plan, stages=["smoke"])), output)
        assert "cli executed" in output.getvalue() and "工作区测试通过" not in output.getvalue()
        try:
            describe(dict(plan=plan, verified=True, attempts=[attempt]), io.StringIO())
        except KeyError as exc:
            assert exc.args == ("report",)
        else:
            raise AssertionError("实跑缺少报告不能作为全命中")
        state["results"] = [item]
        item["plan"] = dict(plan, purpose="mbx-upgrade", pipeline="mbx")
        item.update(verified=False, error="实际测试失败")
        text = render("failure")
        assert "mbx-upgrade · 实际测试失败" in text and "工作区测试通过" not in text
        item["error"] = "候选文本不应进入汇总"
        assert item["error"] not in render("failure")
        state.update(results=[], batch=dict(batch, candidate=dict(candidate, authorized=False)))
        assert "等待维护者批准" in render("pending")


def shared_cost():
    from cost import summarize
    def sample(sha, shared, elapsed, count):
        data = dict(id=81, attempt=1, seconds=dict(queue=3, job=14, total=17),
                    usage=dict(host_starts=1, upload_bytes=130, download_bytes=80, tests=0))
        return dict(batch=dict(candidate=dict(source=dict(sha=sha))), shared_wait=shared, elapsed=elapsed,
                    results=[dict(plan=plan, attempts=[data])] * count)

    a, b, c = sample("a", 15, 19, 1), sample("b", 11, 13, 1), sample("c", 0, 4, 0)
    result = summarize([a, b, c])
    assert result["runs"] == 1
    assert result["totals"] == dict(queue=3,runner=14,upload_bytes=130,download_bytes=80,host_starts=1,tests=0)
    assert [v["elapsed"] for v in result["candidates"].values()] == [19, 13, 4]
    assert [v["shared"] for v in result["candidates"].values()] == [15,11,0]
    assert result["candidates"]["c"]["worker_runs"] == 0
    b["results"][0]["attempts"][0]["usage"]["host_starts"] = 3
    reject(lambda: summarize([a, b]))


shared_cost()
simulate()
failed_quick()
windows_arm64_queue()
retry()
native_jobs()
evidence()
