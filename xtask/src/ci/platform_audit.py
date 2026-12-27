"""同系统的异构结果不能互抵，固定程序时仍须核对共享脚本。"""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import catalog
import execution
from review import digest, require
from storage_inventory import load
from test_flow import batch


def replay(subject, other):
    sample = batch(1)
    worker = dict(sample["plans"][0]["worker"], repository=subject["repository"], sha=subject["worker"])
    plan = dict(sample["plans"][0], platform=subject["platform"], worker=worker,
                environment=dict(host=subject["host"], target=subject["target"]), suites=[])
    policy = catalog.access(plan, sample["candidate"], [worker])
    require(subject["target"] != other["target"] and subject["source"] == other["source"], "需同源异构样本")
    inputs = {"xtask/src/ci/nextest.py": digest((HERE / "nextest.py").read_text())}
    programs = {"test-runtime": dict(sha256=digest("constant test program"))}

    def key(files):
        scripts = execution.sources(dict(plan, stages=["test"]), dict(execution=files))
        return execution.requests(dict(plan=plan, policy=policy, scripts=scripts), programs)["rust"]

    original = key(inputs)
    changed = key(dict(inputs, **{"xtask/src/ci/nextest.py": digest("changed")}))
    now = datetime.now(timezone.utc)
    proof = dict(key=original, name="rust", status="passed", complete=True, fingerprint=subject["selection"],
                 origin=dict(repository=subject["repository"], run=subject["run"], attempt=subject["attempt"]),
                 created="2026-12-27T00:00:00Z", expires=subject["artifact"]["expires_at"])
    history = {original: [proof]}
    require(execution.select({"rust": original}, history, now)[1] == {}, "同端正例")
    require(execution.select({"rust": changed}, history, now)[1] == {"rust": 1}, "共享输入未失效")
    foreign = dict(worker, repository=other["repository"], sha=other["worker"])
    try:
        catalog.access(dict(plan, worker=foreign), sample["candidate"], [foreign])
    except ValueError as exc:
        require(str(exc) == "构建库与平台不符", "拒绝位置不符")
    else:
        raise AssertionError("异构来源被接受")
    return dict(platform=subject["platform"], target=subject["target"], origin=proof["origin"],
                foreign=other["run"], rejected=other["platform"], before=original, after=changed)


if __name__ == "__main__":
    source = load(HERE / "fixtures/selection-shadow.json")
    workers = {w["platform"]: w for w in source["workers"] if w["lane"] == "standard"}
    rows = []
    for system in ("linux", "windows", "macos"):
        first, second = workers[system + "-x64"], workers[system + "-arm64"]
        rows.extend((replay(first, second), replay(second, first)))
    report = dict(schema="cm/platform-audit/1", rows=rows, workflow=os.environ["GITHUB_SHA"],
                  run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"])
    Path("target").mkdir(exist_ok=True)
    Path("target/platform.json").write_text(json.dumps(report, indent=2) + "\n")
