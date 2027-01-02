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


def compile_resources(data, current, free, cgroup=Path("/sys/fs/cgroup"), meminfo=Path("/proc/meminfo")):
    def memory(name):
        try:
            raw = (cgroup / name).read_text(encoding="ascii").strip()
            return "max" if name == "memory.max" and raw == "max" else int(raw)
        except (OSError, ValueError):
            return None

    available = None
    try:
        for line in meminfo.read_text(encoding="ascii").splitlines():
            if line.startswith("MemAvailable:"):
                _, kib, unit = line.split()
                if unit == "kB":
                    available = int(kib) * 1024
                break
    except (OSError, ValueError):
        pass
    kinds = [row[0] for row in current.values()]
    return dict(tree_rss_bytes=sum(row[1] for row in current.values()) if current else None,
                tree_rss_peak_bytes=data.peak.get("tree_rss_bytes"),
                rustc=kinds.count("rustc") if current else None,
                linkers=kinds.count("linker") if current else None,
                mem_available_bytes=available, disk_free_bytes=free,
                cgroup_current_bytes=memory("memory.current"), cgroup_peak_bytes=memory("memory.peak"),
                cgroup_max_bytes=memory("memory.max"),
                cgroup_events_total=memory_events(cgroup / "memory.events") or None)


def watch(root, progress=False):
    done = stop_signal()
    data = Sampler()
    next_log = data.start
    start = memory_events() if sys.platform == "linux" else {}
    while True:
        try:
            disk = shutil.disk_usage(".")
            data.peak["disk_free_min_bytes"] = min(data.peak.get("disk_free_min_bytes", disk.free), disk.free)
            used, free = disk.used, disk.free
        except OSError:
            data.errors.add("disk-unavailable")
            used = free = None
        try:
            current = tree(process_table(), root, os.getpid())
        except (ValueError, OSError, subprocess.SubprocessError):
            current = {}
        now = time.monotonic()
        data.observe(current, now, used)
        if progress and now >= next_log:
            # stdout 只传最终报告。运行器关机时仍能从作业日志取回最近一次采样。
            row = compile_resources(data, current, free)
            try:
                print("CM compile resources", json.dumps(row), file=sys.stderr, flush=True)
            except OSError:
                data.errors.add("progress-unavailable")
                progress = False
            next_log = now + 15
        if done.wait(3 if sys.platform == "win32" else 1):
            end = memory_events() if start else {}
            events = {k:end[k]-v for k,v in start.items() if k in end and end[k]>=v}
            return dict(data.result(), cgroup_events=events or None)


if __name__ == "__main__":
    root = int(sys.argv[1])
    if sys.argv[2:3] == ["link"]:
        result = watch_links(root, int(sys.argv[3]))
    else:
        result = watch(root, progress=sys.argv[2:3] == ["progress"])
    print(json.dumps(result, allow_nan=False))
