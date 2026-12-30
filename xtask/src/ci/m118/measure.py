"""在 Linux 原生托管机测私有进程树。外部采集器不计入被测进程。"""
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import select
import shutil
import subprocess
import tempfile
import time

ROOT = Path.cwd()
OUT = ROOT / "target/m118/results"
DRIVER = ROOT / "target/release/examples/m118"
POOL = ROOT / "target/m118/pool"
CLK = ctypes.CDLL(None).clock_getcpuclockid
NOW = time.perf_counter_ns
TEXT = "你好世界"


def cpu(pid):
    clock = ctypes.c_int()
    assert CLK(pid, ctypes.byref(clock)) == 0
    return time.clock_gettime_ns(clock.value)


def tree(parent, pids):
    actual = {int(x) for t in Path(f"/proc/{parent}/task").iterdir()
              for x in (t / "children").read_text().split()}
    assert actual == set(pids) and len(pids) == len(actual), (actual, pids)
    result = []
    for pid in [parent] + pids:
        path = Path(f"/proc/{pid}")
        values = {x.split()[0]: int(x.split()[1]) * 1024
                  for x in (path / "smaps_rollup").read_text().splitlines()
                  if x.startswith(("Pss:", "Rss:"))}
        result.append(dict(pid=pid, cpu_ns=cpu(pid), rss=values["Rss:"], pss=values["Pss:"]))
    return dict(processes=result, pss=sum(x["pss"] for x in result),
                rss=sum(x["rss"] for x in result), cpu_ns=sum(x["cpu_ns"] for x in result))


def request(p, op=None):
    if op:
        p.stdin.write((op + "\n").encode())
        p.stdin.flush()
    if not select.select([p.stdout], [], [], 90)[0]:
        raise TimeoutError((p.pid, op))
    data = p.stdout.readline(16385)
    assert data.endswith(b"\n") and len(data) <= 16384, (p.pid, op, p.poll())
    return json.loads(data)


def roster(count, listeners):
    selected = [0, count // 2, count - 1][:listeners]
    return [(f"bench-{i:02}", "tool-result" if i not in selected else "translate" if i == 0 else "suffix")
            for i in range(count)]


def expect(result, roles, mode, n):
    owners = [owner for owner, role in roles if role != "tool-result"]
    text = TEXT
    for _, role in roles:
        if role == "translate":
            text = "Hello world"
        elif role == "suffix":
            text += "!"
    trips = {"A": 0, "B1": int(bool(owners)), "B2": len(owners), "C": len(owners)}[mode]
    assert result["reply"] == [text, owners] and result["ipc"] == n * trips, result
    assert len(result["samples"]) == n and (result["bytes"] == 0) == (trips == 0)
    return trips


def archive(owner, role):
    [path] = (POOL / role).glob(f"{owner}-*.cmod")
    return path


def stage(cwd, roles, width):
    groups = []
    for i in range(0, max(1, len(roles)), width):
        part = roles[i:i+width]
        home = cwd / (part[0][0] if part else "empty")
        shutil.copytree(POOL / "empty", home)
        for owner, role in part:
            shutil.copyfile(archive(owner, role), home / "mods" / archive(owner, role).name)
        (home / "cm-runtime.toml").write_text("enabled = " + json.dumps([x[0] for x in part]) + "\n")
        groups.append(len(part))
    return groups


def run(cwd, kind, mode, roles, exe, env, cycle):
    full = kind == "hub-gnu" and mode != "C"
    groups = stage(cwd, roles, 1 if mode == "B2" else 25) if full else []
    replacement = None
    if full and roles:
        owner, role = roles[0]
        new = archive(owner, "translate" if role == "tool-result" else "suffix")
        replacement = cwd / owner / "mods" / new.name
        assert replacement.is_file()
        shutil.copyfile(new, cwd / "next.cmod")
    args = [str(DRIVER), mode, json.dumps(roles)] + ([str(exe)] if exe else [])
    start = NOW()
    with subprocess.Popen(args, cwd=cwd, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, start_new_session=True) as p:
        try:
            ids = request(p)["pids"]
            elapsed = NOW() - start
            assert len(ids) == {"A": 0, "B1": int(bool(roles)), "B2": len(roles), "C": len(roles)}[mode]
            ready = tree(p.pid, ids)
            before = [cpu(pid) for pid in [p.pid] + ids]
            batch = request(p, "sample")
            after = [cpu(pid) for pid in [p.pid] + ids]
            ns = batch["samples"]
            warm = sorted(ns[1:])
            out = dict(cycle=cycle, groups=groups, parent=p.pid, children=ids, startup_ns=elapsed,
                       first_ns=ns[0], p50_ns=warm[49], p95_ns=warm[94],
                       ipc_per_event=expect(batch, roles, mode, 101), ipc_bytes=batch["bytes"],
                       reply=batch["reply"], samples_ns=ns, ready=ready, warm=tree(p.pid, ids),
                       batch_cpu_ns=sum(after)-sum(before), driver_cpu_ns=after[0]-before[0])
            if roles:
                if replacement:
                    os.replace(cwd / "next.cmod", replacement)
                updated = request(p, "reload")
                changed = roles.copy()
                changed[0] = (roles[0][0], "translate" if roles[0][1] == "tool-result" else "suffix")
                verified = request(p, "verify")
                expect(verified, changed, mode, 1)
                next_ids = updated["pids"]
                if mode == "C":
                    assert ids[1:] == next_ids[1:] and ids[0] != next_ids[0]
                else:
                    assert next_ids == ids
                out["reload"] = dict(ns=updated["ns"], result=verified, tree=tree(p.pid, next_ids))
                if mode == "A":
                    started = NOW()
                    p.kill()
                    assert p.wait(timeout=10) == -9
                    fault = dict(lost=p.pid, survivors=[], ns=NOW()-started, status="SIGKILL")
                else:
                    fault = request(p, "fault")
                    assert fault["lost"] == next_ids[0] and fault["survivors"] == next_ids[1:]
                    assert "9" in fault["status"], fault
                fault.update(affected=len(roles) if mode in ("A", "B1") else 1,
                             driver_replied=mode != "A")
                out["fault"] = fault
            p.stdin.close()
            assert p.wait(timeout=30) == (-9 if roles and mode == "A" else 0)
            return out
        finally:
            if p.poll() is None:
                try:
                    os.killpg(p.pid, 9)
                except ProcessLookupError:
                    pass


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def series(kind, folder, modes):
    env = {k: v for k, v in os.environ.items() if k in ("HOME", "PATH", "TMPDIR", "LANG")}
    env["CM_TEST_NATIVE_CHILD"] = "1"
    env["M118_LIBRARY"] = str(folder / "libexample_tool.so")
    if kind == "abi-musl":
        env["M118_LOADER"] = str(folder / "ld-musl.so")
    rows = []
    for count in (0, 1, 10, 50):
        for listeners in (0, 1, 3):
            if listeners > count:
                continue
            roles = roster(count, listeners)
            for mode in modes:
                exe = folder / "m118_program" if mode == "C" else (
                    None if kind == "hub-gnu" else folder / "m118_abi")
                print(kind, count, listeners, mode, flush=True)
                samples = []
                for cycle in ("fresh", "repeat"):
                    with tempfile.TemporaryDirectory() as tmp:
                        samples.append(run(Path(tmp), kind, mode, roles, exe, env, cycle))
                rows.append(dict(mods=count, listeners=listeners, roles=roles, mode=mode, cycles=samples))
    assert len(rows) == len(modes) * 9
    return dict(kind=kind, hashes={x.name: sha(x) for x in folder.iterdir() if x.is_file()}, rows=rows)


def main():
    assert __debug__ and platform.machine() == os.environ["CM_ARCH"]
    os.umask(0o077)
    primary = ROOT / "target/m118/glibc"
    assert not POOL.exists()
    meta = json.loads(subprocess.check_output([DRIVER.with_name("m118_prepare"), POOL]))
    assert meta["sha256"] == sha(primary / "libexample_tool.so")
    data = dict(source=os.environ["GITHUB_SHA"], run=int(os.environ["GITHUB_RUN_ID"]),
                attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]), job=os.environ["GITHUB_JOB"],
                arch=platform.machine(), kernel=platform.release(), glibc=platform.libc_ver(),
                driver=sha(DRIVER), fixture=meta, archives={str(p.relative_to(POOL)):sha(p)
                    for p in sorted(POOL.glob("*/*.cmod"))}, series=[])
    for kind, folder, modes in [
        ("hub-gnu", primary, ("A", "B1", "B2", "C")),
        ("abi-gnu", primary, ("B1", "B2")),
        ("abi-musl", ROOT / "target/m118/musl", ("B1", "B2", "C")),
    ]:
        data["series"].append(series(kind, folder, modes))
        (OUT / "measurements.json").write_text(json.dumps(data, ensure_ascii=False))
    assert len(data["series"]) == 3


if __name__ == "__main__":
    main()
