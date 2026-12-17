"""同一个托管 home 的管理命令、设置交付、真终端和官方配置兼容性。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib

from extensions import check_tui, model_server
from lifecycle import turns
from model_io import frames, messages, submit
from security_checks import configure, project


def panel(binary, root, env, calls):
    if os.name == "nt":
        helper = Path(__file__).parent / "windows/terminal.py"
        subprocess.run([sys.executable, "-I", "-B", str(helper), str(binary), "Targetlanguage"],
                       cwd=root, env=env, timeout=65, check=True)
        return

    import select
    import socket

    def inspect(master, pump, display, buf):
        assert "Tip:" not in display()
        for byte in b"/cm config":
            os.write(master, bytes([byte]))
            pump(.05)
        pump(.35)
        os.write(master, b"\r")
        pump(12, "Targetlanguage")
        pump(5, "<redacted>")

        buf.clear()
        submit(master, pump, prompt)
        pump(20, "Nextreply")
        pump(.5)

    home = Path(env["CODEX_HOME"])
    endpoint = home / "app-server-control/app-server-control.sock"
    endpoint.parent.mkdir(mode=0o700, exist_ok=True)
    # Unix 域套接字路径限长，测试工程使用短路径。
    with socket.socket(socket.AF_UNIX) as old:
        old.bind(str(endpoint))
        old.listen()
        try:
            for index in range(16):
                prompt = f"CM-M03-{index} 中文 空格 '引号' \"双引号\" -- ; $(false)"
                before = len(calls)
                check_tui(binary, root, env, scenario=inspect, managed=True)
                assert not select.select([old], [], [], 0)[0], "托管会话连接了旧后台服务"
                assert not (home / "packages/app-server-daemon").exists()
                assert len(calls) == before + 2
                assert prompt in messages(calls[before]["input"], "user")
                assert any(item.get("call_id") == f"setting-{before + 1}"
                           and "CM-SETTINGS-de-true" in str(item.get("output"))
                           for item in calls[-1]["input"])
        finally:
            endpoint.unlink(missing_ok=True)
    print("CM M03 PTY verified 16 empty-argv starts, native tool round trips and clean exits", flush=True)


def seed_config(home, supplied):
    config = home / "config.toml"
    with config.open("ab") as out:
        # 基线 TUI 启动时会持久化读屏检测和模型提示计数，预置已完成的状态。
        out.write(b'\n[tui]\nscreen_reader_detection_done = true\nalternate_screen = "never"\n')
        out.write(b'[tui.model_availability_nux]\n"gpt-6.1-sol" = 4\n')
        out.write((supplied / "codex-0.177.4.toml").read_bytes())
    official = config.read_bytes()
    assert tomllib.loads(official.decode())["tui"]["keymap"]["chat"]["scroll_down"] == []
    return config, official


def check_management(binary, fixtures):
    calls = []
    dummy = "cm-only-fixture-key"

    def respond(request, key):
        schema = ((request.get("text") or {}).get("format") or {}).get("schema") or {}
        if "title" in schema.get("properties", {}):
            return frames(0, key)
        calls.append(request)
        step = len(calls)
        events = frames(step, key)
        if step % 2:
            if step == 1:
                # 同一线程第一轮尚未执行工具，在另一个进程修改设置。
                run("mod", "config", "translate", "target_lang=de")
                listing(True)
            call = {"type": "function_call", "call_id": f"setting-{step}",
                    "name": "greet", "arguments": "{}"}
            return [events[0], {"type": "response.output_item.done", "item": call}, events[-1]]
        return events

    with project(short=os.name == "posix") as root, model_server(respond) as (url, _):
        # macOS 的 /tmp 指向 /private/tmp，信任配置与子进程的工作目录要一致。
        root = root.resolve(strict=True)
        home, cm, env, _ = configure(binary, fixtures, root, url)
        supplied = root / "supplied"
        cm.rename(supplied)
        package = next(supplied.glob("translate-*.cmod"))
        package.chmod(0o600)
        config, official = seed_config(home, supplied)
        env["CM_LOG"] = "debug"

        def unchanged(step, before=official):
            if config.read_bytes() != before:
                raise AssertionError(f"{step} 期间官方配置发生变化")

        def run(*args, value="", fail=False):
            before = config.read_bytes()
            p = subprocess.run([binary, *args], cwd=root, env=env, capture_output=True,
                               input=value, text=True, encoding="utf-8", timeout=75)
            if dummy in p.stdout + p.stderr:
                raise AssertionError("管理命令或调试输出泄露了设置")
            unchanged(args[:2], before)
            assert bool(p.returncode) == fail, (args, p.returncode, p.stderr[-1400:])
            return p

        def listing(enabled):
            report = json.loads(run("mod", "list", "--json").stdout)
            if enabled is None:
                assert not report["mods"]
            else:
                row = report["mods"]["translate"]
                assert (row["id"], row["version"], row["tier"], row["enabled"]) == (
                    "translate", "1.0.0", "unlisted", enabled)
                assert bool(row["disabled_reason"]) != enabled
                if enabled:
                    assert any(e["resource"] == "greet" and e["active"] for e in row["extensions"])
            return report

        listing(None)
        install = run("mod", "install", str(package), "--json")
        assert install.stderr.count("source is unverified") == 1
        generation = listing(True)["generation"]
        assert generation == json.loads(install.stdout)["generation"]
        assert "CM-SETTINGS-fr-false" in run("showsettings").stdout
        runtime = cm / "cm-runtime.toml"
        runtime.write_text('[modules.startup]\nbanner = "off"\n', encoding="utf-8")
        runtime.chmod(0o600)
        saved = runtime.read_bytes()
        assert listing(True)["disabled"]["banner"] == ["user"]
        overlay = run("--cm-set", "modules.startup.banner=on", "mod", "list", "--json")
        assert "banner" not in json.loads(overlay.stdout)["disabled"] and runtime.read_bytes() == saved
        invalid = run("mod", "config", "translate", "attempts=abc", fail=True)
        assert "attempts" in invalid.stderr and "integer" in invalid.stderr
        run("mod", "config", "translate", "target_lang=en")
        listing(True)
        run("mod", "config", "translate", "--stdin", "api_key", value=dummy + "\n")
        try:
            listing(True)
            assert "<redacted>" in run("mod", "config", "translate", "--json").stdout
            assert "api_key" not in (cm / "config/translate.toml").read_text(encoding="utf-8")
            backend = json.loads(run("mod", "doctor", "--json").stdout)["secret_storage"]["translate"]["api_key"]
            protected = cm / "secrets/translate.toml"
            if backend == "private file" and sys.platform != "darwin":
                assert "secrets/translate.toml" in run("mod", "doctor").stdout
                if os.name == "posix":
                    assert protected.stat().st_mode & 0o777 == 0o600
            else:
                expected = {"darwin": "macOS Keychain", "win32": "Windows Credential Manager"}
                assert backend == expected.get(sys.platform, "Secret Service"), backend
                assert dummy not in protected.read_text(encoding="utf-8")
            assert "CM-SETTINGS-en-true" in run("showsettings").stdout
            print(f"CM managed settings, masked diagnostics and storage verified ({backend})", flush=True)
            log = turns(binary, root, env)
            unchanged("app-server 对话")
            assert dummy not in log and dummy not in json.dumps(calls)
            assert len(calls) == 4
            for step, expected in [(1, "CM-SETTINGS-en-true"), (3, "CM-SETTINGS-de-true")]:
                assert any(item.get("call_id") == f"setting-{step}" and expected in str(item.get("output"))
                           for item in calls[step]["input"]), expected
            print("CM 0.175.0 Host accepted Codex 0.177.4 tui.keymap.chat.scroll_down and reloaded settings", flush=True)
            panel(binary, root, env, calls)
            assert dummy not in json.dumps(calls)
            unchanged("TUI 设置面板")
            print("CM managed terminal /cm config verified", flush=True)
        finally:
            run("mod", "config", "translate", "--stdin", "api_key", value="\n")
        run("mod", "disable", "translate")
        listing(False)
        run("mod", "enable", "translate")
        listing(True)
        run("mod", "disable", "translate")
        listing(False)
        run("mod", "rollback", generation)
        listing(True)
        assert "CM-SETTINGS-de-false" in run("showsettings").stdout
        run("mod", "remove", "translate")
        listing(None)
        cm.rename(root / "removed")
        listing(None)
        assert "showsettings" not in run("--help").stdout
        assert config.read_bytes() == official
        print("CM managed install, list, disable, enable, rollback, remove and clean restart verified", flush=True)
