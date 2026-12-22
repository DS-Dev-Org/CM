"""用真实 Codex app-server 和回环 Responses 服务验收 stdio 等待。"""

from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request

from server import Server
from wait import GitHub, wait_for_event


VERSION = "0.177.4"
PLATFORMS = {
    "linux-x64": ("codex-x86_64-unknown-linux-musl.tar.gz",
                  "ce7f935d57c42f85e579062da33705e99bd1f88dd174d2abd866db077e63d22c"),
    "windows-x64": ("codex-x86_64-pc-windows-msvc.exe.tar.gz",
                    "16a0ee67afa1a9bbf5efe294784ea35ebcc655485a5d903d310374b74065d6b3"),
}
TARGET = {"repo": "fixture/cm", "candidate": "a"*40, "tested": "b"*40, "workflow": ".github/workflows/fixture.yml",
          "run": 701, "attempt": 2, "job": 73, "release": True}
CALL = "fixture_wait_call"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def official_client(platform, root):
    name, sha = PLATFORMS[platform]
    archive = root / name
    if not archive.exists():
        url = f"https://github.com/openai/codex/releases/download/rust-v{VERSION}/{name}"
        with urllib.request.urlopen(url, timeout=80) as response, archive.open("wb") as stream:
            shutil.copyfileobj(response, stream)
    assert digest(archive) == sha, "官方客户端归档摘要不匹配"
    suffix = ".exe" if platform == "windows-x64" else ""
    client = root / ("codex" + suffix)
    with tarfile.open(archive, "r:gz") as package:
        expected = {client.name, name.removesuffix(".tar.gz")}
        matches = [entry for entry in package.getmembers() if entry.isfile() and Path(entry.name).name in expected]
        assert len(matches) == 1, "找不到唯一的客户端程序"
        with package.extractfile(matches[0]) as source, client.open("wb") as stream:
            shutil.copyfileobj(source, stream)
    client.chmod(0o700)
    return client, {"archive": name, "archive_sha256": sha, "client_sha256": digest(client)}


def selected_tool(tools):
    for entry in tools:
        if entry.get("type") == "namespace":
            for tool in entry.get("tools", []):
                if tool["name"].endswith("wait_for_event"):
                    return {"name": tool["name"], "namespace": entry["name"]}
        elif entry.get("name", "").endswith("wait_for_event"):
            return {"name": entry["name"]}
    return None


@contextmanager
def model_service():
    requests = []
    errors = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.send_error(404)

        def do_POST(self):
            if self.path != "/v1/responses":
                self.send_error(404)
                return
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            items = request.get("input", [])
            tools = list(request.get("tools", []))
            for item in items:
                if item.get("type") == "additional_tools":
                    tools.extend(item["tools"])
            tool = selected_tool(tools)
            output = [item.get("output") for item in items if item.get("call_id") == CALL
                      and item.get("type") == "function_call_output"]
            requests.append({"time": time.monotonic(), "output_count": len(output),
                             "output": output, "tool": tool})
            index = len(requests)
            key = f"fixture-response-{index}"
            if index == 1 and not tool:
                errors.append({"advertised": [item.get("name", item.get("type")) for item in tools]})
                self.send_error(400)
                return
            if index == 1:
                item = {"id": "fixture-call", "type": "function_call", "call_id": CALL, "arguments": "{}", **tool}
            else:
                item = {"id": "fixture-answer", "type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "Fixture continuation."}]}
            frames = [
                {"type": "response.created", "response": {"id": key}},
                {"type": "response.output_item.done", "output_index": 0, "item": item},
                {"type": "response.completed", "response": {"id": key, "usage": {
                    "input_tokens": 8, "output_tokens": 2, "total_tokens": 10}}},
            ]
            body = "".join("data: " + json.dumps(frame) + "\n\n" for frame in frames).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except (OSError, BrokenPipeError):
                pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", requests, errors
        finally:
            server.shutdown()
            thread.join()


class Client:
    def __init__(self, binary, cwd, env, stderr):
        self.proc = subprocess.Popen([str(binary), "app-server"], cwd=cwd, env=env,
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr,
                                     text=True, encoding="utf-8")
        self.cv = threading.Condition()
        self.messages = []
        self.ended = False
        self.number = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        try:
            for line in self.proc.stdout:
                with self.cv:
                    self.messages.append((time.monotonic(), json.loads(line)))
                    self.cv.notify_all()
        finally:
            with self.cv:
                self.ended = True
                self.cv.notify_all()

    def expect(self, predicate, timeout=25):
        limit = time.monotonic() + timeout
        with self.cv:
            while True:
                for at, message in self.messages:
                    if predicate(message):
                        return at, message
                if self.ended:
                    raise RuntimeError("客户端在预期通知前关闭")
                amount = limit - time.monotonic()
                if amount <= 0:
                    raise TimeoutError("客户端未发出预期通知")
                self.cv.wait(amount)

    def send(self, **message):
        self.proc.stdin.write(json.dumps(message) + "\n")
        self.proc.stdin.flush()

    def ask(self, method, **params):
        self.number += 1
        number = self.number
        self.send(method=method, id=number, params=params)
        _, message = self.expect(lambda item: item.get("id") == number and "method" not in item)
        if "error" in message:
            raise RuntimeError(f"{method}: {message['error']}")
        return message.get("result")

    def close(self):
        if not self.proc.stdin.closed:
            self.proc.stdin.close()
        try:
            self.proc.wait(15)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(10)
            raise
        finally:
            self.reader.join(5)
            self.proc.stdout.close()


def mcp_item(message, method):
    item = message.get("params", {}).get("item", {})
    return message.get("method") == method and item.get("type") == "mcpToolCall" and item.get("tool") == "wait_for_event"


def read_trace(path):
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines(keepends=True)
            if line.endswith("\n")]


def trace_event(path, event, timeout=20):
    limit = time.monotonic() + timeout
    while time.monotonic() < limit:
        for entry in read_trace(path):
            if entry["event"] == event:
                return entry
        time.sleep(0.05)
    raise TimeoutError(f"工具没有记录 {event}")


def prepare_observation(root, duration, ready=False, deadline=None):
    plan = root / "plan.json"
    if not plan.exists():
        plan.write_text(json.dumps({
            "source": {"kind": "local", "snapshot": str(root/"state.json"), "events": str(root/"events.jsonl")},
            "targets": [TARGET], "deadline_sec": deadline or max(30, duration + 35),
        }), encoding="utf-8")
        (root / "events.jsonl").touch()
        publish(root, ready)
    return plan


def publish(root, final):
    event = dict(TARGET, status="completed" if final else "queued",
                 conclusion="failure" if final else None, started=final, run_complete=final)
    temporary = root / "next.json"
    temporary.write_text(json.dumps([event]), encoding="utf-8")
    for attempt in range(20):
        try:
            temporary.replace(root / "state.json")
            break
        except PermissionError:
            if attempt == 19:
                raise
            time.sleep(0.02)
    with (root / "events.jsonl").open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(event) + "\n")
    return time.monotonic()


def prepare_client(directory, plan, url, tool_limit, mode):
    directory.mkdir()
    home = directory / "codex-home"
    home.mkdir()
    trace = directory / "mcp.jsonl"
    args = ["-B", "-u", str(Path(__file__).resolve()), "mcp", str(plan), str(trace)]
    if mode in ("approval", "query"):
        args.append(mode)
    (home / "config.toml").write_text(f"""
model = "mock-model"
model_provider = "fixture"
web_search = "disabled"
features.plugins = false
features.daemon_auto_start = false
approval_policy = "{'on-request' if mode == 'approval' else 'never'}"
sandbox_mode = "read-only"
[projects.{json.dumps(str(directory))}]
trust_level = "trusted"
[model_providers.fixture]
name = "Controlled loopback"
base_url = "{url}"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0
[mcp_servers.cm_wait]
command = {json.dumps(sys.executable)}
args = {json.dumps(args)}
startup_timeout_sec = 20
tool_timeout_sec = {tool_limit}
required = true
[mcp_servers.cm_wait.tools.wait_for_event]
approval_mode = "approve"
""", encoding="utf-8")
    env = {key: value for key, value in os.environ.items()
           if not key.upper().startswith(("OPENAI_", "CODEX_", "CHATGPT_"))
           and not key.upper().endswith("_PROXY")
           and key not in {"GH_TOKEN", "GITHUB_TOKEN", "CM_EVENT_WAIT_READ_TOKEN"}}
    env.update(CODEX_HOME=str(home), CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED="1",
               OPENAI_BASE_URL=url, HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
               ALL_PROXY="http://127.0.0.1:9", NO_PROXY="127.0.0.1,localhost,::1",
               NO_COLOR="1", RUST_LOG="warn", PYTHONUTF8="1")
    return env, trace


def run_case(binary, root, name, duration, timeout, mode, observation=None):
    work = root / name
    observation = observation or root / f"{name}-observation"
    observation.mkdir(exist_ok=True)
    plan = prepare_observation(observation, duration, ready=mode == "ready",
                               deadline=2 if mode == "server-limit" else None)
    plan_hash = digest(plan)
    milestone = {}
    timer = None
    client = None
    requests = []
    errors = []
    result = {"case": name, "mode": mode, "target_seconds": duration, "client_timeout_sec": timeout}

    def finish():
        milestone["target_at"] = time.monotonic()
        publish(observation, True)

    try:
        with model_service() as (url, requests, errors):
            env, trace = prepare_client(work, plan, url, timeout, mode)
            with (work/"client.stderr").open("w", encoding="utf-8") as stderr:
                client = Client(binary, work, env, stderr)
                try:
                    client.ask("initialize", clientInfo={"name": "cm-event-wait-ci", "version": "1"},
                               capabilities={"experimentalApi": True})
                    client.send(method="initialized")
                    thread = client.ask("thread/start", cwd=str(work))["thread"]["id"]
                    status = client.ask("mcpServerStatus/list", threadId=thread, serverName="cm_wait")
                    result["registered_mcp"] = [{"name": item["name"], "tools": list(item.get("tools", {}))}
                                                for item in status["data"]]
                    params = {"threadId": thread, "input": [
                        {"type": "text", "text": "Wait for the fixture CI event.", "textElements": []}]}
                    turn = client.ask("turn/start", **params)["turn"]["id"]
                    client.expect(lambda message: mcp_item(message, "item/started"))
                    started = trace_event(trace, "tool_started")["time"]
                    if mode != "ready":
                        assert len(requests) == 1, (requests, errors)
                    if mode == "approval":
                        _, request = client.expect(lambda message: message.get("method") == "mcpServer/elicitation/request")
                        assert len(requests) == 1
                        client.send(id=request["id"], result={"action": "accept", "content": {"confirm": True}})
                        trace_event(trace, "approval_received")
                        result["approval_seen"] = True
                    if mode in ("cancel", "input"):
                        if mode == "input":
                            steered = client.ask("turn/steer", threadId=thread, expectedTurnId=turn,
                                                 input=[{"type": "text", "text": "Pause this wait.", "textElements": []}])
                            assert steered["turnId"] == turn
                            result["input_seen"] = True
                        client.ask("turn/interrupt", threadId=thread, turnId=turn)
                        _, end = client.expect(lambda message: message.get("method") == "turn/completed")
                        assert end["params"]["turn"]["status"] == "interrupted"
                        assert trace_event(trace, "tool_finished")["status"] == "cancelled"
                        assert len(requests) == 1
                        result["interrupted"] = True
                    elif mode == "disconnect":
                        client.close()
                        assert client.proc.returncode == 0
                        trace_event(trace, "cancel_received")
                        assert len(requests) == 1 and digest(plan) == plan_hash
                        result.update(client_exit=client.proc.returncode, plan_retained=True, target=TARGET)
                    else:
                        if mode == "ready":
                            milestone["target_at"] = started
                        else:
                            timer = threading.Timer(max(0, started + duration - time.monotonic()), finish)
                            timer.daemon = True
                            timer.start()
                        at, done = client.expect(lambda message: mcp_item(message, "item/completed"),
                                                 max(duration + 20, 30))
                        if mode == "early":
                            assert at - started >= 55 and at - started < duration, done
                            assert done["params"]["item"]["status"] == "failed", done
                            timer.join(40)
                            assert milestone["target_at"] > at
                            assert digest(plan) == plan_hash
                            result.update(qualification="unsupported", plan_retained=True, target=TARGET)
                        elif mode == "server-limit":
                            assert done["params"]["item"]["status"] == "completed", done
                            assert 2 <= at - started < duration
                            timer.join(10)
                            assert milestone["target_at"] > at
                            result.update(qualification="server_limit", plan_retained=digest(plan) == plan_hash)
                        else:
                            assert done["params"]["item"]["status"] == "completed", done
                            assert milestone["target_at"] <= at + 0.25
                        client.expect(lambda message: message.get("method") == "turn/completed")
                        assert len(requests) == 2 and requests[1]["output_count"] == 1, (requests, errors, done)
                        started_count = sum(mcp_item(message, "item/started") for _, message in client.messages)
                        completed_count = sum(mcp_item(message, "item/completed") for _, message in client.messages)
                        assert (started_count, completed_count) == (1, 1)
                        wait_end = at if mode == "early" else trace_event(trace, "tool_finished")["time"]
                        assert requests[0]["time"] <= started
                        result.update(elapsed_seconds=round(at-started, 3), tool_calls=started_count,
                                      terminal_replies=completed_count, target_at=milestone["target_at"],
                                      at_result=at, continuation_requests=1,
                                      model_requests_during_wait=sum(row["time"] < wait_end for row in requests[1:]),
                                      periodic_model_tools=started_count - 1)
                        if mode != "early":
                            assert result["model_requests_during_wait"] == 0
                        if mode not in ("early", "server-limit"):
                            result["qualification"] = "passed"
                            assert "decision" in str(requests[1]["output"])
                        elif mode == "server-limit":
                            assert "transport_limit" in str(requests[1]["output"])
                        if mode == "query":
                            received = json.loads(requests[1]["output"][0][-1]["text"])
                            statuses = [row["status"] for row in read_trace(trace) if row["event"] == "query"]
                            assert statuses == ["queued", "queued", "in_progress", "completed"]
                            assert received["mode"] == "query" and received["network_queries"] == 8
                            result.update(network_queries=received["network_queries"], query_rounds=len(statuses))
                    result["mcp_trace"] = read_trace(trace)
                    result["model_requests_total"] = len(requests)
                    result["status"] = "pass"
                finally:
                    if timer:
                        timer.cancel()
                    if not client.proc.stdin.closed:
                        client.close()
    except Exception as error:
        stderr = work / "client.stderr"
        if stderr.exists():
            print(stderr.read_text(encoding="utf-8", errors="replace")[-3500:], file=sys.stderr)
        result.update(status="fail", reason=str(error))
        result["model_requests"] = requests
        result["model_errors"] = errors
        if client:
            result["notifications"] = [message for _, message in client.messages if message.get("method") in {
                "error", "turn/completed", "mcpServer/startupStatus/updated", "item/completed",
            }]
        print(json.dumps(result, ensure_ascii=False)[-7200:], file=sys.stderr)
        if (work/"mcp.jsonl").exists():
            result["mcp_trace"] = read_trace(work/"mcp.jsonl")
        raise
    finally:
        output = Path(os.environ["CM_WAIT_EVIDENCE"])
        output.mkdir(exist_ok=True)
        (output / f"{name}.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    return result


def verify_pipe_eof(root):
    observation = root / "pipe-observation"
    observation.mkdir()
    plan = prepare_observation(observation, 30)
    trace = root / "pipe.jsonl"
    before = digest(plan)
    args = [sys.executable, "-B", "-u", str(Path(__file__).resolve()), "mcp", str(plan), str(trace)]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                          text=True, encoding="utf-8") as child:
        try:
            for request in (
                {"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
                {"method": "notifications/initialized"},
                {"id": 2, "method": "tools/call", "params": {"name": "wait_for_event", "arguments": {}}},
            ):
                child.stdin.write(json.dumps(dict(request, jsonrpc="2.0")) + "\n")
            child.stdin.flush()
            trace_event(trace, "tool_started")
            child.stdin.close()
            assert child.wait(12) == 0
        finally:
            if child.poll() is None:
                child.kill()
    trace_event(trace, "pipe_closed")
    assert trace_event(trace, "tool_finished")["status"] == "cancelled" and digest(plan) == before
    result = {"status": "pass", "plan_retained": True, "mcp_trace": read_trace(trace)}
    (Path(os.environ["CM_WAIT_EVIDENCE"])/"pipe-eof.json").write_text(json.dumps(result), encoding="utf-8")


def verify_profile(root):
    observation = root / "profile-observation"
    observation.mkdir()
    path = prepare_observation(observation, 0, ready=True)
    profile = json.loads(Path(__file__).with_name("qualified_clients.json").read_text(encoding="utf-8"))
    plan = json.loads(path.read_text(encoding="utf-8"))
    plan["transport"] = profile["transport"]
    path.write_text(json.dumps(plan), encoding="utf-8")
    before = digest(path)
    server = Server(path)
    server.client_info = profile["client"]
    server.protocol = profile["protocol"]
    expected = "decision" if sys.platform in profile["platforms"] else "unqualified_transport"
    assert server.wait(plan)["status"] == expected
    short = dict(plan, transport=dict(plan["transport"], tool_timeout_sec=60))
    fallback = server.wait(short)
    assert fallback["status"] == "unqualified_transport" and fallback["network_queries"] == 0
    assert fallback["targets"][0]["attempt"] == TARGET["attempt"] and digest(path) == before
    report = {"status": "pass", "platform": sys.platform, "admission": expected, "fallback": fallback}
    (Path(os.environ["CM_WAIT_EVIDENCE"])/"qualifications.json").write_text(json.dumps(report), encoding="utf-8")


class QueryFixture(Server):
    def wait(self, plan):
        phases = iter(("queued", "queued", "in_progress", "completed"))
        phase = None

        def open_fixture(request, timeout):
            nonlocal phase
            assert request.get_method() == "GET"
            if "/jobs?" in request.full_url:
                started = phase != "queued"
                row = {"jobs": [{"id": TARGET["job"], "run_id": TARGET["run"], "run_attempt": TARGET["attempt"],
                                 "status": phase, "conclusion": "success" if phase == "completed" else None,
                                 "runner_id": int(started), "steps": [1] if started else []}]}
            else:
                phase = next(phases)
                if phase == "completed":
                    snapshot = json.loads(Path(plan["source"]["snapshot"]).read_text(encoding="utf-8"))
                    assert snapshot[0]["status"] == "completed"
                self.trace("query", status=phase)
                row = {"id": TARGET["run"], "run_attempt": TARGET["attempt"], "status": phase,
                       "repository": {"full_name": TARGET["repo"]}, "head_sha": TARGET["tested"],
                       "path": TARGET["workflow"], "pull_requests": [{"head": {"sha": TARGET["candidate"]}}]}
            return BytesIO(json.dumps(row).encode())

        # 保留生产的节奏计算，缩短夹具时钟与真实客户端的交互。
        speed = 240
        start = time.monotonic()
        return wait_for_event(dict(plan, deadline_sec=1200), GitHub(open_fixture, self.cancel), self.cancel,
                              clock=lambda: (time.monotonic()-start) * speed,
                              sleep=lambda seconds: self.cancel.wait(seconds/speed))


def main():
    binary = Path(os.environ["CM_WAIT_CODEX"]).resolve()
    phase = sys.argv[1]
    with tempfile.TemporaryDirectory(prefix="cm-wait-client-") as directory:
        root = Path(directory).resolve()
        if phase == "smoke":
            run_case(binary, root, "smoke-2s", 2, 60, "positive")
        elif phase == "probe":
            run_case(binary, root, "positive-65s", 65, 140, "positive")
            if os.environ["RUNNER_OS"] == "Linux":
                run_case(binary, root, "outer-60s-target-90s", 90, 60, "early")
                run_case(binary, root, "server-2s-target-5s", 5, 85, "server-limit")
                run_case(binary, root, "query-4-rounds", 2, 85, "query")
            run_case(binary, root, "approval", 1, 85, "approval")
            run_case(binary, root, "user-input", 14, 85, "input")
            run_case(binary, root, "cancel", 14, 85, "cancel")
            run_case(binary, root, "disconnect", 14, 85, "disconnect")
            previous = root / "disconnect-observation"
            publish(previous, True)
            run_case(binary, root, "reopen", 0, 85, "ready", observation=previous)
            verify_pipe_eof(root)
            verify_profile(root)
        elif phase == "long":
            run_case(binary, root, "long-30min", 1800, 1900, "positive")
        else:
            raise SystemExit("未知的客户端验收阶段")


if __name__ == "__main__":
    if sys.argv[1] == "mcp":
        plan = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
        mode = sys.argv[4] if len(sys.argv) > 4 else None
        factory = QueryFixture if mode == "query" else Server
        server = factory(plan, trace=Path(sys.argv[3]), approval=mode == "approval")
        server.trace("process_started")
        server.run()
    elif sys.argv[1] == "download":
        root = Path(sys.argv[2]).resolve()
        root.mkdir(exist_ok=True)
        program, facts = official_client(os.environ["CM_WAIT_PLATFORM"], root)
        facts["version"] = subprocess.check_output([program, "--version"], text=True, encoding="utf-8").strip()
        assert facts["version"].endswith(VERSION), facts
        facts["source"] = os.environ["GITHUB_SHA"]
        facts["platform"] = os.environ["CM_WAIT_PLATFORM"]
        (Path(os.environ["CM_WAIT_EVIDENCE"]) / "client.json").write_text(json.dumps(facts, indent=2), encoding="utf-8")
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as stream:
            stream.write(f"CM_WAIT_CODEX={program}\n")
    else:
        main()
