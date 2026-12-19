"""回放申请、派发、发布、断点恢复和收尾，不需要外部令牌。"""

from copy import deepcopy
from datetime import datetime, timezone, timedelta
import json
from pathlib import Path
import sys
import unittest
import subprocess
import contextlib
import io
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from catalog import CM
from coordination import empty
import flow
import monitor
import queries
import reservation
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
            for creator, consumer in ((batch(1), ordinary(2)), (ordinary(3), batch(4))):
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
        sent = []
        clock = [0]
        caller = batch(1)["dispatch"]

        def poll(path, body=None):
            if body is not None:
                sent.append(body["inputs"]["plan"])
                return dict(workflow_run_id=49602888771)
            if path.endswith("/artifacts"):
                return dict(artifacts=[{}])
            self.assertTrue(path.endswith("/49602888771"))
            phase = "queued" if clock[0] < 1500 else "in_progress" if clock[0] < 1514 else "completed"
            return dict(id=49602888771, status=phase, conclusion="success", head_sha=caller["sha"])

        def sleep(seconds):
            clock[0] += seconds

        def ack(*args):
            return dict(ticket=reservation.unpack(sent[0])["ticket"], format=2)

        with patch.object(reservation.time, "monotonic", side_effect=lambda: clock[0]), patch.object(
            reservation.time, "sleep", side_effect=sleep
        ), patch.object(reservation, "receipt", side_effect=ack):
            reservation.exchange(poll, caller, "leave", control=caller)
        self.assertEqual(len(sent), 1)
        self.assertGreaterEqual(clock[0], 1514)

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
