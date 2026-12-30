"""原生 Linux 故障注入。仅用静态测试程序模拟主程序和沙箱，绝不生成可发布包。"""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from musl_delivery import elf

target = Path("target")
host, dynamic = target / "musl-host", target / "musl"
out = target / "delivery-check"
platform = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[elf.arch]


def fixture():
    host.mkdir()
    shutil.copyfile(dynamic / "parent", host / "cm")
    subprocess.run(["objcopy", "--strip-debug", host / "cm", host / "bwrap"], check=True)
    shutil.copytree(dynamic / "licenses", host / "licenses")
    for name in ("openssl", "libcap", "codex", "bwrap", "COPYING"):
        (host / "licenses" / name).write_text("fixture")
    row = dict(source=os.environ["CM_SOURCE"], machine=elf.arch, target=f"{elf.arch}-unknown-linux-musl",
               cm=elf.static(host / "cm"), bwrap=elf.static(host / "bwrap"), version="fixture",
               licenses={p.name: elf.digest(p) for p in (host / "licenses").iterdir()})
    row["embedded_bwrap"] = row["bwrap"]["sha256"]
    (host / "verified.json").write_text(json.dumps(row))


@contextmanager
def removed(path):
    saved = path.with_suffix(".saved")
    path.rename(saved)
    try:
        yield
    finally:
        saved.replace(path)


def exercise(lane):
    steps = subprocess.check_output(["cargo", "xtask", "ci", "workers", "render-musl", platform, lane], text=True)
    (out / f"{lane}.yml").write_text(steps)
    pin, verify = [s.removeprefix("        run: ") for s in steps.splitlines() if s.startswith("        run: ")]
    assert "@PLATFORM@" not in steps and "--musl" in pin and lane in verify
    plan_path = Path(os.environ["RUNNER_TEMP"]) / f"musl-{lane}.json"
    rejected = {}

    def build_plan():
        subprocess.run(["bash", "-eu", "-c", pin], check=True)
        return json.loads(plan_path.read_bytes())

    def reject(case, reason):
        run = subprocess.run(["bash", "-eu", "-c", verify], capture_output=True, text=True)
        assert run.returncode and not run.stdout and reason in run.stderr, (case, run.stderr)
        rejected[case] = reason

    original = build_plan()
    record = json.loads(subprocess.check_output(["bash", "-eu", "-c", verify]))
    assert record["plan"] == original and original["pipeline"] == lane
    assert original["host"]["fingerprint"] != original["dynamic"]["fingerprint"]
    loader = f"ld-musl-{elf.arch}.so.1"
    assert {x["path"] for x in record["files"] if x["mode"] == "100755"} == {
        "bin/cm", "bin/cm-mod-host", "bin/" + loader, "bin/libgcc_s.so.1", "codex-resources/bwrap"}
    assert not any("example_tool" in x["path"] for x in record["files"])
    assert "libc.so.6" in elf.read("/bin/true")
    with removed(host / "cm"):
        shutil.copyfile("/bin/true", host / "cm")
        reject("gnu", "changed file: bin/cm")
        with removed(host / "verified.json"):
            data = json.loads((host / "verified.saved").read_bytes())
            data["cm"].update(sha256=elf.digest(host / "cm"), size=(host / "cm").stat().st_size)
            (host / "verified.json").write_text(json.dumps(data))
            reject("repacked-gnu", "changed report: host")
            new = build_plan()
            assert new["host"] != original["host"] and new["dynamic"] == original["dynamic"]
            reject("gnu-elf", "dynamic dependency in static ELF: cm")
    assert build_plan() == original
    with removed(dynamic / "bin/cm-mod-host"):
        shutil.copyfile(dynamic / "bin/cm-mod-host.saved", dynamic / "bin/cm-mod-host")
        with (dynamic / "bin/cm-mod-host").open("ab") as f:
            f.write(b"other build")
        reject("worker-bytes", "changed file: bin/cm-mod-host")
    with removed(dynamic / "verified.json"):
        data = json.loads((dynamic / "verified.saved").read_bytes())
        data["source"] = subprocess.check_output(["git", "rev-parse", "HEAD^"], text=True).strip()
        (dynamic / "verified.json").write_text(json.dumps(data))
        reject("worker-report", "changed report: dynamic")
        new = build_plan()
        assert new["host"] == original["host"] and new["dynamic"] != original["dynamic"]
        reject("worker-revision", "wrong build: dynamic")
    assert build_plan() == original
    with removed(dynamic / "bin" / loader):
        reject("missing-loader", "missing or linked:")
        (dynamic / "bin" / loader).symlink_to((dynamic / "bin" / loader).with_suffix(".saved").name)
        reject("linked-loader", "missing or linked:")
    with removed(dynamic / "bin" / elf.gcc):
        reject("missing-libgcc", "missing or linked:")
    with removed(dynamic / "licenses/COPYING.RUNTIME"):
        reject("missing-license", "missing or linked:")
    wrong = dict(original, target=original["target"].replace("musl", "gnu"))
    plan_path.write_text(json.dumps(wrong))
    reject("old-plan", "wrong delivery plan")
    plan_path.write_text(json.dumps(original))
    assert json.loads(subprocess.check_output(["bash", "-eu", "-c", verify])) == record
    (out / f"{lane}.json").write_text(json.dumps(dict(candidate=record, rejected=rejected), indent=2))
    print(platform, lane, "rejected", sorted(rejected))
    return original, verify


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("checks must be enabled")
    out.mkdir()
    fixture()
    standard, cmd = exercise("standard")
    mbx, _ = exercise("mbx")
    for name in ("host", "dynamic"):
        assert standard[name]["report"] == mbx[name]["report"]
        assert standard[name]["fingerprint"] != mbx[name]["fingerprint"]
    result = subprocess.run(["bash", "-eu", "-c", cmd.replace("musl-standard.json", "musl-mbx.json")],
                            capture_output=True, text=True)
    assert result.returncode and not result.stdout and "wrong delivery plan" in result.stderr
    print("cross-lane handoff rejected")
