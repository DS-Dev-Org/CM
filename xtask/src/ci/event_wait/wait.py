"""调度外部事件等待。一次调用交付一次决定。"""

from collections import defaultdict
from email.utils import parsedate_to_datetime
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener


IDENTITY = ("repo", "candidate", "tested", "workflow", "run", "attempt", "job")
PHASES = {"queued", "in_progress", "completed"}


def identity(row):
    key = tuple(row[name] for name in IDENTITY)
    repo, candidate, tested, workflow, *numbers = key
    if (not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo)
            or any(part in (".", "..") for part in repo.split("/"))
            or any(not re.fullmatch(r"[a-f0-9]{40}", sha) for sha in (candidate, tested))
            or not re.fullmatch(r"[A-Za-z0-9_./-]+\.ya?ml", workflow)
            or any(type(number) is not int or number < 1 for number in numbers)):
        raise ValueError("等待目标身份无效")
    return key


def observed(row):
    status = row["status"]
    conclusion = row.get("conclusion")
    if status not in PHASES or (status == "completed") != bool(conclusion):
        raise ValueError("观察状态不完整")
    if conclusion and conclusion not in {
        "success", "failure", "cancelled", "timed_out", "action_required",
        "neutral", "skipped", "stale", "startup_failure",
    }:
        raise ValueError("终态种类未知")
    return dict(zip(IDENTITY, identity(row)), status=status, conclusion=conclusion,
                started=row.get("started") is True, run_complete=row.get("run_complete") is True)


class LocalFeed:
    """已订阅的本地追加事件只作提示，当前快照供复核。"""

    mode = "push"
    queries = 0

    def __init__(self, data):
        self.snapshot = Path(data["snapshot"])
        self.path = Path(data["events"])

    def subscribe(self):
        self.position = self.path.stat().st_size

    def hints(self):
        with self.path.open("rb") as stream:
            if stream.seek(0, os.SEEK_END) < self.position:
                raise ValueError("事件源已轮转，需要对账")
            stream.seek(self.position)
            data = stream.read()
        lines = data.split(b"\n")
        self.position += len(data) - len(lines[-1])
        return [json.loads(line) for line in lines[:-1] if line.strip()]

    def current(self, targets):
        return json.loads(self.snapshot.read_text(encoding="utf-8"))


class Limited(Exception):
    def __init__(self, seconds):
        self.seconds = seconds


def retry_delay(headers, now):
    delays = [0]
    retry = headers.get("Retry-After")
    if retry:
        if retry.isdecimal():
            delays.append(float(retry))
        else:
            delays.append(parsedate_to_datetime(retry).timestamp() - now)
    reset = headers.get("X-RateLimit-Reset")
    if headers.get("X-RateLimit-Remaining") == "0" and reset and reset.isdecimal():
        delays.append(float(reset) - now)
    return max(delays) or 120


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class GitHub:
    mode = "query"

    def __init__(self, opener=None, cancel=None):
        self.open = opener or build_opener(NoRedirect()).open
        self.cancel = cancel
        self.queries = 0

    def subscribe(self):
        pass

    def get(self, path):
        if self.cancel is not None and self.cancel.is_set():
            raise InterruptedError("等待已取消")
        headers = {"Accept": "application/vnd.github+json", "User-Agent": "cm-event-wait"}
        token = os.environ.get("CM_EVENT_WAIT_READ_TOKEN")
        if token:
            headers["Authorization"] = "Bearer " + token
        self.queries += 1
        request = Request("https://api.github.com/" + path, headers=headers, method="GET")
        try:
            with self.open(request, timeout=10) as response:
                return json.load(response)
        except HTTPError as exc:
            if exc.code == 429 or (exc.code == 403 and
                    ("Retry-After" in exc.headers or exc.headers.get("X-RateLimit-Remaining") == "0")):
                raise Limited(retry_delay(exc.headers, time.time())) from None
            if exc.code >= 500:
                raise URLError("GitHub 暂时不可用") from None
            raise ValueError(f"GitHub 只读查询返回 {exc.code}") from None

    def current(self, targets):
        grouped = defaultdict(list)
        for target in targets:
            grouped[target["repo"], target["run"], target["attempt"]].append(target)
        rows = []
        for (repo, run_id, attempt), group in grouped.items():
            path = f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}"
            run = self.get(path)
            if (run.get("id"), run.get("run_attempt"), (run.get("repository") or {}).get("full_name")) != (run_id, attempt, repo):
                continue
            jobs = {}
            for page in range(1, 31):
                found = self.get(f"{path}/jobs?per_page=100&page={page}")["jobs"]
                jobs.update({job["id"]: job for job in found
                             if job["run_id"] == run_id and job["run_attempt"] == attempt})
                if len(found) < 100 or all(target["job"] in jobs for target in group):
                    break
            for target in group:
                proposed = {pr.get("head", {}).get("sha") for pr in run.get("pull_requests", [])}
                tested = run.get("head_sha")
                workflow = run.get("path", "").split("@", 1)[0]
                if (target["candidate"] not in {tested, *proposed}
                        or target["tested"] != tested or target["workflow"] != workflow):
                    continue
                job = jobs.get(target["job"])
                if job is None:
                    if run.get("status") == "completed":
                        raise ValueError("终态缺少目标作业，须核对实际运行")
                    continue
                status = {"requested": "queued", "pending": "queued"}.get(job["status"], job["status"])
                rows.append(dict(target, status=status,
                                 conclusion=job.get("conclusion"),
                                 started=bool(job.get("runner_id") and job.get("steps")),
                                 run_complete=run.get("status") == "completed"))
        return rows


class Schedule:
    def __init__(self, settings):
        self.settings = settings
        self.revision = settings["revision"]
        self.state_path = Path(settings["root"]) / "openspec/scheduling/state.json"
        self.stamp = self.state_stamp()

    def state_stamp(self):
        stat = self.state_path.stat()
        return stat.st_mtime_ns, stat.st_size, stat.st_ino

    def command(self, *args):
        result = subprocess.run([self.settings["program"], "--root", self.settings["root"], *args],
                                capture_output=True, timeout=12, check=True, encoding="utf-8")
        return json.loads(result.stdout)

    def current(self, check_ready=False):
        snapshot = self.command("summary")
        if snapshot["coordinator"] != self.settings["coordinator"] or snapshot["mode"] != "running":
            return "ownership_changed"
        if snapshot["revision"] != self.revision or snapshot["reconcile_required"] or snapshot["lock_present"]:
            return "reconcile_required"
        if check_ready:
            if self.settings["handoffs_pending"] or self.settings["user_decisions"]:
                return "work_ready"
            ready = set(snapshot["readiness"]["dependency_ready"])
            ready.difference_update(row["task"] for row in snapshot["occupied"])
            for request in self.settings["checks"]:
                checked = self.command("check", request)
                if checked["allowed"]:
                    return "work_ready"
                ready.discard(checked["task"])
            if ready:
                return "work_ready"
        return None

    def changed(self):
        stamp = self.state_stamp()
        if stamp == self.stamp:
            return None
        self.stamp = stamp
        return self.current()

    def save(self, target, event, cancel):
        intent = target["intent"]
        workflow = intent["target"]
        if (intent["repo"], intent["candidate"], workflow["kind"], workflow["tested"], workflow["workflow"]) != (
                event["repo"], event["candidate"], "workflow", event["tested"], Path(event["workflow"]).name):
            return "reconcile_required"
        status = {"success": "passed", "skipped": "skipped", "cancelled": "cancelled"}.get(
            event["conclusion"], "failed")
        if not event["started"] and status != "skipped":
            status = "not_started"
        receipt = {"operation": target["operation"], "observed": intent, "reference": {
            "kind": "job", "run": event["run"], "attempt": event["attempt"], "job": event["job"],
            "platform": target["platform"], "arch": target["arch"], "started": event["started"],
            "status": status, "run_complete": event["run_complete"],
        }}
        with tempfile.TemporaryDirectory(prefix="cm-event-receipt-") as directory:
            request = Path(directory) / "request.json"
            request.write_text(json.dumps({"receipts": [receipt]}), encoding="utf-8")
            result = self.command("reconcile", str(request))
            if result["conflicts"] or result["revision"] != self.revision or self.current():
                return "reconcile_required"
            if cancel.is_set():
                return "cancelled"
            if result["proposed_receipts"]:
                request.write_text(json.dumps({
                    "coordinator": self.settings["coordinator"], "revision": self.revision,
                    "id": target["operation"], "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    "action": "receipt", "receipt": receipt,
                }), encoding="utf-8")
                self.revision = self.command("record", str(request))["revision"]
                self.stamp = self.state_stamp()
            else:
                return "already_recorded"
        return None


def wait_for_event(plan, source, cancel, clock=time.monotonic, sleep=None, schedule=None):
    targets = {identity(target): target for target in plan["targets"]}
    if len(targets) != len(plan["targets"]) or not targets:
        raise ValueError("等待目标为空或重复")
    cursor = {identity(row): observed(row) for row in plan.get("cursor", []) if identity(row) in targets}
    prior = {}
    pause = sleep or cancel.wait
    deadline = clock() + plan["deadline_sec"]
    delay = 120
    transient = 0

    def result(status, changes=()):
        return {"status": status, "mode": source.mode, "network_queries": source.queries,
                "main_model_requests": None, "changes": list(changes),
                "cursor": list(cursor.values()), "prior_attempts": list(prior.values()),
                "schedule_revision": schedule.revision if schedule else None}

    def apply_rows(rows, changes):
        for raw in rows:
            if cancel.is_set():
                return "cancelled"
            key = identity(raw)
            if key not in targets:
                if any(key[:5] == tracked[:5] and key[5] < tracked[5] for tracked in targets):
                    prior[key] = observed(raw)
                continue
            event = observed(raw)
            old = cursor.get(key)
            if old == event or (old and old["status"] == "completed"
                                and (old["run_complete"] or not event["run_complete"]
                                     or old["conclusion"] != event["conclusion"])):
                continue
            if event["status"] == "completed":
                guard = schedule.current() if schedule else None
                if guard:
                    return guard
                if schedule:
                    guard = schedule.save(targets[key], event, cancel)
                    if guard == "already_recorded":
                        cursor[key] = event
                        continue
                    if guard:
                        return guard
                if event["conclusion"] != "success" or (targets[key]["release"] and event["run_complete"]):
                    changes.append(event)
            cursor[key] = event
        return None

    if schedule:
        status = schedule.current(check_ready=True)
        if status:
            return result(status)
    source.subscribe()
    initial = True
    while not cancel.is_set():
        remaining = deadline - clock()
        if remaining <= 0:
            return result("transport_limit")
        changes = []
        try:
            if schedule and (guard := schedule.changed()):
                return result(guard)
            if source.mode == "push":
                hints = source.hints()
                # 先订阅，再读现状。后续通知只触发现状核对。
                for hint in hints:
                    key = identity(hint)
                    if key not in targets and any(key[:5] == tracked[:5] and key[5] < tracked[5] for tracked in targets):
                        prior[key] = observed(hint)
                rows = source.current(list(targets.values())) if initial or hints else []
                next_delay = 0.25
            else:
                rows = source.current(list(targets.values()))
                statuses = [row["status"] for row in rows if identity(row) in targets]
                next_delay = delay
                delay = min(delay * 2, 300) if statuses and all(status == "queued" for status in statuses) else 120
            if cancel.is_set():
                return result("cancelled")
            if clock() >= deadline:
                return result("transport_limit")
            initial = False
            transient = 0
            guard = apply_rows(rows, changes)
            if guard:
                return result(guard)
            if changes:
                return result("decision", changes)
            if len(cursor) == len(targets) and all(row["status"] == "completed"
                    and (row["run_complete"] or not targets[key]["release"]) for key, row in cursor.items()):
                return result("settled")
        except Limited as limit:
            next_delay = limit.seconds
        except InterruptedError:
            return result("cancelled")
        except (URLError, TimeoutError):
            transient += 1
            if transient >= 3:
                return result("source_unavailable")
            next_delay = 120 * transient
        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
            return result("reconcile_required")
        pause(max(0, min(next_delay, deadline - clock())))
    return result("cancelled")
