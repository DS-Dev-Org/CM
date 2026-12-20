"""直接执行每份生成的 workflow 内嵌的入口校验，不请求外部服务。"""
from copy import deepcopy
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile

gate = runpy.run_path(sys.argv[1])
verify = gate["verify"]
original = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
worker = original["worker"]
env = dict(GITHUB_ACTOR_ID="367684286", GITHUB_REPOSITORY=worker["repository"], GITHUB_REF="refs/heads/ci-test",
           GITHUB_SHA=worker["sha"], CM_WORKFLOW_SHA=worker["sha"])


def check(plan, actual=env):
    return verify(json.dumps(plan), actual, lambda _: {"model-io"})


def cold_setup(backend):
    # 在同一临时作业中调用真实入口。替身只代替工具安装与编译，留下本次目录。
    script = Path(__file__).resolve().with_name("setup.sh")
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        (work / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "fixed"\n')
        for name, command in (("rustup","exit 0"),("cargo",'mkdir -p "$CARGO_HOME" && touch "$CARGO_HOME/.test"')):
            path = work / name
            path.write_text("#!/bin/bash\n" + command + "\n")
            path.chmod(0o700)
        job = dict(GITHUB_RUN_ID="50631599152", GITHUB_RUN_ATTEMPT="1", GITHUB_JOB="verify",
                   RUNNER_OS="Linux", RUNNER_TEMP=temp, GITHUB_ENV=str(work / "env"),
                   PATH=temp + ":" + os.environ["PATH"], CM_TEST_COLD="true")
        def step(phase, expected, **override):
            command = ["bash",str(script),"x86_64-unknown-linux-gnu","cargo","xtask","ci","linux-x64",
                       "--stage",phase,"--cache",backend]
            result = subprocess.run(command,cwd=temp,env={**job,**override},capture_output=True,text=True)
            assert result.returncode == expected, (phase,result.stderr)
            return result
        stage = "setup" if backend == "mbx" else "setup,compile"
        assert "missing matching setup" in step("report",1).stderr
        assert "verified empty" in step(stage,0).stdout
        job.update(line.split("=",1) for line in (work / "env").read_text().splitlines())
        assert "not empty" in step(stage,1).stderr
        for change in (dict(GITHUB_JOB="other"),dict(GITHUB_RUN_ATTEMPT="2"),
                       dict(GITHUB_RUN_ID="50631622493"),dict(CARGO_HOME=temp),dict(CM_COLD_PREPARED="")):
            assert "missing matching setup" in step("report",1,**change).stderr
        assert "verified empty" not in step("report",0).stdout
        assert (Path(job["CARGO_HOME"]) / ".test").is_file()


assert check(original) == original
if sys.platform == "linux" and original["platform"] == "linux-x64":
    cold_setup("mbx" if original["pipeline"] == "mbx" else "sccache")
with tempfile.TemporaryDirectory() as temp:
    root, cargo = Path(temp) / "cm", Path(temp) / "cargo"
    cold = gate["cold_paths"]
    for path in (root,cargo):
        path.mkdir()
        args = (dict(original,reuse="cold"),dict(CM_TEST_COLD="true"),root,cargo)
        assert cold(*args)["restore"] is False
        (path / "old").write_bytes(b"stale")
        try:
            cold(*args)
        except ValueError as error:
            assert "cold." in str(error)
        else:
            raise AssertionError("cold input was not empty")
        (path / "old").unlink()
units = {"host":"b"*64}
production = gate["split_plan"](original,"produce","a"*64,1,"c"*64,units)
assert check(production) == production
for change in [dict(role="shell"),dict(command="anything"),dict(generation=0),
               dict(schema=4),dict(units={"../bad":"a"*64}),dict(request="old"),
               dict(worker=dict(worker,sha="0"*40)),dict(role="accept")]:
    try:
        check(dict(production,**change))
    except ValueError:
        continue
    raise AssertionError(change)
new = deepcopy(original)
new.update(purpose="protocol", stages=["report"], suites=[], reuse="cold")
new["source"].update(pr=None, head_sha=None, base_sha=None, base_ref=None)
assert check(new) == new
for mode in ("auto", "retest", "rebuild", "clean", "cold"):
    manual = dict(new, purpose="manual", stages=original["stages"], suites=original["suites"], reuse=mode)
    assert check(manual) == manual
    for purpose in ("compare", "mbx-upgrade"):
        forced = dict(manual, purpose=purpose, suites=["cli", "extensions", "model-io"])
        for trial in [forced, dict(forced, suites=["cli"]), dict(forced, cache=dict(forced["cache"], write=True))]:
            allowed = (purpose == "compare" or trial["pipeline"] == "mbx") and (
                mode in ("rebuild", "cold") and trial == forced)
            try:
                verify(json.dumps(trial), env, lambda _: set(forced["suites"]))
            except ValueError:
                assert not allowed, trial
            else:
                assert allowed, trial
for path, value in [
    ("schema", 1), ("schema", 3), ("platform", "other"), ("pipeline", "other"),
    ("purpose", "push"), ("worker.repository", "other/CM-build"),
    ("worker.branch", "main"), ("worker.sha", "3" * 40), ("worker.path", "other.yml"),
    ("command", "unexpected"), ("source.command", "unexpected"),
    ("source.sha", "main"), ("source.repository", "another/CM"),
    ("dispatch.run_id", 0), ("dispatch.attempt", True), ("dispatch.sha", "main"),
    ("stages", ["setup", "exec", "report"]), ("suites", ["other"]),
    ("suites", ["model-io", "model-io"]), ("reuse", "none"), ("cache.write", True),
    ("cache.deps.paths", "../other"), ("cache.deps.key", "other"),
    ("cache.deps.restore_keys", "cm-"), ("cache.generation", "other"),
    ("cache.sccache", {"dir": "../outside"}), ("cache.prune", True),
    ("environment.runner", "other"), ("toolchain", "nightly"),
]:
    p = deepcopy(original)
    *keys, last = path.split(".")
    target = p
    for key in keys:
        target = target[key]
    target[last] = value
    try:
        check(p)
    except ValueError:
        continue
    raise AssertionError(path)

for key in env:
    try:
        check(original, {**env, key: "other"})
    except ValueError:
        continue
    raise AssertionError(key)

def reject(call):
    try:
        call()
    except ValueError:
        return
    raise AssertionError("accepted untrusted evidence")


def fence():
    actor={"id":int(env["GITHUB_ACTOR_ID"])}
    row=dict(id=101,actor=actor,run_attempt=1,head_sha=worker["sha"],path=worker["path"],
        display_title=f"CM test {production['platform']} 3456-2 {production['source']['sha']} PR12 produce {'a'*64} 1")
    actual=dict(env,GITHUB_RUN_ID="101",GITHUB_RUN_ATTEMPT="1")
    def verify(items,e=actual):
        gate["verify_producer"](production,e,lambda path:dict(workflow_runs=items))
    verify([row])
    reject(lambda:verify([dict(row,id=100),row]))
    reject(lambda:verify([row],dict(actual,GITHUB_RUN_ATTEMPT="2")))
    reject(lambda:verify([dict(row,head_sha="2"*40)]))
    reject(lambda:verify([]))


fence()


def exercise_metadata():
    from datetime import datetime, timezone
    import hashlib
    import tempfile
    import zipfile

    current = deepcopy(original)
    current["reuse"] = "auto"
    repo = {"full_name": worker["repository"]}
    run = dict(repository=repo, head_repository=repo, event="workflow_dispatch",
               status="completed", actor={"id":367684286}, id=77, run_attempt=2,
               head_branch="ci-test", head_sha=worker["sha"], path=worker["path"])
    item = dict(id=66, name="cm-units-77-2", digest="sha256:" + "1"*64,
                workflow_run=dict(id=77, head_branch="ci-test", head_sha=worker["sha"]),
                created_at="2026-12-01T01:00:00Z", expires_at="2026-12-08T01:00:00Z", expired=False)
    now = datetime(2026, 12, 2, tzinfo=timezone.utc)

    def eligible(source, entry):
        return gate["eligible"](current, source, entry, "units", now)

    run["html_url"] = "https://github.com/" + worker["repository"] + "/actions/runs/77"
    report = dict(source=original["source"], worker=worker, dispatch=original["dispatch"],
                  platform=original["platform"], sha=original["source"]["sha"], run_id=77, attempt=2,
                  tests="passed", steps={"report":{"status":"passed"}},
                  suites={"budget":{"status":"passed","action":"executed","fingerprint":"f"*64}})
    entry = gate["report_entry"](original, run, item, report)
    assert entry["suites"]["budget"]["status"] == "passed" and entry["origin"]["id"] == 66
    assert entry["expires"] - entry["created"] == 7*86400
    assert not gate["report_entry"](original, run, item, dict(report, tests="failed"))["suites"]
    for key, value in (("attempt",1),("worker",{}),("dispatch",{}),("source",{}),("sha","c"*40)):
        reject(lambda: gate["report_entry"](original,run,item,{**report,key:value}))
    assert eligible(run, item)
    assert not eligible(run, {**item, "expired": True})
    assert not eligible(run, {**item, "expires_at":"2026-12-01T02:00:00Z"})
    for key, value in [("head_branch", "main"), ("head_sha", "a"*40),
                       ("actor", {"id":0}), ("run_attempt", 1), ("path", "wrong.yml")]:
        reject(lambda: eligible({**run, key:value},item))
    reject(lambda: eligible(run, {**item, "id":0}))
    reject(lambda: eligible(run, {**item, "digest":"invalid"}))
    check_scope = gate["scope"]
    check_scope(current, original)
    for key, value in [("pr", 200), ("base_ref","other"), ("repository","other/CM")]:
        bad = deepcopy(original)
        bad["source"][key] = value
        reject(lambda: check_scope(current,bad))
    for key, value in [("pipeline","different"), ("platform","other"), ("purpose","tag")]:
        reject(lambda: check_scope(current,{**original,key:value}))
    reject(lambda: check_scope({**current,"purpose":"push"},original))
    # 上次只重编了 mod，找齐剩余单元后停止下载。
    key = "host"
    runtimes = [dict(run, display_title="CM test PR12", id=i) for i in (80,79,78,77)]
    available = {80: None, 79: (79, ["mod-a"], [key,"mod-a"]),
                 78: (78,[key,"mod-a"],[key,"mod-a"])}
    origins = []
    gate["gather"](current, runtimes, lambda r:available[r["id"]], origins)
    assert origins == [79,78]

    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        path = base / "archive.zip"
        data = b"fixture bytes, never executed"
        index = dict(version=1, plan=original, run_id=77, attempt=2, required=["host"], programs={
            "host":{"restored":None, "size":len(data), "sha256":hashlib.sha256(data).hexdigest()}})
        for mode in ("digest","extra","missing","link","valid"):
            out = base / mode
            out.mkdir()
            with zipfile.ZipFile(path,"w") as z:
                z.writestr("programs.json",json.dumps(index))
                if mode=="link":
                    link=zipfile.ZipInfo("host.bin")
                    link.external_attr=0o120777 << 16
                    z.writestr(link,data)
                elif mode!="missing":
                    z.writestr("host.bin",data if mode!="digest" else bytes(len(data)))
                if mode=="extra":
                    z.writestr("../other",b"extra")
            def unpack():
                gate["unpack"](path,out,original,run)
            if mode=="valid":
                unpack()
                assert (out/"host.bin").read_bytes()==data
            else:
                reject(unpack)
        assert not (base/"other").exists()


exercise_metadata()

def exercise_fallbacks():
    import urllib.error
    import ssl

    retry = gate["retry_read"]
    for code, n in [(404,1),(408,2),(503,2),(401,1),(403,1)]:
        calls = []
        def read():
            calls.append(code)
            raise urllib.error.HTTPError("fixture",code,"error",{},None)
        try:
            retry(read,lambda _:None)
        except urllib.error.HTTPError as exc:
            assert exc.code == code and len(calls)==n
        else:
            raise AssertionError("未上报网络错误")
    policy = gate["cache_policy"]
    for mode, dependencies, compiler in [
        ("auto","true","true"),("retest","true","true"),("rebuild","true","true"),
        ("clean","true","false"),("cold","false","false")
    ]:
        calls = []
        result = policy({"reuse":mode},calls.append)
        assert result["deps"] == dependencies and result["compiler"] == compiler
        assert bool(calls) == (dependencies == "true")
        producer = dict(production, reuse=mode)
        assert policy(producer, calls.append)["compiler"] == compiler
        accepted = policy(dict(producer, role="accept"), calls.append)
        assert accepted["compiler"] == "false" and accepted["deps"] == dependencies
    def failed(path):
        raise TimeoutError()
    assert policy({"reuse":"auto"},failed)["deps"] == "false"
    for status in (404, 503, 401, 403):
        exc = urllib.error.HTTPError("fixture",status,"error",{},None)
        assert gate["unavailable"](exc) == (status in (404,503))
    assert not gate["unavailable"](urllib.error.URLError(ssl.SSLError("TLS")))
    assert not gate["unavailable"](ValueError("integrity"))


exercise_fallbacks()
