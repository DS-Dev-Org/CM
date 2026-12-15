"""历史按最新相关尝试核验。强制样本只统计不同的真实执行。"""

from datetime import datetime, timezone, timedelta
import unittest

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import execution


class Execution(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
