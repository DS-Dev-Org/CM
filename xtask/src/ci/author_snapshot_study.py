"""仅供草稿试验。标准消费作业已有的快照与本次生成的种子分开统计。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import tomllib

from author_deps import fingerprint


def size(root):
    return sum(v[0] for v in fingerprint(root).values())


def write_case(base, sdk, case, env):
    project = base / "hello"
    names = {"sdk": "codex-modloader", "macro": "codex-modloader-macros",
             "dependency": "codex-modloader-abi"}
    if case in names:
        with (sdk / names[case] / "src/lib.rs").open("a", encoding="utf-8") as file:
            file.write('\nconst _: &str = "isolated-author-case";\n')
    if case == "feature":
        path = project / "Cargo.toml"
        source = path.read_text()
        path.write_text(source.replace("codex-modloader = { path", 'codex-modloader = { features = ["testing"], path', 1))
    if case == "lock":
        (project / "Cargo.lock").write_bytes((base / "alternate.lock").read_bytes())
    if case == "toolchain":
        env["RUSTUP_TOOLCHAIN"] = "1.96.0"


def build(base, exe, case, source, env):
    # 不同工具链和目标不使用原平台的编译器缓存。空目录对照保留实际请求数。
    project = base / "hello"
    restore = source is not None and case not in ("arch", "toolchain")
    cache, target = base / "compiler", base / "build"
    begin = time.monotonic()
    if restore:
        shutil.copytree(source, cache)
    else:
        cache.mkdir()
    env = dict(env, CARGO_TARGET_DIR=str(target), RUSTC_WRAPPER=str(exe), SCCACHE_DIR=str(cache),
               CARGO_INCREMENTAL="0", SCCACHE_CACHE_SIZE="1536M", SCCACHE_IDLE_TIMEOUT="0")
    write_case(base, base/"sdk", case, env)
    if case == "profile":
        env["CARGO_PROFILE_DEV_DEBUG"] = "line-tables-only"
    args = ["cargo", "build", "--locked", "--offline", "--package", "codex-modloader",
            "--message-format=json-render-diagnostics"]
    if case == "arch":
        args += ["--target", "aarch64-unknown-linux-gnu"]
    lock = (project / "Cargo.lock").read_bytes()
    version = next(p["version"] for p in tomllib.loads(lock.decode())["package"] if p["name"] == "itoa")
    start = time.monotonic()
    compiler = subprocess.check_output(["rustc", "--version"], env=env, text=True).strip()
    if not compiler.startswith("rustc " + ("1.96.0 " if case == "toolchain" else "1.95.0 ")):
        raise ValueError("compiler mismatch")
    disk = shutil.disk_usage(base).used
    peak = disk
    target_peak = 0
    with tempfile.TemporaryFile() as out:
        try:
            with subprocess.Popen(args, cwd=project, env=env, stdout=out) as child:
                while child.poll() is None:
                    peak = max(peak, shutil.disk_usage(base).used)
                    try:
                        target_peak = max(target_peak, sum(f.stat().st_size for f in target.rglob("*") if f.is_file()))
                    except FileNotFoundError:
                        pass
                    time.sleep(.2)
                if child.returncode:
                    raise subprocess.CalledProcessError(child.returncode, args)
            stats = json.loads(subprocess.check_output(
                [exe, "--show-stats", "--stats-format", "json"], env=env))["stats"]
        finally:
            subprocess.run([exe, "--stop-server"], env=env, check=True)
        out.seek(0)
        rows = [json.loads(line) for line in out]
    built = [r for r in rows if r["reason"] == "compiler-artifact"]
    unit, = [r for r in built if r["target"]["name"] == "codex_modloader"]
    if any(r["fresh"] for r in built) or ("testing" in unit["features"]) != (case == "feature"):
        raise ValueError("unexpected Cargo reuse or feature selection")
    target_bytes = size(target)
    record = dict(case=case, restored=restore, units=len(built), itoa=version, features=unit["features"],
                  restore_seconds=start-begin, seconds=time.monotonic()-start, lock=hashlib.sha256(lock).hexdigest(),
                  target_bytes=target_bytes, target_peak=max(target_bytes, target_peak),
                  compiler_bytes=size(cache), disk_peak=peak, disk_growth=peak-disk,
                  requests=stats["compile_requests"], toolchain=compiler, target=args[-1] if case == "arch" else "native")
    for key in ("cache_hits", "cache_misses", "cache_errors"):
        record[key] = stats[key]["counts"].get("Rust", 0)
    if record["cache_errors"] or not record["cache_misses"] + record["cache_hits"]:
        raise ValueError("invalid cache statistics")
    shutil.rmtree(target)
    return record


def measure(prepared, cli):
    plan = json.loads(os.environ.get("CM_PLAN") or "{}")
    if (plan.get("purpose"), plan.get("pipeline"), plan.get("platform"), plan.get("role"),
            plan.get("reuse")) != ("pr", "standard", "linux-x64", "accept", "auto"):
        return {"status": "excluded"}
    if (plan["worker"]["repository"] != "DS-Dev-Org/CM-build-linux-x64"
            or plan["worker"]["branch"] != "ci-test" or plan["cache"]["write"] is not False
            or plan["cache"]["sccache"]["dir"] != "cm/target/ci-sccache"):
        raise ValueError("untrusted source")
    report = json.loads(Path("target/cache-report.json").read_bytes())
    if (report["sha"] != plan["source"]["sha"] or report["sccache"].get("reason") != "all_programs_restored"
            or any(report["compile_counts"].values())):
        raise ValueError("not an untouched compiler snapshot")
    snapshot = Path("target/ci-sccache").resolve()
    exe, = Path("target/ci-tools").resolve().glob("*/sccache")
    original = fingerprint(snapshot)
    env = {k:v for k,v in os.environ.items() if not k.startswith(("NEXTEST", "SCCACHE_", "CM_", "GH_"))}
    env.pop("RUSTC_WRAPPER", None)
    env["CARGO_NET_OFFLINE"] = "true"
    base = prepared / "snapshot-study"
    base.mkdir()
    sdk = base / "sdk"
    sdk.mkdir()
    workspace = Path("Cargo.toml").read_text()
    (sdk / "Cargo.toml").write_text('[workspace]\nmembers = ["codex-modloader*"]\nresolver = "3"\n'
        + workspace[workspace.index("[workspace.package]"):workspace.index("[profile.")])
    for source in Path("crates").glob("codex-modloader*"):
        shutil.copytree(source, sdk / source.name)
    env["CM_SDK_PATH"] = str(sdk / "codex-modloader")
    subprocess.run([cli, "cm", "new", "hello"], cwd=base, env=env, check=True)
    project = base / "hello"
    manifest = (project / "Cargo.toml").read_bytes()
    locked = (prepared / "hello/Cargo.lock").read_bytes()
    (project / "Cargo.lock").write_bytes(locked)
    # 工具链、目标及锁定的替代依赖只在试验准备时取得。各次编译全部离线。
    online = dict(env, CARGO_NET_OFFLINE="false")
    for args in (["rustup","target","add","aarch64-unknown-linux-gnu","--toolchain",env["RUSTUP_TOOLCHAIN"]],
                 ["rustup","toolchain","install","1.96.0","--profile","minimal"],
                 ["cargo","update","-p","itoa","--precise","1.0.18"], ["cargo","fetch","--locked"]):
        subprocess.run(args, cwd=project, env=online, check=True)
    alternate = (project / "Cargo.lock").read_bytes()
    if locked == alternate:
        raise ValueError("lock change missing")
    (base / "alternate.lock").write_bytes(alternate)
    records = []
    seed = base / "reference"
    changes = ("sdk","macro","lock","dependency","feature","arch","toolchain")
    for label, source, cases in (
            ("standard", snapshot, ("original","profile", *changes)),
            ("empty", None, ("seed",)),
            ("private", seed, ("same", *changes))):
        for case in cases:
            for src in Path("crates").glob("codex-modloader*/src/lib.rs"):
                shutil.copyfile(src, sdk/src.relative_to("crates"))
            (project / "Cargo.toml").write_bytes(manifest)
            (project / "Cargo.lock").write_bytes(locked)
            record = dict(build(base, exe, case, source, env), source=label)
            records.append(record)
            print("CM author study", json.dumps(record), flush=True)
            if case == "seed":
                (base / "compiler").rename(seed)
            else:
                shutil.rmtree(base / "compiler")
    if fingerprint(snapshot) != original:
        raise ValueError("restored snapshot changed")
    return dict(status="measured", snapshot_bytes=sum(v[0] for v in original.values()), cases=records)
