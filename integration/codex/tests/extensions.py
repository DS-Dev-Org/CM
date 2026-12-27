"""用真实 CM 进程、临时 home 和回环 Responses 服务检查扩展点。"""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import threading
import time


@contextmanager
def model_server(response=None):
    requests = []

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            if not self.path.endswith("/responses"):
                self.send_error(404)
                return
            body = self.rfile.read(int(self.headers["Content-Length"]))
            request = json.loads(body)
            requests.append(request)
            key = f"cm-test-{len(requests)}"
            item = ({"type": "function_call", "call_id": "greeting", "name": "greet",
                     "arguments": '{"name":"Sam"}'} if len(requests) == 1 else
                    {"type": "message", "id": "answer", "role": "assistant",
                     "content": [{"type": "output_text", "text": "CM confirmed"}]})
            if len(requests) == 5:
                item = {"type": "function_call", "call_id": "query",
                        "name": "web_search", "arguments": '{"query":"Rust"}'}
            frames = [
                {"type": "response.created", "response": {"id": key}},
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {"id": key, "usage": {
                    "input_tokens": 0, "output_tokens": 0, "total_tokens": 0}}},
            ]
            if response:
                frames = response(request, key)
            data = "".join(f"data: {json.dumps(event)}\n\n" for event in frames).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", requests
        finally:
            server.shutdown()
            thread.join()


def advertised(request):
    tools = list(request.get("tools") or [])
    for item in request.get("input", []):
        if item.get("type") == "additional_tools":
            tools.extend(item["tools"])
    for tool in tools:
        if tool["type"] == "namespace":
            yield from tool["tools"]
        else:
            yield tool


def check_turn(requests):
    if len(requests) < 2:
        raise AssertionError("缺少工具结果对应的下一次请求")
    tools = {tool.get("name", tool["type"]): tool for tool in advertised(requests[0])}
    if "web_search" in tools or "greet" not in tools:
        raise AssertionError(f"工具列表不正确 {sorted(tools)}")
    tool = tools["greet"]
    if (tool["description"] != "Say hello to someone." or tool["parameters"] != {
        "type": "object", "properties": {"name": {"type": "string"}},
        "required": ["name"], "additionalProperties": False,
    } or tool.get("output_schema") != {
        "type": "object", "properties": {"message": {"type": "string"}},
    }):
        raise AssertionError(f"工具元数据不正确 {tool}")
    outputs = [item["output"] for item in requests[1]["input"]
               if item.get("type") == "function_call_output" and item.get("call_id") == "greeting"]
    if len(outputs) != 1 or "Hello!" not in str(outputs[0]):
        raise AssertionError(f"greet 未正确执行 {outputs}")


def check_tui(binary, cwd, env, banner=False, scenario=None, safe_mode=False, managed=False,
              resize_scenario=None, *, startup_timeout=35):
    import fcntl
    import pty
    import select
    import struct
    import termios

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 164, 0, 0))
    terminal = {**env, "TERM": "xterm-256color", "COLORTERM": "truecolor",
                "CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT": "1"}
    terminal.pop("NO_COLOR", None)
    options = ["--safe-mode"] if safe_mode else []
    if not managed:
        options.extend(["--no-daemon", "--no-alt-screen"])
    proc = subprocess.Popen([binary, *options], cwd=cwd, env=terminal,
                            stdin=slave, stdout=slave, stderr=slave)
    buf = bytearray()
    probes = {
        b"\x1b[6n": b"\x1b[1;1R", b"\x1b[c": b"\x1b[?1;2c",
        b"\x1b]10;?": b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\",
        b"\x1b]11;?": b"\x1b]11;rgb:0000/0000/0000\x1b\\",
    }

    def display():
        text = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", bytes(buf))
        return b"".join(text.split()).decode(errors="replace")

    def pump(seconds, expected=None, frame=None, *, present=(), absent=()):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.05)[0]:
                buf.extend(os.read(master, 65536))
                for query in list(probes):
                    if query in buf:
                        os.write(master, probes.pop(query))
            if expected:
                screen = frame(buf) if frame else display()
                if (expected in screen and all(item in screen for item in present)
                        and not any(item in screen for item in absent)):
                    return
            if proc.poll() is not None:
                break
        if expected or proc.poll() is not None:
            observed = frame(buf) if frame else display()
            raise AssertionError(f"等待 {expected!r} 失败 {observed[-1700:]}")

    def type_command(command, label=None):
        buf.clear()
        for byte in command.encode():
            os.write(master, bytes([byte]))
            pump(0.035)
        if label:
            pump(4, label)
        pump(0.25)

    try:
        pump(startup_timeout, "OpenAICodex")
        pump(1)
        if resize_scenario:
            import signal

            def resize(columns):
                fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 48, columns, 0, 0))
                proc.send_signal(signal.SIGWINCH)

            resize_scenario(master, pump, buf, resize)
            return
        if scenario:
            scenario(master, pump, display, buf)
            if managed:
                type_command("/quit")
                os.write(master, b"\r")
                deadline = time.monotonic() + 30
                while proc.poll() is None and time.monotonic() < deadline:
                    if select.select([master], [], [], .1)[0]:
                        buf.extend(os.read(master, 65536))
                assert proc.poll() == 0, f"托管 TUI 未正常退出 {proc.poll()}"
            return
        if banner:
            pump(5, "Tip:")
            return
        if "Tip:" in display() or "Togetstarted" in display():
            raise AssertionError("关闭 banner 后重启仍显示提示")
        type_command("/choose", "command.aliasbyeditor")
        os.write(master, b"\x15")
        pump(0.3)
        type_command("/status", "command.replacebyeditor")
        os.write(master, b"\r")
        pump(8, "CMextensionactive")
        type_command("/logout")
        if "logoutofCodex" in display():
            raise AssertionError("被隐藏的命令仍出现在菜单")
        os.write(master, b"\r")
        pump(8, "hiddenbyeditor")
        type_command("/new")
        os.write(master, b"\r")
        pump(8, "cancelledbyeditor:workinprogress")
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        os.close(master)
        os.close(slave)


def install_fixtures(home, fixtures):
    cm = home / "cm"
    if os.name == "nt":
        # Windows 的 chmod 不会建立私有 DACL。只在本次新建的测试 home 下创建目录。
        powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        create = r"""
$ErrorActionPreference = 'Stop'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($user)
$acl.SetAccessRuleProtection($true, $false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($user, 'FullControl', 'Allow'))
$homeDir = [IO.DirectoryInfo]::new($env:CM_FIXTURE_HOME)
$cm = $homeDir.CreateSubdirectory('cm', $acl)
$null = $cm.CreateSubdirectory('mods', $acl)
"""
        if cm.exists():
            raise FileExistsError(cm)
        subprocess.run([powershell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", create],
                       env={**os.environ, "CM_FIXTURE_HOME": str(home)}, check=True, timeout=30)
    shutil.copytree(fixtures, cm, dirs_exist_ok=os.name == "nt")
    cm.chmod(0o700)
    (cm / "mods").chmod(0o700)
    for path in (cm / "mods").iterdir():
        path.chmod(0o600)
    (cm / "cm-runtime.toml").chmod(0o600)
    return cm


def setup(binary, fixtures, root, url):
    home = root / ".codex"
    home.mkdir(mode=0o700)
    cm = install_fixtures(home, fixtures)
    # 锁定目录中 gpt-5.5 使用直接工具调用，便于在请求边界逐字段比对 schema。
    (home / "config.toml").write_text(f"""
model = "gpt-5.5"
model_provider = "test"
web_search = "live"
suppress_unstable_features_warning = true
features.daemon_auto_start = false
# 临时 home 随会话清理，禁止无关的后台插件同步继续向其中写入。
features.plugins = false
notice.model_migrations."gpt-5.5" = "gpt-6-sol"
[projects.{json.dumps(str(root))}]
trust_level = "trusted"
[model_providers.test]
name = "Mock"
base_url = "{url}"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
supports_standalone_web_search = true
""", encoding="utf-8")
    env = {**os.environ, "CODEX_HOME": str(home), "NO_COLOR": "1",
           "CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED": "1"}
    # cargo run 为 xtask 设置了动态库搜索路径。和原生夹具一样，让被测 CM 从干净的环境启动。
    for key in ("OPENAI_API_KEY", "CODEX_API_KEY", "GH_TOKEN", "GITHUB_TOKEN",
                "LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT",
                "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH"):
        env.pop(key, None)

    def run(*args, timeout=75):
        result = subprocess.run([binary, *args], stdin=subprocess.DEVNULL, capture_output=True,
                                env=env, cwd=root, text=True, encoding="utf-8", timeout=timeout)
        if result.returncode:
            raise RuntimeError(f"{args} exited {result.returncode} {result.stderr[-2000:]}")
        return result
    return home, cm, env, run


def verify_extensions(binary, fixtures):
    from security_checks import check_security
    from lifecycle import check_lifecycle
    from management import check_management
    check_management(binary, fixtures)
    check_lifecycle(binary, fixtures)
    check_security(binary, fixtures)
    from statusbar import check_statusbar
    check_statusbar(binary, fixtures)
    with tempfile.TemporaryDirectory(prefix="cm-extensions-") as directory, model_server() as (url, requests):
        root = Path(directory).resolve()
        home, cm, env, run = setup(binary, fixtures, root, url)
        check_cli(run)
        check_combination(run, requests)
        check_search(cm, run, requests)
        if os.name == "posix":
            check_banners(binary, root, cm, env)


def check_cli(run):
    listing = json.loads(run("mod", "list", "--json").stdout)
    if (set(listing["mods"]) != {"editor", "quiet", "toolkit"}
            or listing["disabled"]["telemetry"] != ["quiet"]
            or listing["disabled"]["banner"] != ["user"]
            or listing["disabled"]["tools.web_search"] != ["toolkit"]
            or not any(row["point"] == "command.replace" and row["resource"] == "/status"
                       and row["owner"] == "editor" and row["active"]
                       for row in listing["mods"]["editor"]["extensions"])):
        raise AssertionError("cm mod list 未列出三份 mod 的实际占用")
    command = run("hello")
    if "CM extension active" not in command.stdout or "command finished" not in command.stderr:
        raise AssertionError("CLI 命令或执行后拦截缺失")
    if "added by editor" not in " ".join(run("--help").stdout.split()):
        raise AssertionError("CLI 帮助缺少 mod 归属")
    if "added by editor" in run("--safe-mode", "--help").stdout:
        raise AssertionError("安全模式仍启用了 mod 命令")
    print("CM CLI 命令、归属与三 mod 列表通过", flush=True)


def check_combination(run, requests):
    run("exec", "--skip-git-repo-check", "Use greet for Sam.")
    check_turn(requests)
    print("CM 模型请求、工具 schema、禁用与执行结果通过", flush=True)


def check_search(cm, run, requests):
    config = cm / "cm-runtime.toml"
    original = config.read_text(encoding="utf-8")
    for name in ("searcher", "filter"):
        package = next(cm.glob(f"{name}-*.cmod"))
        package.chmod(0o600)
        package.rename(cm / "mods" / package.name)
    # 对比同一提供方、同一模型的真实工具声明。两轮均不调用外部搜索。
    def search_specs(request):
        return [tool for tool in advertised(request)
                if tool.get("name") in ("run", "web_search") or tool["type"] == "web_search"]

    config.write_text("format_version=2\nenabled=['quiet']\n", encoding="utf-8")
    run("exec", "--skip-git-repo-check", "Check default tools.")
    config.write_text("format_version=2\nenabled=['quiet','filter']\n", encoding="utf-8")
    result = run("exec", "--skip-git-repo-check", "Check available tools.")
    if (len(requests) != 4 or not search_specs(requests[2])
            or search_specs(requests[2]) != search_specs(requests[3])
            or "requires an active tool.replace:web_search" not in result.stderr):
        raise AssertionError("未选择替代者时应保留默认搜索并拒绝包装")
    config.write_text(
        "format_version=2\nenabled=['quiet','filter','searcher']\n"
        "[exclusive]\n\"tool.replace:web_search\"='searcher'\n", encoding="utf-8")
    run("exec", "--skip-git-repo-check", "Use the local search provider.")
    if len(requests) != 6 or not any(
        tool.get("name") == "web_search" and tool["type"] == "function"
        for tool in advertised(requests[4])
    ) or not any(
        item.get("call_id") == "query" and "filtered-hit" in str(item.get("output"))
        for item in requests[5]["input"]
    ):
        raise AssertionError("搜索替代 mod 未收到改写后的关键词或模型未收到处理后的结果")
    print("CM 默认搜索保持不变，选用替代 mod 后改写关键词与结果通过", flush=True)
    config.write_text(original, encoding="utf-8")


def check_banners(binary, root, cm, env):
    config = cm / "cm-runtime.toml"
    original = config.read_text(encoding="utf-8")
    config.write_text(original.replace("banner=false", "banner=true"), encoding="utf-8")
    check_tui(binary, root, env, True)
    config.write_text(original, encoding="utf-8")
    check_tui(binary, root, env, False)
    print("CM 重启横幅、斜杠菜单和拦截通过", flush=True)
