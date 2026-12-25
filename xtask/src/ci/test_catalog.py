"""在固定的 GitHub 元数据上回放来源、实际编译、失效和清理。"""

from copy import deepcopy
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import catalog
import runtime_helpers
import witness


class RuntimeHelpers(unittest.TestCase):
    def test_required_selection_is_independent_of_discovery(self):
        for platform in ("linux-x64", "linux-arm64", "macos-x64", "macos-arm64", "windows-x64", "windows-arm64"):
            cases = runtime_helpers.required(platform)
            windows = platform.startswith("windows-")
            self.assertEqual(list(cases.values()).count("selected"), 8 if windows else 7)
            self.assertEqual(list(cases.values()).count("ignored"), 10 if windows else 9)
            self.assertEqual(("cm-runtime", "trust::windows::tests::controlled_child") in cases, windows)
            runtime_helpers.verify(cases, platform)
            for key, status in cases.items():
                missing = cases.copy()
                del missing[key]
                for changed in (missing, {**cases, key: "filtered"},
                                {**cases, key: "ignored" if status == "selected" else "selected"}):
                    with self.assertRaisesRegex(ValueError, "必需测试状态异常"):
                        runtime_helpers.verify(changed, platform)

    def test_legacy_source_still_requires_lease_parent(self):
        cases = runtime_helpers.required("linux-x64")
        del cases["cm-runtime::state", "rejects_skipped_or_incomplete_helper"]
        runtime_helpers.verify(cases, "linux-x64", receipts=False)
        del cases["cm-runtime::state", "terminal_lease"]
        with self.assertRaisesRegex(ValueError, "terminal_lease"):
            runtime_helpers.verify(cases, "linux-x64", receipts=False)


class Records(unittest.TestCase):
    def setUp(self):
        cm = catalog.CM
        repo = cm + "-build-linux-x64"
        self.worker = dict(
            repository=repo,
            path=".github/workflows/build.yml",
            branch="ci-test",
            sha="e" * 40,
            sha256="1" * 64,
        )
        self.source = dict(
            sha="a" * 40, pr=8, base_ref="main", base_sha="b" * 40, head_sha="c" * 40, repository=cm
        )
        self.current = dict(source=self.source, authorized=True, head_repo=cm, approval=None)
        self.plan = dict(
            worker=self.worker,
            platform="linux-x64",
            pipeline="standard",
            source=self.source,
            line="main",
            purpose="pr",
            cache={"write": False},
            reuse="auto",
            dispatch=dict(sha="d" * 40, run_id=78, attempt=2),
            toolchain="1.95.0",
            environment=dict(target="x86_64-unknown-linux-gnu"),
        )
        self.policy = catalog.access(self.plan, self.current, [self.worker])
        self.run = dict(
            repository=dict(full_name=repo),
            head_repository=dict(full_name=repo),
            head_sha=self.worker["sha"],
            head_branch="ci-test",
            path=self.worker["path"],
            id=101,
            run_attempt=3,
            event="workflow_dispatch",
        )
        self.now = datetime(2026, 12, 11, tzinfo=timezone.utc)
        self.item = dict(
            workflow_run=dict(id=101, head_sha=self.worker["sha"], head_branch="ci-test"),
            id=5,
            name="cm-host-101-3",
            size_in_bytes=60,
            digest="sha256:" + "3" * 64,
            expired=False,
            created_at=self.now.isoformat(),
            expires_at=(self.now + timedelta(days=60)).isoformat(),
        )
        self.program = dict(action="compiled", sha256="4" * 64, fingerprint="5" * 64, size=100)
        self.report = dict(
            sha=self.source["sha"],
            run_id=101,
            attempt=3,
            programs=dict(host=self.program),
            compile_counts=dict(host=1),
        )

    def test_scope_is_independent_from_one_time_approval(self):
        self.assertTrue(self.policy["publish"] and self.policy["read"])
        self.assertFalse(self.policy["cache_write"])

        def policy(subject, **changes):
            p = {**self.plan, **changes, "source": subject["source"]}
            return catalog.access(p, subject, [p["worker"]])

        pr_b = dict(self.current, source=dict(self.source, pr=9, sha="2" * 40))
        self.assertEqual(self.policy, policy(pr_b))
        push = dict(
            self.current,
            ref="refs/heads/main",
            source=dict(self.source, pr=None, sha="3" * 40, base_ref=None, base_sha=None, head_sha=None),
        )
        main = policy(push, purpose="push", worker=dict(self.worker, branch="main"), cache=dict(write=True))
        self.assertTrue(main["cache_write"])
        manual = policy(
            push,
            purpose="manual",
            reuse="retest",
            dispatch=dict(self.plan["dispatch"], sha=push["source"]["sha"]),
        )
        self.assertTrue(manual["read"])
        self.assertFalse(manual["publish"] or manual["cache_write"] or manual["inherit"])
        selected = policy(push, purpose="manual", dispatch=dict(self.plan["dispatch"], sha=push["source"]["sha"]))
        self.assertTrue(selected["inherit"] and selected["read"])
        self.assertFalse(selected["publish"] or selected["cache_write"])
        self.assertFalse(policy(push, purpose="manual")["inherit"])
        self.assertEqual(main["scope"], self.policy["scope"])
        for other in (
            dict(self.current, head_repo="other/CM", approval={"review_id": 1}),
            dict(self.current, approval={"review_id": 1}),
        ):
            rights = policy(other)
            self.assertFalse(rights["read"] or rights["publish"] or rights["inherit"])
        for purpose in ("tag", "backfill", "compare", "mbx-upgrade"):
            self.assertFalse(policy(push, purpose=purpose)["read"])
        for mode in ("rebuild", "cold", "clean"):
            self.assertFalse(policy(self.current, reuse=mode)["read"])
        retest = policy(self.current, reuse="retest")
        self.assertTrue(retest["read"] and not retest["inherit"])
        mbx = policy(
            pr_b, worker=dict(self.worker, repository=self.worker["repository"] + "-mbx"), pipeline="mbx"
        )
        self.assertNotEqual(mbx["scope"], main["scope"])
        for c, registry in [
            (pr_b, [self.worker]),
            (dict(self.current, authorized=False), [self.worker]),
            (self.current, [dict(self.worker, sha="7" * 40)]),
            (self.current, []),
        ]:
            with self.assertRaises(ValueError):
                catalog.access(self.plan, c, registry)
        with self.assertRaises(ValueError):
            policy(self.current, cache=dict(write=True))

    def test_only_the_original_can_be_indexed(self):
        def produce(report, item):
            return catalog.published(self.plan, self.run, report, {"host": ("host", item)}, self.policy)

        (a,) = produce(self.report, self.item)
        b = dict(self.report, programs=dict(host=dict(self.program, action="restored", source=a["origin"])))
        self.assertEqual(produce(b, self.item), [])
        seen = []

        def check(*args):
            seen.append(args)
            return a

        def resolve(rows, now):
            return catalog.resolve(rows, self.policy, "host", self.program["fingerprint"], check, now)

        cache = catalog.index([a, a], self.now)
        for records in (cache, catalog.index([a], self.now)):
            self.assertEqual(resolve(records, self.now), a)
        self.assertEqual(seen, [(self.worker["repository"], 101, 3, 5)] * 2)
        self.assertIsNone(resolve(cache, self.now + timedelta(days=30)))
        (early,) = produce(
            self.report, dict(self.item, expires_at=(self.now + timedelta(hours=4)).isoformat())
        )
        self.assertFalse(catalog.index([early], self.now + timedelta(hours=4)))
        for change in [
            dict(name="cm-host-101-2"),
            dict(workflow_run=dict(self.item["workflow_run"], id=42)),
            dict(digest="sha256:bad"),
        ]:
            with self.assertRaises(ValueError):
                produce(self.report, dict(self.item, **change))
        forged = deepcopy(cache)
        next(iter(forged.values()))["sha256"] = "8" * 64
        with self.assertRaises(ValueError):
            resolve(forged, self.now)

    def test_quotas_protect_active_and_formal_packages(self):
        repo = self.worker["repository"]
        rows = [
            dict(self.item, repository=repo, kind=kind, id=i)
            for i, kind in enumerate(["host", "transfer", "rust", "mod", "report", "package", "host"])
        ]
        rows[6]["expires_at"] = (self.now + timedelta(seconds=20)).isoformat()

        def clean(privileged):
            return catalog.cleanup(
                rows, {(repo, 2)}, self.now + timedelta(days=1), 90, maintenance=privileged
            )

        with self.assertRaises(ValueError):
            clean(False)
        log = clean(True)
        self.assertEqual([v["id"] for v in log["actions"]], [1, 6, 3, 4, 0])
        self.assertEqual(log["remaining"], 60)
        self.assertEqual(catalog.DAYS, dict(transfer=1, host=30, rust=14, mod=14, report=30, package=14))

    def test_forged_input_and_self_reported_pass(self):
        fields = dict(
            owner="host",
            unit='{"kind":"host"}',
            recipe="recipe.rs",
            profile="release",
            features="default",
            platform=self.plan["platform"],
            pipeline="sccache",
            rustc="rustc 1.95.0 (pinned)",
            cargo="cargo 1.95.0",
            triple=self.plan["environment"]["target"],
            environment=json.dumps(self.plan["environment"]),
        )
        fields.update(
            {"upstream/" + path: "a" * 64 for path in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml")}
        )
        files = {"host/src/lib.rs": "6" * 64}
        unit = dict(
            unit=dict(kind="host"), dir="host", recipe="recipe.rs", profile="release", files=files, unknown=[]
        )
        view = dict(sha=self.source["sha"], version=2, units=dict(host=unit))
        self.program["fingerprint"] = witness.fingerprint(2, fields, files)
        self.report.update(
            build_inputs=dict(host=dict(inputs=fields, version=2, unknown=[])),
            pipeline="sccache",
            compiler_runs=[dict(id=1, units=["host"], status="passed", started_ms=1, seconds=1, exit=0)],
        )
        plan = dict(self.plan, stages=["setup", "compile"])
        job = dict(steps=[dict(name=k, conclusion="success") for k in ("核对源码提交", "准备并编译")])

        def verify():
            witness.verify(plan, self.run, [job], self.report, view)

        verify()
        job["steps"][1]["conclusion"] = "failure"
        with self.assertRaises(ValueError):
            verify()
        job["steps"][1]["conclusion"] = "success"
        self.program["fingerprint"] = witness.fingerprint(2, fields, {"host/src/lib.rs": "1" * 64})
        with self.assertRaises(ValueError):
            verify()


if __name__ == "__main__":
    unittest.main()
