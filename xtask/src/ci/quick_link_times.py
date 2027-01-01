"""Windows x64 独立观测。只输出 cargo 子树的相对区间，不改变快检的编译或测试选择。"""
import ctypes as c
from ctypes import wintypes as w
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from resources import tree
from timeline import intervals


class Entry(c.Structure):
    _fields_ = [("size", w.DWORD), ("uses", w.DWORD), ("pid", w.DWORD),
                ("heap", c.c_size_t), ("module", w.DWORD), ("threads", w.DWORD),
                ("parent", w.DWORD), ("priority", w.LONG), ("flags", w.DWORD),
                ("name", w.WCHAR * 260)]


api = c.WinDLL("kernel32", use_last_error=True)
api.CreateToolhelp32Snapshot.restype = api.OpenProcess.restype = w.HANDLE


def rows():
    handle = w.HANDLE(api.CreateToolhelp32Snapshot(2, 0))  # TH32CS_SNAPPROCESS
    if handle.value == w.HANDLE(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        row = Entry(c.sizeof(Entry))
        more = api.Process32FirstW(handle, c.byref(row))
        while more:
            yield row.pid, row.parent, row.name, 0, 0
            more = api.Process32NextW(handle, c.byref(row))
        if c.get_last_error() != 18:  # ERROR_NO_MORE_FILES
            raise c.WinError(c.get_last_error())
    finally:
        api.CloseHandle(handle)


def observe():
    handles, spans = {}, []
    polls = misses = longest = 0
    last = time.monotonic_ns()
    origin = time.time_ns() // 1000
    with ExitStack() as stack, subprocess.Popen(["cargo", "xtask", "ci", "rust-tests", "windows-x64"]) as cargo:
        # shortcut: 两次快照之间结束的短进程可能漏掉，精确全量归因需改用事件跟踪。
        while cargo.poll() is None:
            now = time.monotonic_ns()
            longest = max(longest, now - last)
            last = now
            polls += 1
            for pid, (kind, _, _) in tree(rows(), cargo.pid, os.getpid()).items():
                if kind not in ("rustc", "linker") or pid in handles:
                    continue
                handle = w.HANDLE(api.OpenProcess(0x1000, False, pid))  # PROCESS_QUERY_LIMITED_INFORMATION
                if not handle:
                    misses += 1
                    continue
                stack.callback(api.CloseHandle, handle)
                handles[pid] = kind, handle
            try:
                cargo.wait(timeout=0.025)
            except subprocess.TimeoutExpired:
                pass
        if cargo.returncode:
            raise SystemExit(cargo.returncode)
        for kind, handle in handles.values():
            stamps = [c.c_ulonglong() for _ in range(4)]
            if not api.GetProcessTimes(handle, *(c.byref(t) for t in stamps)):
                raise c.WinError(c.get_last_error())
            start, end = (t.value // 10 - 11644473600000000 - origin for t in stamps[:2])
            assert 0 <= start <= end
            spans.append((kind, start, end))
    return origin, spans, dict(polls=polls, open_misses=misses, wait_ms=25, max_gap_ms=longest/1e6)


def window(spans, begin, duration):
    end = begin + duration
    groups = {}
    for kind in ("rustc", "linker"):
        ranges = [(max(a, begin), min(b, end)) for k, a, b in spans if k == kind and a < end and b > begin]
        groups[kind] = intervals(ranges)["intervals"]
    rust, links = groups.values()
    overlap = sum(max(0, min(b, d) - max(a, x)) for a, b in rust for x, d in links)
    return dict(start_us=begin, duration_us=duration, overlap_us=overlap if rust and links else None,
                **{k + "_us": sum(b-a for a, b in v) if v else None for k, v in groups.items()})


if __name__ == "__main__":
    check = window([("rustc", 3, 10), ("linker", 4, 6), ("linker", 5, 8)], 3, 4)
    assert (check["rustc_us"], check["linker_us"], check["overlap_us"]) == (4, 3, 3)
    assert window([], 0, 20)["linker_us"] is None
    origin, spans, sampling = observe()
    groups = {}
    for group in ("abi", "sdk", "runtime", "examples"):
        row = json.loads((Path("target/rust-tests/windows-x64") / group / "result.json").read_bytes())
        assert row["exit"] == row["list_exit"] == row["retries"] == 0 and row["starts"] == 1
        groups[group] = dict(counts=row["counts"], selection=row["inputs"]["selection"])
        for phase, length in (("list", "list_seconds"), ("run", "wall_seconds")):
            begin = row[phase + "_started_ms"] * 1000 - origin
            groups[group][phase] = window(spans, begin, round(row[length] * 1e6))
    report = dict(source=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                  attempt=os.environ["GITHUB_RUN_ATTEMPT"], sampling=sampling, spans_us=spans, groups=groups)
    Path("target/quick-link-times.json").write_text(json.dumps(report), encoding="utf-8")
