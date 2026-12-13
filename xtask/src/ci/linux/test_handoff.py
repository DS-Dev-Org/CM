"""用极小的夹具验证跨作业输入和运行器，独立于 Codex CLI 的构建。"""
from copy import deepcopy
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from handoff import digest, identity, prepare, restore


def fixture(work, binding):
    target = work / "target"
    target.mkdir(parents=True)
    (target / "host-fixtures").mkdir()
    (target / "host-fixtures/example.cmod").write_bytes(b"fixture")
    programs = {}
    for name in ("host", "bwrap"):
        path = target / "upstream/codex/codex-rs/target/release" / ("cm" if name == "host" else name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(name.encode())
        programs[name] = dict(sha256=digest(path), file=path.relative_to(work).as_posix(),
                              size=path.stat().st_size)
    manifest = target / "ci-programs.json"
    manifest.write_text(json.dumps(programs), encoding="utf-8")
    passed = dict(status="passed")
    plan = binding["plan"]
    data = dict(platform=plan["platform"], tests="passed", programs=programs, manifest_sha256=digest(manifest),
                sha=plan["source"]["sha"], steps=dict(test=passed, compile=passed))
    (target / "cache-report.json").write_text(json.dumps(data), encoding="utf-8")


def check():
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / "producer/cm"
        binding = dict(attempt=1, run=40, plan=dict(schema=2, source=dict(sha="a"*40), platform="linux-x64"))
        fixture(work, binding)
        (work / "target/omit.txt").write_bytes(b"unrelated")
        history = work.parent / "cm-verified/sources.json"
        history.parent.mkdir()
        history.write_bytes(b'{"history":[]}')
        prepare(work, binding)
        copy = Path(tmp) / "consumer/cm"
        shutil.copytree(work / "target/ci-native", copy / "target")
        assert not (copy / "target/omit.txt").exists()

        def rejected(value):
            try:
                restore(copy, value)
            except ValueError:
                return
            raise AssertionError("无效输入通过")

        rejected(dict(binding, attempt=2))
        rejected(dict(binding, run=41))
        other = deepcopy(binding)
        other["plan"]["source"]["sha"] = "b"*40
        rejected(other)
        binary = copy / "target/upstream/codex/codex-rs/target/release/cm"
        binary.write_bytes(b"bad!")
        rejected(binding)
        binary.write_bytes(b"host")
        restore(copy, binding)
        assert (copy.parent / "cm-verified/sources.json").read_bytes() == history.read_bytes()


def probe(work, binding):
    restore(work, binding)
    machine = {"linux-x64": "x86_64", "linux-arm64": "aarch64"}[binding["plan"]["platform"]]
    assert platform.machine() == machine and not Path("/.dockerenv").exists()
    assert (work / "target/host-fixtures/example.cmod").read_bytes() == b"fixture"
    assert os.access(work / "target/upstream/codex/codex-rs/target/release/cm", os.X_OK)
    with tempfile.TemporaryDirectory(dir=work / "target") as folder:
        root = Path(folder)
        private = root / "runtime"
        private.mkdir()
        protected = private / "original"
        protected.write_bytes(b"intact")
        command = """
from pathlib import Path
Path("control").write_bytes(b"ok")
try:
    Path("runtime/original").write_bytes(b"unexpected")
except OSError as error:
    import errno
    assert error.errno in (errno.EROFS, errno.EACCES, errno.EPERM)
else:
    raise AssertionError("protected write succeeded")
"""
        subprocess.run(["bwrap", "--die-with-parent", "--unshare-user", "--unshare-pid", "--unshare-net",
                        "--ro-bind", "/", "/", "--bind", folder, folder, "--ro-bind", private, private,
                        "--chdir", folder, sys.executable, "-I", "-B", "-c", command], check=True, timeout=20)
        assert (root / "control").read_bytes() == b"ok" and protected.read_bytes() == b"intact"
        print(f"{machine} native Ubuntu bwrap passed with workspace write and read-only runtime")


if __name__ == "__main__":
    check()
    if sys.argv[1:] == ["prepare"]:
        binding = identity(os.environ)
        fixture(Path.cwd(), binding)
        prepare(Path.cwd(), binding)
    elif sys.argv[1:] == ["probe"]:
        probe(Path.cwd(), identity(os.environ))
