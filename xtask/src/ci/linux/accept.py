"""同一份 Linux x64 发行候选。只在离线 KVM 内运行，终端和模型由根目录外的测试端控制。"""
import json
import os
from pathlib import Path
import statistics
import sys
import tarfile
import tempfile
import time
import traceback

work = Path("/work")
here = Path(__file__).resolve().parent
sys.path[:0] = [str(here), str(work / "integration/codex/tests")]
from release import elf, inventory, save, verify_unpack
from extensions import setup
from lifecycle import hot_reload, restart
from macos.translation import author_translation
from management import check_management
from model_io import check_budget, check_resume, check_tools, check_translation
from security_checks import activate_packages, check_git_status, enable
from statusbar import check_statusbar

fixtures = work / "fixtures"
mods = work / "mods"
inputs = work / "inputs"
results = work / "results"
binary = here / "in_distro.sh"


def observe(root):
    # 核对设备和 inode，连 Alpine 上同名的系统加载器也不能抵扣。
    names = ["ld-musl-x86_64.so.1", "cm-mod-host", "libgcc_s.so.1"]
    identities = {}
    for name in names:
        st = (root / "bin" / name).stat()
        identities[os.major(st.st_dev), os.minor(st.st_dev), st.st_ino] = name
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if not (proc / "exe").samefile(root / "bin" / names[0]):
                continue
            maps = (proc / "maps").read_text()
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
        loaded = set()
        for line in maps.splitlines():
            _, mode, _, dev, inode, *_ = line.split()
            key = (*[int(v, 16) for v in dev.split(":")], int(inode))
            if key in identities and "x" in mode:
                loaded.add(identities[key])
        if loaded == set(names):
            return dict(pid=int(proc.name), mapped=sorted(loaded))
    raise AssertionError("没有观察到包内加载器、工作进程和 libgcc 的实际执行映射")


def sandbox(root, cm, run, active):
    enable(cm, ["workspace", "reviewer"] if active else [])
    config = cm / "cm-runtime.toml"
    saved = config.read_bytes()
    mode = "read-only" if active else "workspace-write"
    # 包目录在工作区内可写，拒绝必须由命令沙箱实施。
    paths = [".codex/cm/denied", ".codex/cm/mods/denied.cmod", "host/bin/denied", "host/bin/nested/denied"]
    script = """
        test -x host/bin/cm
        test ! -e /usr/bin/bwrap
        test ! -e /bin/bwrap
        if (printf no >> .codex/cm/cm-runtime.toml) 2>/dev/null; then exit 41; fi
        printf ok > control
        for name in "$@"; do
            test -d "${name%/*}"
            if (echo denied > "$name") 2>/dev/null; then exit 40; fi
            test ! -e "$name"
        done
        printf done > completed
    """
    for name in ("control", "completed"):
        (root / name).unlink(missing_ok=True)
    result = run("-c", f'sandbox_mode="{mode}"', "sandbox", "--", "/bin/sh", "-eu", "-c", script, "cm", *paths)
    assert (root / "control").read_text() == "ok" and (root / "completed").read_text() == "done"
    assert config.read_bytes() == saved and all(not (root / name).exists() for name in paths)
    if active:
        assert "workspace set sandbox to workspace-write" in result.stderr, result.stderr
        assert "reviewer set approval to untrusted" in result.stderr, result.stderr
        assert "reviewer::git-status" in result.stderr, result.stderr
    run("--help")
    return dict(workspace="written", denied=paths, policy_mods=active)


def runs(fn, check):
    times = []
    for _ in range(7):
        start = time.monotonic_ns()
        proc = fn()
        times.append((time.monotonic_ns() - start) // 1000)
        assert check(proc), proc.stdout[-300:]
    return dict(samples_us=times, median_us=statistics.median(times))


def distribution(os_name, root, receipt, packages, run_case):
    image = Path("/images") / os_name
    system = (image / "etc/os-release")
    if system.is_symlink():
        link = system.readlink()
        system = image / link.relative_to("/") if link.is_absolute() else system.parent / link
    assert system.resolve().is_relative_to(image)
    release = dict(line.split("=", 1) for line in system.read_text().splitlines() if "=" in line)
    assert release["ID"].strip('"') == os_name
    os.environ.update(CM_TEST_IMAGE=str(image), CM_TEST_INSTALL=str(root))
    row = dict(os=os_name, release=release.get("VERSION_ID"), runtime=receipt["runtime"]["sha256"],
               mods={path.name: elf.digest(mods / path.name) for path in packages}, workers=[])
    with tempfile.TemporaryDirectory(prefix="cm-dist-") as tmp:
        cwd = Path(tmp)
        _, cm, _, run = setup(binary, fixtures, cwd, "http://127.0.0.1:1/v1")
        enable(cm, [])
        row["version"] = run("--version").stdout.strip()
        assert row["version"] == receipt["version"]
        (cwd / "host").mkdir(exist_ok=True)
        # 在命令沙箱外确实可写，清除探针后再进行保护测试。
        (root / "bin/nested").mkdir()
        for path in (root / "bin/denied", root / "bin/nested/denied", cm / "denied", cm / "mods/denied.cmod"):
            path.touch(exist_ok=False)
            path.unlink()
        activate_packages(cm, ["workspace", "reviewer"])
        for active in (False, True):
            run_case(f"{os_name}.sandbox.{active}", lambda: sandbox(cwd, cm, run, active))
        enable(cm, ["editor"])
        run_case(os_name + ".cli", lambda: runs(lambda: run("hello"),
                 lambda p: "CM extension active" in p.stdout and "command finished" in p.stderr))
    def translation():
        author_translation(work, binary, receipt["plan"]["target"], fixtures, prepared=packages,
                           observe=lambda: row["workers"].append(observe(root)))
        assert len(row["workers"]) == 2
        return row["workers"]
    run_case(os_name + ".translation", translation)
    assert inventory(root) == receipt["inventory"]
    return row


def verify():
    assert __debug__ and os.getuid() == 1801 and elf.arch == "x86_64"
    binding = json.loads((inputs / "accept.json").read_bytes())
    for name, digest in binding["files"].items():
        assert elf.digest(inputs / name) == digest, name
    report = json.loads((inputs / "release.json").read_bytes())
    assert report["binding"] == binding["origin"] and report["plan"]["target"] == "x86_64-unknown-linux-musl"
    runtime = inputs / "cm-linux-x64.tar.gz"
    with tarfile.open(inputs / "fixtures.tar.gz") as tar:
        tar.extractall(fixtures, filter="data")
    mods.mkdir()
    packages = []
    for old, name in (("translate.cmod", "translate-0.1.0-linux-x64.cmod"),
                      ("translate-0.1.1-linux-x64.cmod", "translate-0.1.1-linux-x64.cmod")):
        (inputs / old).rename(mods / name)
        (mods / name).chmod(0o600)
        packages.append(Path("/tmp/mods") / name)
    records = {}
    def run_case(name, test):
        start = time.monotonic_ns()
        try:
            records[name] = dict(status="pass", result=test())
        except Exception as exc:
            records[name] = dict(status="fail", error=type(exc).__name__)
            traceback.print_exc()
        records[name]["elapsed_us"] = (time.monotonic_ns() - start) // 1000
        save(results / "checks.json", records)
        print("CM_CHECK", name, records[name]["status"], records[name]["elapsed_us"], flush=True)

    for name in ("ubuntu", "debian", "arch", "alpine"):
        # 每个系统从同一 tar.gz 重新解包。串行运行，防止其他系统的工作进程干扰映射取证。
        with tempfile.TemporaryDirectory(prefix="release-") as tmp:
            root = Path(tmp)
            verify_unpack(runtime, root, report)
            run_case(name, lambda: distribution(name, root, report, packages, run_case))

    # 需要 git、bash 和长时交互的完整集成测试在控制系统复用同一份包。
    root = work / "full"
    verify_unpack(runtime, root, report)
    exe = root / "bin/cm"
    (work / "target").mkdir(exist_ok=True)
    for test in [check_management, check_git_status, check_resume, check_tools, check_translation, check_budget,
                 hot_reload, check_statusbar]:
        run_case(test.__name__, lambda: test(exe, fixtures))
    run_case("restart", lambda: restart(exe, fixtures, shared=True))
    assert inventory(root) == report["inventory"]
    failed = [k for k, v in records.items() if v["status"] != "pass"]
    assert not failed and len(records) == 29, (failed, len(records))


if __name__ == "__main__":
    verify()
