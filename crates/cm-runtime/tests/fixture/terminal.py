"""在独立 PTY 中验证终端会话的写租约。"""
import os
from pathlib import Path
import subprocess
import sys

binary = sys.argv[1]
args = ["--exact", "terminal_owner", "--nocapture", "--ignored"]
marker = "terminal-checked"
if os.name == "nt":
    sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "integration/codex/tests/windows"))
    from terminal import check

    check(binary, marker, args)
else:
    import pty

    master, slave = pty.openpty()
    try:
        subprocess.run([binary, *args], stdin=slave, stdout=slave, timeout=45, check=True)
        data = bytearray()
        while marker.encode() not in data:
            data.extend(os.read(master, 4096))
    finally:
        os.close(slave)
        os.close(master)
