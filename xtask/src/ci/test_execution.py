"""历史按最新相关尝试核验。强制样本只统计不同的真实执行。"""

from datetime import datetime, timezone, timedelta
import unittest

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import execution
import bundles
from test_environment import snapshot
from review import digest
import witness
import json


class Execution(unittest.TestCase):
    def test_retest_must_have_real_execution_on_the_third_machine(self):
        source = snapshot(image="20261216.100.1")
        plan = dict(environment=source["identity"], platform="windows-x64", pipeline="standard")
        inputs = {"environment": source["audit"]}
        unit = dict(starts=1, exit=0, counts=dict(passed=1, unrun=0, filtered=0), failures=[],
                    selection=["one"], fingerprint=digest(inputs), inputs=inputs)
        cli = dict(unit, action="executed", status="passed")
        report = dict(environments={"worker": source}, rust_tests=[unit], suites={"cli": cli})
        where = dict(created=self.now.isoformat(), expires=(self.now + timedelta(days=1)).isoformat(),
                     run=101, attempt=1)
        keys = dict(rust="r", cli="c")
        facts = execution.facts(plan, report, where, None, keys)
        self.assertTrue(all(r["snapshot"] == source and r["origin"]["run"] == 101 for r in facts.values()))
        cli.update(starts=0, action="reused")
        with self.assertRaisesRegex(ValueError, "继承"):
            execution.facts(plan, report, where, None, keys)

    def test_migrate_without_extending_or_rewriting(self):
        source = snapshot()
        plan = dict(environment=source["identity"], platform="windows-x64", pipeline="standard")
        fp = witness.fingerprint(2, {"rustc": "1.95.0"}, {})
        row = dict(fingerprint=fp, sha256="8" * 64, size=91, action="compiled")
        original = dict(row, key="host", origin=dict(name="host", expires="2026-12-12T00:00:00Z"))
        report = dict(programs=dict(host=row), environments=dict(worker=source),
                      build_inputs={"host": dict(inputs={"rustc": "1.95.0"}, unknown=[], version=2)})
        manifest = {"units": {"host": {"files": {}}}}
        old = json.dumps([original, report])
        inputs = {"environment": {"python": "3.13.1"}}
        cli = dict(key="abc", name="cli", fingerprint=digest(inputs), origin={"name": "test-report"})
        tests = dict(suites=dict(cli=dict(inputs=inputs, fingerprint=digest(inputs))))
        new = dict(snapshot=source, fingerprint="c" * 64)
        for attempt in range(2):
            host = execution.migrate(original, report, plan, manifest)
            self.assertEqual(host["origin"], original["origin"])
            self.assertEqual(host["fingerprint"], fp)
            trial = execution.migrate(cli, tests, plan, manifest)
            self.assertEqual([k for k, r in dict(host=host, cli=trial, rust=new).items() if not r],
                             [] if attempt else ["cli"])
            self.assertEqual(json.dumps([original, report]), old)
            tests = dict(tests, environments={"worker": source})
        bad = dict(original, fingerprint="a" * 64)
        with self.assertRaisesRegex(ValueError, "清单"):
            execution.migrate(bad, report, plan, manifest)
        self.assertIsNone(execution.migrate(original, dict(report, environments={}), plan, manifest))

    def test_untrusted_artifacts_stop_before_restore(self):
        from test_flow import batch
        plan = batch(1)["plans"][0]
        worker = plan["worker"]
        source = dict(worker=worker, repository=worker["repository"], platform=plan["platform"],
                      source=plan["source"], pipeline="standard", plan="9" * 64)
        for bad in (dict(source, pipeline="mbx"), dict(source, worker=dict(worker, path="untrusted")),
                    dict(source, repository=source["repository"] + "-mbx")):
            with self.assertRaisesRegex(ValueError, "流水线"):
                execution.verify_locations(None, [{"origin": bad}], self.now, plan=plan)
        author = "test-cargo-cm-test-author"
        row = {"restored": None, "fingerprint": {"unknown": []}, "sha256": "b" * 64}
        test = dict(row, nextest={"unit": {"helper": {"sha256": "a" * 64}}})
        with self.assertRaisesRegex(ValueError, "辅助程序"):
            bundles.partition({"programs": {author: test, "aux-cargo-cm": row}})
        with self.assertRaisesRegex(ValueError, "同源"):
            bundles.partition({"programs": {author: test}})

    def setUp(self):
        self.now = datetime(2026, 12, 1, tzinfo=timezone.utc)
        self.keys = {
            name: str(n) * 64
            for n, name in enumerate(("cli", "extensions", "budget", "translation", "resume"))
        }
        self.history = {key: [self.good(name, key)] for name, key in self.keys.items()}

    def good(self, name, key):
        return dict(
            name=name,
            key=key,
            complete=True,
            status="passed",
            fingerprint="f" * 64,
            origin=dict(repository="repo", run=19, attempt=1, id=777),
            created=self.now.isoformat(),
            expires=(self.now + timedelta(days=1)).isoformat(),
        )

    def test_latest_result_and_missing_page(self):
        key = self.keys["budget"]
        old = self.history[key][0]
        for failure in [
            dict(old, status=reason) for reason in ("failed", "cancelled", "pending", "interrupted")
        ] + [
            dict(old, complete=False),
            dict(old, key="irrelevant"),
            {},
            dict(old, expires=self.now.isoformat()),
        ]:
            self.history[key] = [failure, old]
            reuse, missing = execution.select(self.keys, self.history, self.now)
            self.assertEqual(missing, {"budget": 1})
            self.assertEqual(len(reuse), 4)
        with self.assertRaises(ValueError):
            execution.select({}, self.history, self.now)

    def test_required_repetitions_and_package(self):
        key = self.keys["cli"]
        first = self.history[key][0]
        duplicate = dict(first)
        second = dict(first, origin=dict(first["origin"], attempt=2))
        hit, missing = execution.select({"cli": key}, {key: [second, first, duplicate]}, self.now, repeats=3)
        self.assertEqual(len(hit["cli"]), 2)
        self.assertEqual(missing, {"cli": 1})
        self.assertEqual(execution.stages({"stages": ["test", "smoke"]}, {"missing": []}), ([], []))
        self.assertEqual(
            execution.stages({"stages": ["test", "smoke"]}, {"missing": ["rust"]}),
            (["setup", "compile", "test", "report"], []),
        )
        self.assertEqual(
            execution.stages({"stages": ["test", "smoke"]}, {"missing": ["budget"]})[1], ["budget"]
        )

    def test_omissions_and_empty_results_do_not_count(self):
        selected = {"rust": "a" * 64}
        for row in [
            dict(starts=0, exit=0),
            dict(starts=1, exit=0, counts=dict(passed=0)),
            dict(starts=1, exit=0, counts=dict(passed=1, unrun=1)),
        ]:
            with self.assertRaises(ValueError):
                execution.facts({}, {"rust_tests": [row]}, None, None, selected)

    def test_old_success_cannot_cover_new_cancellation(self):
        state = {"executions": self.history}
        execution.begin(state, "one", self.keys, 10)
        execution.begin(state, "two", self.keys, 20)
        execution.finish(state, "one", {n: self.good(n, k) for n, k in self.keys.items()})
        self.assertEqual(execution.select(self.keys, state["executions"], self.now)[0], {})
        self.assertEqual(execution.select(self.keys, self.history, self.now, force=self.keys)[0], {})

    def test_execution_changes_do_not_change_other_scopes(self):
        item = dict(
            plan=dict(
                environment={"runner": "windows-2025"}, worker=dict(sha256="c" * 64), toolchain="1.95.0"
            ),
            policy={"scope": "scope"},
            scripts={"cli": "a", "rust": "b", "budget": "c"},
        )
        programs = {key: {"sha256": key} for key in ("host", "mod-tool", "test-a")}
        initial = execution.requests(item, programs)
        for change, affected in [
            ("host", {"budget", "cli"}),
            ("test-a", {"rust"}),
            ("mod-tool", {"rust", "budget"}),
        ]:
            newer = execution.requests(item, {**programs, change: {"sha256": "changed"}})
            self.assertEqual({key for key in initial if initial[key] != newer[key]}, affected)
        changed = execution.requests(dict(item, scripts=dict(item["scripts"], budget="edited")), programs)
        self.assertEqual({key for key in initial if initial[key] != changed[key]}, {"budget"})

    def test_python_changes_only_consumers(self):
        source, target = snapshot(), snapshot(image="20261213.340.1")
        target["tools"]["python"]["value"] = "3.14.0"
        target["tools"]["browser"] = {"value": "99"}
        target["tools"]["msvc"]["value"] = None
        plan = dict(environment=source["identity"], dispatch=dict(sha="a" * 40),
                    platform="windows-x64", pipeline="standard")
        hits = {name: {"snapshot": source} for name in ("cli", "rust")}
        rows = execution.recheck(dict(plan=plan), hits, {"worker": target})
        self.assertEqual(rows["rust"]["missing"], [])
        self.assertEqual(rows["cli"]["missing"], ["python"])
        source["tools"]["vcruntime140.dll"] = {"value": "0" * 64}
        target["tools"]["vcruntime140.dll"] = {"value": "1" * 64}
        hits["rust"]["libraries"] = ["vcruntime140.dll"]
        self.assertEqual(execution.recheck(dict(plan=plan), hits, {"worker": target})["rust"]["missing"],
                         ["vcruntime140.dll"])
        del hits["rust"]["libraries"]
        hits["rust"]["consumed"] = ["ImageVersion"]
        self.assertEqual(execution.recheck(dict(plan=plan), hits, {"worker": target})["rust"]["missing"],
                         ["input.ImageVersion"])
        self.assertEqual(execution.recheck(dict(plan=plan), hits, {}), {})


if __name__ == "__main__":
    unittest.main()
