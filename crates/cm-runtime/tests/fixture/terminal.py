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
    import select
    import time

    # 调试构建中子进程也要核验完整包。边运行边读取，退出与等标记共用一个截止时间。
    master, slave = pty.openpty()
    deadline = time.monotonic() + 180
    try:
        with subprocess.Popen([binary, *args], stdin=slave, stdout=slave) as child:
            data = bytearray()
            try:
                while marker.encode() not in data:
                    if select.select([master], [], [], .2)[0]:
                        data.extend(os.read(master, 4096))
                    elif child.poll() is not None:
                        break
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"terminal_owner exceeded 180 seconds {data[-512:]!r}")
                status = child.wait(timeout=max(.1, deadline - time.monotonic()))
                assert status == 0 and marker.encode() in data, (status, data[-512:])
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(slave)
        os.close(master)
