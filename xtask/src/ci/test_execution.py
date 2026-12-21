"""历史按最新相关尝试核验。强制样本只统计不同的真实执行。"""

from datetime import datetime, timezone, timedelta
import hashlib
import unittest
from unittest.mock import patch

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import execution
import bundles
import compatibility
import environment
import lineage
from test_environment import snapshot
from review import digest
import witness
import json


class Execution(unittest.TestCase):
    def test_manual_auto_read_and_retest_write_are_separate(self):
        plan = dict(purpose="manual", dispatch={"run_id":1,"attempt":1})
        task = dict(plan=plan, policy=dict(inherit=True))
        keys = {"cli":self.keys["cli"]}
        with patch.object(execution, "requests", return_value=keys):
            hit = execution.decision(task, {}, self.history, self.now)
            self.assertEqual(set(hit["hits"]), {"cli"})
            task["policy"]["inherit"] = False
            missed = execution.decision(task, {}, self.history, self.now)
            self.assertEqual(missed["missing"], ["cli"])
            self.assertNotEqual(missed["keys"]["cli"], keys["cli"])

    def test_author_inputs_and_release_cannot_inherit_clean_cli(self):
        base = dict(platform="linux-x64", purpose="pr", reuse="auto", line="main",
                    dispatch=dict(sha="c"*40, run_id=41, attempt=1))
        keys = {"rust": "a" * 64, "cli": "b" * 64}
        history = {key: [self.good(name, key)] for name, key in keys.items()}

        def check(plan, changed, expected):
            policy = execution.author_validation(plan, dict(author_inputs=changed))
            task = dict(plan=plan, policy=dict(inherit=True), author_validation=policy)
            with patch.object(execution, "requests", return_value=keys):
                result = execution.decision(task, {}, history, self.now)
            self.assertEqual(result["missing"], expected)
            self.assertEqual(set(result["hits"]), keys.keys() - set(expected))
            return policy

        self.assertFalse(check(base, [], [])["cold_required"])
        for reason in ("sdk", "dependency", "template", "tool"):
            self.assertEqual(check(base, [reason], ["cli"])["inputs"], [reason])
            check(dict(base, platform="linux-arm64"), [reason], [])
        paired = check(base, ["cache", "template"], ["cli", "rust"])
        self.assertEqual(paired["comparison"], ["auto", "cold"])
        self.assertTrue(paired["cold_required"])
        self.assertTrue(check(dict(base, line="release/0.1"), [], ["cli", "rust"])["cold_required"])
        for mode in ("auto", "retest", "rebuild", "clean", "cold"):
            policy = check(dict(base, purpose="manual", reuse=mode), [], [] if mode == "auto" else ["cli", "rust"])
            self.assertEqual(policy["cold_required"], mode == "cold")
        self.assertTrue(all(r[0]["status"] == "passed" for r in history.values()))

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

    def test_runtime_scripts_invalidate_rust_with_identical_programs(self):
        # #48 的 50517022124 曾沿用 #47 的 17320074960。程序没变，两份断言都变了。
        before = {
            "xtask/src/ci/test_author_deps.py": "9128b0dbecf1416ff3ad8439fd7b769bda1d2f134bbdded3ce143003b4ae30c0",
            "xtask/src/ci/test_flow.py": "4374bc3e0b1a3bf9cd004d712ec64e5c32bfb9a03dfe557eb25cdf3ace7f9c4d",
        }
        after = {
            "xtask/src/ci/test_author_deps.py": "d47f3b7e2dfed3d129e912671ab7411fa6b552bdac1db0d35ec1786e834ec7bc",
            "xtask/src/ci/test_flow.py": "e1769189b6b95282b973549e35b9ba6c27a599d0f4cf6d864bcb0e524faf5a50",
        }
        plan = dict(stages=["test"], platform="linux-x64", environment={},
                    worker=dict(sha256="c" * 64), toolchain="1.95.0")
        programs = {"host":dict(sha256="1"*64), "test-xtask-bin-xtask":dict(sha256="2"*64)}

        def keys(files):
            scripts = execution.sources(plan, dict(execution=files))
            scripts["budget"] = "unchanged"
            return execution.requests(dict(plan=plan, policy=dict(scope="same"), scripts=scripts), programs)

        original = keys(before)
        history = {key: [self.good(name, key)] for name, key in original.items()}
        self.assertEqual(keys(dict(reversed(list(before.items())))), original)
        self.assertEqual(keys({**before, "docs/test_flow.py": "d"*64}), original)
        variants = [before | {k: v} for k, v in after.items()]
        for changed in [after, *variants, {}, before | {"xtask/src/ci/fixtures/input.json": "a"*64},
                        before | {"xtask/src/ci/flow.py": "b"*64}]:
            hits, missing = execution.select(keys(changed), history, self.now)
            self.assertEqual(set(hits), {"budget"})
            self.assertEqual(missing, {"rust": 1})
        self.assertFalse(execution.select(original, history, self.now)[1])

    def test_nextest_group_and_timeout_only_expire_rust(self):
        config = ".config/nextest.toml"
        base = (Path(__file__).resolve().parents[3] / config).read_bytes()
        plan = dict(stages=["test"], platform="windows-x64", environment={},
                    worker=dict(sha256="c" * 64), toolchain="fixture")
        programs = {"host": dict(sha256="1" * 64), "test-unit-lib-unit": dict(sha256="2" * 64)}

        def keys(data):
            manifest = {config: hashlib.sha256(data).hexdigest()}
            scripts = execution.sources(plan, dict(execution=manifest))
            scripts.update(cli="same", budget="same")
            return execution.requests(dict(plan=plan, policy=dict(scope="same"), scripts=scripts), programs)

        original = keys(base)
        history = {key: [self.good(name, key)] for name, key in original.items()}
        self.assertFalse(execution.select(original, history, self.now)[1])
        for field, old, new in [
            ("group", b"max-threads = 2", b"max-threads = 1"),
            ("timeout", b'period = "30s"', b'period = "31s"'),
        ]:
            with self.subTest(field=field):
                self.assertEqual(base.count(old), 1)
                updated = keys(base.replace(old, new))
                hits, missing = execution.select(updated, history, self.now)
                self.assertEqual(set(hits), {"cli", "budget"})
                self.assertEqual(missing, {"rust": 1})
                self.assertNotEqual(original["rust"], updated["rust"])
                print(f"M1-11 4.2 {field} rust={original['rust']} -> {updated['rust']} unchanged=cli,budget")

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

    def test_incomplete_python_cannot_be_an_unobserved_full_hit(self):
        task = dict(plan=dict(environment={}, worker=dict(sha256="a" * 64), toolchain="1.95.0"),
                    policy={"inherit": True, "scope": "pr"}, scripts={"cli": "c", "rust": "r"},
                    environment_policy={"enabled": True})
        keys = execution.requests(task, {})
        source = snapshot()
        history = {k: [dict(self.good(n, k), snapshot=source)] for n, k in keys.items()}
        self.assertEqual(execution.decision(task, {}, history, self.now)["missing"], [])
        for version in (None, "3.15", "3.15.0rc1", "3.15.2+local"):
            source["tools"]["python"]["value"] = version
            self.assertEqual(execution.decision(task, {}, history, self.now)["missing"], ["cli"])


class PythonSmoke(unittest.TestCase):
    def setUp(self):
        self.rules, self.basis = compatibility.trusted("a" * 40)

    def test_macos_arm64_both_directions_in_the_failed_batch(self):
        # 两次成功作业各自执行的集合。仅回放环境判定，不修改原始执行证据。
        sample = json.loads((Path(__file__).parent / "fixtures/macos-python-patches.json").read_bytes())
        plan = sample["plan"]
        first, second = sample["runs"]

        def measured(row):
            return dict(format=1, identity=sample["identity"], metrics={"collections": 1},
                        audit={"ImageVersion": row["image"]},
                        tools={"python": environment.value(row["python"], "python runtime")})

        for old, new in ((second, first), (first, second)):
            hits = {s: dict(snapshot=measured(old), origin=old["origin"]) for s in old["suites"]}
            checks = execution.recheck({"plan": plan}, hits, {"worker": measured(new)})
            self.assertEqual(set(checks), set(old["suites"]))
            for name, row in checks.items():
                before = compatibility.compare(dict(self.rules, exceptions=[]), measured(old), measured(new), name)
                self.assertEqual(before["missing"], ["python"])
                self.assertEqual(row["status"], "compatible")
                self.assertEqual(row["changes"]["python"],
                                 {"from": old["python"], "to": new["python"], "reason": "different"})
                self.assertEqual(row["missing"], [])
            refs = lineage.summary(dict(plan=plan, choice={"hits": hits}, execution_checks=checks))
            self.assertEqual([r["artifact"] for r in refs], [old["origin"]["id"]] * len(hits))
            self.assertEqual(lineage.rejected(self.rules, refs), [])
            self.assertEqual(lineage.rejected(dict(self.rules, enabled=False), refs), refs)

    def test_six_platforms_and_only_applicable_host_suites(self):
        for system in ("macos", "linux", "windows"):
            for arch in ("x64", "arm64"):
                platform = system + "-" + arch
                target = compatibility.TARGETS[arch] + "-" + {
                    "macos": "apple-darwin", "linux": "unknown-linux-gnu", "windows": "pc-windows-msvc"
                }[system]
                host = "aarch64-apple-darwin" if system == "macos" else target
                env = dict(host=host, target=target, runner=platform, container=None)
                identity = environment.identity(platform, "standard", env, system == "linux")
                identity["series"] = system
                source = snapshot()
                source["identity"] = identity
                source["tools"].update(glibc={"value": "2.41"}, bwrap={"value": "a" * 64})
                target = dict(source, tools=dict(source["tools"], python={"value": "3.13.10"}))
                suites = ["cli", "extensions", "resume", "tools"]
                if system != "windows":
                    suites += ["translation", "budget"]
                for name in suites:
                    for a, b in ((source, target), (target, source)):
                        with self.subTest(platform=platform, name=name):
                            row = compatibility.compare(self.rules, a, b, name)
                            self.assertEqual(row["missing"], [])
                            self.assertEqual(row["rules"]["python"]["id"], "python-patch-" + platform)
                for stage in ("rust", "compile"):
                    self.assertNotIn("python", compatibility.compare(self.rules, source, target, stage)["changes"])
                self.assertEqual(compatibility.compare(self.rules, source, target, "artifact-probe")["status"], "miss")

    def test_unverified_or_cross_series_versions_miss_and_other_inputs_stay_exact(self):
        source = snapshot()
        for version in (None, "", "3.13", "3.13.02", "3.13.2rc1", "3.13.2.dev0", "3.13.2+local",
                        "3.13.2.1", "3.14.1", "4.13.1"):
            target = snapshot()
            target["tools"]["python"]["value"] = version
            for a, b in ((source, target), (target, source)):
                self.assertEqual(compatibility.compare(self.rules, a, b, "cli")["missing"], ["python"])
        target = snapshot()
        target["tools"]["python"]["value"] = "3.13.2"
        source["tools"]["msvcp140.dll"] = {"value": "a" * 64}
        target["tools"]["msvcp140.dll"] = {"value": "b" * 64}
        row = compatibility.compare(self.rules, source, target, "cli", libraries=["msvcp140.dll"])
        self.assertEqual(row["missing"], ["msvcp140.dll"])
        self.assertEqual(compatibility.compare(self.rules, source, source, "cli")["status"], "exact")
        no_rules = dict(self.rules, exceptions=[])
        with patch.object(compatibility, "trusted", return_value=(no_rules, self.basis)):
            result = compatibility.assess("a" * 40, source, target, "cli", candidate=self.rules)
        self.assertEqual(result["missing"], ["python"])
        self.assertEqual(result["shadow"]["missing"], [])
        rule = next(r for r in self.rules["exceptions"] if r["platform"] == "windows-x64")
        for data in (dict(self.rules, enabled=False), dict(self.rules, exceptions=[dict(rule, status="revoked")]),
                     dict(self.rules, exceptions=[rule, dict(rule, id="conflict")])):
            self.assertEqual(compatibility.compare(data, source, target, "cli")["missing"], ["python"])


if __name__ == "__main__":
    unittest.main()
