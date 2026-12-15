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

    def test_mixed_runner_images_return_only_old_programs_to_preparation(self):
        a, b = batch(1), batch(2)
        for item in (a, b):
            item["plans"][0]["platform"] = "windows-arm64"
            item["plans"][0]["worker"]["repository"] = CM + "-build-windows-arm64"
        b["manifest"]["units"]["mod-example"]["files"]["mod-example"] = "6" * 64
        old, new = "a" * 64, "b" * 64

        def collect(api, entry, actor, context):
            self.collect(api, entry, actor, context)
            for row in entry["productions"]:
                row["image"] = old if entry["plan"]["source"]["pr"] == 1 else new
                row["origin"]["created"] = (self.now + timedelta(seconds=row["origin"]["run"])).isoformat()
                if row["image"] == new:
                    row["sha256"] = "6" * 64

        with patch.object(flow, "exchange", side_effect=self.exchange):
            first = flow.reserve(None, a)
            self.assertTrue(flow.advance(None, a, first, 7, self.enqueue, collect))
            second = flow.reserve(None, b)
            self.assertFalse(flow.advance(None, b, second, 7, self.enqueue, collect))
            self.assertEqual(second["results"], [])
            self.assertEqual(self.jobs[-1]["role"], "produce")
            self.assertEqual(list(self.jobs[-1]["units"]), ["mod-example"])
            self.assertEqual(second["fallback"][0]["reason"], "ImageVersion")
            self.assertTrue(flow.advance(None, b, second, 7, self.enqueue, collect))
            self.assertEqual([p["role"] for p in self.jobs[3:]], ["produce", "produce", "produce", "accept"])
            self.assertEqual(
                {k for p in self.jobs[4:6] for k in p["units"]}, {"host", "test-example-lib-example"}
            )
            self.assertEqual({r["run"] for r in self.jobs[-1]["origins"]}, {4, 5, 6})
            self.assertFalse(second["results"][0]["choice"]["hits"])
            records = list(second["results"][0]["programs"].values())
            records[0]["image"] = old
            for r in records:
                r["origin"]["created"] = self.now.isoformat()
            with self.assertRaisesRegex(ValueError, "顺序不明确"):
                flow.execution.image_changes(records, {})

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
            return dict(status=phase, conclusion="success", head_sha=caller["sha"])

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
