"""只计 xtask 及子进程。原始进程表、命令行、路径和环境不进入报告。"""
from collections import defaultdict
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time


def parse_table(raw, windows):
    """进程退出后部分计数器可能为空，逐行处理，不能丢掉同批其他进程。"""
    for line in raw.decode(errors="replace").splitlines():
        try:
            pid, parent, rss, clock, name = line.split(maxsplit=4)
            if windows:
                yield int(pid), int(parent), name, int(rss), int(clock)/10_000_000
            else:
                days, _, value = clock.rpartition("-")
                cpu = sum(float(v) * 60**i for i,v in enumerate(reversed(value.split(":"))))
                yield int(pid), int(parent), name, int(rss)*1024, cpu + int(days or 0)*86400
        except (ValueError, OverflowError):
            continue


def process_table():
    if sys.platform == "linux":
        ticks = os.sysconf("SC_CLK_TCK")
        page = os.sysconf("SC_PAGE_SIZE")
        for stat in Path("/proc").glob("[0-9]*/stat"):
            try:
                data = stat.read_text(errors="replace")
                fields = data[data.rindex(")") + 2:].split()
                yield (int(stat.parent.name), int(fields[1]), data[data.index("(")+1:data.rindex(")")],
                       int(fields[21])*page, (int(fields[11]) + int(fields[12]))/ticks)
            except (OSError, IndexError, ValueError):
                continue  # 枚举与读取之间进程可能已退出
    elif sys.platform == "win32":
        cmd = ("$ErrorActionPreference='Stop'; Get-CimInstance Win32_Process -Property "
               "ProcessId,ParentProcessId,Name,WorkingSetSize,UserModeTime,KernelModeTime | "
               "ForEach-Object { '{0} {1} {2} {3} {4}' -f $_.ProcessId,$_.ParentProcessId,"
               "$_.WorkingSetSize,($_.UserModeTime+$_.KernelModeTime),$_.Name }")
        raw = subprocess.check_output(["powershell.exe","-NoProfile","-NonInteractive","-Command",cmd],
                                      stderr=subprocess.DEVNULL, timeout=10)
        yield from parse_table(raw, True)
    elif sys.platform == "darwin":
        raw = subprocess.check_output(["ps","-axo","pid=,ppid=,rss=,time=,comm="],
                                      stderr=subprocess.DEVNULL, timeout=5)
        yield from parse_table(raw, False)
    else:
        raise OSError("unsupported")


def category(name):
    name = os.path.basename(name).lower().removesuffix(".exe")
    if name in {"rustc","cargo","cargo-nextest","cargo-cm","xtask","cm","sccache","mbx"}:
        return name
    if name in {"ld","ld.bfd","ld.gold","lld","ld.lld","rust-lld","link","lld-link","ld64","collect2"}:
        return "linker"
    return "other"


def tree(rows, root, excluded):
    children = defaultdict(list)
    by_pid = {}
    for pid, parent, name, rss, cpu in rows:
        children[parent].append(pid)
        by_pid[pid] = (category(name),rss,cpu)
    pending = [root]
    selected = {}
    while pending:
        pid = pending.pop()
        if pid in selected or pid == excluded or pid not in by_pid:
            continue
        selected[pid] = by_pid[pid]
        pending.extend(children[pid])
    return selected


def memory_events(path=Path("/sys/fs/cgroup/memory.events")):
    try:
        rows = dict(s.split() for s in path.read_text(encoding="ascii").splitlines())
        return {k:int(rows[k]) for k in ("oom", "oom_kill") if k in rows}
    except (OSError, ValueError):
        return {}


class Sampler:
    def __init__(self):
        self.count = 0
        self.start = time.monotonic()
        self.previous = {}
        self.when = None
        self.cpu = 0
        self.peak = {}
        self.by_type = {}
        self.errors = set()

    def observe(self, current, now, used):
        if used is not None:
            self.peak["disk_used_bytes"] = max(self.peak.get("disk_used_bytes", 0), used)
            self.peak.setdefault("disk_initial_bytes", used)
        if not current:
            self.errors.add("process-table-unavailable")
            return
        self.count += 1
        rss = sum(v[1] for v in current.values())
        self.peak["tree_rss_bytes"] = max(rss, self.peak.get("tree_rss_bytes", 0))
        cpu = 0
        grouped = defaultdict(int)
        for pid, (kind, memory, seconds) in current.items():
            prior = self.previous.get(pid)
            delta = max(0, seconds - prior[2]) if prior and prior[0] == kind else 0
            cpu += delta
            grouped[kind] += 1
            stats = self.by_type.setdefault(kind, dict(processes_peak=0, rss_bytes_peak=0, cpu_seconds=0))
            stats["processes_peak"] = max(stats["processes_peak"], grouped[kind])
            stats["rss_bytes_peak"] = max(stats["rss_bytes_peak"], memory)
            stats["cpu_seconds"] += delta
        if self.when is not None and now > self.when:
            self.cpu += cpu
            self.peak["cpu_cores"] = max(self.peak.get("cpu_cores", 0), cpu / (now - self.when))
        self.previous = current
        self.when = now

    def result(self):
        if self.count < 2:
            self.errors.add("insufficient-cpu-samples")
            for stats in self.by_type.values():
                stats["cpu_seconds"] = None
        return dict(samples=self.count, seconds=time.monotonic()-self.start,
                    cpu_seconds=self.cpu if self.count >= 2 else None,
                    peak=self.peak, processes=self.by_type, gaps=sorted(self.errors))


def stop_signal():
    done = threading.Event()

    def stop():
        try:
            os.read(0, 1)
        finally:
            done.set()

    threading.Thread(target=stop,daemon=True).start()
    return done


def link_intervals(samples, period):
    """仅计两次采样中相同链接进程连续存在的时段。多个链接重叠时只算一次。"""
    previous, observed = set(), set()
    elapsed, count, last = 0, 0, None
    for now, links in samples:
        count += 1
        if links & previous:
            elapsed += max(0, now - last)
        observed.update(links)
        previous, last = links, now
    return dict(samples=count, period_ms=period, processes=len(observed),
                observed_wall_ms=round(1000*elapsed, 2) if elapsed > 0 else None)


def watch_links(root, period):
    done = stop_signal()
    def sample():
        while True:
            # 只采本次编译的后代。collect2 是驱动，和实际链接器不能重复计入。
            rows = list(process_table())
            selected = tree(rows, root, os.getpid())
            links = {p for p,_,name,_,_ in rows
                     if p in selected and selected[p][0] == "linker" and name != "collect2"}
            yield time.monotonic(), links
            if done.wait(period/1000):
                return
    return link_intervals(sample(), period)


def windows_quick(root):
    """只关联发起采样的 xtask，不设限额。采集器已启动，不计入新作业。"""
    import ctypes
    import struct

    if sys.platform != "win32" or root != os.getppid():
        raise ValueError("unexpected quick parent")
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.CreateJobObjectW.restype = api.OpenProcess.restype = ctypes.c_void_p
    job = ctypes.c_void_p(api.CreateJobObjectW(None, None))
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        # AssignProcessToJobObject 要求 PROCESS_SET_QUOTA 和 PROCESS_TERMINATE。
        parent = ctypes.c_void_p(api.OpenProcess(0x0101, False, root))
        if not parent:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            if not api.AssignProcessToJobObject(job, parent):
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            api.CloseHandle(parent)

        def clock():
            # JobObjectBasicAccountingInformation，包括已经退出的编译子进程。
            buf = ctypes.create_string_buffer(48)
            if not api.QueryInformationJobObject(job, 1, buf, len(buf), None):
                raise ctypes.WinError(ctypes.get_last_error())
            user, kernel, _, _, _, total, _, _ = struct.unpack("<4q4I", buf.raw)
            return user + kernel, total, time.monotonic()

        return watch(root, clock)
    finally:
        api.CloseHandle(job)


def account(row, start, end):
    ticks, children, elapsed = (b-a for a, b in zip(start, end))
    row["sampled_cpu_seconds"] = row["cpu_seconds"]
    row["job_clock"] = dict(start_ticks=start[0], end_ticks=end[0], children=children, seconds=elapsed)
    if ticks <= 0 or children <= 0 or elapsed <= 0 or row["cpu_seconds"] is None:
        row["gaps"].append("job-clock-incomplete")
        return
    # 同一批进程的两种观测有重叠，按作业累计值计一次。
    row["cpu_seconds"] = ticks / 10_000_000
    row["peak"]["cpu_cores"] = max(row["peak"]["cpu_cores"], row["cpu_seconds"] / elapsed)


def watch(root, clock=None):
    first = final = None
    done = stop_signal()
    data = Sampler()
    start = memory_events() if sys.platform == "linux" else {}
    while True:
        try:
            disk = shutil.disk_usage(".")
            data.peak["disk_free_min_bytes"] = min(data.peak.get("disk_free_min_bytes", disk.free), disk.free)
            used = disk.used
        except OSError:
            data.errors.add("disk-unavailable")
            used = None
        try:
            current = tree(process_table(), root, os.getpid())
        except (ValueError, OSError, subprocess.SubprocessError):
            current = {}
        data.observe(current, time.monotonic(), used)
        if clock and first is None:
            first = clock()
            sys.stdout.write("+")
            sys.stdout.flush()
        if final is not None:
            break
        period = 3 if sys.platform == "win32" else 1
        if done.wait(0.1 if data.count == 1 else period):
            if not clock:
                break
            final = clock()
    end = memory_events() if start else {}
    events = {k:end[k]-v for k,v in start.items() if k in end and end[k]>=v}
    row = dict(data.result(), cgroup_events=events or None)
    if clock:
        account(row, first, final)
    return row


if __name__ == "__main__":
    root = int(sys.argv[1])
    if sys.argv[2:] == ["windows-quick"]:
        result = windows_quick(root)
    else:
        result = watch_links(root, int(sys.argv[3])) if sys.argv[2:3] == ["link"] else watch(root)
    print(json.dumps(result, allow_nan=False))
