"""用服务端作业时间和订阅事件回放实际消耗。"""
import json
from copy import deepcopy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from coordination import consumer
from cost import summarize
from timeline import job_times, intervals


def job(jid, start, end, *, number=8, attempt=1, **extra):
    return dict(id=jid, run_id=number, run_attempt=attempt, started_at=start,
                completed_at=end, conclusion="success", steps=[], **extra)


def record(*jobs, repo="worker", created=0, role="produce"):
    run = dict(id=jobs[0]["run_id"], run_attempt=jobs[0]["run_attempt"], created_at=created)
    if run["run_attempt"] != 1:
        run["queued_at"] = created
    item = dict(id=run["id"], attempt=run["run_attempt"], seconds=job_times(run, jobs))
    return dict(plan=dict(worker=dict(repository=repo, sha="a"*40), platform="linux-x64",
                          pipeline="standard", role=role), attempts=[item])


def sample(*records, name="candidate", start=0, end=55, decision="success"):
    return dict(batch=dict(candidate=dict(source=dict(sha=name, base_sha="old")),
                           dispatch=dict(run_id=5, attempt=1)), trigger_at=start,
                concluded_at=end, results=list(records), decision=decision)


def result(*records, **kwargs):
    return summarize([sample(*records, **kwargs)])["candidates"]["candidate"]["timeline"]


class Costs(unittest.TestCase):
    def test_parallel_55_70(self):
        a, b = record(job(1, 10, 40)), record(job(2, 10, 50))
        value = summarize([sample(a, b, deepcopy(a))])
        self.assertEqual((value["jobs"], value["runs"], value["totals"]["runner"]), (2, 1, 70))
        trace = value["candidates"]["candidate"]["timeline"]
        self.assertEqual([trace[k] for k in ("elapsed", "queue", "summary_seconds")], [55, 10, 5])
        self.assertEqual(trace["critical_path"], ["worker/8/1/2"])
        self.assertEqual([s["seconds"] for s in trace["segments"]], [10,40,5])
        duplicate = deepcopy(a)
        duplicate["attempts"][0]["seconds"]["jobs"][0]["runner"] = 32
        with self.assertRaises(ValueError):
            summarize([sample(a, duplicate)])

    def test_retry_and_physical_identity(self):
        a = record(job(1, 5, 15))
        b = record(job(1, 19, 27, attempt=2), created=16)
        a["attempts"].extend(b["attempts"])
        other = record(job(1, 3, 6), repo="another")
        value = summarize([sample(a, other, a)])
        self.assertEqual(value["totals"], dict(queue=11, runner=21))
        self.assertEqual(value["runs"], 3)
        self.assertEqual(result(a, other)["critical_path"], ["worker/8/1/1", "worker/8/2/1"])

    def test_shared_cancelled(self):
        production = record(job(1, 2, 45))
        def view(name, start, end, decision):
            state = sample(production, name=name, start=start, end=end, decision=decision)
            plan = dict(production["plan"], reuse="auto", source=name, dispatch=state["batch"]["dispatch"])
            who = consumer(plan)
            pending = dict(audit=[dict(operation="join", at=10, request="build", subscriber="other"),
                                  dict(operation="published", at=46, request="build")],
                           consumers={who:dict(since=start, requests={"build":["host"]})},
                           producers={"build":dict(run=8, subscribers={who:start})})
            state["flow"] = dict(pending=pending, tasks=[dict(plan=plan)])
            return state
        a, b = view("first", 1, 50, "success"), view("second", 10, 30, "cancelled")
        data = summarize([a, b])
        self.assertEqual(data["totals"]["runner"], 43)
        first, second = data["candidates"].values()
        self.assertEqual([first["shared"], second["shared"]], [45, 20])
        self.assertIn("cancelled", second["timeline"]["issues"])
        self.assertEqual(second["subscriptions"][0]["end"], 30)

    def test_no_runner(self):
        item = record(job(7, 0, 30, runner_id=0))
        value = summarize([sample(item, decision="failure")])
        self.assertEqual(value["unassigned"], 1)
        self.assertEqual(value["totals"], {"queue":30})
        self.assertIsNone(result(item)["jobs"][0]["runner"])
        self.assertFalse(result(item)["critical_path"])

    def test_dispatched_after_production(self):
        producer = record(job(9, 3, 20))
        worker = record(job(10, 27, 40, number=9), job(11, 42, 50, number=9), role="accept", created=22)
        worker["programs"] = {"host":dict(origin=dict(repository="worker", run=8, attempt=1))}
        trace = result(worker, producer, record(job(12, 1, 47, number=7), repo="CM", role="quick"))
        self.assertEqual(trace["critical_path"], ["worker/8/1/9","worker/9/1/10","worker/9/1/11"])
        self.assertEqual(trace["queue"], 10)
        self.assertEqual(trace["base"], "old")
        self.assertIn("stale", result(worker, producer, decision="stale")["issues"])

    def test_bad_clocks_and_missing(self):
        for row, reason in ((job(22, None, 5),"missing-time"), (job(22, 8, 2),"clock-skew")):
            trace = result(record(row))
            self.assertFalse(trace["critical_path"])
            self.assertIn(reason, str(trace["issues"]))
            self.assertIsNone(trace["jobs"][0]["runner"])
        self.assertIsNone(result(start=100)["elapsed"])
        self.assertIsNone(result(end=None)["elapsed"])
        raw = dict(id=2, run_attempt=1)
        with self.assertRaises(ValueError):
            job_times(raw, [job(1, 2, 3)])
        hidden = job(1, 2, 3)
        hidden["steps"] = [dict(name="secret!", started_at=2,completed_at=3)]
        self.assertNotIn("secret!", json.dumps(record(hidden)))

    def test_overlap(self):
        self.assertEqual(intervals([(0, 30), (30, 90)])["seconds"], 90)
        self.assertEqual(intervals([(0, 30), (20, 80)]), dict(seconds=80, overlap=10, intervals=[[0,80]]))


if __name__ == "__main__":
    unittest.main()
