"""回放申请、派发、发布、断点恢复和收尾，不需要外部令牌。"""

from copy import deepcopy
from datetime import datetime, timezone, timedelta
import hashlib
import json
from pathlib import Path
import sys
import unittest
import subprocess
import contextlib
import io
import zipfile
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from catalog import CM
from coordination import empty
from execution import verify_locations
from contract import contract
import flow
import monitor
import queries
import reservation
import lane_result
from review import digest
from test_environment import snapshot, historical, policy, latest
import compatibility
import environment_check
import environment_audit
import bundles
import witness


def batch(number):
    sha = str(number) * 40
    dispatch = dict(sha="c" * 40, run_id=number, attempt=1)
    source = dict(sha=sha, base_sha="d" * 40, head_sha="e" * 40, repository=CM, pr=number, base_ref="main")
    candidate = dict(source=source, head_repo=CM, approval=None, authorized=True)
    repo = CM + "-build-linux-x64"
    worker = dict(
        repository=repo, branch="ci-test", sha="f" * 40, sha256="e" * 64, path=".github/workflows/build.yml"
    )
    plan = dict(
        schema=2,
        source=source,
        worker=worker,
        cache={"write": False},
        line="main",
        platform="linux-x64",
        pipeline="standard",
        purpose="pr",
        dispatch=dispatch,
        environment=dict(host="x86_64-unknown-linux-gnu", target="x86_64-unknown-linux-gnu",
                         runner="ubuntu-26.04", container="manylinux_2_28:latest"),
        reuse="auto",
        stages=["setup", "compile", "test", "smoke", "report"],
        suites=["cli"],
        toolchain="1.95.0",
        sccache_version="1",
        mbx=None,
    )
    return dict(
        plans=[plan],
        dispatch=dispatch,
        candidate=candidate,
        manifest=dict(
            sha=sha,
            version=2,
            units={
                key: dict(files={key: "a" * 64}, unknown=[])
                for key in ["host", "mod-example", "test-example-lib-example"]
            },
        ),
    )


class Flow(unittest.TestCase):
    def test_optional_pr_requires_the_original_merge_and_cannot_replace_standard(self):
        item = self.mbx(batch(1))
        candidate = item["candidate"]
        moved = dict(candidate, source=dict(candidate["source"], base_sha="3"*40))
        with patch.dict(monitor.os.environ, CM_COORDINATOR_XTASK="trusted"), \
             patch.object(monitor.subprocess, "check_output", side_effect=[json.dumps(candidate),json.dumps(moved)]):
            self.assertTrue(monitor.current_experiment(item))
            self.assertFalse(monitor.current_experiment(item))
            with self.assertRaisesRegex(ValueError, "标准检查"):
                monitor.current_experiment(batch(1))

    def test_independent_receipts_do_not_change_when_experiment_arrives(self):
        env = dict(GITHUB_REPOSITORY=CM, GITHUB_REF="refs/heads/main", GITHUB_EVENT_NAME="push",
                   GITHUB_WORKFLOW_SHA="a"*40, GITHUB_SHA="a"*40, GITHUB_RUN_ID="21", GITHUB_RUN_ATTEMPT="1")
        standard = dict(origin=lane_result.identity(env), lane="standard", status="success", digest="1"*64)
        env["STANDARD"] = json.dumps(standard)
        self.assertEqual(lane_result.results(env, False)["lanes"], {"standard": standard})
        self.assertEqual(lane_result.results(env, True)["lanes"]["mbx"]["status"], "missing")
        mbx = dict(standard, lane="mbx", status="failure")
        env["MBX"] = json.dumps(mbx)
        for _ in range(2):
            self.assertEqual(lane_result.results(env, True)["lanes"], dict(standard=standard, mbx=mbx))
            self.assertEqual(lane_result.results(env, False)["lanes"], {"standard": standard})
        for key in ("sha", "run_id", "run_attempt", "workflow_sha", "ref"):
            env["MBX"] = json.dumps(dict(mbx, origin={**mbx["origin"], key:"newer"}))
            result = lane_result.results(env, True)["lanes"]
            self.assertEqual(result["mbx"]["status"], "stale")
            self.assertEqual(result["standard"], standard)
        self.assertEqual(lane_result.results(dict(env, STANDARD=env["MBX"]), False)["lanes"]["standard"]["status"],
                         "stale")

    def test_macos_partial_subscription_verifies_the_complete_original_job(self):
        # PR #43 的 50492702564 同时编译作者程序、辅助程序与 xtask。
        data = json.loads((Path(__file__).parent / "fixtures/macos-partial-production.json").read_bytes())
        plan = data["plan"]
        units = data["units"]
        for unit in units.values():
            unit["files"] = dict(data["files"][i] for i in unit["files"])
        original = dict(sha=plan["source"]["sha"], version=data["version"], units=units)
        self.assertEqual(flow.expected(plan, original), data["registered"])
        current = deepcopy(original)
        current["sha"] = data["candidate"]
        current["units"]["test-xtask-bin-xtask"]["files"].update(data["changed"])
        fresh = flow.expected(plan, current)
        self.assertEqual({k for k in units if fresh[k] == data["registered"][k]}, set(data["subscribed"]))
        with self.assertRaisesRegex(ValueError, "源码或指纹 test-xtask-bin-xtask"):
            witness.builds(plan, data["report"], dict(current, sha=original["sha"]))
        with patch.object(flow, "original_inputs", return_value=original) as lookup:
            actual = flow.producer_manifest(plan, data["registered"], current)
            lookup.assert_called_once_with(original["sha"])
        witness.builds(plan, data["report"], actual)
        corrupted = deepcopy(original)
        corrupted["units"]["test-xtask-bin-xtask"]["files"].update(data["changed"])
        for invalid in (corrupted, dict(original, sha=current["sha"])):
            with patch.object(flow, "original_inputs", return_value=invalid):
                with self.assertRaisesRegex(ValueError, "整批输入"):
                    flow.producer_manifest(plan, data["registered"], current)
        with patch.object(flow, "original_inputs") as lookup:
            same = flow.producer_manifest(plan, data["registered"], dict(original, sha=current["sha"]))
            self.assertEqual(same, original)
            lookup.assert_not_called()
        with self.assertRaisesRegex(ValueError, "无效的生产提交"):
            flow.original_inputs("--help")

    def test_partial_consumer_keeps_only_its_two_matching_units(self):
        a, b = batch(1), batch(2)
        b["manifest"]["units"]["mod-example"]["files"]["mod-example"] = "6" * 64

        def find(api, wire, actor):
            return dict(id=self.jobs.index(wire) + 1, attempt=1, url="link")

        with patch.object(flow, "exchange", side_effect=self.exchange), patch.object(
                flow, "lookup", side_effect=find), patch.object(flow, "original_inputs", return_value=a["manifest"]):
            first = flow.reserve(None, a)
            self.assertFalse(flow.advance(None, a, first, 7, self.enqueue, lambda *_: None))
            second = flow.reserve(None, b)
            self.assertTrue(flow.advance(None, b, second, 7, self.enqueue, self.collect))
            self.assertEqual([p["role"] for p in self.jobs], ["produce", "produce", "produce", "accept"])
            self.assertEqual(set(self.jobs[2]["units"]), {"mod-example"})
            result, = second["results"]
            self.assertTrue(result["verified"])
            selected = result["programs"]
            self.assertEqual({k: r["origin"]["run"] for k, r in selected.items()},
                             {"host": 1, "mod-example": 3, "test-example-lib-example": 2})
            self.assertTrue(all(p["phase"] == "published" for p in self.ledger["producers"].values()))

    def test_successful_worker_with_rejected_evidence_terminates_without_retry(self):
        item = batch(1)

        def reject(api, job, actor, context):
            job["attempts"][-1].update(conclusion="success", infrastructure="network")
            job.update(verified=False, error="源码或指纹不符")

        with patch.object(flow, "exchange", side_effect=self.exchange):
            work = flow.reserve(None, item)
            self.assertTrue(flow.advance(None, item, work, 7, self.enqueue, reject))
            self.assertFalse(work["results"][0]["verified"])
            self.assertTrue(all(r["error"] == "源码或指纹不符" for r in work["productions"].values()))
            self.assertEqual(self.events, ["reserve", "failure"])
            self.assertFalse(self.ledger["active"])
            self.assertFalse(self.ledger["retries"])
            self.assertEqual(len(self.jobs), 2)
            self.assertTrue(all(p["phase"] == "failed" for p in self.ledger["producers"].values()))
            failures = [e for e in self.ledger["audit"] if e["operation"] == "failed"]
            self.assertEqual(len(failures), 2)
            self.assertTrue(all(e["conclusion"] == "success" and e["cause"] == "verification" for e in failures))

    def test_json_and_summary_use_one_count_for_shared_attempts(self):
        import html
        plan = batch(1)["plans"][0]
        where = dict(repository=plan["worker"]["repository"], run=90, attempt=1, id=55)
        job = dict(plan=plan, attempts=[dict(id=90, attempt=1, seconds={"job": 5})],
                   report=dict(compile_counts={"host": 1}, rust_tests=[dict(starts=1)],
                               suites={"cli": dict(starts=1)}, environments={"worker": snapshot()}))
        accept = dict(plan=plan, attempts=[], choice=dict(hits={"cli": dict(
            origin=dict(where, run=70), fingerprint="8" * 64)}),
            execution_checks=dict(cli=dict(status="compatible", changes={"python": {"from": "3.12"}},
                                           rules={"python": {"id": "demo"}})))
        work = dict(productions={"a": job, "b": deepcopy(job)}, results=[accept], fallback=[],
                    environment_policy=compatibility.trusted(plan["dispatch"]["sha"])[1])
        report = work["environment_report"] = environment_audit.document(work)
        out = io.StringIO()
        environment_audit.emit(work, out)
        lines = [json.loads(html.unescape(line)) for line in out.getvalue().splitlines() if line.startswith("{")]
        for key in ("runs", "decisions"):
            self.assertEqual([x[key] for x in lines if key in x], report[key])
        self.assertEqual(report["totals"], dict(runs=1, compiled=1, starts=2, inherited=1, whole=0))
        self.assertIn({"totals": report["totals"]}, lines)

    def test_full_hit_keeps_original_runs_separate_from_compiler_hits(self):
        import push
        import storage_inventory
        plan = batch(1)["plans"][0]
        where = dict(repository=plan["worker"]["repository"], run=90, attempt=1, id=55, digest="f"*64)
        item = dict(plan=plan,verified=True,programs=dict(host=dict(origin=where)),choice=dict(hits={
            k:dict(origin=dict(where,run=91)) for k in ("cli","tools","budget","extensions","resume","translation")}))
        work = dict(results=[item])
        row, = environment_audit.reuse_counts(work,set())
        self.assertEqual((row["host_avoided"],row["executions_avoided"],row["reuse_rate"]), (1,6,1))
        self.assertEqual(row["programs"]["host"]["run"],90)
        self.assertEqual(row["tests"]["budget"]["run"],91)
        self.assertIsNone(row["estimated_seconds"])
        self.assertEqual(row["compiler_cache"], "not-applicable")
        policy = storage_inventory.load(storage_inventory.POLICY)
        repo = policy["workers"]["linux-x64"]["standard"]
        work["pending"] = dict(storage={str(repo):dict(owner=dict(ceiling=600_000_000))})
        with patch("storage_control.cache_inventory",return_value=dict(ledger="cache",bytes=8_000_000_000,errors=[])):
            self.assertEqual(push.cache_balance(work,None)["linux-x64"]["available"],400_000_000)
        with patch("storage_control.cache_inventory",side_effect=ValueError("incomplete")):
            self.assertIsNone(push.cache_balance(work,None)["linux-x64"]["available"])
        row, = environment_audit.reuse_counts(work,{(where["repository"],90,1)})
        self.assertEqual(row["host_avoided"],0)
        item["verified"] = False
        self.assertFalse(environment_audit.reuse_counts(work,set()))

    def windows_history(self, number, mode="retest"):
        # 沿用历史工件分组和运行号。旧报告未采集的工具在本回放中明确使用受控样本。
        sample, rows = historical()
        item = batch(number)
        plan = item["plans"][0]
        plan.update(platform="windows-x64", reuse=mode, environment=snapshot()["identity"])
        plan["worker"].update(repository=sample["repository"], sha=sample["worker"])
        item["manifest"]["units"] = {k: {"files": {}, "unknown": []} for k in rows}
        ids = flow.expected(plan, item["manifest"])
        scope = flow.access(plan, item["candidate"], [plan["worker"]])["scope"]
        versions = {p["run"]: p["image"] for p in sample["producers"]}
        for k, r in rows.items():
            origin = r["origin"]
            rid = origin["run"]
            origin.update(repository=sample["repository"], platform="windows-x64", pipeline="standard",
                          name=next(f["bundle"] for p in sample["producers"] for f in p["files"] if k in f["units"]),
                          worker=plan["worker"], plan=digest(rid), source=dict(plan["source"], sha=sample["source"]),
                          expires=(self.now + timedelta(days=4)).isoformat())
            measured = snapshot(image=versions[rid])
            fields = {"env/ImageVersion": r["image"]}
            r.update(scope=scope, compilation=ids[k], shareable=True, snapshot=measured, effective=digest({}),
                     fingerprint=witness.fingerprint(2, fields, {}), sha256=digest(k), size=51)
            self.ledger["producers"].setdefault(str(rid), dict(
                phase="published", subscribers={}, records=[]))["records"].append(r)
        return item

    def migration_history(self):
        # 原运行号、工件分组与摘要取自 25+1。补读报告、工具和 API 应答均为受控夹具。
        self.now = datetime.now(timezone.utc)
        item = self.windows_history(1)
        plan = item["plans"][0]
        worker = plan["worker"]
        repo = worker["repository"]
        api = f"repos/{repo}/actions/"
        replies = {}
        for info in self.ledger["producers"].values():
            rows = info["records"]
            origin = rows[0]["origin"]
            rid = origin["run"]
            where = dict(id=rid, head_sha=worker["sha"], head_branch=worker["branch"])
            source = dict(full_name=repo)
            replies[api + f"runs/{rid}/attempts/1"] = dict(
                where, run_attempt=1, actor=dict(id=367684286), event="workflow_dispatch",
                status="completed", conclusion="success", path=worker["path"],
                repository=source, head_repository=source)
            artifacts = {}
            common = dict(workflow_run=where, expired=False, created_at=self.now.isoformat(),
                          expires_at=origin["expires"])
            for row in rows:
                ref = row["origin"]
                ref.update(bytes=51, dispatch=plan["dispatch"])
                artifacts[ref["id"]] = dict(common, name=f"cm-{ref['name']}-{rid}-1",
                                            id=ref["id"], digest=ref["digest"], size_in_bytes=51)
            if len(rows) == 1:
                row, = rows
                key = row["key"]
                env = row.pop("snapshot")
                row.pop("effective")
                fields = {"env/ImageVersion": row["image"]}
                program = dict(action="compiled", **{k: row[k] for k in ("fingerprint", "sha256", "size")})
                report = dict(run_id=rid, attempt=1, worker=worker, dispatch=origin["dispatch"],
                              sha=origin["source"]["sha"], platform=plan["platform"], programs={key:program},
                              build_inputs={key:dict(inputs=fields, unknown=[], version=2)},
                              restore=dict(deps=dict(status="exact", key="retained")))
                if key == "host":
                    report["environments"] = dict(worker=env)
                # 旧 xtask 没有可验证的环境。只能为它单独申请生产。
                buf = io.BytesIO()
                with zipfile.ZipFile(buf, "w") as archive:
                    archive.writestr("cache-report.json", json.dumps(report))
                raw = buf.getvalue()
                replies[api + f"artifacts/{rid}/zip"] = raw
                artifacts[rid] = dict(common, name=f"cm-test-report-{rid}-1", id=rid,
                                      digest="sha256:" + hashlib.sha256(raw).hexdigest(), size_in_bytes=len(raw))
            replies[api + f"runs/{rid}/artifacts?per_page=100"] = dict(
                artifacts=list(artifacts.values()), total_count=len(artifacts))
        return item, replies

    def test_upgrade_twice_keeps_originals_and_only_produces_the_gap(self):
        item, replies = self.migration_history()
        frozen = deepcopy((item, replies, self.ledger["producers"]))
        gap = "test-xtask-bin-xtask"
        peer = deepcopy(item)
        other = batch(2)
        peer.update(dispatch=other["dispatch"], candidate=other["candidate"])
        peer["plans"][0].update(dispatch=peer["dispatch"], source=peer["candidate"]["source"])
        peer["manifest"]["sha"] = other["manifest"]["sha"]

        def api(path, **kwargs):
            return replies[path]

        with patch.object(flow, "exchange", side_effect=self.exchange):
            with patch.object(flow.execution, "verify_locations", verify_locations):
                first, second = [flow.reserve(api, current) for current in (item, peer)]
            for state in (first, second):
                self.assertEqual(state["fallback"][0]["units"], [gap])
                self.assertEqual(state["fallback"][0]["ids"], [])
                derived, = state["migrated"].values()
                self.assertEqual(set(derived), {"host", gap})
                self.assertEqual(derived["host"]["migrated"], 1)
                self.assertIsNone(derived[gap])
            pending, = [p for p in self.ledger["producers"].values() if p["phase"] == "dispatched"]
            self.assertEqual(list(pending["units"]), [gap])
            self.assertEqual(len(pending["subscribers"]), 2)
            self.assertTrue(flow.advance(None, item, first, 7, self.enqueue, self.collect))
            with patch.object(flow, "lookup", return_value=dict(id=1, attempt=1, url="link")):
                self.assertTrue(flow.advance(None, peer, second, 7, self.enqueue, self.collect))
        producer, consumer, repeated = self.jobs
        self.assertEqual([job["role"] for job in self.jobs], ["produce", "accept", "accept"])
        self.assertEqual(repeated["origins"], consumer["origins"])
        self.assertEqual(list(producer["units"]), [gap])
        self.assertFalse(consumer["cache"]["write"])
        used = {name: ref["run"] for ref in consumer["origins"] for name in ref["programs"]}
        self.assertEqual(len(used), 26)
        self.assertEqual(used[gap], 1)
        self.assertEqual(used["host"], 49984318553)
        self.assertTrue(all(v == 49984314660 for k, v in used.items() if k not in ("host", gap)))
        old = {k:self.ledger["producers"][k] for k in frozen[2]}
        self.assertEqual((item, replies, old), frozen)
        # 协议切换失败不能降级成消费端补编，原始两份计划仍可按原协议读取。
        for plan in (producer, consumer):
            with self.assertRaisesRegex(ValueError, "schema"):
                contract(dict(plan, schema=4))
            self.assertEqual(contract(deepcopy(plan)), plan)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            contract(dict(consumer, origins=consumer["origins"][1:]))

    def test_missing_host_rebuilds_without_discarding_other_bundles(self):
        item, replies = self.migration_history()
        page, = [data for path, data in replies.items() if "/49984318553/artifacts?" in path]
        page["artifacts"] = [entry for entry in page["artifacts"] if entry["id"] != 17085184895]
        page["total_count"] = len(page["artifacts"])
        with patch.object(flow, "exchange", side_effect=self.exchange), \
             patch.object(flow.execution, "verify_locations", verify_locations):
            state = flow.reserve(lambda path, **kwargs: replies[path], item)
        self.assertEqual(state["fallback"][0]["ids"], [17085184895])
        self.assertEqual(state["fallback"][0]["units"], ["test-xtask-bin-xtask"])
        sub, = state["pending"]["consumers"].values()
        self.assertEqual(len(sub["available"]), 24)
        self.assertEqual(sorted(sub["requests"].values()), [["host"], ["test-xtask-bin-xtask"]])

    def test_untrusted_migration_stops_without_retry_or_rebuild(self):
        item, replies = self.migration_history()
        initial = deepcopy(self.ledger)
        for kind, error in (("actor", "权限"), ("source", "摘要冲突"), ("bytes", "传输摘要"),
                            ("page", "工件页不完整"), ("duplicate", "编号重复")):
            with self.subTest(kind=kind):
                self.ledger = deepcopy(initial)
                calls = []

                def api(path, **kwargs):
                    calls.append(path)
                    result = deepcopy(replies[path])
                    if kind == "actor" and path.endswith("/attempts/1"):
                        result["actor"]["id"] = 1
                    if kind == "source" and "artifacts?" in path:
                        result["artifacts"][0]["workflow_run"]["id"] += 1
                    if kind in ("page", "duplicate") and "artifacts?" in path:
                        result["total_count"] += 1
                        if kind == "duplicate":
                            result["artifacts"].append(result["artifacts"][0])
                    if kind == "bytes" and path.endswith("/zip"):
                        return result + b"x"
                    return result

                with patch.object(flow, "exchange", side_effect=self.exchange), \
                     patch.object(flow.execution, "verify_locations", verify_locations):
                    with self.assertRaisesRegex(ValueError, error):
                        flow.reserve(api, item)
                self.assertTrue(calls)
                self.assertEqual(len(calls), len(set(calls)))
                self.assertEqual(self.jobs, [])
                self.assertEqual(self.ledger["producers"], initial["producers"])

    def test_auto_no_worker_then_one_suite_and_local_recheck(self):
        self.partial_python_change("3.14.0", expect_recheck=True)

    def test_python_patch_keeps_other_host_results_without_another_dispatch(self):
        self.partial_python_change("3.13.2", expect_recheck=False)

    def partial_python_change(self, version, *, expect_recheck):
        item = self.windows_history(1, "auto")
        rules, meta = compatibility.trusted(item["dispatch"]["sha"])
        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            measured = snapshot(image="20261213.340.1")
            if self.jobs[-1]["source"]["pr"] == 3:
                measured["tools"]["python"]["value"] = version
            entry["report"] = dict(environments=dict(worker=measured))
            for k, row in entry["proofs"].items():
                row["snapshot"] = measured
                row["origin"]["platform"] = "windows-x64"
                if k == "rust":
                    row["fixture"] = dict(worker=entry["plan"]["worker"], expires=row["expires"], id=53,
                                          run=row["origin"]["run"], attempt=1, digest="sha256:" + "3"*64)
        def another(number):
            newer = deepcopy(item)
            original = batch(number)
            newer.update(dispatch=original["dispatch"], candidate=original["candidate"])
            newer["plans"][0].update(dispatch=newer["dispatch"], source=newer["candidate"]["source"])
            newer["manifest"]["sha"] = original["manifest"]["sha"]
            return newer
        with patch.object(flow, "exchange", side_effect=self.exchange), \
             patch.object(compatibility, "trusted", return_value=(rules, meta)), \
             patch.object(flow.execution, "sources", return_value={"rust": "r", "cli": "c", "tools": "t"}):
            initial = flow.reserve(None, item)
            self.assertTrue(flow.advance(None, item, initial, 7, self.enqueue, collect))
            second = another(2)
            reuse = flow.reserve(None, second)
            self.assertTrue(flow.advance(None, second, reuse, 7, self.enqueue, collect))
            self.assertEqual(len(self.jobs), 1)
            self.assertEqual(reuse["results"][0]["attempts"], [])
            self.assertEqual(reuse["environment_report"]["totals"],
                             dict(runs=0, compiled=0, starts=0, inherited=3, whole=0))
            keys = initial["results"][0]["choice"]["keys"]
            del self.ledger["executions"][keys["cli"]]
            third = another(3)
            partial = flow.reserve(None, third)
            done = flow.advance(latest(rules), third, partial, 7, self.enqueue, collect)
            self.assertEqual(done, not expect_recheck)
            self.assertEqual(self.jobs[-1]["suites"], ["cli"])
            if not expect_recheck:
                result = partial["results"][0]
                self.assertNotIn("recheck", self.events)
                self.assertEqual([p["role"] for p in self.jobs], ["accept", "accept"])
                self.assertEqual(result["choice"]["hits"]["tools"]["origin"]["run"], 1)
                self.assertEqual(set(result["proofs"]), {"cli"})
                self.assertEqual(result["references"][0]["id"], "python-patch-windows-x64")
                self.assertEqual(partial["environment_report"]["unexplained"], [])
                return
            self.assertTrue(flow.advance(None, third, partial, 7, self.enqueue, collect))
            self.assertEqual(self.jobs[-1]["suites"], ["tools"])
            self.assertEqual([p["role"] for p in self.jobs], ["accept"] * 3)
            self.assertEqual(partial["results"][0]["choice"]["hits"]["rust"]["origin"]["run"], 1)
            self.assertEqual(set(partial["results"][0]["proofs"]), {"tools"})

    def test_revoke_after_selection_reexecutes_only_stale_suite(self):
        base = self.windows_history(1, "auto")
        rules = policy()
        revoked = policy()
        revoked["exceptions"][0]["status"] = "revoked"
        first_rule = rules["exceptions"][0]
        meta = compatibility.metadata(rules, base["dispatch"]["sha"])
        with patch.object(flow, "exchange", side_effect=self.exchange), \
             patch.object(compatibility, "trusted", return_value=(rules, meta)):
            initial = flow.reserve(None, base)
            self.assertTrue(flow.advance(None, base, initial, 7, self.enqueue, self.collect))
            keys = initial["results"][0]["choice"]["keys"]
            old = self.ledger["executions"][keys["cli"]][0]
            old["references"] = [dict(id=first_rule["id"], digest=digest(first_rule),
                                      platform="windows-x64", path=["compile/host", "execution/cli"])]
            before = deepcopy(old)
            newer = deepcopy(base)
            newer["dispatch"]["run_id"] = 4
            newer["plans"][0]["dispatch"] = newer["dispatch"]
            work = flow.reserve(latest(revoked), newer)
            self.assertTrue(flow.advance(latest(revoked), newer, work, 7, self.enqueue, self.collect))
            self.assertEqual(work["revoked"][0]["stage"], "select")
            self.assertEqual(self.jobs[-1]["suites"], ["cli"])
            self.assertTrue(self.jobs[-1]["carry"])
            self.assertEqual(self.ledger["executions"][keys["cli"]][1], before)
            self.assertFalse(work["results"][0]["references"])
            self.assertFalse(work["fallback"] or self.ledger["retries"])

    def test_conflict_recovery_uses_one_whole_platform_producer(self):
        item = self.windows_history(1)
        original = self.ledger["producers"]["49983564532"]["records"][0]
        original["snapshot"]["tools"]["windows_sdk"]["value"] = "10.0.28000.0"
        rules = dict(policy(), exceptions=[])
        meta = compatibility.metadata(rules, item["dispatch"]["sha"])
        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            for r in entry["productions"]:
                r["snapshot"] = deepcopy(original["snapshot"])
                group = bundles.group(r["key"])
                r["origin"].update(platform="windows-x64", pipeline="standard", name=group,
                                   id=int(digest([group, r["origin"]["run"]])[:10], 16))
            if entry["plan"]["role"] == "accept":
                entry.update(verified=False, environment_conflict=snapshot())
        with patch.object(flow, "exchange", side_effect=self.exchange), \
             patch.object(compatibility, "trusted", return_value=(rules, meta)):
            a = flow.reserve(None, item)
            self.assertFalse(flow.advance(None, item, a, 7, self.enqueue, collect))
            self.assertFalse(flow.advance(None, item, a, 7, self.enqueue, collect))
            self.assertEqual(list(self.jobs[0]["units"]), [original["key"]])
            self.assertEqual([row["whole"] for row in a["fallback"]], [False, True])
            token, = a["fallback"][-1]["requests"]
            self.assertEqual(len(self.ledger["producers"][token]["units"]), 26)
            # 第二批独立订阅者请求相同整批输入，必须沿用已登记的生产。
            from coordination import Ledger, consumer
            db = Ledger(self.ledger)
            task = deepcopy(a["tasks"][0])
            task["plan"]["dispatch"]["run_id"] = 23
            before = set(db.producers)
            requests = db.reserve(task["plan"], task["policy"], task["units"], 100, together=True)
            self.assertEqual(set(requests), {token})
            self.assertEqual(before, set(db.producers))
            db.validate()
            self.ledger = db.data
            # 保存意图再续等。不会派发另一个整批生产者。
            self.assertFalse(flow.advance(None, item, a, 7, self.enqueue, lambda *_: None))
            again = json.loads(json.dumps(a))
            self.assertEqual(again["pending"]["consumers"][consumer(item["plans"][0])]
                             ["environment_conflicts"][-1]["requests"], [token])
            with self.assertRaisesRegex(ValueError, "整批生产后仍冲突"):
                flow.advance(None, item, again, 7, self.enqueue, collect)
            self.assertEqual([j["role"] for j in self.jobs], ["produce", "produce", "accept"])
            self.assertEqual(len(self.jobs[1]["units"]), 26)
            self.assertEqual(len(self.ledger["retries"]), 0)
            self.assertEqual(self.ledger["producers"][token]["phase"], "published")

    def test_no_environment_budget_for_other_failures(self):
        rules = dict(policy(), exceptions=[])
        for fault in ("compile", "test", "digest", "runner", "date"):
            self.jobs, self.ledger = [], empty()
            a = self.windows_history(1)
            meta = compatibility.metadata(rules, a["dispatch"]["sha"])
            if fault == "compile":
                del self.ledger["producers"]["49984318553"]
            def collect(api, entry, actor, context):
                if fault == "date":
                    return self.collect(api, entry, actor, context)
                entry["verified"] = False
                entry["attempts"][-1].update(conclusion="failure",
                    infrastructure="runner" if fault == "runner" else None)
                entry["error"] = fault
            with self.subTest(fault=fault), patch.object(flow, "exchange", side_effect=self.exchange), \
                 patch.object(compatibility, "trusted", return_value=(rules, meta)):
                work = flow.reserve(None, a)
                done = flow.advance(None, a, work, 7, self.enqueue, collect)
                if fault == "runner":
                    self.assertFalse(done)
                    done = flow.advance(None, a, work, 7, self.enqueue, collect)
                self.assertTrue(done)
                self.assertEqual(work["results"][0]["verified"], fault == "date")
                self.assertEqual(work["fallback"], [])
                self.assertFalse(any(x["operation"] == "environment" for x in self.ledger["audit"]))
                self.assertEqual(len(self.ledger["retries"]), int(fault == "runner"))
                self.assertEqual(len(self.jobs), 2 if fault == "runner" else 1)

    def test_retest_25_plus_one_on_third_image(self):
        item = self.windows_history(1)
        measure = snapshot(image="20261216.100.1")
        rules = dict(policy(), exceptions=[])
        meta = compatibility.metadata(rules, item["dispatch"]["sha"])
        def collect(api, entry, actor, context):
            plan = entry["plan"]
            self.assertEqual(plan["role"], "accept")
            self.assertFalse(plan["cache"]["write"])
            wanted, packets = {}, {}
            for key, row in context["selected"].items():
                old = dict(version=2, unit=key, dir=key, files={}, unknown=[], digest=row["fingerprint"],
                           inputs={"env/ImageVersion": row["image"]})
                packet = packets.setdefault(str(row["origin"]["id"]), dict(environment=row["snapshot"], programs={}))
                packet["programs"][key] = dict(fingerprint=old)
                fields = {"env/ImageVersion": digest("third")}
                wanted[key] = dict(old, inputs=fields, digest=witness.fingerprint(2, fields, {}))
            checks = environment_check.restore(plan, measure, wanted, packets, rules)
            self.assertEqual(sum(r["allowed"] for r in checks.values()), 26)
            report = dict(environment_checks=checks, environments={"worker": measure})
            compatibility.confirm(plan, report, context["selected"])
            self.collect(api, entry, actor, context)
            entry["report"] = dict(report, compiler_runs=[], compile_counts={k: 0 for k in checks})
            for p in entry["proofs"].values():
                p.update(snapshot=measure)
        with patch.object(flow, "exchange", side_effect=self.exchange), \
             patch.object(compatibility, "trusted", return_value=(rules, meta)):
            replay = flow.reserve(None, item)
            self.assertTrue(flow.advance(None, item, replay, 7, self.enqueue, collect))
        self.assertEqual([j["role"] for j in self.jobs], ["accept"])
        actual, = replay["results"]
        self.assertEqual({r["run"] for r in actual["wire"]["origins"]}, {49984318553, 49984314660, 49983564532})
        self.assertEqual(actual["choice"]["hits"], {})
        self.assertEqual(set(actual["proofs"]), {"cli", "rust"})
        self.assertEqual(actual["proofs"]["rust"]["snapshot"], measure)
        self.assertEqual(sum(actual["report"]["compile_counts"].values()), 0)
        self.assertFalse(replay["fallback"])

    def setUp(self):
        scripts = patch.object(flow.execution, "sources", return_value={"rust": "1" * 64, "cli": "2" * 64})
        scripts.start()
        self.addCleanup(scripts.stop)
        check = patch.object(flow.execution, "verify_locations", return_value=set())
        check.start()
        self.addCleanup(check.stop)
        self.ledger = empty()
        self.events = []
        self.jobs = []
        self.now = datetime(2026, 12, 1, tzinfo=timezone.utc)

    def exchange(self, api, caller, action, **body):
        msg = dict(caller=caller, action=action, **body)
        msg["ticket"] = digest(msg)
        wire = reservation.encode(msg)
        self.assertLessEqual(len(wire), 65000)
        value = reservation.commit(
            self.ledger, reservation.unpack(wire), len(self.events) + 1, caller["sha"], self.now.timestamp()
        )
        self.events.append(action)
        self.ledger = json.loads(json.dumps(value["state"]))
        return deepcopy(value)

    def enqueue(self, api, plan):
        self.jobs.append(plan)
        return dict(id=len(self.jobs), attempt=1, url="link")

    def collect(self, api, entry, actor, context):
        p = entry["plan"]
        row = entry["attempts"][0]
        entry.update(verified=True, productions=[])
        if p["role"] == "produce":
            measured = snapshot(arch="aarch64" if p["platform"].endswith("arm64") else "x86_64")
            if p["platform"].startswith("linux"):
                measured["identity"] = dict(flow.environment.identity(p["platform"], p["pipeline"],
                                            p["environment"], False), series="almalinux-8")
                measured["tools"].update(cc={"value": "14.2.1"}, glibc={"value": "2.28"})
            for name, fp in p["units"].items():
                loc = dict(
                    repository=p["worker"]["repository"],
                    worker=p["worker"],
                    id=row["id"] * 100 + len(name),
                    run=row["id"],
                    attempt=1,
                    digest="sha256:" + "8" * 64,
                    source=p["source"],
                    plan=digest(p),
                    name="rust-core" if name.startswith("test-") else name,
                    expires=(self.now + timedelta(days=1)).isoformat(),
                )
                entry["productions"].append(
                    dict(
                        key=name,
                        scope=p["scope"],
                        compilation=fp,
                        snapshot=deepcopy(measured),
                        shareable=True,
                        fingerprint="4" * 64,
                        sha256="5" * 64,
                        size=12,
                        origin=loc,
                    )
                )
        else:
            self.assertEqual(p["source"], context["candidate"]["source"])
            choice = context["choice"]
            entry["proofs"] = {
                k: dict(
                    key=choice["keys"][k],
                    status="passed",
                    name=k,
                    complete=True,
                    created=self.now.isoformat(),
                    expires=(self.now + timedelta(days=1)).isoformat(),
                    fingerprint="5" * 64,
                    origin=dict(repository=p["worker"]["repository"], run=row["id"], id=999, attempt=1),
                )
                for k in choice["missing"]
            }

    def test_coordinator_rebuilds_after_response_loss_and_preserves_original(self):
        a, b, c = batch(1), batch(2), batch(3)
        with patch.object(flow, "exchange", side_effect=self.exchange):
            first = flow.reserve(None, a)

            def incomplete(*args):
                pass

            self.assertFalse(flow.advance(None, a, first, 7, self.enqueue, incomplete))
            second = flow.reserve(None, b)
            self.assertEqual([p["role"] for p in self.jobs], ["produce", "produce"])
            self.assertEqual(self.events, ["reserve", "attach", "reserve"])
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, self.collect))
            flow.withdraw(None, 7, a["dispatch"], a["dispatch"])
            departed = self.ledger["consumers"][flow.consumer(a["plans"][0])]
            self.assertNotIn("available", departed)
            self.assertNotIn("choice", departed)
            self.assertTrue(departed["requests"])
            with self.assertRaisesRegex(ValueError, "订阅已撤销"):
                flow.reserve(None, a)

            def find(api, wire, actor):
                return dict(id=self.jobs.index(wire) + 1, attempt=1, url="link")

            with patch.object(flow, "lookup", side_effect=find):
                self.assertTrue(flow.advance(None, b, second, 7, self.enqueue, self.collect))
            recovered = flow.reserve(None, c)
            self.assertTrue(flow.advance(None, c, recovered, 7, self.enqueue, self.collect))
            self.assertEqual([p["role"] for p in self.jobs], ["produce", "produce", "accept"])
            for p in self.jobs[2:]:
                self.assertEqual({r["run"] for r in p["origins"]}, {1, 2})
                self.assertEqual({r["source"] for r in p["origins"]}, {"1" * 40})
            for current in [second, recovered]:
                self.assertEqual(current["results"][0]["attempts"], [])
                self.assertTrue(current["results"][0]["inherited"])
                self.assertEqual(current["results"][0]["choice"]["hits"]["rust"]["origin"]["run"], 3)
            self.assertEqual(
                [current["results"][0]["plan"]["source"]["pr"] for current in [first, second, recovered]],
                [1, 2, 3],
            )

    def test_auto_counts_and_exact_sources_for_assertion_and_host_changes(self):
        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            built = {}
            for program in entry["productions"]:
                program["sha256"] = digest(program["compilation"])
                built[program["key"]] = 1
            ran = entry.get("proofs", {})
            entry["report"] = dict(compile_counts=built, rust_tests=[dict(starts=1)] if "rust" in ran else [],
                                   suites={k:dict(starts=1) for k in ran if k != "rust"})

        def run(number, cli):
            item = batch(number)
            if number == 4:
                item["manifest"]["units"]["host"]["files"]["host"] = "b"*64
            with patch.object(flow.execution, "sources", return_value={"rust":digest("rust"), "cli":digest(cli)}):
                work = flow.reserve(None, item)
                self.assertTrue(flow.advance(None, item, work, 7, self.enqueue, collect))
            totals = work["environment_report"]["totals"]
            return (totals["compiled"], totals["starts"], totals["runs"]), work["results"][0]

        with patch.object(flow, "exchange", side_effect=self.exchange):
            base, first = run(1, "v1")
            self.assertEqual(base, (3, 2, 3))
            unchanged, second = run(2, "v1")
            self.assertEqual(unchanged, (0, 0, 0))
            self.assertTrue(second["inherited"])
            changed, third = run(3, "v2")
            self.assertEqual(changed, (0, 1, 1))
            self.assertEqual(third["choice"]["missing"], ["cli"])
            self.assertEqual(third["programs"], first["programs"])
            host, last = run(4, "v2")
            self.assertEqual(host, (1, 1, 2))
            self.assertEqual(list(self.jobs[-2]["units"]), ["host"])
            self.assertEqual(last["choice"]["missing"], ["cli"])
            self.assertEqual(last["programs"]["host"]["origin"]["run"], 5)
            self.assertEqual(last["choice"]["hits"]["rust"]["origin"]["run"], 3)
            self.assertEqual(last["proofs"]["cli"]["origin"]["run"], 6)
            self.assertEqual({r["run"] for r in last["wire"]["origins"]}, {2,5})

    def test_tool_changes_recompile_the_whole_lane_and_a_mod_only_its_users(self):
        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            for program in entry["productions"]:
                program["sha256"] = digest(program["compilation"])

        for convert in (lambda x:x, self.mbx):
            self.jobs, self.ledger = [], empty()
            with patch.object(flow, "exchange", side_effect=self.exchange):
                for n in (1,2,3):
                    item = convert(batch(n))
                    if n > 1:
                        item["manifest"]["units"]["mod-example"]["files"]["mod-example"] = "b"*64
                    if n == 3:
                        item["plans"][0]["toolchain"] = "1.96.0"
                        if item["plans"][0]["mbx"]:
                            item["plans"][0]["mbx"]["toolchain"] = "1.96.0"
                    before = len(self.jobs)
                    state = flow.reserve(None, item)
                    self.assertTrue(flow.advance(None, item, state, 7, self.enqueue, collect))
                    made = {k for j in self.jobs[before:] if j["role"] == "produce" for k in j["units"]}
                    if n == 2:
                        self.assertEqual(made, {"mod-example"})
                        self.assertEqual(state["results"][0]["choice"]["missing"], ["rust"])
                    else:
                        self.assertEqual(made, set(item["manifest"]["units"]))
                        self.assertEqual(state["results"][0]["choice"]["missing"], ["cli","rust"])

    def test_mixed_images_preserve_all_independent_inputs(self):
        a, b = batch(1), batch(2)
        for item in (a, b):
            plan = item["plans"][0]
            plan["platform"] = "windows-arm64"
            plan["environment"] = snapshot(arch="aarch64")["identity"]
            plan["worker"]["repository"] = CM + "-build-windows-arm64"
        b["manifest"]["units"]["mod-example"]["files"]["mod-example"] = "6" * 64

        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            for row in entry["productions"]:
                if entry["plan"]["source"]["pr"] == 2:
                    row["snapshot"]["audit"]["ImageVersion"] = "20261213.244.1"
                    row["sha256"] = "6" * 64

        with patch.object(flow, "exchange", side_effect=self.exchange):
            first = flow.reserve(None, a)
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, collect))
            second = flow.reserve(None, b)
            self.assertTrue(flow.advance(None, b, second, 7, self.enqueue, collect))
            self.assertFalse(second["fallback"])
            self.assertEqual([p["role"] for p in self.jobs[3:]], ["produce", "accept"])
            self.assertEqual(list(self.jobs[3]["units"]), ["mod-example"])
            self.assertEqual({r["run"] for r in self.jobs[-1]["origins"]}, {1, 2, 4})
            self.assertEqual(set(second["results"][0]["choice"]["hits"]), {"cli"})
    def test_expired_artifact_is_rebuilt_but_a_forgery_stops(self):
        with patch.object(flow, "exchange", side_effect=self.exchange):
            a, b, c = batch(1), batch(2), batch(3)
            first = flow.reserve(None, a)
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, self.collect))
            host = next(p for p in self.ledger["producers"].values() if "host" in p["units"])
            lost = host["records"][0]["origin"]["id"]
            with patch.object(flow.execution, "verify_locations", return_value={lost}):
                second = flow.reserve(None, b)
            self.assertEqual(second["fallback"][0]["ids"], [lost])
            pending = [p for p in self.ledger["producers"].values() if p["phase"] == "dispatched"]
            self.assertEqual([list(p["units"]) for p in pending], [["host"]])
            self.assertTrue(flow.advance(None, b, second, 7, self.enqueue, self.collect))
            with patch.object(flow.execution, "verify_locations", side_effect=ValueError("bad digest")):
                with self.assertRaisesRegex(ValueError, "bad digest"):
                    flow.reserve(None, c)
            self.assertEqual(len(self.jobs), 4)

    def test_retest_inherits_only_programs_and_always_runs_selected_cases(self):
        with patch.object(flow, "exchange", side_effect=self.exchange):
            a, b = batch(1), batch(2)
            first = flow.reserve(None, a)
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, self.collect))
            b["plans"][0].update(reuse="retest")
            repeat = flow.reserve(None, b)
            self.assertTrue(flow.advance(None, b, repeat, 7, self.enqueue, self.collect))
            self.assertEqual(self.jobs[-1]["role"], "accept")
            self.assertEqual(len(self.jobs), 4)
            self.assertEqual(repeat["results"][0]["choice"]["hits"], {})
            self.assertEqual(repeat["results"][0]["choice"]["missing"], ["cli", "rust"])

    def test_owner_submits_all_requests_before_polling_and_never_resubmits(self):
        a = batch(1)
        with patch.object(flow, "exchange", side_effect=self.exchange):
            first = flow.reserve(None, a)

            def unavailable(*args):
                self.assertEqual(len(self.jobs), 2)
                raise TimeoutError()

            with self.assertRaises(TimeoutError):
                flow.advance(None, a, first, 7, self.enqueue, unavailable)
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, self.collect))
            self.assertEqual([p["role"] for p in self.jobs], ["produce", "produce", "accept"])
            info = flow.binding(next(iter(first["productions"].values())))
            revision = self.ledger["revision"]
            self.exchange(None, a["dispatch"], "attach", updates=[info])
            self.assertEqual(revision, self.ledger["revision"])
            info["run"]["id"] += 1
            with self.assertRaises(ValueError):
                self.exchange(None, a["dispatch"], "attach", updates=[info])

    def four_targets(self):
        data = batch(1)
        platforms = ["linux-x64","linux-arm64","windows-x64","windows-arm64"]
        default = data["plans"][0]
        data["plans"] = []
        for platform in platforms:
            if platform.startswith("windows"):
                environment = snapshot(arch="aarch64" if platform.endswith("arm64") else "x86_64")["identity"]
            else:
                environment = default["environment"]
                if platform.endswith("arm64"):
                    environment = dict(environment,runner="ubuntu-26.04-arm",host="aarch64-unknown-linux-gnu",
                                       target="aarch64-unknown-linux-gnu")
            data["plans"].append(dict(default,platform=platform,environment=environment,
                                      worker=dict(default["worker"],repository=CM+"-build-"+platform)))
        return data, platforms

    def test_verified_workspace_and_host_overlap_across_controller_restart(self):
        from concurrent.futures import ThreadPoolExecutor
        from threading import Barrier
        from readiness import CAPABILITY, workspace, waiting

        item = batch(1)
        item["manifest"]["execution"] = {CAPABILITY: digest("version")}
        stages = []
        overlap = Barrier(2, timeout=10)

        def collect(api, entry, actor, context):
            plan = entry["plan"]
            if plan["role"] == "produce" and "host" in plan["units"]:
                return
            if plan["role"] == "produce":
                stages.append("verified-tests")
            else:
                self.assertTrue(workspace(plan))
                self.assertTrue(context["workspace_only"])
                self.assertEqual(set(context["selected"]), item["manifest"]["units"].keys() - {"host"})
                self.assertEqual(stages, ["verified-tests"])
                stages.append("nextest")
                overlap.wait()
            self.collect(api, entry, actor, context)

        with patch.object(flow, "exchange", side_effect=self.exchange), ThreadPoolExecutor(1) as pool:
            work = flow.reserve(None, item)
            steps = work["tasks"][0]["steps"]
            tests = steps["produce-tests"]
            restore = steps["restore-tests"]
            self.assertFalse(waiting(tests, tests["needs"], [steps["produce-host"]]))
            self.assertEqual(waiting(restore, restore["needs"], [tests]),
                             ["busy:target/ci-workspace", "busy:target/cm-test-mods"])
            self.assertEqual(waiting(steps["nextest"], ["environment"]), ["restore-tests"])
            self.assertEqual(waiting(steps["native-smoke"], ["native-environment", "fixtures"]),
                             ["restore-host"])
            self.assertEqual(waiting(steps["package"], ["restore-host", "nextest"]), ["native-smoke"])
            self.assertFalse(flow.advance(None, item, work, 7, self.enqueue, lambda *_: None))
            self.assertEqual(len(self.jobs), 2)
            linking = pool.submit(overlap.wait)
            self.assertFalse(flow.advance(None, item, work, 7, self.enqueue, collect))
            linking.result()
            self.assertFalse(work["results"])
            self.assertTrue(work["previous_accepts"][0]["verified"])
            work = json.loads(json.dumps(work))
            self.assertFalse(flow.advance(None, item, work, 7, self.enqueue, collect))
            self.assertTrue(flow.advance(None, item, work, 7, self.enqueue, self.collect))
            self.assertEqual(len(self.jobs), 4)
            self.assertEqual(self.jobs[-1]["suites"], ["cli"])
            self.assertIn("host", self.jobs[-1]["units"])
            self.assertEqual(self.jobs[-1]["carry"]["report"], 999)
            result, = work["results"]
            self.assertEqual(result["choice"]["hits"]["rust"]["origin"]["run"], 3)
            self.assertEqual(result["choice"]["missing"], ["cli"])

    def test_writer_claims_wait_for_the_same_target_and_verified_inputs(self):
        from concurrent.futures import ThreadPoolExecutor
        from threading import Barrier, Event
        from readiness import steps, waiting
        table = steps(batch(1)["manifest"]["units"])
        compile_job = table["produce-tests"]
        restore = table["restore-tests"]
        check = table["nextest"]
        active = []
        claimed = Barrier(2, timeout=10)
        release = Event()

        def writer():
            active.append(compile_job)
            claimed.wait()
            self.assertTrue(release.wait(10))
            active.remove(compile_job)

        with ThreadPoolExecutor(1) as pool:
            writing = pool.submit(writer)
            claimed.wait()
            try:
                self.assertTrue(waiting(restore, restore["needs"], active))
                self.assertTrue(waiting(check, check["needs"], active))
                self.assertFalse(waiting(table["produce-host"], compile_job["needs"], active))
            finally:
                release.set()
            writing.result()
        self.assertFalse(waiting(restore, restore["needs"], active))
        self.assertTrue(waiting(check, check["needs"], [restore]))
        self.assertTrue(waiting(check, ["environment"]))
        self.assertTrue(waiting(check, ["restore-tests"]))
        self.assertFalse(waiting(check, check["needs"]))

    def test_partial_workspace_and_legacy_sources_cannot_start(self):
        from readiness import CAPABILITY, ready
        item = batch(1)
        with patch.object(flow, "exchange", side_effect=self.exchange):
            work = flow.reserve(None, item)
        task, = work["tasks"]
        complete = task["units"].keys() - {"host"}
        manifest = item["manifest"]
        self.assertFalse(ready(task, complete, {}, manifest))
        manifest["execution"] = {CAPABILITY: digest("version")}
        self.assertTrue(ready(task, complete, {}, manifest))
        for k in complete:
            self.assertFalse(ready(task, complete - {k}, {}, manifest))
        self.assertFalse(ready(task, complete, {"workspace":"already"}, manifest))
        self.assertFalse(ready(dict(task,policy=dict(task["policy"],inherit=False)), complete, {}, manifest))

    def test_stale_quick_and_cancelled_subscriber_leave_peer_and_grace_intact(self):
        from coordination import Ledger, GRACE
        from review import decision
        a, b = batch(1), batch(2)
        source = a["candidate"]["source"]
        a.update(quick=dict(id=81, attempt=1, merge_sha=source["sha"]),
                 route=dict(targets=[dict(platform="linux-x64", suites=["cli"], blocked_by=None)]))
        quick = dict(id=81, run_attempt=1, status="completed", conclusion="success",
                     referenced_workflows=[dict(sha=source["sha"], ref="refs/pull/1/merge",
                         path=CM + "/.github/workflows/cm-quick.yml@" + source["sha"])])
        newer = deepcopy(a)
        newer["candidate"]["source"].update(sha="7"*40, base_sha="9"*40)
        newer["quick"]["merge_sha"] = "7"*40
        result = [dict(plan=newer["plans"][0], verified=True)]
        self.assertEqual(decision(newer, newer["candidate"], quick, result), "stale")
        self.assertEqual(decision(a, a["candidate"], quick, result), "stale")
        self.assertEqual(decision(a, a["candidate"], quick, [dict(plan=a["plans"][0], verified=True)]),
                         "success")
        with patch.object(flow, "exchange", side_effect=self.exchange):
            first = flow.reserve(None, a)
            self.assertFalse(flow.advance(None, a, first, 7, self.enqueue, lambda *_: None))
            flow.reserve(None, b)
            flow.withdraw(None, 7, a["dispatch"], a["dispatch"])
            db = Ledger(self.ledger)
            self.assertEqual(len(db.producers), 2)
            peer = flow.consumer(b["plans"][0])
            now = self.now.timestamp() + GRACE
            for token, p in db.producers.items():
                self.assertEqual(set(p["subscribers"]), {peer})
                self.assertIsNone(db.cancel(token, 1, now, dict(id=p["run"],attempt=1,status="in_progress")))
            db.unsubscribe(peer, now)
            for token, p in db.producers.items():
                running = dict(id=p["run"], attempt=1, status="in_progress")
                self.assertIsNone(db.cancel(token, 1, now + GRACE - 1, running))
                self.assertEqual(db.cancel(token, 1, now + GRACE, running), p["run"])
            self.assertFalse(db.active)

    def test_failed_windows_assertion_keeps_linux_and_waits_for_delayed_peer(self):
        from review import decision
        data, platforms = self.four_targets()
        data.update(quick=dict(id=92,attempt=1),
                    route=dict(targets=[dict(platform=p, suites=["cli"], blocked_by=None) for p in platforms]))
        quick = dict(id=92, run_attempt=1, status="completed", conclusion="success")
        starts = []

        def inject(api, entry, actor, context):
            plan = entry["plan"]
            if plan["role"] == "accept":
                platform = plan["platform"]
                if platform == "linux-arm64" and platform not in starts:
                    starts.append(platform)
                    return
                if platform == "windows-arm64":
                    entry["attempts"][0].update(conclusion="failure", infrastructure=None)
                    entry.update(verified=False, error="assertion: test-example-lib-example")
                    return
            self.collect(api, entry, actor, context)

        with patch.object(flow, "exchange", side_effect=self.exchange):
            work = flow.reserve(None, data)
            self.assertFalse(flow.advance(None, data, work, 7, self.enqueue, inject))
            saved = deepcopy(work["results"][0])
            self.assertTrue(saved["verified"])
            self.assertTrue(flow.advance(None, data, work, 7, self.enqueue, inject))
            self.assertEqual(dict(saved, references=[]), work["results"][0])
            self.assertEqual([e["verified"] for e in work["results"]], [True, True, True, False])
            failed = work["results"][-1]
            self.assertIn("test-example-lib-example", failed["error"])
            self.assertEqual(self.jobs[failed["attempts"][0]["id"] - 1], failed["wire"])
            self.assertFalse(self.ledger["retries"])
            self.assertEqual([j["platform"] for j in self.jobs if j["role"] == "accept"], platforms)
            self.assertEqual(decision(data, data["candidate"], quick, work["results"]), "failure")

    def test_four_independent_submissions_before_delayed_receipt(self):
        data, platforms = self.four_targets()
        events = []
        def submit(api, plan):
            row = self.enqueue(api, plan)
            events.append(("submit", plan["platform"], plan["role"]))
            if row["id"] == 1:
                raise TimeoutError("响应丢失")
            return row
        def delayed(api, plan, actor):
            self.assertEqual(set(platforms),{p["platform"] for p in self.jobs})
            self.assertEqual(self.jobs[0], plan)
            events.append(("lookup",plan["platform"],plan["role"]))
            return None if sum(a=="lookup" for a,_,_ in events)==1 else dict(id=1,attempt=1,url="link")
        def observe(api, job, actor, context):
            self.assertEqual(set(platforms),{p["platform"] for p in self.jobs})
            events.append(("read",job["plan"]["platform"],job["attempts"][0]["id"]))
        with patch.object(flow, "exchange", side_effect=self.exchange),patch.object(flow,"lookup",side_effect=delayed):
            work=flow.reserve(None,data)
            for _ in range(3):
                self.assertFalse(flow.advance(None,data,work,7,submit,observe))
        self.assertEqual(len(self.jobs),8)
        self.assertEqual(len({j["request"] for j in self.jobs}),8)
        self.assertEqual([x[0] for x in events[:9]], ["submit"]*8+["lookup"])
        self.assertEqual(sum(x[0]=="lookup" for x in events),2)
        self.assertEqual(sum(x[0]=="read" and x[2]==1 for x in events),2)

    def test_accepts_are_all_submitted_before_first_lookup(self):
        data, _ = self.four_targets()
        def submit(api, plan):
            row = self.enqueue(api, plan)
            if row["id"] == 9:
                raise TimeoutError()
            return row
        reads = []
        def observe(api, job, actor, context):
            if job["plan"]["role"] == "accept":
                self.assertEqual(len(self.jobs),12)
                reads.append(job["attempts"][0]["id"])
            else:
                self.collect(api,job,actor,context)
        def find(api,plan,actor):
            self.assertEqual(len(self.jobs),12)
            self.assertEqual(self.jobs[8],plan)
            return None if not reads else dict(id=9,attempt=1,url="link")
        with patch.object(flow,"exchange",side_effect=self.exchange),patch.object(flow,"lookup",side_effect=find):
            work = flow.reserve(None,data)
            for _ in range(2):
                self.assertFalse(flow.advance(None,data,work,7,submit,observe))
        self.assertEqual(reads,[10,11,12,9,10,11,12])
        self.assertEqual(len(self.jobs),12)

    def test_trusted_snapshot_read_and_write_share_a_bound(self):
        repo = dict(full_name=CM)
        run = dict(id=50651660930, repository=repo, head_repository=repo, head_branch="main",
                   event="workflow_dispatch", actor=dict(id=reservation.ACTOR), path=reservation.PATH,
                   run_attempt=1, head_sha="a"*40, display_title="CM reserve " + "b"*64)
        state = dict(empty(), revision=1968, audit=[""])
        snapshot = dict(format=2, run=run["id"], sha=run["head_sha"], ticket="b"*64,
                        state=state, digest=digest(state))
        # 17375879653 的解压字节数。用等长样本保留原始账本和审计记录。
        state["audit"][0] = "x" * (8_445_859 - len(reservation.snapshot_bytes(snapshot)))
        snapshot["digest"] = digest(state)
        raw = reservation.snapshot_bytes(snapshot)
        self.assertEqual(len(raw),8_445_859)
        buf = io.BytesIO()
        with zipfile.ZipFile(buf,"w",compression=zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("reservation.json",raw)
        data = buf.getvalue()
        item = dict(name="cm-coordination", id=17375879653, workflow_run=dict(id=run["id"],head_sha=run["head_sha"]),
                    expired=False, size_in_bytes=len(data), digest="sha256:"+hashlib.sha256(data).hexdigest())
        def read(path, binary):
            self.assertTrue(binary)
            self.assertEqual(path,reservation.BASE+"/artifacts/17375879653/zip")
            return data
        self.assertEqual(reservation.SNAPSHOT_LIMIT,32 << 20)
        self.assertEqual(reservation.receipt(read,run,item),snapshot)
        with self.assertRaisesRegex(ValueError,"工件清单"):
            reservation.decode(data,item,"reservation.json")
        with self.assertRaisesRegex(ValueError,"非协调"):
            reservation.receipt(read,dict(run,head_branch="ci-test"),item)
        with self.assertRaisesRegex(ValueError,"传输摘要"):
            reservation.receipt(read,run,dict(item,digest="sha256:"+"0"*64))
        with patch.object(reservation,"SNAPSHOT_LIMIT",len(raw)-1):
            with self.assertRaisesRegex(ValueError,"工件清单"):
                reservation.receipt(read,run,item)
            with self.assertRaisesRegex(ValueError,"停止发布"):
                reservation.snapshot_bytes(snapshot)

    def test_latest_uses_write_time_across_pages_and_isolates_forked_history(self):
        base = self.now
        rows = [
            dict(
                name="cm-coordination",
                id=n + 1,
                expired=False,
                workflow_run=dict(id=n + 1, head_branch="main"),
                created_at=(base - timedelta(seconds=n)).isoformat(),
            )
            for n in reversed(range(101))
        ]

        def read(path):
            if "/runs/" in path:
                return {"id": int(path.split("/")[-1])}
            page = int(path.split("=")[-1])
            return dict(total_count=101, artifacts=rows[100 * (page - 1) : 100 * page])

        state = dict(revision=27)
        row = dict(run=1, sha="a" * 40, digest=digest(state), state=state)
        with patch.object(reservation, "trusted", return_value=True), patch.object(
            reservation, "receipt", return_value=row
        ) as decoded:
            isolated = reservation.latest(read)
            self.assertEqual(isolated["quarantined"]["run"], 1)
            self.assertFalse(isolated["active"])
            self.assertEqual(decoded.call_args.args[1]["id"], 1)
            row["format"] = 2
            self.assertEqual(reservation.latest(read), state)
            row["format"] = 3
            with self.assertRaisesRegex(ValueError, "版本"):
                reservation.latest(read)
            row["format"] = 2
            rows[-1]["created_at"] = rows[-2]["created_at"]
            with self.assertRaisesRegex(ValueError, "无法确定"):
                reservation.latest(read)
            rows[-1] = rows[0]
            with self.assertRaisesRegex(ValueError, "重复"):
                reservation.latest(read)
            rows.pop()
            with self.assertRaisesRegex(ValueError, "缺页"):
                reservation.latest(read)

    def test_transient_read_after_dispatch_does_not_retry_posts_or_permissions(self):
        path = "repos/org/name/actions/runs/42"

        def error(code):
            return subprocess.CalledProcessError(1, ["gh"], stderr=f"gh: hidden (HTTP {code})".encode())

        with contextlib.redirect_stderr(io.StringIO()) as output:
            with patch(
                "subprocess.run",
                side_effect=[error(404), error(503), subprocess.CompletedProcess([], 0, stdout=b'{"id":42}')],
            ) as send, patch.object(queries.time, "sleep") as wait:
                self.assertEqual(monitor.api(path), {"id": 42})
                self.assertEqual((send.call_count, wait.call_count), (3, 2))
            for code, body in ((401, None), (403, None), (503, {}), (404, {}), (422, None)):
                with patch("subprocess.run", side_effect=error(code)) as send:
                    with self.assertRaises(subprocess.CalledProcessError):
                        monitor.api(path, body)
                    self.assertEqual(send.call_count, 1)
            with patch("subprocess.run", side_effect=error(503)) as send, patch.object(queries.time, "sleep"):
                with self.assertRaises(subprocess.CalledProcessError):
                    monitor.api(path)
                self.assertEqual(send.call_count, 5)
        self.assertNotIn("hidden", output.getvalue())

    @staticmethod
    def mbx(item):
        p, = item["plans"]
        p.update(pipeline="mbx", sccache_version=None,
                 mbx=dict(version=Path(__file__).with_name("mbx-version.txt").read_text().strip(),
                          toolchain=p["toolchain"], generation="g1"))
        p["worker"]["repository"] += "-mbx"
        return item

    def test_one_push_can_finish_either_lane_without_withdrawing_the_other(self):
        standard = batch(1)
        experimental = self.mbx(batch(1))
        control = standard["dispatch"]
        with patch.object(flow, "exchange", side_effect=self.exchange):
            for item in [standard, experimental]:
                flow.reserve(None, item)
            flow.withdraw(None, 7, control, control, pipeline="standard")
            self.assertFalse(self.ledger["consumers"][flow.consumer(standard["plans"][0])]["active"])
            self.assertTrue(self.ledger["consumers"][flow.consumer(experimental["plans"][0])]["active"])
            flow.withdraw(None, 7, control, control, pipeline="mbx")
            self.assertTrue(all(not row["active"] for row in self.ledger["consumers"].values()))

    def test_mixed_batch_rejected_before_reservation_and_lanes_never_share(self):
        standard = batch(1)
        experimental = self.mbx(batch(2))
        with patch.object(flow, "exchange", side_effect=self.exchange):
            for extra in (standard, experimental):
                with self.assertRaisesRegex(ValueError, "流水线"):
                    flow.reserve(None, dict(standard, plans=standard["plans"] + extra["plans"]))
            self.assertFalse(self.events)
            for item in (standard, experimental):
                work = flow.reserve(None, item)
                self.assertTrue(flow.advance(None, item, work, 7, self.enqueue, self.collect))
                self.assertFalse(work["results"][0]["choice"]["hits"])
            self.assertEqual([p["pipeline"] for p in self.jobs], ["standard"] * 3 + ["mbx"] * 3)

    def test_ordinary_main_and_pull_requests_share_both_directions(self):
        def ordinary(number):
            b = batch(number)
            p = b["plans"][0]
            p["source"].update(sha=p["dispatch"]["sha"], pr=None, base_ref=None, base_sha=None, head_sha=None)
            b["candidate"].update(ref="refs/heads/main")
            b["manifest"]["sha"] = p["dispatch"]["sha"]
            b["test_templates"] = {p["platform"]: p["worker"]["sha256"]}
            p["worker"].update(branch="main", sha256="0" * 64)
            p.update(purpose="push")
            return b

        with patch.object(flow, "exchange", side_effect=self.exchange):
            for creator, consumer in ((batch(1), ordinary(2)), (ordinary(3), batch(4)),
                                      (self.mbx(batch(1)), self.mbx(ordinary(2))),
                                      (self.mbx(ordinary(3)), self.mbx(batch(4)))):
                self.ledger = empty()
                self.jobs = []
                original = flow.reserve(None, creator)
                self.assertTrue(flow.advance(None, creator, original, 7, self.enqueue, self.collect))
                following = flow.reserve(None, consumer)
                self.assertTrue(flow.advance(None, consumer, following, 7, self.enqueue, self.collect))
                self.assertEqual(len(self.jobs), 3)
                result = following["results"][0]
                self.assertTrue(result["inherited"])
                self.assertFalse(result["attempts"])
                self.assertEqual(
                    result["programs"]["host"]["origin"]["worker"], creator["plans"][0]["worker"]
                )
                self.assertEqual(result["plan"]["worker"], consumer["plans"][0]["worker"])
                self.assertEqual(len(result["choice"]["hits"]), 2)

    def test_empty_receipt_after_success_reads_same_run_without_resubmitting(self):
        sent = []
        requests = []
        control = batch(1)["dispatch"]
        run = dict(id=50050065455, status="completed", conclusion="success", head_sha=control["sha"])
        item = {"id": 17113882362}
        def api(path, body=None):
            if body:
                sent.append(reservation.unpack(body["inputs"]["plan"]))
                return {"workflow_run_id": run["id"]}
            if path.endswith("/artifacts"):
                requests.append(path)
                return {"artifacts": [item] if len(requests) == 3 else []}
            return run
        def check(actual, observed, artifact):
            self.assertEqual((actual, observed, artifact), (api, run, item))
            return dict(format=2, ticket=sent[0]["ticket"])
        with patch.object(reservation.time, "sleep") as pause, patch.object(reservation, "receipt", side_effect=check):
            reservation.exchange(api, control, "expire", updates=[])
            self.assertEqual((len(sent), len(requests), len(set(requests)), pause.call_count), (1, 3, 1, 2))
            with self.assertRaisesRegex(TimeoutError, "禁止重复"):
                reservation.exchange(api, control, "expire", updates=[])
            self.assertEqual((len(sent), len(requests)), (2, 8))
            with self.assertRaisesRegex(ValueError, "冲突"):
                reservation.completed_receipt(lambda path: {"artifacts": [item, item]}, run)

    def test_new_receipt_download_keeps_the_first_artifact_and_one_wait_budget(self):
        run = dict(id=50096655724)
        item = dict(id=17136926917)
        missing = subprocess.CalledProcessError(1, ["gh"], stderr=b"HTTP 404")
        page = {"artifacts": [item]}
        with patch.object(reservation.time, "sleep") as pause, patch.object(
            reservation, "receipt", side_effect=[missing, missing, {"run": run["id"]}]
        ) as get:
            api = unittest.mock.Mock(side_effect=[{"artifacts": []}, page])
            self.assertEqual(reservation.completed_receipt(api, run), {"run": run["id"]})
            self.assertEqual(api.call_count, 2)
            self.assertEqual([c.args for c in get.call_args_list], [(api, run, item)] * 3)
            self.assertEqual([c.args[0] for c in pause.call_args_list], [2, 5, 10])
        with patch.object(reservation.time, "sleep"), patch.object(
            reservation, "receipt", side_effect=missing
        ) as get:
            api = unittest.mock.Mock(side_effect=[{"artifacts": []}, page])
            with self.assertRaisesRegex(TimeoutError, "禁止重复"):
                reservation.completed_receipt(api, run)
            self.assertEqual((api.call_count, get.call_count), (2, 4))
        for error in (subprocess.CalledProcessError(1, ["gh"], stderr=b"HTTP 403"), ValueError("摘要")):
            with patch.object(reservation, "receipt", side_effect=error) as get:
                with self.assertRaises(type(error)):
                    reservation.completed_receipt(lambda _: page, run)
                get.assert_called_once()

    def test_busy_queue_waits_for_original_run_without_reissuing(self):
        caller = batch(1)["dispatch"]

        def poll(path, body=None):
            if body is not None:
                sent.append(body["inputs"]["plan"])
                return dict(workflow_run_id=run_id)
            if path.endswith("/artifacts"):
                return dict(artifacts=[{}])
            self.assertTrue(path.endswith(f"/{run_id}"))
            phase = "queued" if clock[0] < start else "in_progress" if clock[0] < finish else "completed"
            return dict(id=run_id, status=phase, conclusion="success", head_sha=caller["sha"])

        def sleep(seconds):
            clock[0] += seconds

        def ack(*args):
            return dict(ticket=reservation.unpack(sent[0])["ticket"], format=2)

        for run_id, start, finish, timeout in (
            (49602888771, 1500, 1514, None),
            (50673563268, 1845, 1864, None),
            (50674873740, 1941, 1955, None),
            (81, 2701, 2720, 2700),
            (82, 30, 391, 390),
        ):
            sent, clock = [], [0]
            with (
                self.subTest(run=run_id),
                patch.object(reservation.time, "monotonic", side_effect=lambda: clock[0]),
                patch.object(reservation.time, "sleep", side_effect=sleep),
                patch.object(reservation, "receipt", side_effect=ack),
            ):
                if timeout is None:
                    reservation.exchange(poll, caller, "leave", control=caller)
                    self.assertGreaterEqual(clock[0], finish)
                else:
                    with self.assertRaisesRegex(TimeoutError, "等待登记超时"):
                        reservation.exchange(poll, caller, "leave", control=caller)
                    self.assertEqual(clock[0], timeout)
                self.assertEqual(len(sent), 1)

    def test_late_experiment_failure_preserves_the_standard_verdict(self):
        standard, trial = batch(1), self.mbx(batch(1))
        def fail(api, job, actor, context):
            if job["plan"]["role"] == "produce":
                self.collect(api, job, actor, context)
            else:
                job["attempts"][-1].update(conclusion="failure", infrastructure="network")
                job.update(verified=False, error="network")
        with patch.object(flow, "exchange", side_effect=self.exchange):
            slow = flow.reserve(None, trial)
            fast = flow.reserve(None, standard)
            self.assertTrue(flow.advance(None, standard, fast, 7, self.enqueue, self.collect))
            verdict = deepcopy(fast["results"])
            self.assertTrue(verdict[0]["verified"])
            self.assertTrue(flow.advance(None, trial, slow, 7, self.enqueue, fail))
            self.assertFalse(slow["results"][0]["verified"])
            self.assertEqual(len(slow["results"][0]["attempts"]), 1)
            self.assertEqual(verdict, fast["results"])
            self.assertNotIn("retry-accept", self.events)

    def test_acceptance_spends_remaining_infrastructure_budget_once(self):
        with patch.object(flow, "exchange", side_effect=self.exchange):

            def failed(api, job, actor, context):
                if job["plan"]["role"] == "produce":
                    self.collect(api, job, actor, context)
                else:
                    job["attempts"][-1].update(conclusion="failure", infrastructure="network")
                    job["verified"] = False

            for spent in (False, True):
                self.ledger = empty()
                self.jobs = []
                a = batch(1)
                state = flow.reserve(None, a)
                key = flow.consumer(a["plans"][0])
                if spent:
                    self.ledger["retries"][key] = "production"
                self.assertEqual(flow.advance(None, a, state, 7, self.enqueue, failed), spent)
                if not spent:
                    self.assertTrue(flow.advance(None, a, state, 7, self.enqueue, failed))
                result = state["results"][0]
                self.assertFalse(result["verified"])
                self.assertEqual(len(result["attempts"]), 1 if spent else 2)
                self.assertEqual(
                    [p["generation"] for p in self.jobs if p["role"] == "accept"], [1] if spent else [1, 2]
                )
                self.assertEqual(len(self.ledger["retries"]), 1)

    def test_slow_remote_is_inspected_but_never_replaced_by_time(self):
        for target, (period, threshold) in monitor.PROBES.items():
            attempt = dict(id=44, attempt=1)
            run = dict(id=44, run_attempt=1, status="in_progress")
            observations = []

            def jobs(path):
                observations.append(path)
                return dict(jobs=[dict(id=999, status="in_progress", run_id=44, run_attempt=1, steps=[])])

            monitor.observe(jobs, "run", run, attempt, target, 10)
            self.assertEqual(attempt["observation"]["next"], 10 + period)
            monitor.observe(jobs, "run", run, attempt, target, 9 + threshold)
            self.assertFalse(observations)
            monitor.observe(jobs, "run", run, attempt, target, 10 + threshold)
            self.assertEqual(observations, ["run/attempts/1/jobs"])
            self.assertEqual(attempt["observation"]["inspections"], 1)
            self.assertNotIn("conclusion", attempt)
            with self.assertRaises(ValueError):
                monitor.observe(jobs, "run", dict(run, run_attempt=2), attempt, target, 12 + threshold)

    def test_mismatched_ledger_is_rejected(self):
        request = dict(caller=batch(1)["dispatch"], action="leave", control=batch(1)["dispatch"])
        request["ticket"] = digest(request)
        with self.assertRaises(ValueError):
            reservation.commit(empty(), request, 1, "x" * 40, 0)
        request["action"] = "unknown"
        with self.assertRaises(ValueError):
            reservation.commit(empty(), request, 1, "c" * 40, 0)


if __name__ == "__main__":
    unittest.main()
