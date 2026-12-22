"""托管 CI 的事件、队列与调度写入口夹具。"""

from collections import deque
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from urllib.error import HTTPError, URLError

from client_fixture import TARGET
from server import Server
from wait import GitHub, Limited, LocalFeed, Schedule, retry_delay, wait_for_event


def event(status="completed", conclusion="failure", **changes):
    return dict(TARGET, status=status, conclusion=conclusion,
                started=status != "queued", run_complete=status == "completed", **changes)


def put(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8")


class Clock:
    def __init__(self):
        self.now = 0
        self.delays = []

    def read(self):
        return self.now

    def wait(self, amount):
        self.delays.append(amount)
        self.now += amount


class Query:
    mode = "query"

    def __init__(self, batch, effect=lambda: None):
        self.batch = deque(batch)
        self.effect = effect
        self.queries = 0
        self.armed = False

    def subscribe(self):
        self.armed = True

    def current(self, targets):
        assert self.armed and targets
        self.queries += 1
        self.effect()
        value = self.batch.popleft()
        if isinstance(value, Exception):
            raise value
        return [value]


def run_wait(source, *, schedule=None, cursor=None, cancel=None, clock=None, release=True):
    plan = {"targets": [dict(TARGET, release=release)], "cursor": cursor or [], "deadline_sec": 7000}
    if schedule:
        plan["targets"] = [dict(plan["targets"][0], operation="target", intent=intent(),
                                platform="linux", arch="x64")]
        plan["deadline_sec"] = 1200
    clock = clock or Clock()
    return wait_for_event(plan, source, cancel or threading.Event(), clock.read, clock.wait, schedule)


def early_and_duplicate():
    current = event()
    prior = dict(current, attempt=1)
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        (root/"events").touch()
        put(root/"state", [current])

        class Arrival(LocalFeed):
            def subscribe(self):
                super().subscribe()
                with self.path.open("a", encoding="utf-8") as stream:
                    for row in (prior, current, current):
                        stream.write(json.dumps(row) + "\n")

        settings = {"snapshot": str(root/"state"), "events": str(root/"events")}
        result = run_wait(Arrival(settings))
        assert result["mode"] == "push" and result["network_queries"] == 0
        assert len(result["changes"]) == 1 and result["changes"][0]["attempt"] == 2
        assert [row["attempt"] for row in result["prior_attempts"]] == [1]
        duplicate = run_wait(Arrival(settings), cursor=result["cursor"])
        assert duplicate["status"] == "settled" and not duplicate["changes"]
        return {"first": result, "reopened": duplicate}


def polling():
    queued = event("queued", None)
    running = event("in_progress", None)
    passed = event(conclusion="success")
    clock = Clock()
    result = run_wait(Query([queued, dict(queued, updated_at="irrelevant"), running, passed]), clock=clock)
    assert result["network_queries"] == 4 and len(result["changes"]) == 1
    assert clock.delays == [120, 240, 300]
    delay = Clock()
    result2 = run_wait(Query([queued] * 5 + [passed]), clock=delay)
    assert delay.delays == [120, 240, 300, 300, 300]
    assert result2["status"] == "decision"
    limit = Clock()
    assert retry_delay({"Retry-After": "660"}, 1) == 660
    assert retry_delay({"X-RateLimit-Remaining": "0", "X-RateLimit-Reset": "900"}, 20) == 880
    result3 = run_wait(Query([Limited(660), URLError("transient"), passed]), clock=limit)
    assert limit.delays == [660, 120] and result3["network_queries"] == 3
    broken = run_wait(Query([URLError("offline")] * 3))
    assert broken["status"] == "source_unavailable" and broken["network_queries"] == 3
    cancel = threading.Event()
    cut = run_wait(Query([queued], cancel.set), cancel=cancel)
    assert cut["status"] == "cancelled" and cut["network_queries"] == 1 and not cut["cursor"]
    return {"normal_seconds": clock.delays, "long_queue_seconds": delay.delays,
            "rate_limit_seconds": limit.delays, "normal_queries": result["network_queries"],
            "model_accounting": result["main_model_requests"], "cancelled": cut}


def github_binding():
    paths = []
    run = {"id": TARGET["run"], "run_attempt": TARGET["attempt"], "repository": {"full_name": TARGET["repo"]},
           "head_sha": TARGET["tested"], "status": "completed", "path": TARGET["workflow"]+"@fixture",
           "pull_requests": [{"head": {"sha": TARGET["candidate"]}}]}
    job = {"id": TARGET["job"], "run_id": TARGET["run"], "run_attempt": TARGET["attempt"],
           "status": "completed", "conclusion": "failure", "runner_id": 8, "steps": [1]}

    def opener(request, timeout):
        assert request.get_method() == "GET" and timeout == 10
        paths.append(request.full_url)
        assert request.full_url.startswith("https://api.github.com/repos/fixture/cm/actions/runs/701/attempts/2")
        value = {"jobs": [dict(job, run_attempt=1), job]} if "/jobs" in request.full_url else run
        return io.BytesIO(json.dumps(value).encode())

    source = GitHub(opener)
    result = run_wait(source)
    assert result["changes"][0]["job"] == 73 and result["network_queries"] == 2
    run["head_sha"] = "d"*40
    assert not source.current([TARGET])

    cancel = threading.Event()

    def cancel_after_run(request, timeout):
        assert "/jobs" not in request.full_url
        cancel.set()
        return io.BytesIO(json.dumps(dict(run, repository={"full_name": TARGET["repo"]})).encode())

    run["head_sha"] = TARGET["tested"]
    stopped = run_wait(GitHub(cancel_after_run, cancel), cancel=cancel)
    assert stopped["status"] == "cancelled" and stopped["network_queries"] == 1
    run["head_sha"] = TARGET["tested"]
    run["repository"]["full_name"] = "fixture/forged"
    assert not source.current([TARGET])

    def limited(request, timeout):
        raise HTTPError(request.full_url, 429, "limit", {"Retry-After": "360"}, None)

    try:
        GitHub(limited).get("repos/fixture/cm/actions/runs/701/attempts/2")
    except Limited as limit:
        assert limit.seconds == 360
    else:
        raise AssertionError("缺少限流信号")
    return {"requests": paths, "binding": result["changes"][0], "verified_queries": 2}


def intent(candidate=TARGET["candidate"]):
    return {"repo": TARGET["repo"], "base": "c"*40, "candidate": candidate,
            "target": {"kind": "workflow", "workflow": "fixture.yml", "tested": TARGET["tested"],
                       "batch": "verified" if candidate == TARGET["candidate"] else "replacement"}}


class SchedulingFixture:
    def __init__(self, root):
        self.root = root
        self.program = os.environ["CM_SCHEDULE_PROGRAM"]
        self.directory = root/"openspec/scheduling"
        (self.directory/"history").mkdir(parents=True)
        (root/"openspec/changes/m1-90-fixture").mkdir(parents=True)
        self.tasks = root/"openspec/changes/m1-90-fixture/tasks.md"
        self.state = self.directory/"state.json"
        put(self.state, {"revision": 17, "updated_at": "2026-01-02T03:04:05Z", "repo": TARGET["repo"],
                         "mode": "running", "coordinator": "fixture-session", "reconcile_required": False,
                         "tasks": {}, "batches": {
                            "verified": {"weight": "heavy", "phase": "reserved", "product": True,
                                         "repo": TARGET["repo"], "head": TARGET["candidate"]},
                            "other": {"weight": "heavy", "phase": "running", "product": False},
                            "replacement": {"weight": "heavy", "phase": "reserved", "product": True,
                                            "repo": TARGET["repo"], "head": "e"*40},
                         }, "integration": None})
        (self.directory/"dependencies.yaml").write_text(
            "version: 2\nlimits:\n  active_default: 1\n  active_independent: 2\n  active_temporary: 3\n"
            "  heavy_batches: 2\n  product_reserve: 1\n  awaiting_heavy_batches: 1\n  integration_batches: 1\n"
            "rules:\n  - tasks: [m1-90/1.1]\n    develop: fixture\n", encoding="utf-8")
        self.tasks.write_text("# Tasks\n\n- [x] 1.1 Fixture\n", encoding="utf-8")
        (self.directory/"history/events.jsonl").write_text('{"revision":17,"event":"fixture"}\n', encoding="utf-8")
        (self.directory/"dashboard.md").write_text("# 看板\n\n修订 17 · 夹具\n", encoding="utf-8")
        self.record("target", "intent", intent=intent())

    def schedule(self, **overrides):
        return Schedule(dict({"root": str(self.root), "program": self.program, "coordinator": "fixture-session",
                              "revision": self.revision(), "handoffs_pending": False,
                              "user_decisions": False, "checks": []}, **overrides))

    def revision(self):
        return json.loads(self.state.read_text(encoding="utf-8"))["revision"]

    def record(self, name, action, actor="fixture-session", **data):
        request = self.root/"record.json"
        put(request, dict(id=name, action=action, coordinator=actor, revision=self.revision(),
                          at="2026-01-02T03:04:05Z", **data))
        return self.schedule().command("record", str(request))

    def light(self):
        repo = self.root/"work"
        repo.mkdir()
        def git(*args):
            return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()
        git("init", "-b", "fixture")
        git("remote", "add", "origin", "https://github.com/fixture/cm.git")
        git("-c", "user.email=fixture@example.invalid", "-c", "user.name=Fixture",
            "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "fixture")
        path = self.root/"check.json"
        put(path, {"task": "m1-90/1.1", "repo": TARGET["repo"], "worktree": str(repo),
                   "branch": "fixture", "base": git("rev-parse", "HEAD"), "paths": ["generated/ci"]})
        return str(path)


def readiness():
    with tempfile.TemporaryDirectory() as directory:
        fixture = SchedulingFixture(Path(directory))
        # 两批重型在途，独立轻量写入仍可开发。
        state = json.loads(fixture.state.read_text(encoding="utf-8"))
        state["batches"]["replacement"]["phase"] = "released"
        put(fixture.state, state)
        source = Query([event()])
        fixture.tasks.write_text("# Tasks\n\n- [ ] 1.1 Fixture\n", encoding="utf-8")
        light = fixture.light()
        assert len(fixture.schedule().command("summary")["capacity"]["active"]) == 2
        result = run_wait(source, schedule=fixture.schedule(checks=[light]))
        assert result["status"] == "work_ready" and not source.armed
        assert run_wait(source, schedule=fixture.schedule())["status"] == "work_ready"
        fixture.tasks.write_text("# Tasks\n\n- [x] 1.1 Fixture\n", encoding="utf-8")
        assert run_wait(source, schedule=fixture.schedule(user_decisions=True))["status"] == "work_ready"
        before = fixture.revision()
        def no_write_lock():
            assert not (fixture.directory/".write-lock").exists(), "等待期间持锁"
        source = Query([event(conclusion="success")], effect=no_write_lock)
        available = run_wait(source, schedule=fixture.schedule())
        assert available["status"] == "decision" and fixture.revision() == before + 1
        assert len(available["changes"]) == 1 and len(available["cursor"]) == 1
        repeated = run_wait(Query([event(conclusion="success")]), schedule=fixture.schedule(),
                            cursor=available["cursor"])
        assert repeated["status"] == "settled" and fixture.revision() == before + 1
        fixture.record("completion", "finish_batch", batch="verified")
        capacity = fixture.schedule().command("summary")["capacity"]
        assert len(capacity["active"]) == 1
        return {"light": result["status"], "terminal": available, "duplicate": repeated["status"], "capacity": capacity}


def schedule_reconcile():
    with tempfile.TemporaryDirectory() as directory:
        base = Path(directory)
        rebind = SchedulingFixture(base/"candidate")
        stale = Query([event()], effect=lambda: rebind.record("replacement", "intent", intent=intent("e"*40)))
        changed = run_wait(stale, schedule=rebind.schedule())
        assert changed["status"] == "reconcile_required" and not rebind.schedule().command("summary")["evidence"]

        ownership = SchedulingFixture(base/"ownership")
        def handover():
            ownership.record("pause", "pause")
            ownership.record("resume", "resume", actor="new-owner", confirmed=True)
            ownership.record("confirm", "confirm_reconciled", actor="new-owner", confirmed=True)
        lost = run_wait(Query([event()], effect=handover), schedule=ownership.schedule())
        assert lost["status"] == "ownership_changed" and lost["changes"] == []

        fixture = SchedulingFixture(base/"disconnect")
        cancel = threading.Event()
        revision = fixture.revision()
        disconnected = run_wait(Query([event()], effect=cancel.set), schedule=fixture.schedule(), cancel=cancel)
        assert disconnected["status"] == "cancelled" and fixture.revision() == revision
        restored = run_wait(Query([event()]), schedule=fixture.schedule())
        assert restored["status"] == "decision" and fixture.revision() == revision + 1
        duplicate = run_wait(Query([event()]), schedule=fixture.schedule())
        assert duplicate["status"] == "settled" and fixture.revision() == revision + 1
        summary = fixture.schedule().command("summary")
        assert len(summary["evidence"]) == 1 and not summary["pending"] and not summary["lock_present"]
        return {"candidate_replaced": changed["status"], "owner_changed": lost["status"],
                "disconnect": disconnected["status"], "reopened": restored, "repeated": duplicate["status"]}


def manual_fallback():
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory)/"plan.json"
        plan = {"targets": [TARGET], "source": {"kind": "github"}, "cursor": [event("in_progress", None)],
                "deadline_sec": 90, "transport": {"wrapper": "codex app-server stdio", "tool_timeout_sec": 60}}
        put(path, plan)
        server = Server(path)
        server.client_info = {"name": "codex-mcp-client", "version": "0.177.4"}
        server.protocol = "2025-06-18"
        before = path.read_bytes()
        result = server.wait(plan)
        assert result["status"] == "unqualified_transport" and result["network_queries"] == 0
        assert result["cursor"] == plan["cursor"] and result["targets"][0]["attempt"] == TARGET["attempt"]
        assert path.read_bytes() == before
        return result


if __name__ == "__main__":
    report = {test.__name__: test() for test in (
        early_and_duplicate, polling, github_binding, readiness, schedule_reconcile, manual_fallback,
    )}
    put(Path(os.environ["CM_WAIT_EVIDENCE"])/"fixtures.json", report)
    print(json.dumps({key: "pass" for key in report}, ensure_ascii=False))
