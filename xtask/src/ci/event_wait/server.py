"""按需启动的 stdio MCP 等待入口。"""

import json
from pathlib import Path
import platform
import subprocess
import sys
import threading
import time

from wait import GitHub, IDENTITY, LocalFeed, Schedule, wait_for_event


TOOL = {
    "name": "wait_for_event",
    "description": "Wait for the configured CI target to require a scheduling decision.",
    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    "annotations": {"readOnlyHint": False, "idempotentHint": True, "openWorldHint": True},
}


class Server:
    def __init__(self, plan, *, trace=None, approval=False):
        self.plan = plan
        self.trace_path = trace
        self.approval = approval
        self.output = threading.Lock()
        self.cancel = threading.Event()
        self.answered = threading.Event()
        self.closed = threading.Event()
        self.answer = None
        self.rpc_id = None
        self.worker = None
        self.previous = None
        self.client_info = {}
        self.protocol = None

    def trace(self, event, **facts):
        if self.trace_path:
            with self.trace_path.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(dict(event=event, time=time.monotonic(), **facts)) + "\n")

    def send(self, **message):
        with self.output:
            if self.closed.is_set():
                return
            try:
                print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
            except (BrokenPipeError, OSError):
                self.closed.set()
                self.cancel.set()

    def call(self, request_id, plan):
        self.trace("tool_started")
        try:
            if self.approval:
                self.send(id="fixture-approval", method="elicitation/create", params={
                    "mode": "form",
                    "message": "Confirm the isolated wait fixture.",
                    "requestedSchema": {"type": "object", "properties": {"confirm": {"type": "boolean"}},
                                        "required": ["confirm"]},
                })
                if not self.answered.wait(25) or self.answer != "accept" or self.cancel.is_set():
                    result = {"status": "cancelled"}
                else:
                    self.trace("approval_received")
                    result = self.wait(plan)
            else:
                result = self.wait(plan)
        except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError) as error:
            self.trace("adapter_error", kind=type(error).__name__)
            result = {"status": "reconcile_required"}
        self.trace("tool_finished", status=result["status"])
        if not self.cancel.is_set():
            self.send(id=request_id, result={"content": [{"type": "text", "text": json.dumps(result)}]})

    def wait(self, plan):
        if isinstance(self.plan, Path) and not self.qualified(plan):
            return {"status": "unqualified_transport", "cursor": plan.get("cursor", []),
                    "targets": [{key: target[key] for key in IDENTITY} for target in plan["targets"]],
                    "network_queries": 0, "main_model_requests": None}
        source_config = plan["source"]
        if source_config["kind"] == "local":
            source = LocalFeed(source_config)
        elif source_config["kind"] == "github":
            source = GitHub(cancel=self.cancel)
        else:
            raise ValueError("观察来源无效")
        schedule = Schedule(plan["schedule"]) if plan.get("schedule") else None
        return wait_for_event(plan, source, self.cancel, schedule=schedule)

    def qualified(self, plan):
        facts = json.loads(Path(__file__).with_name("qualified_clients.json").read_text(encoding="utf-8"))
        return (sys.platform in facts["platforms"] and platform.machine().lower() in {"x86_64", "amd64"}
                and self.client_info == facts["client"] and self.protocol == facts["protocol"]
                and plan.get("transport") == facts["transport"] and 0 < plan["deadline_sec"] <= facts["deadline_sec"])

    def receive(self, message):
        method = message.get("method")
        request_id = message.get("id")
        params = message.get("params", {})
        if method == "initialize":
            info = params.get("clientInfo", {})
            self.client_info = {key: info.get(key) for key in ("name", "version")}
            self.protocol = params.get("protocolVersion")
            self.trace("initialized", client=self.client_info, protocol=self.protocol)
            self.send(id=request_id, result={
                "protocolVersion": params.get("protocolVersion", "2024-11-05"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "cm-event-wait", "version": "1"},
            })
        elif method == "tools/list":
            self.send(id=request_id, result={"tools": [TOOL]})
        elif method in ("resources/list", "resources/templates/list"):
            self.send(id=request_id, result={"resources" if method == "resources/list" else "resourceTemplates": []})
        elif method == "ping":
            self.send(id=request_id, result={})
        elif method == "tools/call" and request_id is not None:
            if params.get("name") != TOOL["name"] or params.get("arguments") or (self.worker and self.worker.is_alive()):
                self.send(id=request_id, error={"code": -32602, "message": "Invalid or repeated wait request"})
                return
            try:
                plan = json.loads(self.plan.read_text(encoding="utf-8")) if isinstance(self.plan, Path) else self.plan
            except (OSError, ValueError):
                self.send(id=request_id, error={"code": -32602, "message": "Wait plan unavailable"})
                return
            if self.previous == plan:
                self.send(id=request_id, error={"code": -32602, "message": "Reconcile before starting a new wait"})
                return
            self.previous = plan
            self.cancel.clear()
            self.answered.clear()
            self.answer = None
            self.rpc_id = request_id
            self.worker = threading.Thread(target=self.call, args=(request_id, plan), daemon=True)
            self.worker.start()
        elif method == "notifications/cancelled" and params.get("requestId") == self.rpc_id:
            self.trace("cancel_received")
            self.cancel.set()
            self.answered.set()
        elif method is None and request_id == "fixture-approval":
            self.answer = (message.get("result") or {}).get("action")
            self.answered.set()
        elif method is not None and request_id is not None:
            self.send(id=request_id, error={"code": -32601, "message": "Unsupported MCP method"})

    def run(self):
        try:
            for line in sys.stdin:
                try:
                    self.receive(json.loads(line))
                except json.JSONDecodeError:
                    self.send(id=None, error={"code": -32700, "message": "Invalid JSON"})
        finally:
            self.closed.set()
            self.cancel.set()
            self.answered.set()
            if self.worker:
                self.worker.join(12)
            self.trace("pipe_closed")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("用法 server.py <已登记观察计划.json>")
    Server(Path(sys.argv[1])).run()
