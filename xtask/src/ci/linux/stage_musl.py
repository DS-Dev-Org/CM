"""在编译作业封存未剥离程序和独立的来源记录。验收端不能从下载件反推预期指纹。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from musl_delivery import checked, elf, fingerprint, report, require


def stage(role):
    lane = os.environ["CM_MUSL_LANE"]
    target = f"{elf.arch}-unknown-linux-musl"
    platform = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[elf.arch]
    repo = "DS-Dev-Org/CM-build-" + platform + {"standard": "", "mbx": "-mbx"}[lane]
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    require(__debug__ and sha == os.environ["CM_SOURCE"] and repo == os.environ["GITHUB_REPOSITORY"]
            and os.environ["TARGET"] == target, "unexpected build")
    folder = {"host": "musl-host", "dynamic": "musl"}[role]
    root = Path("target") / folder
    builder = (root / "builder").read_text().strip()
    require(builder.startswith("cargo ") if lane == "standard" else "2.5.1" in builder, "wrong builder")
    plan = dict(schema="cm.linux.musl.v1", purpose="verification-only", source=sha,
                pipeline=lane, target=target, platform=platform, worker=repo)
    digest = elf.digest(checked(root / "verified.json"))
    plan[role] = dict(report=digest, fingerprint=fingerprint(plan, role, digest))
    record = report(plan, role, root)
    if role == "host":
        files = ["cm", "bwrap"]
        for name in files:
            require(elf.static(checked(root / name)) == record[name], name)
    else:
        names = elf.libraries(root / "bin")
        for name, info in names.items():
            require(info["sha256"] == record[name]["sha256"], name)
        files = ["bin/" + name for name in names]
    files += ["licenses/" + name for name in record["licenses"]]
    files.append("verified.json")
    archive = Path("target") / (role + ".tar.gz")
    with tarfile.open(archive, "x:gz", compresslevel=1, dereference=True) as tar:
        for name in sorted(files):
            tar.add(checked(root / name), arcname=folder + "/" + name, recursive=False)
    receipt = dict(role=role, plan=plan, run=int(os.environ["GITHUB_RUN_ID"]),
                   attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]), workflow=os.environ["GITHUB_SHA"],
                   job=os.environ["GITHUB_JOB"], builder=builder, bytes=archive.stat().st_size,
                   sha256=elf.digest(archive), members=sorted(files))
    (root / "origin.json").write_text(json.dumps(receipt, indent=2))
    print(json.dumps(receipt))


if __name__ == "__main__":
    stage(sys.argv[1])
