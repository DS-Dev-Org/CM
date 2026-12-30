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

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from delivery import check_linux_program

machine_target = platform.machine() + "-unknown-linux-musl"
directory = Path("target/upstream/codex/codex-rs/target") / machine_target / "release"
native = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[platform.machine()]


def fixture(work, binding):
    target = work / "target"
    target.mkdir(parents=True)
    (target / "host-fixtures").mkdir()
    (target / "host-fixtures/example.cmod").write_bytes(b"fixture")
    programs = {}
    for name in ("host", "bwrap"):
        path = work / directory / ("cm" if name == "host" else name)
        path.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["cc", "-x", "c", "-nostdlib", "-static", "-", "-o", path],
                       input=f"void _start(void){{}} int {name};".encode(), check=True)
        programs[name] = dict(sha256=digest(path), file=path.relative_to(work).as_posix(),
                              size=path.stat().st_size)
    helper = programs.pop("bwrap")
    manifest = target / "ci-programs.json"
    manifest.write_text(json.dumps(programs), encoding="utf-8")
    passed = dict(status="passed")
    plan = binding["plan"]
    data = dict(platform=plan["platform"], tests="passed", programs=programs, manifest_sha256=digest(manifest),
                sha=plan["source"]["sha"], steps=dict(test=passed, compile=passed),
                bwrap=dict(helper, target=machine_target), host_symbols={"target": machine_target, "bwrap": helper})
    (target / "cache-report.json").write_text(json.dumps(data), encoding="utf-8")


def check():
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / "producer/cm"
        binding = dict(attempt=1, run=40, plan=dict(schema=2, source=dict(sha="a"*40), platform=native))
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
        binary = copy / directory / "cm"
        check_linux_program(binary, native)
        helper = binary.with_name("bwrap")
        for file in (binary, helper):
            original = file.read_bytes()
            file.write_bytes(b"bad!")
            rejected(binding)
            file.write_bytes(original)
        report = copy / "target/cache-report.json"
        manifest = copy / "target/ci-programs.json"
        saved = [p.read_bytes() for p in (report, manifest, binary)]
        data, programs = map(json.loads, saved[:2])
        data["host_symbols"]["target"] = machine_target.replace("musl", "gnu")
        report.write_text(json.dumps(data))
        rejected(binding)
        data["host_symbols"]["target"] = machine_target
        shutil.copyfile("/bin/true", binary)
        try:
            check_linux_program(binary, native)
        except ValueError as error:
            assert "静态程序" in str(error)
        else:
            raise AssertionError("错误交付 GNU 程序")
        programs["host"].update(sha256=digest(binary), size=binary.stat().st_size)
        manifest.write_text(json.dumps(programs))
        data.update(programs=programs, manifest_sha256=digest(manifest))
        report.write_text(json.dumps(data))
        rejected(binding)
        for path, content in zip((report, manifest, binary), saved, strict=True):
            path.write_bytes(content)
        restore(copy, binding)
        assert os.access(helper, os.X_OK)
        assert (copy.parent / "cm-verified/sources.json").read_bytes() == history.read_bytes()


def cli_only():
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp) / "producer/cm"
        carry = dict(report=89, fingerprint="a"*64, fixture=None)
        plan = dict(schema=3, role="accept", suites=["cli"], carry=carry,
                    source=dict(sha="b"*40), platform=native)
        binding = dict(attempt=1, run=47, plan=plan)
        fixture(work, binding)
        report = work / "target/cache-report.json"
        data = json.loads(report.read_bytes())
        data["test_source"] = carry
        report.write_text(json.dumps(data), encoding="utf-8")
        (work / "target/host-fixtures/example.cmod").unlink()
        prepare(work, binding)
        copy = Path(tmp) / "consumer/cm"
        shutil.copytree(work / "target/ci-native", copy / "target")
        assert not (copy / "target/host-fixtures").exists()
        restore(copy, binding)
        for invalid in (dict(suites=["cli", "extensions"]), dict(suites=["model-io"]),
                        dict(carry=None), dict(carry=dict(carry, report=90)),
                        dict(carry=dict(carry, fixture={"id": 1})), dict(role="produce")):
            value = dict(binding, plan=dict(plan, **invalid))
            (copy / "target/binding.json").write_text(json.dumps(value), encoding="utf-8")
            try:
                restore(copy, value)
            except ValueError as err:
                assert "夹具" in str(err)
            else:
                raise AssertionError("错误接受了缺少夹具的输入")


def probe(work, binding):
    restore(work, binding)
    machine = {"linux-x64": "x86_64", "linux-arm64": "aarch64"}[binding["plan"]["platform"]]
    assert platform.machine() == machine and not Path("/.dockerenv").exists()
    assert (work / "target/host-fixtures/example.cmod").read_bytes() == b"fixture"
    assert os.access(work / directory / "cm", os.X_OK)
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
    cli_only()
    if sys.argv[1:] == ["prepare"]:
        binding = identity(os.environ)
        fixture(Path.cwd(), binding)
        prepare(Path.cwd(), binding)
    elif sys.argv[1:] == ["probe"]:
        probe(Path.cwd(), identity(os.environ))
