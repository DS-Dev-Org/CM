"""只在同一次运行的 Linux 编译和原生验收作业之间传递已核对的程序。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import musl_audit as elf


def require(condition, label):
    if not condition:
        raise ValueError(label)


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def identity(env):
    plan = json.loads(env["CM_PLAN"])
    return dict(plan=plan, repository=env["GITHUB_REPOSITORY"], worker=env["GITHUB_SHA"],
                run=int(env["GITHUB_RUN_ID"]), attempt=int(env["GITHUB_RUN_ATTEMPT"]))


def regular(root, path):
    require(path.is_file() and not path.is_symlink()
            and path.resolve().is_relative_to(root.resolve()), f"无效文件 {path}")


def inventory(root, binding):
    manifest = root / "ci-programs.json"
    report = root / "cache-report.json"
    for path in (manifest, report):
        regular(root, path)
    data = json.loads(report.read_bytes())
    plan = binding["plan"]
    sha = plan["source"]["sha"] if plan["schema"] in (2, 3) else plan["sha"]
    require(data["sha"] == sha and data["platform"] == plan["platform"]
            and data["tests"] == "passed" and data["steps"]["test"]["status"] == "passed"
            and data["steps"]["compile"]["status"] == "passed"
            and data["manifest_sha256"] == digest(manifest), "编译和测试记录不匹配")
    programs = json.loads(manifest.read_bytes())
    require("host" in programs and programs.keys() == data["programs"].keys(), "程序清单不完整")
    target = f"{elf.arch}-unknown-linux-musl"
    require(__debug__ and plan["platform"] == {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[elf.arch]
            and programs["host"]["file"] == f"target/upstream/codex/codex-rs/target/{target}/release/cm"
            and data.get("bwrap", {}).get("target") == target
            and data.get("host_symbols", {}).get("target") == target, "发行目标不符")
    files = [manifest, report]
    for key, item in programs.items():
        rel = Path(item["file"])
        require(not rel.is_absolute() and ".." not in rel.parts and rel.parts[:1] == ("target",),
                "程序路径越界")
        path = root / rel.relative_to("target")
        regular(root, path)
        require(item["size"] == path.stat().st_size and
                digest(path) == item["sha256"] == data["programs"][key]["sha256"], key)
        files.append(path)
    binary = root / Path(programs["host"]["file"]).relative_to("target")
    helper = binary.with_name("bwrap")
    regular(root, helper)
    require(digest(helper) == data["bwrap"]["sha256"] == data["host_symbols"]["bwrap"]["sha256"]
            and helper.stat().st_size == data["bwrap"]["size"], "bwrap 与 Host 摘要不符")
    elf.static(binary)
    elf.static(helper)
    files.append(helper)
    fixtures = root / "host-fixtures"
    # 单独执行 CLI 且继承 Rust 时没有夹具，文件归档不会保留空目录。
    carry = plan.get("carry")
    if (not fixtures.exists() and not fixtures.is_symlink() and plan["schema"] == 3
            and plan.get("role") == "accept" and plan.get("suites") == ["cli"]
            and isinstance(carry, dict) and carry.get("fixture", False) is None
            and type(carry.get("report")) is int and carry["report"] > 0
            and data.get("test_source") == carry):
        return files, programs
    require(fixtures.is_dir() and not fixtures.is_symlink(), "缺少 Host 夹具")
    for path in sorted(fixtures.rglob("*")):
        if path.is_dir() and not path.is_symlink():
            continue
        regular(root, path)
        files.append(path)
    return files, programs


def prepare(work, binding):
    target = work / "target"
    files, _ = inventory(target, binding)
    out = target / "ci-native"
    out.mkdir()
    for path in files:
        dest = out / path.relative_to(target)
        dest.parent.mkdir(parents=True, exist_ok=True)
        os.link(path, dest)
    history = work.parent / "cm-verified" / "sources.json"
    if history.exists():
        regular(history.parent, history)
        shutil.copyfile(history, out / "sources.json")
    (out / "binding.json").write_text(json.dumps(binding, sort_keys=True), encoding="utf-8")


def restore(work, binding):
    target = work / "target"
    require(json.loads((target / "binding.json").read_bytes()) == binding, "运行、尝试或计划不匹配")
    _, programs = inventory(target, binding)
    for key in ("host", "bwrap"):
        if key in programs:
            (work / programs[key]["file"]).chmod(0o755)
    (work / programs["host"]["file"]).with_name("bwrap").chmod(0o755)
    history = target / "sources.json"
    if history.exists():
        regular(target, history)
        verified = work.parent / "cm-verified"
        verified.mkdir()
        history.rename(verified / "sources.json")


if __name__ == "__main__":
    {"prepare": prepare, "restore": restore}[sys.argv[1]](Path.cwd(), identity(os.environ))
