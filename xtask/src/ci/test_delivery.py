"""普通推送交付只使用已核对的原始 Host 和执行范围。"""

from copy import deepcopy
from datetime import datetime, timezone, timedelta
from hashlib import sha256
from pathlib import Path
import sys
import tempfile
import tarfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import delivery
import push
import catalog
from test_flow import batch
from contract import contract
from review import digest, required_suites


class Delivery(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 12, 16, tzinfo=timezone.utc)
        # 通用调度测试也在 Windows 和 macOS 上运行。真实 ELF 由 linux/test_handoff.py 核验。
        self.contents = b"non executable input"
        self.elf = patch.object(delivery, "subprocess")
        self.readelf = self.elf.start().check_output
        self.addCleanup(self.elf.stop)
        self.readelf.return_value = "Machine: Advanced Micro Devices X86-64\n"
        plan = batch(2)["plans"][0]
        plan["cache"]["generation"] = "g2"
        plan["environment"]["target"] = delivery.linux_target(plan["platform"])
        plan.update(purpose="push", suites=["cli", "extensions", "model-io"])
        plan["source"].update(
            pr=None, sha=plan["dispatch"]["sha"], head_sha=None, base_ref=None, base_sha=None
        )
        plan["worker"]["branch"] = "main"
        origin = dict(
            repository=plan["worker"]["repository"],
            worker=dict(plan["worker"], branch="ci-test"),
            id=33,
            run=40,
            attempt=1,
            digest="sha256:" + "1" * 64,
            source=dict(plan["source"], sha="2" * 40),
            name="host",
            plan="d" * 64,
            platform=plan["platform"],
            pipeline="standard",
            created=self.now.isoformat(),
            expires=(self.now + timedelta(days=1)).isoformat(),
        )
        host = dict(
            key="host",
            origin=origin,
            scope="c" * 64,
            shareable=True,
            compilation="3" * 64,
            size=len(self.contents),
            sha256=sha256(self.contents).hexdigest(),
            fingerprint="d" * 64,
        )
        keys = {n: digest(n) for n in delivery.required(plan["platform"])}
        hits = {
            n: dict(
                name=n,
                key=k,
                origin=dict(origin, id=34, run=41, name="test-report"),
                complete=True,
                status="passed",
                fingerprint="4" * 64,
                created=origin["created"],
                expires=origin["expires"],
            )
            for n, k in keys.items()
        }
        self.entry = dict(
            plan=plan, programs={"host": host}, verified=True, choice=dict(hits=hits, keys=keys, missing=[])
        )
        self.fixed = dict(source=catalog.CM, platform=plan["platform"], repository=origin["repository"])
        self.seen = patch.object(push.execution, "verify_locations", return_value=set())
        self.check = self.seen.start()
        self.addCleanup(self.seen.stop)

    def make(self):
        return push.packet(self.entry, self.now, None)

    def experimental(self):
        entry = deepcopy(self.entry)
        base = entry["plan"]
        base.update(pipeline="mbx", sccache_version=None,
                    mbx=dict(version=Path(__file__).with_name("mbx-version.txt").read_text().strip(),
                             generation="g2", toolchain=base["toolchain"]))
        repo = base["worker"]["repository"] + "-mbx"
        base["worker"]["repository"] = repo
        for row in [entry["programs"]["host"], *entry["choice"]["hits"].values()]:
            row["origin"].update(pipeline="mbx", repository=repo)
            row["origin"]["worker"]["repository"] = repo
        return entry

    def test_experiment_keeps_only_verification_and_is_never_a_delivery(self):
        entry = self.experimental()
        plan = push.packet(entry, self.now, None)
        with self.assertRaises(ValueError):
            delivery.check(plan, self.fixed, contract)
        with self.assertRaises(ValueError):
            delivery.check(self.make(), delivery.policy(plan), contract)
        self.assertEqual(delivery.index(plan)[0], "experiments")
        self.assertEqual(delivery.index(self.make())[0], "packages")
        for target in [entry["programs"]["host"], entry["choice"]["hits"]["cli"]]:
            target["origin"]["pipeline"] = "standard"
            with self.assertRaises(ValueError):
                push.packet(entry, self.now, None)
            target["origin"]["pipeline"] = "mbx"
        for change in [dict(purpose="tag"), dict(purpose="backfill"), dict(sign=True),
                       dict(experiment=dict(plan["experiment"], recipe="0"*64))]:
            forged = dict(plan, **change)
            forged["request"] = delivery.identity({k:v for k,v in forged.items() if k != "request"})
            with self.assertRaises(ValueError):
                delivery.check(forged, delivery.policy(plan), contract)
        checkout = Path(__file__).resolve().parents[3]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "33").mkdir()
            (root / "33/host.bin").write_bytes(self.contents)
            report = delivery.package(plan, checkout, root, root / "out", 53, 1)
            self.assertFalse(list((root / "out").iterdir()))
            self.assertEqual(report["test_starts"], 0)
            self.assertEqual(report["compile_counts"], {"host":0})
            self.assertEqual(report["experiment"]["purpose"], "verification-only")
            self.assertEqual(report["experiment"]["host"], sha256(self.contents).hexdigest())
            self.assertEqual(report["experiment"]["platform"], "linux-x64")
            another = delivery.package(plan, checkout, root, root / "other", 55, 1)
            self.assertEqual(another["package_sha256"], report["package_sha256"])
            for name in ("Cargo.toml", *delivery.DOCUMENTS):
                (root / name).write_bytes((checkout / name).read_bytes())
            (root / "NOTICE").write_text("new notice", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "实验包输入"):
                delivery.package(plan, root, root, root / "changed", 56, 1)
            changed = delivery.experiment(root, plan["platform"], report["host_sha256"], plan["experiment"]["recipe"])
            self.assertNotEqual(delivery.index(plan), delivery.index(dict(plan, experiment=changed)))

    def test_experiment_content_hit_across_commits_and_standard_sha_binding(self):
        entry = self.experimental()
        old = push.packet(entry, self.now, None)
        for row in (entry, self.entry):
            row["plan"]["source"]["sha"] = row["plan"]["dispatch"]["sha"] = "a" * 40
        current = push.packet(entry, self.now, None)
        standard = self.make()
        self.assertNotEqual(delivery.index(standard), delivery.index(dict(standard, source=old["source"])))
        self.assertEqual(delivery.index(current), delivery.index(old))
        table, key = delivery.index(old)
        meta = dict(id=101, expires=(self.now+timedelta(days=1)).isoformat(),
                    verification=dict(experiment=old["experiment"], pipeline="mbx", sha=old["source"]["sha"],
                                      run_id=50, package_sha256="2"*64, request=old["request"]))
        prior = dict(plan=old, verified=True, repository=old["worker"]["repository"], id=50, package=meta)
        work = dict(results=[entry], pending={table:{key:prior}}, productions={})
        state = dict(flow=work, deliveries={})
        def api(path):
            return dict(id=50) if path.endswith("/runs/50") else dict(total_count=1,
                       artifacts=[dict(id=101, expired=False)])
        with patch.object(push.flow, "advance", return_value=True), patch.object(push, "matches", return_value=True), \
             patch.object(push, "verify_package", return_value=meta), patch.object(push.flow, "start") as start:
            self.assertTrue(push.advance(api, dict(plans=[current]), state, lambda:self.now))
            start.assert_not_called()
        summary = push.trial_report(work, entry, state["deliveries"]["linux-x64"])
        self.assertTrue(summary["reused"])
        self.assertEqual(summary["package_sha"], old["source"]["sha"])
        self.assertEqual(summary["sha"], current["source"]["sha"])
        self.assertIsNone(summary["mbx"]["compilations"])
        self.assertIsNone(push.existing(api, work, standard, self.now))
        changed = dict(current, experiment=dict(current["experiment"], version="other"))
        self.assertIsNone(push.existing(api, work, changed, self.now))

    def test_all_standard_targets_require_the_full_acceptance_scope(self):
        for system in ("linux", "macos", "windows"):
            for arch in ("x64", "arm64"):
                platform = f"{system}-{arch}"
                with self.subTest(platform=platform):
                    entry = deepcopy(self.entry)
                    plan = entry["plan"]
                    plan["platform"] = platform
                    if system == "linux":
                        plan["environment"]["target"] = delivery.linux_target(platform)
                    repo = plan["worker"]["repository"] = f"{catalog.CM}-build-{platform}"
                    expected = {"rust"} | required_suites(plan)
                    self.assertEqual(delivery.required(platform), expected)
                    choice = entry["choice"]
                    for name in set(choice["hits"]) - expected:
                        del choice["hits"][name], choice["keys"][name]
                    for row in [entry["programs"]["host"], *choice["hits"].values()]:
                        row["origin"].update(platform=platform, repository=repo)
                        row["origin"]["worker"]["repository"] = repo
                    packet = push.packet(entry, self.now, None)
                    self.assertEqual(set(packet["evidence"]), expected)
                    fixed = dict(self.fixed, platform=platform, repository=repo)
                    for missing in expected:
                        partial = deepcopy(packet)
                        del partial["evidence"][missing], partial["request"]
                        partial["request"] = delivery.identity(partial)
                        with self.assertRaisesRegex(ValueError, "正式包"):
                            delivery.check(partial, fixed, contract)

    def test_old_release_and_renamed_gnu_are_rejected(self):
        for entry in (deepcopy(self.entry), self.experimental()):
            for key, field, value in (("cache", "generation", "g1"),
                                      ("environment", "target", "x86_64-unknown-linux-gnu")):
                changed = deepcopy(entry)
                changed["plan"][key][field] = value
                with self.assertRaises(ValueError):
                    push.packet(changed, self.now, None)
        self.readelf.return_value += "  INTERP\n"
        with self.assertRaisesRegex(ValueError, "静态程序"):
            delivery.check_linux_program(Path("host.bin"), "linux-x64")

    def test_package_uses_only_bound_host_and_current_licenses(self):
        plan = self.make()
        self.assertEqual(plan["stages"], ["package", "report"])
        self.assertEqual(list(plan["units"]), ["host"])
        self.assertEqual(plan["source"]["sha"], "c" * 40)
        self.assertEqual(plan["origins"][0]["source"], "2" * 40)
        self.assertEqual(len(self.check.call_args.args[1]), 8)
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "33").mkdir()
            host = root / "33/host.bin"
            host.write_bytes(self.contents)
            for name in delivery.DOCUMENTS:
                (root / name).write_text("from main", encoding="utf-8")
            report = delivery.package(plan, root, root, root / "out", 42, 1)
            self.assertEqual(report["compile_counts"], {"host": 0})
            self.assertEqual(report["test_starts"], 0)
            with tarfile.open(root / "out/cm-linux-x64.tar.gz") as archive:
                self.assertEqual(archive.getnames(), ["./cm", *("./" + x for x in delivery.DOCUMENTS)])
                self.assertEqual(archive.extractfile("./cm").read(), self.contents)
                self.assertEqual(archive.extractfile("./NOTICE").read(), b"from main")
            host.write_bytes(b"x" * len(self.contents))
            with self.assertRaises(ValueError):
                delivery.package(plan, root, root, root / "out2", 43, 1)
            self.assertFalse((root / "out2").exists())

    def test_delivery_waits_for_the_original_run_title_and_checks_every_other_field(self):
        plan = self.make()
        w = plan["worker"]
        repo = dict(full_name=w["repository"])
        current = dict(plan=plan, repository=w["repository"], id=42, attempt=1)
        run = dict(
            id=42,
            run_attempt=1,
            repository=repo,
            head_repository=repo,
            head_sha=w["sha"],
            head_branch="main",
            actor=dict(id=push.ACTOR),
            path=w["path"],
            event="workflow_dispatch",
            status="queued",
            display_title="build.yml",
        )
        for delta in (
            dict(id=43),
            dict(run_attempt=2),
            dict(head_branch="ci-test"),
            dict(head_sha="0" * 40),
            dict(actor=dict(id=1)),
            dict(path=".github/workflows/other.yml"),
            dict(event="push"),
            dict(head_repository=dict(full_name="another/worker")),
            dict(status="completed"),
        ):
            with self.assertRaises(ValueError):
                push.observed(deepcopy(current), dict(run, **delta))
        for _ in range(5):
            self.assertFalse(push.observed(current, run))
        start = current["title_first_seen"]
        placeholder = dict(run, display_title=f"CM {plan['platform']} sccache")
        for elapsed in (2008, 2011, 2699):
            with patch.object(push.time, "time", return_value=start + elapsed):
                self.assertFalse(push.observed(deepcopy(current), placeholder))
                with self.assertRaisesRegex(ValueError, "标题"):
                    push.observed(deepcopy(current), dict(placeholder, status="completed"))
        with patch.object(push.time, "time", return_value=start + 2700), self.assertRaisesRegex(ValueError, "标题"):
            push.observed(deepcopy(current), placeholder)
        with self.assertRaisesRegex(ValueError,"标题"):
            push.observed(deepcopy(current),dict(run,display_title="CM test unrelated"))
        self.assertFalse(push.observed(current, dict(run, status="in_progress")))
        with self.assertRaisesRegex(ValueError, "标题"):
            push.observed(deepcopy(current), run)
        dispatch = plan["dispatch"]
        title = (
            f"CM test {plan['platform']} {dispatch['run_id']}-{dispatch['attempt']} "
            f"{plan['source']['sha']} PR accept {plan['request']} 1"
        )
        self.assertTrue(push.observed(current, dict(run, status="completed", display_title=title)))

    def test_fresh_evidence_is_checked_at_delivery_after_collection(self):
        state = dict(flow=dict(results=[self.entry], pending={}), deliveries={})
        batch = dict(plans=[self.entry["plan"]])
        observed = self.now - timedelta(seconds=1)

        def collect(*args):
            nonlocal observed
            observed = self.now
            return True

        with self.assertRaisesRegex(ValueError, "验收记录"):
            push.packet(self.entry, observed, None)
        with patch.object(push.flow, "advance", side_effect=collect), patch.object(
            push.flow, "start", return_value=dict(id=1, attempt=1)
        ) as start, patch.object(push, "save"):
            self.assertFalse(push.advance(None, batch, state, lambda: observed))
            start.assert_called_once()
        self.assertEqual(self.check.call_args.args[2], self.now)
        with self.assertRaisesRegex(ValueError, "验收记录"):
            push.packet(self.entry, self.now + timedelta(days=1), None)

    def test_all_deliveries_are_submitted_before_observation_even_after_response_loss(self):
        plans = [
            dict(self.make(), platform=t)
            for t in ("linux-x64", "linux-arm64", "windows-x64", "windows-arm64")
        ]
        rows = [dict(plan=p, verified=True) for p in plans]
        state = dict(flow=dict(results=rows, pending={}), deliveries={})
        batch = dict(plans=plans)
        calls = []

        def start(api, plan, *args):
            calls.append(plan["platform"])
            return None if len(calls) == 1 else dict(id=len(calls), attempt=1)

        def poll(path):
            self.assertEqual(len(calls), 4)
            return dict(id=int(path.split("/")[-1]), status="in_progress")

        with patch.object(push, "packet", side_effect=lambda r, *_: r["plan"]), patch.object(
            push, "save"
        ), patch.object(push.flow, "advance", return_value=True), patch.object(
            push.flow, "start", side_effect=start
        ), patch.object(
            push.flow, "lookup", side_effect=[None, dict(id=1, attempt=1)]
        ) as lookup, patch.object(
            push, "observed", return_value=True
        ) as seen:
            self.assertFalse(push.advance(poll, batch, state, lambda: self.now))
            seen.assert_not_called()
            lookup.assert_not_called()
            self.assertEqual(calls, [p["platform"] for p in plans])
            self.assertFalse(push.advance(poll, batch, state, lambda: self.now))
            self.assertEqual(seen.call_count, 3)
            self.assertFalse(push.advance(poll, batch, state, lambda: self.now))
            self.assertEqual(seen.call_count, 7)
            self.assertEqual(len(calls), 4)
            self.assertEqual([v["id"] for v in state["deliveries"].values()], [1, 2, 3, 4])

    def test_missing_historical_package_only_dispatches_delivery(self):
        plan = self.make()
        key = digest({k:v for k,v in plan.items() if k not in ("dispatch", "request")})
        prior = dict(plan=plan, verified=True, repository=self.fixed["repository"], id=50,
                     package=dict(id=101, expires=(self.now + timedelta(days=1)).isoformat()))
        state = dict(flow=dict(results=[self.entry], pending=dict(packages={key:prior})), deliveries={})

        def api(path):
            if path.endswith("/runs/50"):
                return dict(id=50)
            self.assertTrue(path.endswith("/runs/50/artifacts?per_page=100"))
            return dict(total_count=0, artifacts=[])

        with patch.object(push, "matches", return_value=True), patch.object(push, "save"), \
             patch.object(push.flow, "advance", return_value=True), \
             patch.object(push.flow, "start", return_value=dict(id=52, attempt=1)) as start:
            self.assertFalse(push.advance(api, dict(plans=[self.entry["plan"]]), state, lambda: self.now))
            start.assert_called_once()
        packet = start.call_args.args[1]
        self.assertEqual(packet["stages"], ["package","report"])
        self.assertEqual({ref["run"] for ref in packet["origins"]}, {40})
        self.assertEqual({p["run"] for p in packet["evidence"].values()}, {41})
        self.assertEqual(set(packet["evidence"]), delivery.required("linux-x64"))
        self.assertEqual(state["deliveries"]["linux-x64"]["id"], 52)

    def test_missing_mandatory_package_is_not_a_cache_miss(self):
        plan = self.make()
        run = dict(id=42, run_attempt=1, conclusion="success")
        job = dict(name="delivery", run_id=42, run_attempt=1, conclusion="success")

        def api(path):
            if path.endswith("/jobs"):
                return dict(jobs=[job])
            return dict(total_count=1, artifacts=[dict(name="cache-report")])

        with patch.object(push, "matches", return_value=True):
            with self.assertRaisesRegex(ValueError, "正式包或缓存报告缺失"):
                push.verify_package(api, plan, run, self.now)

    def test_no_foreign_or_incomplete_execution_can_be_shipped(self):
        safe = deepcopy(self.entry)
        for field, value in [
            ("key", "a" * 64),
            ("complete", False),
            ("expires", self.now.isoformat()),
            ("status", "failed"),
        ]:
            self.entry = deepcopy(safe)
            self.entry["choice"]["hits"]["cli"][field] = value
            with self.assertRaises(ValueError):
                self.make()
        self.entry = deepcopy(safe)
        del self.entry["choice"]["hits"]["rust"]
        with self.assertRaises(ValueError):
            self.make()
        self.entry = safe
        self.check.return_value = {33}
        with self.assertRaises(ValueError):
            self.make()

    def test_only_standard_main_is_eligible_and_input_is_closed(self):
        p = self.make()
        for change in [dict(purpose=k) for k in ("pr", "manual", "tag", "backfill", "warmup")] + [
            dict(pipeline="mbx"),
            dict(command="anything"),
            dict(line="release/1"),
            dict(reuse="cold"),
            dict(worker=dict(p["worker"], branch="ci-test")),
            dict(source=dict(p["source"], pr=9)),
            dict(source=dict(p["source"], sha="7" * 40)),
            dict(cache={"write": True}),
            dict(evidence={}),
        ]:
            altered = dict(p, **change)
            altered["request"] = delivery.identity({k: v for k, v in altered.items() if k != "request"})
            with self.assertRaises(ValueError):
                delivery.check(altered, self.fixed, contract)
        self.assertEqual(delivery.check(p, self.fixed, contract), p)

    def test_expiry_or_report_exchange_stops_worker(self):
        plan = self.make()
        old = plan["origins"][0]
        info = dict(
            id=41,
            run_attempt=1,
            status="completed",
            conclusion="success",
            actor=dict(id=17),
            event="workflow_dispatch",
            head_branch="ci-test",
            path=plan["worker"]["path"],
            head_sha=old["worker"],
            repository=dict(full_name=self.fixed["repository"]),
            head_repository=dict(full_name=self.fixed["repository"]),
        )
        item = dict(
            id=34,
            name="cm-test-report-41-1",
            digest=old["digest"],
            expired=False,
            expires_at=(self.now + timedelta(days=1)).isoformat(),
            workflow_run=dict(id=41, head_sha=old["worker"], head_branch="ci-test"),
        )

        def read(path):
            return item if path.startswith("artifacts/") else info

        delivery.verify_reports(plan, read, 17, self.now)
        with self.assertRaises(ValueError):
            delivery.verify_reports(plan, read, 17, self.now + timedelta(days=1))
        item["digest"] = "sha256:" + "6" * 64
        with self.assertRaises(ValueError):
            delivery.verify_reports(plan, read, 17, self.now)


if __name__ == "__main__":
    unittest.main()
