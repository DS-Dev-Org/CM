"""在固定调度代码上回放，不写生产索引。"""
from contextlib import chdir
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import sys
import tempfile
import unittest
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import author_deps
import catalog
import execution
import nextest
from review import digest, require
from storage_inventory import PLATFORMS
from test_flow import batch

SOURCE = "1f1f0380daebc8901b8837dc86149bad4a9f9072"
WORKFLOW = "eddb62a6de11ee2a6b937abcfb515037c2547275"
HASH = "8de424947f7618f0f7d158cad46bed1866e6463d6b0d9ff3e0b7d03660fb1bc6"
BACKENDS = ("standard", "mbx")
MODES = ("auto", "retest", "rebuild", "clean", "cold")


def checksum(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def original(tmp, now):
    item = json.loads((tmp / "common.json").read_bytes())
    path = tmp / "common.zip"
    require(item["id"] == 17837460439 and item["workflow_run"]["id"] == 51755971077
            and item["workflow_run"]["head_sha"] == WORKFLOW and not item["expired"]
            and catalog.timepoint(item["expires_at"]) > now and item["size_in_bytes"] == path.stat().st_size
            and item["digest"] == "sha256:" + HASH and checksum(path) == HASH, "共同 CI 工件来源")
    with zipfile.ZipFile(path) as archive:
        report = json.loads(archive.read("report.json"))
        result = json.loads(archive.read("result.json"))
        selection = {(b, n): s for b, n, s in result["selection"]}
        raw = nextest.parse(archive.read("junit.xml"), selection, False)
    require(report["schema"] == "cm/common-ci/1" and report["base"] == SOURCE and report["exit"] == 0
            and report["job"] == dict(repository=catalog.CM, sha=WORKFLOW, workflow_sha=WORKFLOW,
                                      run_id="51755971077", run_attempt="1", job="common-ci")
            and len(selection) == len(result["selection"]) and result["starts"] == 1 and result["retries"] == 0
            and nextest.passed(dict(raw, exit=result["exit"])) and raw["sha256"] == result["sha256"] == report["junit"]
            and result["fingerprint"] == report["fingerprint"] and raw["counts"]["passed"] == 59, "原始 JUnit")
    rows = {}
    for name, case in report["cases"].items():
        require(selection["xtask::bin/xtask", name] == "selected" and case["uuid"] == raw["uuid"], "原始用例")
        if case["scope"] != "main":
            continue
        key = digest([catalog.CM, SOURCE, name, case["implementation"], case["blob"], report["fingerprint"]])
        origin = dict(repository=catalog.CM, run=51755971077, attempt=1, job=159999695044,
                      id=item["id"], digest=item["digest"], junit=report["junit"], uuid=raw["uuid"])
        rows[name] = dict(name=name, key=key, fingerprint=result["fingerprint"], origin=origin,
                          status="passed", complete=True, created=item["created_at"], expires=item["expires_at"])
    require(len(rows) == 38 and len(report["cases"]) == 59, "审阅范围")
    return rows


def subscribe(plan, trusted, history, now):
    # 原件由受信端直接重建。申请方不能声明自己是纯逻辑，也不能替换原执行。
    require(plan["source"]["repository"] == catalog.CM and plan["source"]["sha"] == SOURCE
            and plan["pipeline"] in BACKENDS and plan["platform"] in PLATFORMS
            and plan["line"] == "main" and plan["purpose"] == "push" and plan["reuse"] == "auto",
            "来源或模式不符")
    hits, missing = execution.select({n: r["key"] for n, r in trusted.items()}, history, now)
    for name, (row,) in hits.items():
        require(row == trusted[name], "索引与原件冲突")
    return dict(bound=sorted(hits), missing=sorted(missing))


def subscription_replay(rows, now):
    history = {row["key"]: [row] for row in rows.values()}
    plans = [dict(pipeline=lane, platform=p, source=dict(repository=catalog.CM, sha=SOURCE),
                  line="main", purpose="push", reuse="auto") for p in sorted(PLATFORMS) for lane in BACKENDS]
    bindings = {p["platform"] + "/" + p["pipeline"]: subscribe(p, rows, history, now) for p in plans}
    require(len(bindings) == 12 and all(len(x["bound"]) == 38 for x in bindings.values()), "双路订阅")
    name, row = next(iter(rows.items()))
    key = row["key"]
    plan = plans[0]
    negative = {}
    for label, source, proof in (
        ("project", dict(repository="other/project", sha=SOURCE), row),
        ("digest", plan["source"], dict(row, origin=dict(row["origin"], digest="sha256:" + "0"*64))),
        ("program", plan["source"], dict(row, fingerprint="0"*64)),
    ):
        try:
            subscribe(dict(plan, source=source), rows, {**history, key: [proof]}, now)
        except ValueError as exc:
            negative[label] = str(exc)
        else:
            raise AssertionError(label)
    for state in ("failed", "cancelled"):
        refused = subscribe(plan, rows, {**history, key: [dict(row, status=state), row]}, now)
        require(refused["missing"] == [name] and len(refused["bound"]) == 37, "越过最新失败")
        negative[state] = refused["missing"]
    return dict(origin=row["origin"], keys={n: r["key"] for n, r in rows.items()},
                consumers=bindings, negative=negative, executions=1, new_starts=0)


def replay_modes():
    sample = batch(2)
    initial = sample["plans"][0]
    path = Path(os.environ["RUNNER_TEMP"]) / "lanes.zip"
    require(checksum(path) == "cd11b8dd8f272c3bde571de9fb99ed87a9a21288a7a46ce2181f07113b23d3ab",
            "十二库原件摘要")
    with zipfile.ZipFile(path) as archive:
        lanes = json.loads(archive.read("ci-lanes.json"))
    require(lanes["sha"] == "c8c34de18ee071b2ad79f09c748983f7fa79c927" and lanes["run"] == "52179875617"
            and lanes["attempt"] == "1" and len(lanes["workers"]) == 12, "十二库计划来源")
    records, scopes = [], set()
    programs = {key: dict(sha256=digest(key)) for key in sample["manifest"]["units"]}
    # 使用工作库实际装入的脚本，冷测时不允许查询恢复源。
    actor, = re.findall(r"const DISPATCH_ACTOR: u64 = (\d+);", (HERE / "workers.rs").read_text())
    with tempfile.TemporaryDirectory() as tmp:
        rendered = Path(tmp) / "restore.py"
        rendered.write_text((HERE / "restore.py").read_text().replace("@APP_ID@", actor))
        driver = runpy.run_path(str(rendered), init_globals=dict(json=json, Path=Path, os=os))
    for platform in sorted(PLATFORMS):
        for lane in BACKENDS:
            repo = catalog.CM + "-build-" + platform + ("-mbx" if lane == "mbx" else "")
            item, = (w for w in lanes["workers"] if w["name"] == repo)
            worker = dict(initial["worker"], repository=repo, **item["original"]["ci-test"])
            plan = dict(initial, platform=platform, pipeline=lane, worker=worker,
                        environment=item["environment"], toolchain=item["toolchain"])
            policy = catalog.access(plan, sample["candidate"], [worker])
            require(policy["scope"] not in scopes, "原生结果跨端复用")
            scopes.add(policy["scope"])
            task = dict(plan=plan, policy=policy, scripts=dict(rust=digest("rust"), cli=digest("cli")))
            now = datetime(2026, 12, 18, tzinfo=timezone.utc)
            history = {key: [dict(key=key, name=n, status="passed", complete=True, fingerprint=digest(n),
                       origin=dict(repository=repo, run=1, attempt=1), created="2026-12-17T00:00:00Z",
                       expires="2026-12-19T00:00:00Z")] for n, key in execution.requests(task, programs).items()}
            for mode in MODES:
                subject = dict(plan, reuse=mode)
                policy = catalog.access(subject, sample["candidate"], [worker])
                choice = execution.decision(dict(task, plan=subject, policy=policy), programs, history, now)
                probes = []
                caches = driver["cache_policy"](subject, probes.append)
                require(not policy["cache_write"] and policy["read"] == (mode in ("auto", "retest"))
                        and set(choice["hits"]) == ({"rust", "cli"} if mode == "auto" else set())
                        and set(choice["missing"]) == (set() if mode == "auto" else {"rust", "cli"})
                        and (caches["compiler"] == "true") == (mode in MODES[:3])
                        and (caches["deps"] == "true") == bool(probes) == (mode != "cold"), "复用模式")
                if mode == "cold":
                    with tempfile.TemporaryDirectory() as tmp, chdir(tmp):
                        driver["restore"](subject)
                        restored = json.loads(Path("cm-verified/sources.json").read_bytes())
                        require(not restored["sources"] and not restored["history"], "冷测恢复了历史结果")
                        cases = {("cargo-cm::author", name): "selected" for name in author_deps.CASES}
                        require(author_deps.selection(platform, cases, {"CM_PLAN": json.dumps(subject)}) == "cold",
                                "生成项目冷验收")
                records.append(dict(platform=platform, pipeline=lane, mode=mode, read=policy["read"],
                                    missing=choice["missing"], cache=caches, probes=len(probes)))
    require(len(records) == 60, "计划不完整")
    return records


if __name__ == "__main__":
    names = ["test_delivery.Delivery.test_" + n for n in (
        "missing_historical_package_only_dispatches_delivery", "all_standard_targets_require_the_full_acceptance_scope",
        "experiment_keeps_only_verification_and_is_never_a_delivery", "no_foreign_or_incomplete_execution_can_be_shipped")]
    names += ["test_flow.Flow.test_" + n for n in (
        "independent_receipts_do_not_change_when_experiment_arrives",
        "retest_inherits_only_programs_and_always_runs_selected_cases",
        "expired_artifact_is_rebuilt_but_a_forgery_stops",
        "stale_quick_and_cancelled_subscriber_leave_peer_and_grace_intact")]
    tests = unittest.TextTestRunner(verbosity=2).run(unittest.defaultTestLoader.loadTestsFromNames(names))
    require(tests.wasSuccessful() and tests.testsRun == len(names) and not tests.skipped, "受信调度回放")
    now = datetime.now(timezone.utc)
    evidence = original(Path(os.environ["RUNNER_TEMP"]), now)
    report = dict(schema="cm/evidence-replay/1", baseline="c8c34de18ee071b2ad79f09c748983f7fa79c927",
                  job={k: os.environ["GITHUB_" + k] for k in ("REPOSITORY", "SHA", "RUN_ID", "RUN_ATTEMPT", "JOB")},
                  checked_at=now.isoformat(), originals=names, subscriptions=subscription_replay(evidence, now),
                  replay=replay_modes(), dispatched=0, shadow=True)
    Path("target").mkdir(exist_ok=True)
    Path("target/evidence.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
