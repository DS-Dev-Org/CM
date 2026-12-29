"""只构造验收附件和配对记录。正式来源证明、签名和 GitHub Release 归 M1-19。"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from delivery import DOCUMENTS, archive
from symbols import bwrap, record, require


def runtime(binary, platform, pair, output, source, version):
    start = time.monotonic_ns()
    require(binary.name == ("cm.exe" if platform.startswith("windows-") else "cm"), "Host 名称")
    require(record(binary) == pair["program"], "Host 字节不符")
    require(re.fullmatch(r"[0-9a-f]{40}", source) and pair["identity"], "构建来源缺失")
    files = [binary, *map(Path, DOCUMENTS)]
    if platform.startswith("linux-"):
        files.append(binary.with_name("bwrap"))
        require(bwrap(binary, pair["bwrap"]["sha256"]) == pair["bwrap"], "沙箱版本不符")
    output.mkdir(exist_ok=True, parents=True)
    name = f"cm-{platform}.tar.gz"
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        path = Path(tmp) / name
        with archive(path, True) as tar:
            for f in files:
                require(f.is_file() and not f.is_symlink(), f"无效输入 {f.name}")
                member = tarfile.TarInfo(f.name)
                member.mode = 0o755 if f.name in (binary.name, "bwrap") else 0o644
                member.size = f.stat().st_size
                with f.open("rb") as stream:
                    tar.addfile(member, stream)
        with tempfile.TemporaryDirectory() as folder:
            work = Path(folder)
            with tarfile.open(path) as tar:
                require(tar.getnames() == [f.name for f in files], "运行包清单不符")
                tar.extractall(work, filter="data")
            exe = work / binary.name
            require(record(exe) == pair["program"], "解档 Host 不匹配")
            if "bwrap" in pair:
                require(bwrap(exe, pair["bwrap"]["sha256"]) == pair["bwrap"], "解档沙箱不匹配")
            home = work / "home"
            home.mkdir()
            env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR", "TEMP", "TMP") if k in os.environ}
            env.update(HOME=str(home), USERPROFILE=str(home), CODEX_HOME=str(home), CM_HOME=str(home))
            timeout = 300 if platform == "macos-x64" else 120
            launch = time.monotonic_ns()
            line = subprocess.check_output([exe, "--version"], cwd=work, env=env, text=True, timeout=timeout)
            version_us = (time.monotonic_ns() - launch) // 1000
            require(line.strip() == version, "独立运行包版本不符")
        path.replace(output / name)
    build = dict(source=source, target=pair["target"], identity=pair["identity"],
                 program=pair["program"]["sha256"])
    delivery = dict(platform=platform, version=version, build=build,
                    runtime=record(output / name), symbols=pair["symbols"],
                    files=sorted(f.name for f in files), duration_us=(time.monotonic_ns()-start)//1000)
    if platform == "macos-x64":
        delivery["version_us"] = version_us
    return delivery


if __name__ == "__main__":
    binary = Path(sys.argv[1])
    report = json.loads(Path("target/cache-report.json").read_bytes())
    pin = tomllib.loads(Path("upstream.toml").read_text())["tag"].removeprefix("rust-v")
    cm = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    data = runtime(binary, report["platform"], report["host_symbols"], Path(sys.argv[2]),
                   report["sha"], f"cm {pin}-{cm}")
    print(json.dumps(data))
