"""只读路径对照。每轮从同一份私有种子和空项目、空编译目录开始。"""
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

import author_warmup
from author_deps import fingerprint
from author_warmup import prepare
from storage_worker import bound


def sample(checkout, report, env, size, project_id, target_id):
    # 仅替换作业内的路径选择。生成、离线编译、sccache 进程及统计仍走原函数。
    slots = checkout.parent / "slots"
    slots.mkdir()
    project = slots / project_id
    target = slots / target_id / "seed"
    project.mkdir()
    if project_id != target_id:
        target.parent.mkdir()
    original = author_warmup.generate

    def generate(root, cli, child, sdk):
        result = original(root, cli, child, sdk)
        if result != project/"hello" or target.exists() or (project/"seed").exists():
            raise ValueError("unexpected project or target")
        child["CARGO_TARGET_DIR"] = str(target)
        return result

    location = SimpleNamespace(TemporaryDirectory=lambda **_: nullcontext(project))
    with patch.object(author_warmup, "tempfile", location), patch.object(author_warmup, "generate", generate):
        row = prepare(checkout, report, env, size)
    if not target.is_dir() or not (project/"hello/Cargo.lock").is_file():
        raise ValueError("missing isolated target or project")
    row.update(project=project_id, target=target_id,
               manifest=hashlib.sha256((project/"hello/Cargo.toml").read_bytes()).hexdigest())
    return row


def replay(platform, cli):
    plan = json.loads(os.environ.get("CM_PLAN") or "{}")
    if platform not in ("linux-x64", "macos-x64") or plan.get("purpose") != "pr":
        return {"status": "excluded"}
    if (plan["pipeline"] != "standard" or plan["role"] != "accept" or plan["platform"] != platform
            or plan["reuse"] != "auto" or plan["cache"]["write"] is not False or plan.get("storage")
            or plan["worker"]["branch"] != "ci-test"
            or plan["worker"]["repository"] != "DS-Dev-Org/CM-build-" + platform):
        raise ValueError("expected read-only standard acceptance")
    report = json.loads(Path("target/cache-report.json").read_bytes())
    if report["sha"] != plan["source"]["sha"] or any(report["compile_counts"].values()):
        raise ValueError("unexpected source or additional compilation")
    tool, = Path("target/ci-tools").glob("*/sccache")
    with tempfile.TemporaryDirectory(prefix="cm-author-control-") as tmp:
        checkout = Path(tmp).resolve()/"cm"
        sdk = checkout/"crates"
        sdk.mkdir(parents=True)
        manifest = Path("Cargo.toml").read_text()
        (checkout/"Cargo.toml").write_text('[workspace]\nmembers = ["crates/codex-modloader*"]\nresolver = "3"\n'
            + manifest[manifest.index("[workspace.package]"):manifest.index("[profile.")])
        for source in Path("crates").glob("codex-modloader*"):
            shutil.copytree(source, sdk/source.name)
        for source, dest in ((cli,checkout/"target/ci-workspace/debug/cargo-cm"),(tool,checkout/tool)):
            dest.parent.mkdir(parents=True)
            shutil.copy2(source,dest)
        cache = checkout/"target/ci-sccache"
        version = "1.95.0" + ("-x86_64-apple-darwin" if platform == "macos-x64" else "")
        env = dict(os.environ, CM_AUTHOR_SCCACHE=str(checkout/tool), RUSTUP_TOOLCHAIN=version)
        rustc = subprocess.check_output(["rustc","-vV"],env=env,text=True)
        expected = "x86_64-apple-darwin" if platform == "macos-x64" else "x86_64-unknown-linux-gnu"
        if "host: "+expected not in rustc.splitlines() or "release: 1.95.0" not in rustc.splitlines():
            raise ValueError("wrong test compiler")
        samples, original = [], None
        base = checkout.parent
        seed = base / "empty-cache"
        for label, project, target in (("empty","a","a"), ("same","a","a"), ("project","b","a"),
                                       ("target","a","b"), ("both","b","b"), ("same-end","a","a")):
            if original is None:
                cache.mkdir()
            else:
                shutil.copytree(seed, cache)
                if fingerprint(cache) != original:
                    raise ValueError("seed copy differs")
            row = sample(checkout, report, env, plan["cache"]["sccache"]["size"], project, target)
            row.update(sample=label, cache_bytes=sum(v[0] for v in fingerprint(cache).values()),
                       upper=bound("cm/target/ci-sccache",checkout))
            print("CM author paths",json.dumps(row),flush=True)
            samples.append(row)
            # 旧项目和 target 留在本次临时根目录下，下一轮必须从空目录重新生成。
            (base/"slots").rename(base/(label+"-slots"))
            cache.rename(base/(label+"-cache"))
            if original is None:
                original = fingerprint(seed)
        if fingerprint(seed) != original:
            raise ValueError("seed changed")
        for key in ("manifest", "cli", "lock", "units", "toolchain"):
            if len({row[key] for row in samples}) != 1:
                raise ValueError("input changed: " + key)
        if (samples[0]["hits"] or samples[0]["misses"] != 28
                or any(v["hits"] + v["misses"] != 28 or not v["upper"] >= v["cache_bytes"] > 0 for v in samples)
                or any(samples[i]["hits"] != 28 or samples[i]["misses"] for i in (1, 5))):
            raise ValueError("unstable cache control")
        return dict(status="measured", compiler=expected, samples=samples, seed_files=len(original),
                    helper=hashlib.sha256(Path(__file__).with_name("author_warmup.py").read_bytes()).hexdigest())
