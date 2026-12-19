"""独立草稿的一次性对照。只在私有临时目录运行依赖准备，不经过保存入口。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from author_deps import fingerprint
from author_warmup import prepare
from storage_worker import bound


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
        cache.mkdir()
        version = "1.95.0" + ("-x86_64-apple-darwin" if platform == "macos-x64" else "")
        env = dict(os.environ, CM_AUTHOR_SCCACHE=str(checkout/tool), RUSTUP_TOOLCHAIN=version)
        rustc = subprocess.check_output(["rustc","-vV"],env=env,text=True)
        expected = "x86_64-apple-darwin" if platform == "macos-x64" else "x86_64-unknown-linux-gnu"
        if "host: "+expected not in rustc.splitlines() or "release: 1.95.0" not in rustc.splitlines():
            raise ValueError("wrong test compiler")
        samples = []
        for label in ("empty", "same-job"):
            row = prepare(checkout, report, env, plan["cache"]["sccache"]["size"])
            row.update(sample=label, cache_bytes=sum(v[0] for v in fingerprint(cache).values()),
                       upper=bound("cm/target/ci-sccache",checkout))
            print("CM isolated author",json.dumps(row),flush=True)
            samples.append(row)
        first, second = samples
        if (not first["misses"] or first["hits"] or second["hits"] != first["misses"] or second["misses"]
                or first["lock"] != second["lock"] or first["units"] != second["units"]
                or first["cli"] != second["cli"] or not all(v["upper"] >= v["cache_bytes"] > 0 for v in samples)):
            raise ValueError("isolated author requests differ")
        return dict(status="measured", compiler=expected, samples=samples,
                    helper=hashlib.sha256(Path(__file__).with_name("author_warmup.py").read_bytes()).hexdigest())
