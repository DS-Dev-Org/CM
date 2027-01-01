"""Windows 构建库专用。只查当前 xtask 子树的资源，采集器本身不计入。"""
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import os
import struct
import sys
import time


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


class Memory(c.Structure):
    _fields_ = [("size", w.DWORD), ("faults", w.DWORD), ("peak", c.c_size_t),
                ("working", c.c_size_t), ("other", c.c_size_t * 6)]


def readings(root, tree):
    current = {}
    for pid, (kind, _, _) in tree(rows(), root, os.getpid()).items():
        handle = w.HANDLE(api.OpenProcess(0x1000, False, pid))  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            if pid == root:
                raise c.WinError(c.get_last_error())
            continue
        try:
            mem = Memory(c.sizeof(Memory))
            stamps = [c.c_ulonglong() for _ in range(4)]
            if not (api.K32GetProcessMemoryInfo(handle, c.byref(mem), mem.size)
                    and api.GetProcessTimes(handle, *(c.byref(t) for t in stamps))):
                if pid == root:
                    raise c.WinError(c.get_last_error())
                continue
            current[pid] = kind, mem.working, (stamps[2].value + stamps[3].value) / 10_000_000
        finally:
            api.CloseHandle(handle)
    return current


@contextmanager
def job_clock(root):
    """只关联发起采样的 xtask，不设限额。采集器已启动，不计入新作业。"""
    if sys.platform != "win32" or root != os.getppid():
        raise ValueError("unexpected worker parent")
    api.CreateJobObjectW.restype = w.HANDLE
    job = c.c_void_p(api.CreateJobObjectW(None, None))
    if not job:
        raise c.WinError(c.get_last_error())
    try:
        # AssignProcessToJobObject 要求 PROCESS_SET_QUOTA 和 PROCESS_TERMINATE。
        parent = c.c_void_p(api.OpenProcess(0x0101, False, root))
        if not parent:
            raise c.WinError(c.get_last_error())
        try:
            if not api.AssignProcessToJobObject(job, parent):
                raise c.WinError(c.get_last_error())
        finally:
            api.CloseHandle(parent)

        def clock():
            # JobObjectBasicAccountingInformation，包括已经退出的编译子进程。
            buf = c.create_string_buffer(48)
            if not api.QueryInformationJobObject(job, 1, buf, len(buf), None):
                raise c.WinError(c.get_last_error())
            user, kernel, _, _, _, total, _, _ = struct.unpack("<4q4I", buf.raw)
            return user + kernel, total, time.perf_counter_ns(), time.monotonic()

        yield clock
    finally:
        api.CloseHandle(job)


def account(row, start, end):
    ticks, children, elapsed_ns, coarse = (b-a for a, b in zip(start, end))
    elapsed = elapsed_ns / 1_000_000_000
    row["sampled_cpu_seconds"] = row["cpu_seconds"]
    row["job_clock"] = dict(start_ticks=start[0], end_ticks=end[0], children=children,
                            seconds=elapsed, monotonic_seconds=coarse)
    # 报告阶段可能没有派生进程，两个有效端点间没有新增时钟刻度时保留实测零值。
    if ticks < 0 or children < 0 or elapsed <= 0 or row["cpu_seconds"] is None:
        row["gaps"].append("job-clock-incomplete")
        return
    # 同一批进程的两种观测有重叠，按作业累计值计一次。
    row["cpu_seconds"] = ticks / 10_000_000
    # 短步骤的进程采样可能落在同一刻度，此时只有高精度作业区间可用。
    cores = row["cpu_seconds"] / elapsed
    row["peak"]["cpu_cores"] = max(cores, row["peak"].get("cpu_cores", cores))
