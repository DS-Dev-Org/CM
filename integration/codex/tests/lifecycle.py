"""同一真实 Host、同一线程中切换工具版本，另用一次性进程验证硬故障。"""
import json
import os
from pathlib import Path
from queue import Queue, Empty
import signal
import subprocess
import sys
import threading
import time

from extensions import check_tui, model_server
from model_io import frames
from security_checks import activate_packages, configure, enable, project


def turns(binary, root, env):
    """走上游标准输入输出协议。每轮要等到 turn/completed，不能用进程重启冒充重载。"""
    stderr = root / "lifecycle.stderr"
    messages = Queue()
    with stderr.open("wb") as log:
        proc = subprocess.Popen([binary, "app-server", "--listen", "stdio://"], cwd=root, env=env,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log,
                                text=True, encoding="utf-8")

        def receive():
            for line in proc.stdout:
                messages.put(line)
            messages.put(None)

        def wait(predicate):
            deadline = time.monotonic() + 75
            while time.monotonic() < deadline:
                try:
                    line = messages.get(timeout=max(.1, deadline - time.monotonic()))
                except Empty:
                    break
                if line is None:
                    break
                message = json.loads(line)
                if "error" in message:
                    raise AssertionError(message["error"])
                if predicate(message):
                    return message
            raise AssertionError("CM app-server 未完成请求")

        def send(method, params, index=None):
            msg = {"method": method, "params": params}
            if index is not None:
                msg["id"] = index
            proc.stdin.write(json.dumps(msg) + "\n")
            proc.stdin.flush()
            if index is not None:
                return wait(lambda m: m.get("id") == index)["result"]

        reader = threading.Thread(target=receive, daemon=True)
        reader.start()
        try:
            send("initialize", {"clientInfo": {"name": "cm_lifecycle", "version": "1.0.0"}}, 1)
            send("initialized", {})
            thread = send("thread/start", {"cwd": str(root)}, 2)["thread"]["id"]
            for index in (3, 4):
                result = send("turn/start", {"threadId": thread, "input": [
                    {"type": "text", "text": f"Use greet in turn {index}."}]}, index)
                turn = result["turn"]["id"]
                done = wait(lambda m: m.get("method") == "turn/completed" and
                            m["params"]["turn"]["id"] == turn)["params"]["turn"]
                assert done["status"] == "completed", done.get("error")
            print(f"CM same Host pid={proc.pid} thread={thread} completed two turns", flush=True)
        except BaseException:
            print(stderr.read_text(encoding="utf-8", errors="replace")[-2400:], flush=True)
            raise
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
            reader.join(timeout=5)
            proc.stdout.close()
    return stderr.read_text(encoding="utf-8", errors="replace")


def hot_reload(binary, fixtures):
    responses = []

    def respond(request, key):
        schema = ((request.get("text") or {}).get("format") or {}).get("schema") or {}
        if "title" in schema.get("properties", {}):
            return frames(0, key)
        responses.append(request)
        step = len(responses)
        events = frames(step, key)
        if step in (1, 3):
            if step == 1:
                # 第一轮已经发出请求，尚未收到工具调用。替换源包后仍须执行旧回调。
                updated.replace(active)
            call = {"type": "function_call", "call_id": f"revision-{step}",
                    "name": "greet", "arguments": "{}"}
            return [events[0], {"type": "response.output_item.done", "item": call}, events[-1]]
        return events

    with project() as root, model_server(respond) as (url, _):
        _, cm, env, _ = configure(binary, fixtures, root, url)
        activate_packages(cm, ["panicker", "timeline-1.0.0"])
        active = next((cm / "mods").glob("timeline-1.0.0-*.cmod"))
        updated = next(cm.glob("timeline-1.1.0-*.cmod"))
        updated.chmod(0o600)
        enable(cm, ["timeline", "panicker"])
        log = turns(binary, root, env)
        assert log.count("panicker disabled: panic in tool.wrap") == 1, log[-2000:]
        assert len(responses) == 4, len(responses)
        for index, expected in ((1, "CM-LIVE-ONE"), (3, "CM-LIVE-TWO")):
            outputs = [i["output"] for i in responses[index]["input"]
                       if i.get("type") == "function_call_output" and i.get("call_id") == f"revision-{index}"]
            assert len(outputs) == 1 and expected in str(outputs[0]), (expected, outputs)
        print("CM tool.wrap panic isolated once, original tool ran, CM-LIVE-ONE -> CM-LIVE-TWO", flush=True)


def restart(binary, fixtures, *, shared=False):
    with project() as root:
        _, cm, env, run = configure(binary, fixtures, root, "http://127.0.0.1:1/v1")
        activate_packages(cm, ["faulty"])
        enable(cm, ["faulty"])
        assert "faultprobe" in run("--help").stdout
        proc = subprocess.run([binary, "faultprobe"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=45)
        expected = 0xc0000005 if os.name == "nt" else -signal.SIGSEGV
        if shared:
            # 故障发生在工作进程，CLI 必须报告失败并正常退出。
            assert proc.returncode > 0 and b"shared worker lost" in proc.stderr, (
                proc.returncode, proc.stderr[-1200:])
        else:
            assert proc.returncode == expected, (proc.returncode, proc.stderr[-1200:])
        recovered = run("--help")
        assert "faultprobe" not in recovered.stdout and "cm mod enable faulty" in recovered.stderr, recovered.stderr
        assert "faultprobe" not in run("--help").stdout
        run("mod", "enable", "faulty")
        assert "faultprobe" in run("--help").stdout
        assert "faultprobe" not in run("--safe-mode", "--help").stdout
        if os.name == "nt":
            helper = Path(__file__).parent / "windows/terminal.py"
            subprocess.run([sys.executable, "-I", "-B", str(helper), str(binary), "Safemode", "--safe-mode"],
                           cwd=root, env=env, timeout=60, check=True)
        else:
            check_tui(binary, root, env, safe_mode=True,
                      scenario=lambda _m, pump, _d, _b: pump(15, "Safemode"))
        print("CM native crash, restart, persistent disablement, enable and Safe mode verified", flush=True)


def check_lifecycle(binary, fixtures):
    hot_reload(binary, fixtures)
    restart(binary, fixtures)
