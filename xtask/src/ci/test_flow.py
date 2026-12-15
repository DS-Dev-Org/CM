"""回放申请、派发、发布、断点恢复和收尾，不需要外部令牌。"""
# M1-10 临时验证 B。两个候选使用相同的编译和验收输入。

from copy import deepcopy
from datetime import datetime, timezone, timedelta
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from catalog import CM
from coordination import empty
import flow
import reservation
from review import digest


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
        environment={},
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
