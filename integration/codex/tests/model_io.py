"""用真实 cm 和本地 Responses 服务检查模型、会话记录与转录视图。"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import tempfile
import unicodedata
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
    text = {0: '{"title":"Fixture session"}', 1: "English answer"}.get(index, "Next reply")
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
    requests = []
    titles = []

    def respond(request, key):
        # TUI 通过独立的临时会话请求结构化标题。它不能消耗主对话的采样编号。
        schema = ((request.get("text") or {}).get("format") or {}).get("schema") or {}
        if schema.get("required") == ["title"] and "title" in schema.get("properties", {}):
            titles.append(request)
            return frames(0, key)
        requests.append(request)
        return frames(len(requests), key, tool)

    with tempfile.TemporaryDirectory(prefix="cm-io-") as directory, model_server(respond) as (url, all_requests):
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
        try:
            yield root, home, env, requests, run, configure
        finally:
            print(f"CM {enabled} 对话请求 {len(requests)}，自动标题 {len(titles)}", flush=True)
        if "translator" in enabled:
            assert "中文回复" not in str(all_requests) and "你好世界" not in str(all_requests)
            for title in titles:
                assert "Hello world" in str(title["input"]), "标题未使用提交译文"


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


# 转录视图只发送相对上一帧变化的字符。保留坐标未被重写的单元格。
def transcript_frame(buf):
    grid = [[" "] * 164 for _ in range(48)]
    row = col = 0
    for token in re.findall(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\].*?(?:\x07|\x1b\\)|.",
                            buf.decode(errors="ignore"), re.DOTALL):
        if token.startswith("\x1b["):
            args = token[2:-1].split(";")
            first = int(args[0]) if args[0].isdigit() else 0
            count = first or 1
            match token[-1]:
                case "H" | "f":
                    row = count - 1
                    col = int(args[1] or 1) - 1 if len(args) > 1 else 0
                case "G": col = count - 1
                case "d": row = count - 1
                case "A": row -= count
                case "B": row += count
                case "C": col += count
                case "D": col -= count
                case "K" | "X" | "J":
                    start = 0 if first in (1, 2) else col
                    stop = col + 1 if first == 1 else 164
                    if token[-1] == "X":
                        start, stop = col, min(164, col + count)
                    grid[row][start:stop] = [" "] * (stop - start)
                    if token[-1] == "J":
                        for idx in range(48):
                            if first == 2 or (idx < row if first == 1 else idx > row):
                                grid[idx] = [" "] * 164
        elif token == "\r":
            col = 0
        elif token == "\n":
            row += 1
        elif token.isprintable() and not unicodedata.combining(token):
            grid[row][col] = token
            col += 1
            if unicodedata.east_asian_width(token) in ("W", "F") and col < 164:
                grid[row][col] = ""
                col += 1
        row, col = min(47, max(0, row)), min(163, max(0, col))
    return "\n".join("".join(line).rstrip() for line in grid).strip()


def check_transcript_redraw():
    # 上一行的 rewrite 与下一帧的 answer 在同一列有 w，终端会直接跳过它。
    start = b"\x1b[4;3H[display.rewrite]"
    update = b"\x1b[4;3HEnglish ans\x1b[4;15Her\x1b[K"
    assert transcript_frame(start + update) == "English answer"
    assert "English answer" not in transcript_frame(update)
    assert transcript_frame(start + update + b"\x1b[4;3H\x1b[2K") == ""
    prompt = "› Ask Codex to do anything".encode()
    echo = prompt + b"\x1b[1;3Hdraft"
    assert "› draft" not in transcript_frame(prompt + b"draft").splitlines()
    assert "› draft" not in transcript_frame(echo).splitlines()
    assert "› draft" in transcript_frame(echo + b"\x1b[K").splitlines()


def translation(master, pump, display, buf):
    import time

    # 首屏和 PTY 回显都可能早于 Codex 的空闲通知。
    start = time.monotonic()
    pump(6, "\x1b]7501;state=idle:app=codex\x1b\\")
    ready = time.monotonic()
    os.write(master, b"draft")
    # 启动时 PTY 可能先回显按键，等输入框实际绘出草稿再发快捷键。
    pump(3, "› draft", lambda raw: [line.strip() for line in transcript_frame(raw).splitlines()])
    pump(0.4)
    shortcut = time.monotonic()
    os.write(master, b"\x1bu")
    print(f"CM PTY idle 后发送 draft，等待就绪 {ready - start:.3f}s，草稿到 Alt+U {shortcut - ready:.3f}s", flush=True)
    pump(6, "Revised")
    print(f"CM PTY Alt+U 到 Revised {time.monotonic() - shortcut:.3f}s", flush=True)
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
    pump(5, "中文回复", transcript_frame)
    pump(3, "你好世界", transcript_frame)
    os.write(master, b"o")
    pump(5, "English answer", transcript_frame)
    pump(3, "Hello world", transcript_frame)
    os.write(master, b"o")
    pump(5, "中文回复", transcript_frame)
    pump(0.25)
    if "English answer" in transcript_frame(buf):
        raise AssertionError("切回后仍显示英文原文")
    buf.clear()
    # 该版本 Esc 会进入回退选择，q 直接关闭转录视图。
    os.write(master, b"q")
    pump(0.8)
    submit(master, pump, "Follow up")
    pump(15, "Nextreply")
    pump(0.8)


def check_translation(binary, fixtures, *, startup_timeout=35):
    with session(binary, fixtures, ["translator"]) as (root, home, env, requests, _, _):
        check_tui(binary, root, env, scenario=translation, startup_timeout=startup_timeout)
        assert len(requests) == 2
        assert messages(requests[0]["input"], "user").count("Hello world") == 1
        assert "English answer" in messages(requests[1]["input"], "assistant")
        assert "Follow up" in messages(requests[1]["input"], "user")
        rows = history(home)
        assert messages([r["payload"] for r in rows], "assistant").count("English answer") == 1
        assert "中文回复" not in str(rows) and "中文回复" not in str(requests)
        assert "你好世界" not in str(requests)
        print("CM 快捷键、提交改写、中文显示、Ctrl+T 双向切换与英文历史通过", flush=True)


def check_budget(binary, fixtures, *, startup_timeout=35):
    with session(binary, fixtures, ["project", "supplement", "budget", "toolkit"], True) as (
            root, _, env, requests, _, _):
        def terminal(master, pump, display, buf):
            submit(master, pump, "Use greet")
            pump(20, "Turnbudgetexhausted")
            pump(3, "model.request·project")
            assert len(requests) == 1, "耗尽预算的采样仍然发送到了模型"
            buf.clear()
            submit(master, pump, "New turn")
            pump(15, "Nextreply")

        check_tui(binary, root, env, scenario=terminal, startup_timeout=startup_timeout)
        assert len(requests) == 2
        assert "Use greet" in messages(requests[0]["input"], "user")
        assert "New turn" in messages(requests[1]["input"], "user")
        for request in requests:
            assert request["model"] == "cm-test-model", request["model"]
            assert request["reasoning"]["effort"] == "high", request["reasoning"]
            # 锁定版本把基础指令放在第一条 developer 消息中，后两条是追加的上下文。
            developer = messages(request["input"], "developer")
            assert developer[0].endswith("Project instruction\n\nExtra instruction"), developer[0][-120:]
            assert developer[-2:] == ["First segment", "Second segment"]
        print("CM 项目模型、系统指令、推理参数、上下文和 G02A 终端预算恢复通过", flush=True)


def verify_model_io(binary, fixtures):
    check_transcript_redraw()
    cases = [check_resume, check_tools]
    if os.name == "posix":
        cases.extend([check_translation, check_budget])
    failures = []
    for case in cases:
        try:
            case(binary, fixtures)
        except Exception as error:
            error.add_note(case.__name__)
            failures.append(error)
    if failures:
        raise ExceptionGroup("CM 模型输入与输出验收失败", failures)
