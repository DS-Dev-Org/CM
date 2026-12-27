"""采集测试内部的固定事件。只保留枚举值和数值，不接受命令或诊断文本。"""
from collections import defaultdict
from pathlib import Path
import re
import subprocess

from timeline import intervals

AUTHOR = {"new","test","check","pack","other","cargo","probe","compile","dependency","link",
          "slot","exclusive","wait"}
FIXTURE = {"prepare","generate","copy","archive","load"}


def traces(folder):
    rows, windows, cases = defaultdict(list), defaultdict(list), defaultdict(list)
    jobs = set()
    pattern = re.compile(r"(?:author-(cargo|nextest|portable|prepare)|fixture)-[0-9]+\.csv")
    for file in sorted(Path(folder).glob("*.csv")):
        match = pattern.fullmatch(file.name)
        if not match or file.is_symlink() or not file.is_file() or file.stat().st_size > 2**20:
            raise ValueError("invalid trace source")
        name = match[1]
        for line in file.read_text(encoding="ascii").splitlines():
            event, stamp, duration, ok = line.split(",")
            if name and event == "jobs" and ok in ("0","1"):
                pair = int(stamp), int(duration), int(ok)
                if min(pair) < 0 or max(pair) >= 2**32:
                    raise ValueError("invalid job count")
                jobs.add(pair)
                continue
            if event not in (AUTHOR if name else FIXTURE) or ok not in ("0","1"):
                raise ValueError("invalid trace event")
            start, length = int(stamp), int(duration)
            if not (0 < start < 2**53 and 0 <= length < 86400*10**6):
                raise ValueError("invalid trace interval")
            end = start + length
            category = "author" if name else "fixture"
            rows[category,event].append((start,end))
            if name and event in {"new","test","check","pack"}:
                windows[name].append((start,end))
                cases[name].append(dict(action=event,start_us=start,seconds=length/1e6,success=ok=="1"))
    result = {"format":2, "author": {}, "fixture": {}, "commands":dict(cases)}
    for (category,event), samples in rows.items():
        merged = intervals(samples)
        result[category][event] = dict(count=len(samples), seconds=merged["seconds"]/1e6,
                                       overlap=merged["overlap"]/1e6)
    pair = [row for name in ("cargo","nextest") for row in windows[name]]
    result["command_overlap"] = intervals(pair)["overlap"]/1e6 if pair else None
    if jobs:
        active = peak = 0
        for kind in ("slot", "exclusive"):
            for _, diff in sorted((t, change) for a,b in rows["author",kind] if a<b
                                  for t,change in ((a,1),(b,-1))):
                active += diff
                peak = max(active, peak)
        result["jobs"] = dict(observed=sorted({n for n,_,_ in jobs if n}),
                              slots=sorted({n for _,n,_ in jobs if n}),
                              unknown=any(not n for n,_,_ in jobs),
                              makeflags=any(flag for _,_,flag in jobs), peak=peak)
    log = Path(folder) / "slots.log"
    if log.exists():
        if log.is_symlink() or not log.is_file() or log.stat().st_size > 2**20:
            raise ValueError("invalid slot record")
        events, active, pending, peak = [], {}, set(), 0
        for line in log.read_text(encoding="ascii").splitlines():
            if not re.fullmatch(r"[1-3](?:,[0-9]{1,16}){5}", line):
                raise ValueError("invalid slot event")
            event = list(map(int, line.split(",")))
            phase, slot, pid, wall, stamp, length = event
            events.append(event)
            if phase == 1:
                if slot in active or slot >= max(result["jobs"]["slots"]):
                    raise ValueError("slot already held or out of range")
                active[slot] = pid
                peak = max(peak, len(active))
            elif phase == 2:
                if active.pop(slot, None) != pid or not stamp:
                    raise ValueError("wrong slot owner")
                pending.add((slot, pid, stamp, length))
            else:
                pending.remove((slot, pid, stamp, length))
        if active or pending or len(events) != 3 * len(rows["author","slot"]):
            raise ValueError("incomplete slot history")
        result["slot_events"] = events
        result["observed_slot_peak"] = peak
    return result


def compile_cost(report):
    counts = report.get("compile_counts", {})
    runs = report.get("compiler_runs")
    workspace = [] if not runs else [r for r in runs if "host" not in r["units"]]
    host = [] if not runs else [r for r in runs if "host" in r["units"]]
    restored = sum(p.get("action") == "restored" for p in report.get("programs",{}).values())
    generated = [row["trace"] for row in report.get("rust_tests", []) if row.get("trace")]
    def count(event):
        if event == "link" and any(r.get("format", 1) < 2 for r in generated):
            return None
        return sum(r["author"].get(event,{}).get("count",0) for r in generated) if generated else None
    requests = {k:sum(r["requests"][k] for r in workspace) for k in ("probe","compile","dependency","link")
                if (workspace or restored) and all("requests" in r for r in workspace)}
    def seconds(group):
        return sum(r["seconds"] for r in group) if all("seconds" in r for r in group) else None
    return dict(workspace=dict(starts=len(workspace) if runs is not None or counts else None,
                               requests=requests,
                               programs=sum(n for k,n in counts.items() if k != "host") if counts else None,
                               seconds=seconds(workspace) if runs is not None or counts else None),
                host=dict(starts=counts.get("host"), seconds=seconds(host) if runs is not None or counts else None),
                restored=restored, generated=dict(cargo=count("cargo"), compiles=count("compile"),
                                                   dependencies=count("dependency"), probes=count("probe"),
                                                   link_requests=count("link")))


def cache_cost(report):
    restore = report.get("restore", {})
    hits = sum(v.get("status") in ("exact", "prefix") for v in restore.values())
    requests = sum(v.get("status") in ("exact","prefix","miss") for v in restore.values())
    stats = report.get("sccache",{}).get("stats",{})
    def count(key):
        values = stats.get(key,{}).get("counts")
        return sum(values.values()) if isinstance(values,dict) else None
    scc_hits, misses = count("cache_hits"), count("cache_misses")
    denominator = scc_hits + misses if None not in (scc_hits, misses) else None
    return dict(archive=dict(hits=hits, requests=requests, rate=hits/requests if requests else None),
                sccache=dict(hits=scc_hits, requests=denominator, rate=scc_hits/denominator if denominator else None),
                mbx=report.get("mbx",{}).get("cache_hit"))


def transfer(log, expected):
    """只取恢复动作完成时的压缩字节。截断、不一致或非标准日志不作猜测。"""
    if expected == 0:
        return 0
    sizes = re.findall(rb"(?m)^\S+ Cache Size: ~[0-9]+ MB \(([0-9]{1,18}) B\)\r?\n"
                       rb"(?:(?!\S+ Cache Size:)[^\n]*\n){0,8}\S+ Cache restored successfully\r?$",log)
    received = re.findall(rb"(?m)^\S+ Received ([0-9]{1,18}) of \1 \(100\.0%\),",log)
    if len(sizes) == expected and sizes == received:
        return sum(map(int,sizes))
    return None


def downloads(api, plan, job, report):
    from contextlib import suppress
    expected = cache_cost(report)["archive"]["hits"]
    if not expected:
        return 0 if report.get("restore") else None
    path = f"repos/{plan['worker']['repository']}/actions/jobs/{job['id']}/logs"
    with suppress(subprocess.SubprocessError, OSError):
        return transfer(api(path,binary=True), expected)
    return None
