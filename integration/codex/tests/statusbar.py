"""在同一终端帧上核对慢槽位、仍可编辑的输入框和恢复。"""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import time

from extensions import check_tui, setup


def delayed_frame(master, pump, buf, resize):
    from model_io import transcript_frame

    pump(5, "Meter ready", transcript_frame)
    start = time.monotonic()
    resize(58)
    pump(5, "meter not responding", transcript_frame)
    elapsed = time.monotonic() - start
    assert elapsed >= 0.48, f"过早提示超时 {elapsed}"
    os.write(master, b"uiok")
    # PTY 一次读取可能只到输入行。等同一帧的状态栏也写完再核对。
    pump(1, "uiok", transcript_frame, present=("meter not responding",))
    screen = transcript_frame(buf)
    assert "uiok" in screen and "meter not responding" in screen, screen
    pump(5, "Meter recovered", transcript_frame, present=("uiok",), absent=("meter not responding",))
    screen = transcript_frame(buf)
    assert "Meter recovered" in screen and "uiok" in screen and "meter not responding" not in screen, screen
    print(f"CM statusbar timeout {elapsed:.3f}s, concurrent input and recovery passed", flush=True)


def check_statusbar(binary, fixtures):
    with tempfile.TemporaryDirectory(prefix="cm-statusbar-") as tmp:
        root = Path(tmp).resolve()
        if os.name == "nt":
            scratch = root.parent
            assert scratch.samefile(os.environ["TEMP"]) and scratch.samefile(os.environ["TMP"])
            assert scratch.parent.samefile(os.environ["RUNNER_TEMP"])
            print("CM smoke scratch sha256=" + hashlib.sha256(os.fsencode(scratch)).hexdigest(), flush=True)
        _, cm, env, run = setup(binary, fixtures, root, "http://127.0.0.1:1/v1")
        archive, = cm.glob("meter-*.cmod")
        archive.chmod(0o600)
        archive.rename(cm / "mods" / archive.name)
        (cm / "cm-runtime.toml").write_text(
            "format_version=2\nenabled=['meter']\n[modules]\nbanner=false\nupdates=false\ntelemetry=false\n",
            encoding="utf-8")
        listing = json.loads(run("mod", "list", "--json").stdout)
        slot, = [s for s in listing["mods"]["meter"]["extensions"] if s["point"] == "ui.slot.statusbar.right"]
        assert slot["owner"] == "meter" and slot["active"] and slot["module"] == "statusbar", slot
        if os.name == "posix":
            check_tui(binary, root, env, resize_scenario=delayed_frame)
