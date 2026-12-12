"""用真实 cm 和本地 Responses 服务检查模型、会话记录与转录视图。"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import tempfile
from extensions import check_tui, model_server, setup


def frames(index, key, tool=False):
    start = {"type": "response.created", "response": {"id": key}}
    done = {"type": "response.completed", "response": {"id": key, "usage": {
        "input_tokens": 8, "output_tokens": 2, "total_tokens": 10}}}
    if tool and index == 1:
        return [start, {"type": "response.output_item.done", "item": {
            "type": "function_call", "call_id": "greeting", "name": "greet",
            "arguments": '{"name":"Sam"}'}}, done]
    item = {"type": "message", "role": "assistant", "id": f"message-{index}", "content": []}
    text = "English answer" if index == 1 else "Next reply"
    return [
        start,
        {"type": "response.output_item.added", "output_index": 0, "item": item},
        *({"type": "response.output_text.delta", "item_id": item["id"],
           "content_index": 0, "output_index": 0, "delta": chunk}
          for chunk in (text[:4], text[4:])),
        {"type": "response.output_item.done", "output_index": 0,
         "item": {**item, "content": [{"type": "output_text", "text": text}]}},
        done,
    ]


@contextmanager
def session(binary, fixtures, enabled, tool=False):
    with tempfile.TemporaryDirectory(prefix="cm-io-") as directory, model_server(
            lambda n, key: frames(n, key, tool)) as (url, requests):
        root = Path(directory).resolve()
        home, cm, env, run = setup(binary, fixtures, root, url)
        for path in (cm / "model-io").glob("*.cmod"):
            path.chmod(0o600)
            path.rename(cm / "mods" / path.name)

        def configure(names):
            (cm / "cm-runtime.toml").write_text(
                f"format_version=2\nenabled={json.dumps(names)}\n"
                "[modules]\nbanner=false\nupdates=false\ntelemetry=false\n", encoding="utf-8")

        configure(enabled)
        yield root, home, env, requests, run, configure


def messages(items, role):
    return [part.get("text") for item in items if item.get("role") == role
            for part in item.get("content", []) if isinstance(part, dict)]


def history(home):
    rows = []
    for path in (home / "sessions").rglob("*.jsonl"):
        for line in path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            if row["type"] == "response_item":
                rows.append(row)
    if not rows:
        raise AssertionError("没有找到真实会话记录")
    return rows


def revised(rows):
    return [change["revision"] for row in rows
            for change in (row.get("metadata") or {}).get("cm_rewrites", [])]


def check_resume(binary, fixtures):
    with session(binary, fixtures, ["translator", "writer"]) as (_, home, _, requests, run, enable):
        run("exec", "--skip-git-repo-check", "你好世界")
        assert "Hello world!" in messages(requests[0]["input"], "user")
        rows = history(home)
        changes = revised(rows)
        assert any(r["original"] == "你好世界" and r["text"] == "Hello world!"
                   and [a["mod_id"] for a in r["changes"]] == ["translator", "writer"]
                   for r in changes), changes
        assert any(r["original"] == "English answer" and r["text"] == "Recorded English answer"
                   and r["changes"] == [{"layer": "content.rewrite", "mod_id": "writer"}]
                   for r in changes), changes
        enable([])
        run("exec", "resume", "--skip-git-repo-check", "--last", "Continue")
        assert len(requests) == 2
        items = requests[-1]["input"]
        assert "Hello world!" in messages(items, "user")
        assert "Recorded English answer" in messages(items, "assistant")
        assert "你好世界" not in str(items) and "cm_rewrites" not in str(items)
        assert revised(history(home)) == changes
        print("CM 内容层归属与禁用 mod 后恢复会话通过", flush=True)


def check_tools(binary, fixtures):
    with session(binary, fixtures, ["writer", "toolkit"], True) as (_, home, _, requests, run, _):
        run("exec", "--skip-git-repo-check", "Use greet")
        assert len(requests) == 2
        items = requests[-1]["input"]
        assert any(i.get("call_id") == "greeting" and i.get("arguments") == '{"name":"Jamie"}'
                   for i in items), "模型未收到改写后的工具调用"
        assert any(i.get("call_id") == "greeting" and "Recorded output" in str(i.get("output"))
                   for i in items), "模型未收到改写后的工具结果"
        changes = revised(history(home))
        assert any(r["kind"] == "tool_call" and "Sam" in r["original"] for r in changes)
        assert any(r["kind"] == "tool_result" and "Hello!" in r["original"] for r in changes)
        print("CM 工具调用与结果的原文、历史和下一次请求通过", flush=True)


def submit(master, pump, text):
    os.write(master, b"\x1b[200~" + text.encode() + b"\x1b[201~")
    pump(0.5)
    os.write(master, b"\r")


def translation(master, pump, display, buf):
    os.write(master, b"draft")
    pump(3, "draft")
    pump(0.4)
    os.write(master, b"\x1bu")
    pump(6, "Revised")
    os.write(master, b"!")
    pump(0.5)
    os.write(master, b"\x15")
    pump(0.5)
    buf.clear()
    submit(master, pump, "你好世界")
    pump(20, "中文回复")
    pump(4, "input.submit·translator")
    pump(4, "display.rewrite·translator")
    if "你好世界" not in display() or "Englishanswer" in display():
        raise AssertionError(f"原始输入或占位显示异常 {display()[-1200:]}")
    pump(0.7)
    buf.clear()
    os.write(master, b"\x14")
    pump(5, "中文回复")
    pump(3, "你好世界")
    buf.clear()
    os.write(master, b"o")
    pump(5, "Englishanswer")
    buf.clear()
    os.write(master, b"o")
    pump(5, "中文回复")
    os.write(master, b"\x1b")
    pump(0.8)
    submit(master, pump, "Follow up")
    pump(15, "Nextreply")
    pump(0.8)


def check_translation(binary, fixtures):
    with session(binary, fixtures, ["translator"]) as (root, home, env, requests, _, _):
        check_tui(binary, root, env, scenario=translation)
        assert len(requests) == 2
        assert "Hello world" in messages(requests[0]["input"], "user")
        assert "English answer" in messages(requests[1]["input"], "assistant")
        rows = history(home)
        assert "English answer" in messages([r["payload"] for r in rows], "assistant")
        assert "中文回复" not in str(rows) and "中文回复" not in str(requests)
        assert "你好世界" not in str(requests)
        print("CM 快捷键、提交改写、中文显示、Ctrl+T 双向切换与英文历史通过", flush=True)


def check_budget(binary, fixtures):
    with session(binary, fixtures, ["project", "supplement", "budget", "toolkit"], True) as (
            root, _, env, requests, _, _):
        def terminal(master, pump, display, buf):
            submit(master, pump, "Use greet")
            pump(20, "Turnbudgetexhausted")
            pump(3, "model.request·project")
            assert len(requests) == 1, "耗尽预算的采样仍然发送到了模型"
            submit(master, pump, "New turn")
            pump(15, "Nextreply")

        check_tui(binary, root, env, scenario=terminal)
        assert len(requests) == 2
        for request in requests:
            assert request["model"] == "cm-test-model", request["model"]
            assert request["reasoning"]["effort"] == "high"
            assert "Project instruction\n\nExtra instruction" in request["instructions"]
            assert messages(request["input"], "developer")[-2:] == ["First segment", "Second segment"]
        print("CM 项目模型、系统指令、推理参数、上下文和 G02A 终端预算恢复通过", flush=True)


def verify_model_io(binary, fixtures):
    check_resume(binary, fixtures)
    check_tools(binary, fixtures)
    if os.name == "posix":
        check_translation(binary, fixtures)
        check_budget(binary, fixtures)
