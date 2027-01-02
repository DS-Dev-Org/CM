"""从记录样本回放存储边界。所有写操作测试只使用内存替身。"""

from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import storage
import storage_inventory as inv
import keep
import warmup

NOW = "2026-12-18T09:22:26Z"
POLICY = inv.load(inv.POLICY)
LINUX = POLICY["workers"]["linux-x64"]["standard"]


def cache(i, size=100, key=None):
    return dict(id=i, ref="refs/heads/main", size_in_bytes=size, version="1" * 64, created_at=NOW,
                key=key or "cm-g1-deps-linux-x64-" + f"{i:064x}")


def artifact(i, size=300, name="cm-native-90-1"):
    return dict(id=i, name=name, workflow_run=dict(id=90, head_sha="6" * 40), digest="sha256:" + "a" * 64,
                size_in_bytes=size, created_at=NOW, expires_at="2026-12-21T09:22:26Z", expired=False)


def snapshot(policy=POLICY):
    result = dict(policy=inv.digest(policy), time=NOW, repos=[])
    for repo in inv.registry(policy).values():
        result["repos"].append(dict(repo=repo, owner=policy["owner_id"], cache=[dict(count=0, rows=[])],
                                    artifact=[dict(count=0, rows=[])]))
    return result


def box(data, rid=LINUX):
    return next(row for row in data["repos"] if row["repo"]["id"] == rid)


def ledger(data, kind="cache", rid=LINUX, policy=POLICY):
    return next(row for row in inv.inventory(policy, data)[0]
                if row["repo"]["id"] == rid and row["ledger"] == kind)


class Inventory(unittest.TestCase):
    def test_optional_metrics_expiry_never_authorizes_cleanup(self):
        data = snapshot()
        names = ["cm-diagnostic-worker-90-1","cm-timings-worker-90-1","cm-performance-worker-90-1",
                 "cm-linux-x64","cm-test-report-90-1","release-v1","cm-native-90-1","cm-host-90-1"]
        rows = [dict(artifact(i+1,name=name), expires_at="2027-06-01T00:00:00Z")
                for i,name in enumerate(names)]
        box(data)["artifact"] = [dict(count=len(rows),rows=rows)]
        objects = ledger(data, "artifact")["objects"]
        for row, days in zip(objects,(7,14,90,14,30,None,1,30),strict=True):
            actual = (inv.utc(row["expires"])-inv.utc(NOW)).days
            self.assertEqual(actual,days if days is not None else (inv.utc(rows[5]["expires_at"])-inv.utc(NOW)).days)
        args = storage.arguments(["list"])
        view = storage.describe_scope(args, POLICY, data)
        scoped = next(r for r in view["ledgers"] if r["repo"]["id"]==LINUX and r["ledger"]=="artifact")
        self.assertTrue(all(r["protected"] and not r.get("reason") for r in scoped["objects"]))
        rows[2]["expires_at"] = "2026-12-19T09:22:26Z"
        self.assertEqual(ledger(data,"artifact")["objects"][2]["expires"],"2026-12-19T09:22:26+00:00")
        repo = inv.registry(POLICY)[POLICY["controller_id"]]
        self.assertEqual(inv.artifact_kind(repo, "cm-performance-controller-1-2"), "performance")
        self.assertEqual(inv.artifact_kind(repo, names[0]), "unknown")

    def test_recorded_totals_and_independent_ledgers(self):
        # 2026-12-18 09:22 UTC。保留实测的每库对象数和总字节，用等量的脱敏记录回放。
        records = [
            (0, 0, 1173, 431826063), (4, 10367415303, 436, 16155629170), (6, 9489804964, 29, 1253367567),
            (4, 10340147548, 368, 11684129446), (6, 9454085560, 28, 1135846390),
            (3, 7453909588, 395, 8783692642), (6, 11005809553, 26, 168173127),
            (3, 7451007950, 390, 8216797591), (6, 10971299099, 26, 152939587),
            (0, 0, 94, 1764460790), (7, 8468035288, 34, 1099857591),
            (0, 0, 102, 1891910377), (7, 8309137778, 33, 905872401),
        ]
        data = snapshot()
        for repo, (n, a, m, b) in zip(data["repos"], records, strict=True):
            for kind, factory, count, size in (("cache", cache, n, a), ("artifact", artifact, m, b)):
                rows = [factory(i + 1, size // count + int(i < size % count)) for i in range(count)]
                repo[kind] = [dict(count=count, rows=rows[i:i+100]) for i in range(0, count or 1, 100)]
        result = inv.totals(*inv.inventory(POLICY, data))
        for kind, expected in (("cache", (12, 52, 93310652631)), ("artifact", (13, 3134, 53644502742))):
            row = result[kind]
            self.assertEqual((row["repositories"], row["count"], row["bytes"]), expected)
            self.assertTrue(row["complete"])
        self.assertTrue(result["artifact"]["restrict_optional"])

    def test_pagination_gap_deduplicates_only_physical_ids(self):
        data = snapshot()
        raw = [artifact(i + 1) for i in range(351)]
        raw.append(deepcopy(raw[0]))
        def read(path):
            page = int(path.split("=")[-1])
            return dict(total_count=352, artifacts=raw[(page-1)*100:page*100])
        box(data)["artifact"] = inv.pages(read, "repos/worker", "artifact")
        row = ledger(data, "artifact")
        self.assertEqual((row["reported"], row["count"], row["bytes"]), (352, 351, 105300))
        totals = inv.totals(*inv.inventory(POLICY, data))
        self.assertTrue(totals["artifact"]["lower_bound"])
        self.assertTrue(totals["cache"]["complete"])
        raw[-1]["size_in_bytes"] += 5
        self.assertIn("conflicting-id", ledger(data, "artifact")["errors"])
        box(data)["artifact"][0]["count"] = 351
        self.assertIn("pagination-gap", ledger(data, "artifact")["errors"])

    def test_unknown_keys_count_but_are_redacted(self):
        data = snapshot()
        box(data)["cache"] = [dict(count=1, rows=[cache(19, key="private-string")])]
        args = storage.arguments(["list", "--platform", "linux-x64"])
        view = storage.describe_scope(args, POLICY, data)
        self.assertEqual(view["totals"]["cache"]["bytes"], 100)
        self.assertNotIn("private-string", json.dumps(view))
        self.assertEqual(ledger(data)["objects"][0]["kind"], "unknown")
        box(data)["artifact"] = [dict(count=1, rows=[artifact(90)])]
        self.assertEqual(ledger(data, "artifact")["objects"][0]["expires"], "2026-12-19T09:22:26+00:00")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "summary.md"
            storage.emit(view, "report", {"GITHUB_STEP_SUMMARY": str(path)})
            self.assertIn("| cache | 12 | 1 / 1 | 100 |", path.read_text(encoding="utf-8"))

    def test_no_approval_by_name_or_owner(self):
        with self.assertRaisesRegex(ValueError, "身份"):
            inv.collect(POLICY, lambda _: dict(id=1, full_name=inv.CM, owner=dict(id=POLICY["owner_id"])))
        with self.assertRaisesRegex(ValueError, "身份"):
            data = snapshot()
            box(data)["owner"] += 1
            inv.inventory(POLICY, data)


class References(unittest.TestCase):
    def setUp(self):
        import coordination
        from test_flow import batch
        self.plan = batch(1)["plans"][0]
        self.data = snapshot()
        self.db = coordination.Ledger(coordination.empty())
        self.cid = coordination.consumer(self.plan)
        self.fp = "2" * 64
        self.token, = self.db.reserve(self.plan, {"scope": "3" * 64}, {"host": self.fp}, 1)
        self.db.consumers[self.cid].update(caller=self.plan["dispatch"], execution="4"*64)
        self.db.requesting(self.token, 1, 1)
        self.origin = dict(worker=self.plan["worker"], repository=self.plan["worker"]["repository"],
                           platform="linux-x64", run=90, attempt=1, created=NOW, bytes=300, plan="a"*64,
                           source=self.plan["source"], pipeline="standard", dispatch=self.plan["dispatch"],
                           expires="2026-12-19T09:22:26Z", digest="sha256:"+"a"*64)
        self.db.attach(self.token, 1, [dict(request=self.token, generation=1, id=90, attempt=1,
                                           repository=self.origin["repository"])], 3)
        self.rows = [artifact(i, name=f"cm-{name}-90-1") for i, name in enumerate(("native", "test-report", "host"), 1)]
        for raw in self.rows:
            raw["workflow_run"].update(head_sha=self.origin["worker"]["sha"], head_branch="ci-test")
        box(self.data)["artifact"] = [dict(count=len(self.rows), rows=self.rows)]
        self.update = dict(consumer=self.cid, request="4"*64, transfer=dict(self.origin, name="native", id=1),
                           proofs={"cli": dict(status="passed", complete=True, origin=dict(self.origin, name="test-report", id=2))})

    def read(self, done=True, after=1000):
        from storage_refs import project
        records, _ = inv.inventory(POLICY, self.data)
        row = next(r for r in records if r["ledger"] == "artifact" and r["repo"]["id"] == LINUX)
        for item in row["objects"]:
            item["protected"] = ["pending-verification"]
        from datetime import timedelta
        original = deepcopy(self.db.data)
        project(records, self.db.data, inv.utc(NOW) + timedelta(seconds=after), lambda _: done)
        self.assertEqual(original, self.db.data)
        return row["objects"]

    def publish(self):
        self.db.publish(self.token, 1, [dict(key="host", fingerprint=self.fp,
                                           origin=dict(self.origin, name="host", id=3))], 4)

    def test_consumers_and_pending_control(self):
        import coordination
        import storage_refs
        other = dict(self.plan, dispatch=dict(self.plan["dispatch"], run_id=2))
        self.db.reserve(other, {"scope": "3"*64}, {"host": self.fp}, 2)
        self.publish()
        self.assertEqual(self.read()[2]["generations"], [1])
        self.assertTrue(self.read()[0]["protected"])
        storage_refs.remember_transfer(self.db.data, self.update)
        self.assertIn("consumer-active", self.read()[0]["protected"])
        now = inv.utc(NOW).timestamp()
        self.db.unsubscribe(self.cid, now)
        self.assertIn("subscriber:" + coordination.consumer(other), self.read()[2]["protected"])
        self.db.unsubscribe(coordination.consumer(other), now)
        self.assertIn("withdrawal-grace", self.read(after=299)[0]["protected"])
        self.assertIn("controller-pending", self.read(False)[0]["protected"])
        rows = self.read()
        self.assertEqual(rows[0]["protected"], [])
        self.assertIn("original-evidence", rows[1]["protected"])
        self.assertIn("original-program", rows[2]["protected"])

    def test_false_conclusion_and_different_origin_are_rejected(self):
        import storage_refs
        self.publish()
        bad = deepcopy(self.update)
        bad["proofs"]["cli"]["status"] = "failed"
        with self.assertRaisesRegex(ValueError, "原始证明"):
            storage_refs.remember_transfer(self.db.data, bad)
        self.assertNotIn("transfers", self.db.data)
        self.rows[-1]["digest"] = "sha256:" + "f"*64
        with self.assertRaisesRegex(ValueError, "摘要"):
            self.read()
        self.db.producers[self.token]["records"][0]["origin"]["pipeline"] = "mbx"
        with self.assertRaisesRegex(ValueError, "跨流水线"):
            self.read()


class Preview(unittest.TestCase):
    def setUp(self):
        from storage_refs import remember_transfer
        case = References()
        case.setUp()
        case.publish()
        remember_transfer(case.db.data, case.update)
        case.db.unsubscribe(case.cid, inv.utc(NOW).timestamp() - 400)
        self.data, self.state = case.data, case.db.data
        self.policy = deepcopy(POLICY)
        self.policy["enabled"]["artifact_delete"] = [LINUX]
        self.data["policy"] = inv.digest(self.policy)
        self.args = storage.arguments(["prune", "--platform", "linux-x64"])
        self.initial = self.refresh()
        self.args.preview = self.initial["preview"]
        self.events, self.deleted = [], []

    def refresh(self):
        return storage.describe_scope(self.args, self.policy, self.data, state=self.state,
                                      controller_done=lambda _: True)

    def remove(self, repo, kind, ident):
        self.deleted.append((repo["id"], kind, ident))
        page = box(self.data)[kind][0]
        page["rows"] = [r for r in page["rows"] if r["id"] != ident]
        page["count"] = len(page["rows"])

    def commit(self, **kwargs):
        return storage.storage_actions.execute(
            self.args, self.policy, self.refresh, lambda repo, kind: ledger(self.data, kind, policy=self.policy),
            self.events.append, delete=kwargs.pop("delete", self.remove),
            verify=kwargs.pop("verify", lambda *_: None), **kwargs)

    def test_preview_is_bound_to_scope_and_id(self):
        self.assertEqual([r["id"] for r in self.initial["plan"]["candidates"]], [1])
        self.assertFalse(self.initial["deleted"])
        with self.assertRaises(ValueError):
            self.commit()
        self.args.yes = True
        for field, value in (("platform", "macos-x64"), ("inventory", "replay"), ("preview", "old")):
            old = getattr(self.args, field)
            setattr(self.args, field, value)
            with self.assertRaises(ValueError):
                self.commit()
            setattr(self.args, field, old)
        self.assertFalse(self.deleted)
        self.commit()
        self.assertEqual(self.deleted, [(LINUX, "artifact", 1)])
        self.assertEqual([e["status"] for e in self.events], ["requested", "confirmed"])

    def test_changed_state_stops_before_delete(self):
        self.args.yes = True
        with self.assertRaisesRegex(ValueError, "过期|失效"):
            self.commit(clock=lambda: self.initial["plan"]["expires"])
        self.state["revision"] += 1
        with self.assertRaisesRegex(ValueError, "失效"):
            self.commit()
        self.state["revision"] -= 1
        next(iter(self.state["consumers"].values()))["active"] = True
        with self.assertRaisesRegex(ValueError, "失效"):
            self.commit()
        self.assertEqual(self.deleted, [])
        self.assertEqual(self.events, [])

    def test_unauthorized_never_calls_delete(self):
        self.args.yes = True
        for event, branch in (("pull_request", "main"), ("workflow_dispatch", "ci-test")):
            env = dict(GITHUB_EVENT_NAME=event, GITHUB_REF="refs/heads/" + branch)
            with self.assertRaisesRegex(ValueError, "未获准"):
                self.commit(verify=storage.storage_actions.trusted, env=env)
        self.policy["enabled"]["artifact_delete"] = []
        with self.assertRaises(ValueError):
            self.commit()
        self.assertEqual(self.deleted, [])


def expansion_cases():
    # 使用保留在本测试内的合成 ID，绝不把额外项目写入默认清单。
    for n in (0, 1, 2, 4, 6):
        policy = deepcopy(POLICY)
        for i, platform in enumerate(("linux-x64", "macos-arm64", "windows-x64",
                                      "linux-arm64", "windows-arm64", "macos-x64")[:n]):
            policy["bazel"].append(dict(platform=platform, id=100+i,
                                         name=f"{inv.CM}-build-{platform}-bazel", approval=f"simulation-{i}"))
        data = snapshot(policy)
        for repo in data["repos"]:
            if not repo["repo"]["platform"]:
                continue
            # 同一物理 ID 在不同库中分别计量。重复页不产生第二份预算。
            obj = cache(10, inv.BUDGET - 12, key="unclassified")
            repo["cache"] = [dict(count=1, rows=[obj, deepcopy(obj)])]
        yield policy, data


def expansion_report():
    report = []
    for policy, data in expansion_cases():
        rows, issues = inv.inventory(policy, data)
        totals = inv.totals(rows, issues)
        caches = [row for row in rows if row["ledger"] == "cache"]
        report.append(dict(simulated=True, approved=len(policy["bazel"]),
                           worker_ledgers=len(caches), artifact_ledgers=totals["artifact"]["repositories"],
                           cache_bytes=totals["cache"]["bytes"],
                           headroom_by_id={r["repo"]["id"]: inv.BUDGET - r["bytes"] for r in caches},
                           independent=len({r["repo"]["id"] for r in caches}) == len(caches),
                           complete=all(t["complete"] for t in totals.values())))
    return report


class Expansion(unittest.TestCase):
    def test_independent_and_partial(self):
        for result, n in zip(expansion_report(), (0, 1, 2, 4, 6), strict=True):
            self.assertTrue(result["complete"] and result["independent"])
            self.assertEqual(result["worker_ledgers"], 12+n)
            self.assertEqual(result["artifact_ledgers"], 13+n)
            self.assertEqual(result["cache_bytes"], (inv.BUDGET - 12) * (12+n))
            self.assertEqual(set(result["headroom_by_id"].values()), {12})

    def test_missing_page_unknown_id_and_revocation(self):
        policy, data = list(expansion_cases())[2]
        args = storage.arguments(["prune", "--platform", "linux-x64"])
        revoked = deepcopy(policy)
        revoked["bazel"].pop(0)
        result = storage.describe_scope(args, revoked, data)
        self.assertIn("outside-scope:100", result["issues"])
        self.assertFalse(result["plan"]["candidates"])
        self.assertFalse(result["deleted"])
        self.assertFalse(any(r["repo"]["id"] == 100 for r in result["ledgers"]))
        box(data, 100)["cache"][0]["count"] = 2
        result = storage.describe_scope(args, policy, data)
        self.assertTrue(result["totals"]["cache"]["lower_bound"])
        self.assertFalse(result["plan"]["candidates"])
        policy["bazel"][0]["id"] = LINUX
        with self.assertRaisesRegex(ValueError, "重复"):
            inv.registry(policy)


class Writes(unittest.TestCase):
    def setUp(self):
        import storage_budget as budget
        self.policy = deepcopy(POLICY)
        self.policy["enabled"]["cache_write"] = [LINUX]
        self.caller = dict(sha="a"*40, run_id=1000, attempt=1)
        self.plan = dict(schema=1, sha=self.caller["sha"], pipeline="sccache", platform="linux-x64",
                         line="main", trigger="push", cache=dict(write=True))
        self.state, self.row = {}, ledger(snapshot())
        self.ticket = budget.reserve(self.state, self.policy, self.row, self.plan, self.caller)
        self.output = dict(sha=self.plan["sha"], verified=True, steps=dict(compile=dict(status="passed")))

    def admit(self, **changes):
        import storage_budget as budget
        args = dict(output=self.output, changed=True, upper=400, cancelled=False)
        args.update(changes)
        return budget.admission(self.policy, self.row, self.plan, self.ticket, **args)

    def test_conditions_are_independent_of_test_outcome(self):
        self.output.update(restore=dict(sccache=dict(status="prefix")))
        self.assertFalse(self.admit(output=dict(self.output, steps={"compile": {"status": "failed"}}))["save"])
        self.assertFalse(self.admit(cancelled=True)["save"])
        self.assertFalse(self.admit(output=dict(self.output, verified=False))["save"])
        self.assertFalse(self.admit(upper=None)["save"])
        self.assertFalse(self.admit(upper=inv.BUDGET+1)["save"])
        self.assertFalse(self.admit(changed=False)["save"])
        self.output["steps"]["smoke"] = dict(status="failed")
        self.assertTrue(self.admit()["save"])
        self.assertEqual(self.output["steps"]["smoke"]["status"], "failed")
        self.row["errors"].append("pagination-gap")
        self.assertFalse(self.admit()["save"])

    def test_authorization(self):
        import storage_budget as budget
        for trigger in ("manual", "tag", "mbx-upgrade", "backfill", "compare"):
            self.assertFalse(budget.authority(self.policy, LINUX, dict(self.plan, trigger=trigger)))
        for plan in (dict(self.plan, schema=3), dict(self.plan, cache={"write": False}),
                     dict(self.plan, pipeline="mbx"), dict(self.plan, line="release/0.1")):
            self.assertFalse(budget.authority(self.policy, LINUX, plan))
        self.assertFalse(budget.authority(POLICY, LINUX, self.plan))
        for policy, _ in expansion_cases():
            for rid, repo in inv.registry(policy).items():
                if repo["backend"] == "controller":
                    continue
                plan = dict(self.plan, platform=repo["platform"],
                            pipeline="sccache" if repo["backend"] == "standard" else repo["backend"])
                self.assertFalse(budget.authority(policy, rid, plan))
                policy["enabled"]["cache_write"].append(rid)
                self.assertTrue(budget.authority(policy, rid, plan))
        self.assertTrue(budget.authority(self.policy, LINUX, dict(self.plan, line="release/0.1"), "release/0.1"))

    def test_fixed_worker_and_warmup(self):
        import storage_budget as budget
        import storage_worker as worker
        env = dict(GITHUB_REPOSITORY_ID=str(LINUX), GITHUB_REPOSITORY=self.row["repo"]["name"],
                   GITHUB_SHA="1"*40, GITHUB_WORKFLOW_SHA="1"*40, GITHUB_REF="refs/heads/main",
                   GITHUB_ACTOR_ID="367684286", GITHUB_RUN_ATTEMPT="1", GITHUB_RUN_ID="8",
                   GITHUB_EVENT_NAME="workflow_dispatch", CM_DEPS_MATCHED="same", CM_CI_AUTHOR_DEPS="off")
        self.plan.update(trigger="warmup", cache=dict(write=True, deps=dict(paths="cm/deps", key="same"),
                         sccache=dict(dir="cm/sccache", key_prefix="prefix-")))
        grant = budget.reserve({}, self.policy, self.row, self.plan, self.caller)
        payload = dict(report=dict(self.output, platform="linux-x64", pipeline="sccache"),
                       plan=dict(self.plan, storage=grant), entries=[])
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "cm"
            (root / "sccache").mkdir(parents=True)
            (root / "sccache/file").write_bytes(b"sample")
            self.assertFalse(worker.prepare(self.policy, payload, env, root)["save"])
            payload["report"]["sccache"] = dict(stats=dict(cache_misses=dict(counts={"rust":1})))
            verdict = worker.prepare(self.policy, payload, env, root)
            self.assertTrue(verdict["save"])
            self.assertEqual(set(verdict["entries"]), {"sccache"})
            with self.assertRaisesRegex(ValueError, "非受信任"):
                worker.prepare(self.policy, payload, dict(env, GITHUB_REF="refs/heads/ci-test"), root)
            payload["entries"] = [dict(ref="other", key="other", size_in_bytes=inv.BUDGET-1)]
            self.assertFalse(worker.prepare(self.policy, payload, env, root)["save"])


class AuthorWarmup(unittest.TestCase):
    def setUp(self):
        import storage_budget
        import storage_worker
        self.worker = storage_worker
        self.policy = deepcopy(POLICY)
        self.policy["enabled"]["cache_write"] = [LINUX]
        row = ledger(snapshot())
        name = row["repo"]["name"]
        self.env = dict(GITHUB_REPOSITORY_ID=str(LINUX), GITHUB_REPOSITORY=name, GITHUB_SHA="1"*40,
                        GITHUB_WORKFLOW_SHA="1"*40, GITHUB_REF="refs/heads/main", GITHUB_ACTOR_ID="367684286",
                        GITHUB_WORKFLOW_REF=name+"/.github/workflows/build.yml@refs/heads/main",
                        GITHUB_RUN_ATTEMPT="1", GITHUB_RUN_ID="8", GITHUB_EVENT_NAME="workflow_dispatch",
                        RUSTUP_TOOLCHAIN="1.95.0", CM_DEPS_MATCHED="same")
        self.prefix = "cm-g1-sccache-linux-x64-1.95.0-main-"
        cache_plan = dict(write=True, generation="g1", deps=dict(paths="cm/deps", key="same"),
                          sccache=dict(dir="cm/target/ci-sccache", size="1536M",
                                       key_prefix=self.prefix, restore_keys=self.prefix))
        caller = dict(sha="a"*40, run_id=1000, attempt=1)
        plan = dict(schema=1, sha=caller["sha"], platform="linux-x64", pipeline="sccache", line="main",
                    trigger="warmup", stages=["setup","compile"], cache=cache_plan)
        grant = storage_budget.reserve({}, self.policy, row, plan, caller)
        report = dict(sha=plan["sha"], platform=plan["platform"], pipeline=plan["pipeline"],
                      trigger="warmup", line="main", cache_write=True, storage_policy=grant["policy"],
                      tests="skipped", steps=dict(compile=dict(status="passed")))
        self.payload = dict(plan=dict(plan, storage=grant), report=report, entries=[])
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)/"cm"
        self.cache = self.root/"target/ci-sccache"
        self.cache.mkdir(parents=True)
        (self.cache/"original").write_bytes(b"content")

    def evaluate(self, payload=None, env=None):
        return self.worker.prepare(self.policy, payload or self.payload, env or self.env, self.root)

    @patch("storage_worker.author_warmup.prepare")
    def test_only_approved_verified_standard_warmup(self, build):
        self.assertEqual(self.worker.prepare(POLICY, self.payload, self.env, self.root)["reason"], "read-only")
        for change in (dict(schema=3, purpose="pr"), dict(pipeline="mbx"), dict(line="release/0.1"),
                       dict(trigger="manual"), dict(trigger="push"), dict(sha="b"*40)):
            payload = deepcopy(self.payload)
            payload["plan"].update(change)
            payload["report"].update(change)
            self.assertFalse(self.evaluate(payload)["save"])
        for mode in ("cold","clean"):
            with self.assertRaisesRegex(ValueError, "模式"):
                self.evaluate(dict(self.payload, plan=dict(self.payload["plan"], reuse=mode)))
        for change in (dict(GITHUB_REF="refs/heads/ci-test"), dict(GITHUB_RUN_ATTEMPT="2"),
                       dict(GITHUB_EVENT_NAME="pull_request"), dict(GITHUB_WORKFLOW_REF="other"),
                       dict(CM_SCCACHE_MATCHED="foreign"), dict(RUSTUP_TOOLCHAIN="1.96.0")):
            with self.assertRaises(ValueError):
                self.evaluate(env=dict(self.env, **change))
        for change in (dict(generation=1001), dict(caller=dict(sha="b"*40, run_id=1000, attempt=1))):
            payload = deepcopy(self.payload)
            payload["plan"]["storage"].update(change)
            with self.assertRaisesRegex(ValueError, "来源"):
                self.evaluate(payload)
        self.assertFalse(self.evaluate(env=dict(self.env, CM_CI_AUTHOR_DEPS="off"))["save"])
        self.payload["entries"] = [cache(8, key=self.prefix+"8-1")]
        self.assertFalse(self.evaluate()["save"])
        self.payload["entries"] = [cache(8, size=inv.BUDGET-1)]
        self.assertEqual(self.evaluate()["reason"], "budget")
        self.payload["entries"] = []
        self.payload["report"]["steps"]["compile"]["status"] = "failed"
        self.assertEqual(self.evaluate()["reason"], "compile-failed")
        build.assert_not_called()

    @patch("storage_worker.author_warmup.prepare")
    def test_author_misses_charge_only_existing_snapshot_and_remeasure(self, build):
        build.return_value = dict(misses=0, hits=28)
        verdict = self.evaluate()
        self.assertEqual((verdict["reason"],verdict["entries"]), ("unchanged",{}))
        build.return_value = dict(misses=28, hits=0)
        verdict = self.evaluate()
        self.assertEqual(set(verdict["entries"]), {"sccache"})
        self.assertEqual(verdict["entries"]["sccache"]["key_hash"], inv.digest(self.prefix+"8-1"))
        self.assertEqual(verdict["upper"], verdict["author_warmup"]["upper_before"])
        self.assertEqual(self.payload["report"]["tests"], "skipped")
        self.payload["entries"] = [cache(2, size=inv.BUDGET-verdict["upper"])]

        def grow(*args):
            (self.cache/"extra").write_bytes(b"new")
            return dict(misses=1, hits=27)

        build.side_effect = grow
        verdict = self.evaluate()
        self.assertEqual(verdict["author_warmup"]["peak_before"], inv.BUDGET)
        self.assertGreater(verdict["peak"], inv.BUDGET)
        self.assertEqual((verdict["reason"], verdict["entries"]), ("budget", {}))

    @patch("storage_worker.author_warmup.prepare", side_effect=OSError("seed failed"))
    def test_failed_author_build_stops_the_existing_save(self, build):
        self.payload["report"]["sccache"] = dict(stats=dict(cache_misses=dict(counts={"Rust":1})))
        with self.assertRaisesRegex(OSError, "seed failed"):
            self.evaluate()
        build.assert_called_once()

    def test_mac_target_and_restore_line_are_bound(self):
        plan = self.payload["plan"]
        plan["platform"] = "macos-x64"
        prefix = self.prefix.replace("linux-x64", "macos-x64")
        plan["cache"]["sccache"].update(key_prefix=prefix, restore_keys=prefix)
        env = dict(self.env, RUSTUP_TOOLCHAIN="1.95.0-x86_64-apple-darwin", CM_SCCACHE_MATCHED=prefix+"123-1")
        validate = self.worker.author_warmup.validate
        validate(plan, plan["storage"], self.payload["report"], env)
        for change in (dict(RUSTUP_TOOLCHAIN="1.95.0"), dict(CM_SCCACHE_MATCHED=self.prefix+"123-1"),
                       dict(CM_SCCACHE_MATCHED=prefix+"unknown")):
            with self.assertRaises(ValueError):
                validate(plan, plan["storage"], self.payload["report"], dict(env, **change))


class Fence(unittest.TestCase):
    def setUp(self):
        import coordination
        self.db = coordination.empty()
        self.policy = deepcopy(POLICY)
        self.policy["enabled"]["cache_write"] = [LINUX]
        self.plan = dict(schema=1, sha="a"*40, pipeline="sccache", platform="linux-x64",
                         line="main", trigger="warmup", cache=dict(write=True))
        self.data = snapshot()
        box(self.data)["cache"] = [dict(count=1, rows=[cache(1)])]

    def act(self, event, run_id, *updates):
        import storage_control
        msg = dict(action="storage-" + event, policy=inv.digest(self.policy),
                   caller=dict(sha="a"*40, run_id=run_id, attempt=1), updates=updates)
        storage_control.apply(self.db, self.policy, msg)
        self.db = json.loads(json.dumps(self.db))
        return self.db["storage"][str(LINUX)]

    def claim(self, rid):
        choice = dict(action="compile",upper=inv.BUDGET,parts=["deps"])
        with patch.object(warmup,"assess",return_value=choice):
            return self.act("reserve", rid, dict(ledger=ledger(self.data), plan=self.plan,warmup=choice))

    def test_missing_decision_cannot_reserve_space(self):
        with self.assertRaisesRegex(ValueError,"保活选择"):
            self.act("reserve",40,dict(ledger=ledger(self.data),plan=self.plan))
        self.assertFalse(self.db.get("storage"))

    def test_compilers_continue_reading_under_exclusive_reservation(self):
        import storage_refs
        owner = self.claim(40)["owner"]
        self.assertEqual(self.claim(41)["owner"], owner)
        self.db["storage"][str(LINUX)]["readers"]["read-1"] = [1]
        rows, _ = inv.inventory(POLICY, self.data)
        for row in rows:
            for item in row["objects"]:
                item["protected"] = []
        storage_refs.project(rows, self.db, inv.utc(NOW), lambda _: True)
        row = next(r for r in rows if r["repo"]["id"] == LINUX and r["ledger"] == "cache")
        self.assertEqual(set(row["objects"][0]["protected"]), {"reader", "in-flight"})
        self.assertEqual(row["peak"], inv.BUDGET)
        self.assertEqual(row["available"], 0)
        done = dict(ticket=owner, confirmed=True, outcome="skipped", evidence={})
        self.act("settle", 40, done)
        updated = self.claim(41)
        self.assertEqual(updated["readers"], {"read-1": [1]})
        self.assertEqual(updated["owner"]["generation"], 41)
        with self.assertRaisesRegex(ValueError, "过时"):
            self.act("settle", 40, done)
        current = dict(ticket=updated["owner"], outcome="published", confirmed=True, evidence={"objects":[{"id":1}]})
        self.act("settle", 41, current)
        self.assertNotIn("owner", self.claim(40))
        self.assertEqual(self.db["storage"][str(LINUX)]["history"][-1]["generation"], 41)

    def test_missing_ack_is_not_free_space(self):
        slot = self.claim(42)
        update = dict(ticket=slot["owner"], outcome="failed", evidence=dict(run=99), confirmed=False)
        self.act("settle", 42, update)
        self.assertTrue(self.claim(43)["pending"])
        self.assertEqual(self.claim(43)["owner"], slot["owner"])
        self.act("settle", 42, dict(update, confirmed=True))
        self.assertEqual(self.claim(43)["owner"]["generation"], 43)

    def test_trusted_workflow_and_paused_default(self):
        import storage_control as controller
        env = dict(GITHUB_REPOSITORY=inv.CM, GITHUB_REF="refs/heads/main", GITHUB_EVENT_NAME="schedule",
                   GITHUB_WORKFLOW_REF=inv.CM+"/.github/workflows/cm-build.yml@refs/heads/main",
                   GITHUB_RUN_ATTEMPT="1", GITHUB_RUN_ID="24", GITHUB_SHA="a"*40,
                   GITHUB_WORKFLOW_SHA="a"*40, KIND="standard", CM_CI_TRIGGER="warmup")
        self.assertFalse(controller.selected(POLICY, env))
        self.assertEqual([v["id"] for v in controller.selected(self.policy, env)], [LINUX])
        self.assertEqual(controller.control(env)["run_id"], 24)
        with self.assertRaisesRegex(ValueError, "正式调度"):
            controller.control(dict(env, GITHUB_EVENT_NAME="pull_request"))


class Warmup(unittest.TestCase):
    def setUp(self):
        self.now = inv.utc("2026-12-21T03:13:00Z")
        self.policy = deepcopy(POLICY)
        self.policy["enabled"]["cache_write"] = [LINUX]
        self.plan = dict(schema=1, sha="a"*40, trigger="warmup", line="main", stages=["setup","compile"],
                         platform="linux-x64", pipeline="sccache", mbx=None,
                         cache=dict(write=True, deps=dict(key="exact"), sccache=dict(key_prefix="scc-main-")))
        self.ledger = ledger(snapshot())
        self.samples = {}

    def sample(self, upper, avoided=100):
        return dict(inputs=warmup.inputs(self.plan), repo=LINUX, created=NOW, expires="2027-01-01T00:00:00Z",
                    evidence=[51,52], upper=upper, avoided=avoided, transfer=20, unpack=5, verify=4, save=1)

    def assess(self, reserved=0):
        return warmup.assess(self.policy, self.ledger, self.plan, self.now, self.samples, reserved)

    def test_next_run_risk_and_no_unnecessary_runner(self):
        self.assertEqual(warmup.checkpoint(self.now), inv.utc("2026-12-24T03:13:00Z"))
        self.assertEqual(warmup.checkpoint(warmup.checkpoint(self.now)), inv.utc("2026-12-28T03:13:00Z"))
        self.assertEqual(self.assess()["action"], "skip")
        for kind, key in (("dependencies","exact"), ("sccache","scc-main-1-1")):
            self.ledger["objects"].append(dict(kind=kind, key=key, ref="refs/heads/main", id=len(key),
                    created="2026-12-11T02:00:00Z", accessed="2026-12-20T03:13:00Z"))
        self.assertEqual(self.assess()["reason"], "healthy")
        older = self.ledger["objects"][1]
        older["accessed"] = "2026-12-16T03:13:00Z"
        self.assertEqual(self.assess()["action"], "keep")
        self.assertEqual(self.assess()["parts"], [])
        older["expires"] = NOW
        self.assertEqual(self.assess()["statuses"]["compiler"]["state"], "expired")
        self.assertEqual(self.assess()["action"], "skip")
        self.assertEqual(older["expires"], NOW)
        self.samples["compiler"] = self.sample(100)
        self.assertEqual(self.assess()["action"], "compile")
        self.plan["cache"]["sccache"]["key_prefix"] = "changed-toolchain-"
        self.assertEqual(self.assess()["action"], "skip")
        self.assertEqual(self.assess()["statuses"]["compiler"]["state"], "unverified")

    def test_net_payoff_does_not_spend_protected_or_concurrent_bytes(self):
        self.samples = dict(deps=self.sample(2_840_000_000), compiler=self.sample(7_050_000_000, 200),
                            both=self.sample(9_890_000_000, 500))
        review = self.assess()
        self.assertEqual(review["parts"], ["compiler"])
        self.assertEqual(review["costs"][2]["net_ms"], 170)
        self.assertEqual(review["costs"][3]["reason"], "budget")
        self.ledger.update(bytes=3_000_000_000, objects=[dict(id=5,kind="unknown",ref="refs/heads/main")])
        self.assertEqual(self.assess()["parts"], ["deps"])
        self.assertEqual(self.assess()["protected"], [5])
        self.ledger.update(bytes=8_000_000_000)
        self.samples["deps"] = self.sample(500_000_000)
        self.assertEqual(self.assess(600_000_000)["action"], "skip")
        self.assertEqual(self.assess(600_000_000)["costs"][1]["peak"], 9_100_000_000)
        self.samples["deps"] = self.sample(None)
        self.assertEqual(self.assess()["costs"][1]["reason"], "unbounded")
        self.samples["deps"] = self.sample(500_000_000, 30)
        self.assertEqual(self.assess()["costs"][1]["reason"], "no-benefit")
        self.assertEqual(self.assess()["action"], "skip")
        result = warmup.compare(self.ledger, 0, self.samples, compiler="mbx",
                                inputs_digest=warmup.inputs(self.plan), now=self.now)
        self.assertEqual([r["reason"] for r in result[2:]], ["unbounded-post-save"]*2)

    def test_readonly_inventory_does_not_create_any_writes(self):
        rows = warmup.inventory_replay()
        self.assertEqual(len(rows), 12)
        self.assertEqual(sum(not row["costs"][0]["admitted"] for row in rows), 5)
        self.assertFalse(any(r["reason"] == "eligible" for row in rows for r in row["costs"]))
        self.samples["deps"] = self.sample(500_000_000)
        self.policy["enabled"]["cache_write"] = []
        self.assertEqual(self.assess()["reason"], "read-only")
        self.plan.update(stages=["setup", "compile", "test"])
        with self.assertRaisesRegex(ValueError, "预热"):
            self.assess()


def keep_cases():
    """供 Rust 主控回放 Python 实际选出的临期项，同一物理库保留两个代次。"""
    for rid, repo in inv.registry(POLICY).items():
        if repo["backend"] not in ("standard", "mbx"):
            continue
        standard = repo["backend"] == "standard"
        plan = dict(platform=repo["platform"], trigger="warmup", stages=["setup", "compile"],
                    pipeline="sccache" if standard else "mbx", line="main", sha="a"*40,
                    mbx=None if standard else dict(version="2.5.1"),
                    cache=dict(write=True, deps=dict(key="exact", paths="registry\ngit"),
                               sccache=dict(key_prefix="scc-main-") if standard else None))
        obj = dict(id=17, key="exact", kind="dependencies", ref="refs/heads/main",
                   created="2026-12-12T10:00:00Z", accessed="2026-12-16T10:00:00Z", bytes=40, version="1"*64)
        old = dict(obj, id=18, key="previous", version="2"*64)
        inventory = dict(ledger(snapshot(), rid=rid), objects=[obj, old], bytes=80, count=2, reported=2)
        choice = warmup.assess(POLICY, inventory, plan, inv.utc("2026-12-21T03:13:00Z"), {})
        yield rid, dict(plan=plan, choice=choice, objects=inventory["objects"])


class KeepProof(unittest.TestCase):
    def setUp(self):
        case = dict(keep_cases())[LINUX]
        self.choice = case["choice"]
        self.before = {o["id"]: o for o in case["objects"]}
        self.after = deepcopy(self.before)
        self.after[17]["accessed"] = "2026-12-21T03:14:06Z"

        def hit(run, job, day):
            return dict(key="exact", status="exact", verified=True,
                        windows=[dict(run=run, job=job, started=f"2026-12-{day}T03:14:00Z",
                                      completed=f"2026-12-{day}T03:14:08Z")])

        self.trial = dict(run=45, job=51, repo=LINUX, event="schedule", restore={"deps": hit(45, 51, 21)},
                          cache_write=False, reservation=None, writes=[], target_commands=[], tests="skipped",
                          expiry_before={71: "2026-12-26T03:00:00Z"}, expiry_after={71: "2026-12-26T03:00:00Z"},
                          inputs=self.choice["inputs"],
                          baseline=dict(run=44, repo=LINUX, inputs=self.choice["inputs"],
                                        runner_ms=50_000, download_ms=5000, unpack_ms=3000,
                                        bootstrap_ms=400, verify_ms=800),
                          runner_ms=10_000, download_ms=5000, unpack_ms=3000,
                          bootstrap_ms=400, verify_ms=800)
        self.normal = dict(run=46, job=52, repo=LINUX, trigger="push", restore={"deps": hit(46, 52, 22)},
                           before=deepcopy(self.after), after=deepcopy(self.after))
        self.normal["after"][17]["accessed"] = "2026-12-22T03:14:02Z"

    def review(self):
        return keep.review(self.choice, self.before, self.after, self.trial, self.normal)

    def test_keep_excludes_other_generations_and_incomparable_costs(self):
        self.assertEqual(self.choice["protected"], [17, 18])
        with patch.dict(self.choice["statuses"]["deps"], id=18), self.assertRaises(ValueError):
            self.review()
        with patch.dict(self.choice, protected=[17]), self.assertRaises(ValueError):
            self.review()
        for change in (dict(repo=1), dict(inputs="b"*64), dict(run=45), dict(run=46)):
            with patch.dict(self.trial["baseline"], change), self.assertRaises(ValueError):
                self.review()

    def test_readonly_keep_needs_exact_followup_and_positive_savings(self):
        self.assertEqual(self.review(), 40_000)
        for field, invalid in (
            ("event", "workflow_dispatch"), ("repo", 1), ("cache_write", True), ("reservation", 1),
            ("writes", None), ("verify_ms", None),
            ("target_commands", ["cargo build"]), ("tests", "passed"), ("writes", [18]),
            ("expiry_after", {71: "2027-01-01T03:00:00Z"}), ("runner_ms", 50_000),
        ):
            with self.subTest(field=field), patch.dict(self.trial, {field: invalid}):
                with self.assertRaises(ValueError):
                    self.review()
        for change in (dict(trigger="warmup"), dict(run=45), dict(restore={}), dict(before={})):
            with patch.dict(self.normal, change), self.assertRaises(ValueError):
                self.review()

    def test_changed_object_or_ambiguous_visit_invalidates_keep(self):
        for field, value in (("id", 18), ("key", "nearby"), ("version", "2"*64),
                             ("bytes", 41), ("ref", "refs/heads/ci-test"),
                             ("accessed", self.before[17]["accessed"])):
            with self.subTest(field=field), patch.dict(self.after[17], {field: value}):
                with self.assertRaises(ValueError):
                    self.review()
        for target in (self.trial, self.normal):
            for change in (dict(status="prefix"), dict(key="nearby"), dict(windows=[]), dict(verified=False)):
                with patch.dict(target["restore"]["deps"], change), self.assertRaises(ValueError):
                    self.review()
        with patch.dict(self.choice["statuses"]["deps"], object="0"*64), self.assertRaises(ValueError):
            self.review()
        with patch.dict(self.normal["restore"]["deps"]["windows"][0],
                        started="2026-12-21T03:14:04Z"), self.assertRaises(ValueError):
            self.review()
        with patch.dict(self.normal["before"][17], accessed="2026-12-21T04:14:00Z"), self.assertRaises(ValueError):
            self.review()

    def test_concurrent_linux_dependency_restores_cannot_prove_keep(self):
        proof = inv.load(Path(__file__).with_name("fixtures") / "keep-overlap.json")
        self.assertEqual(proof["repository"], LINUX)
        windows = proof["restore_windows"]
        self.assertEqual(len({w["job"] for w in windows}), 10)
        for window in windows:
            with self.assertRaises(ValueError):
                keep.exclusive_visit(proof["accessed"], window["run"], window["job"], windows)
        with self.assertRaisesRegex(ValueError, "并发访问"):
            keep.exclusive_visit(proof["accessed"], 53122236195, 164499915569, windows)


class Recovery(unittest.TestCase):
    def setUp(self):
        self.data = snapshot()
        box(self.data)["cache"] = [dict(count=1, rows=[cache(1, 7_000_000_000)])]
        self.deleted, self.uploads = [], []

    def plan(self, upper, **changes):
        import storage_budget as budget
        args = dict(local_verified=True, allow_before=True, rebuildable={1}, removable=[1])
        args.update(changes)
        return budget.replacement(ledger(self.data), 0, upper, **args)

    def replay(self, plan, *, apply=True, fail=False):
        import storage_budget as budget
        def remove(ident):
            self.deleted.append(ident)
            if apply:
                box(self.data)["cache"] = [dict(count=0, rows=[])]
            raise ConnectionError("response dropped")
        def upload():
            self.uploads.append(1)
            if fail:
                raise TimeoutError("upload")
        return budget.replay_replacement(plan, lambda: ledger(self.data), remove, upload, lambda: 87)

    def test_single_working_set_does_not_fit(self):
        decision = self.plan(7_040_000_000 + 2_850_000_000)
        self.assertEqual(decision["shortfall"], 890_000_000)
        self.assertEqual(self.replay(decision)["result"], "no-fit")
        for options in (dict(allow_before=False), dict(local_verified=False), dict(rebuildable=set())):
            self.assertTrue(self.replay(self.plan(7_000_000_000, **options))["paused"])
        self.assertFalse(self.deleted or self.uploads)

    def test_unknown_response_is_not_a_retry(self):
        plan = self.plan(7_000_000_000)
        result = self.replay(plan, apply=False)
        self.assertEqual(result["result"], "unknown")
        self.assertTrue(result["paused"])
        self.assertEqual(self.deleted, [1])
        self.assertFalse(self.uploads)

    def test_cold_recovery_preserves_original_failure(self):
        result = self.replay(self.plan(7_000_000_000), fail=True)
        self.assertEqual((self.deleted, self.uploads), ([1], [1]))
        self.assertEqual(result["result"], "failed")
        self.assertTrue(result["cold"] and result["paused"])
        self.assertEqual((result["error"], result["recovery_seconds"]), ("TimeoutError", 87))
        self.assertEqual(result["events"][-1]["status"], "absence-confirmed")

    def test_same_generation_read_and_verified_newest(self):
        import storage_budget as budget
        box(self.data)["cache"] = [dict(count=4, rows=[cache(1), cache(2), cache(3),
                                                        cache(4, key="cm-g2-deps-linux-x64-"+"f"*64)])]
        row = ledger(self.data)
        history = [dict(outcome="published", evidence=dict(objects=deepcopy(row["objects"])))]
        slot = dict(history=history, readers={"active": [2]})
        self.assertEqual(budget.superseded(row, slot), [1])
        self.assertEqual(budget.superseded(row, slot, [1]), [])
        self.assertFalse(budget.superseded(row, dict(slot, owner={"generation":9})))
        self.assertFalse(budget.superseded(row, {}))
        row["objects"][2]["version"] = "2"*64
        self.assertNotIn(3, budget.superseded(row, slot))

    def test_missing_response_on_actual_preview_protocol(self):
        test = Preview()
        test.setUp()
        test.args.yes = True
        def interrupted(*_):
            raise TimeoutError()
        with self.assertRaisesRegex(ValueError, "重新盘点"):
            test.commit(delete=interrupted)
        self.assertEqual(test.events[-1]["released"], 0)
        self.assertTrue(test.events[-1]["response_lost"])
        def applied(*args):
            test.remove(*args)
            raise TimeoutError()
        test.commit(delete=applied)
        self.assertEqual(test.deleted, [(LINUX, "artifact", 1)])
        self.assertTrue(test.events[-1]["response_lost"])
        self.assertEqual(test.events[-1]["status"], "confirmed")


class Events(unittest.TestCase):
    def test_source_allowlist_including_cancel_and_final_check(self):
        import storage_events as events
        env = dict(GITHUB_EVENT_NAME="workflow_run", GITHUB_REPOSITORY=inv.CM,
                   GITHUB_REF="refs/heads/main", GITHUB_WORKFLOW_REF=storage.storage_actions.WORKFLOW,
                   GITHUB_RUN_ATTEMPT="1", GITHUB_JOB="maintain", GITHUB_SHA="f", GITHUB_WORKFLOW_SHA="f")
        for path in events.SOURCES:
            for conclusion in ("success", "cancelled", "failure"):
                row = dict(status="completed", id=4, run_attempt=1, path=path,
                           repository=dict(full_name=inv.CM), conclusion=conclusion)
                event = events.event(env, dict(action="completed", workflow_run=row))
                self.assertEqual(event["status"], conclusion)
                with self.assertRaisesRegex(ValueError, "事件来源"):
                    events.event(env, dict(action="completed", workflow_run=dict(row, path="candidate")))
        self.assertEqual(events.choices(POLICY, env), [])

    def test_transfer_release_and_migration_keep_evidence(self):
        import storage_refs
        case = References()
        case.setUp()
        case.publish()
        case.db.producers[case.token]["records"][0]["origin"].update(name="units")
        case.rows[2]["name"] = "cm-units-90-1"
        storage_refs.remember_transfer(case.db.data, case.update)
        case.db.unsubscribe(case.cid, inv.utc(NOW).timestamp())
        pending = case.read(False)
        released = case.read()
        self.assertTrue(pending[0]["protected"])
        self.assertEqual(released[0]["reason"], "verified-final-consumer")
        self.assertEqual(released[2]["kind"], "units")
        self.assertIn("original-program", released[2]["protected"])
        self.assertTrue(released[1]["protected"])
        self.assertEqual(case.rows[2]["expires_at"], "2026-12-21T09:22:26Z")
        self.assertTrue(case.db.data["transfers"])
        self.assertFalse(case.db.data.get("executions"))

    def test_policy_pause_rejects_held_preview(self):
        import storage_events as events
        example = Preview()
        example.setUp()
        example.args.yes = True
        example.policy["writer"] = "paused"
        with self.assertRaises(ValueError):
            example.commit()
        self.assertFalse(example.deleted)
        with self.assertRaisesRegex(ValueError, "维护已暂停"):
            events.sweep(example.policy, {"CM_STORAGE_WRITE": "true"}, {"event": "schedule"})


if __name__ == "__main__":
    if sys.argv[1:] == ["--keep-cases"]:
        print(json.dumps(dict(keep_cases())))
    else:
        unittest.main()
