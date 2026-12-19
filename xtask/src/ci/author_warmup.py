"""受信标准预热。只给已获预留的本地 sccache 补充生成项目的编译依赖。"""
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

from author_deps import build_dependencies, generate
from storage_inventory import check, exact, number


def validate(plan, ticket, report, env):
    caller = ticket["caller"]
    check(caller["sha"] == plan["sha"] and caller["attempt"] == 1
          and number(caller["run_id"], 1) == ticket["generation"]
          and env["GITHUB_WORKFLOW_REF"] == env["GITHUB_REPOSITORY"] + "/.github/workflows/build.yml@refs/heads/main"
          and plan["stages"] == ["setup", "compile"] and not plan.get("mbx")
          and not plan.get("inject_failure") and report["storage_policy"] == ticket["policy"]
          and report["trigger"] == "warmup" and report["line"] == "main"
          and report["cache_write"] is True and report["tests"] == "skipped", "作者预热来源不符")
    cache, platform = plan["cache"], plan["platform"]
    suffix = "-x86_64-apple-darwin" if platform == "macos-x64" else ""
    version = env["RUSTUP_TOOLCHAIN"].removesuffix(suffix)
    check(env["RUSTUP_TOOLCHAIN"] == version + suffix and re.fullmatch(r"\d+\.\d+\.\d+", version),
          "作者预热工具链与目标不符")
    prefix = f"cm-{cache['generation']}-sccache-{platform}-{version}-main-"
    matched = env.get("CM_SCCACHE_MATCHED")
    check(cache["sccache"] == dict(dir="cm/target/ci-sccache", size="1536M",
                                   key_prefix=prefix, restore_keys=prefix)
          and (not matched or re.fullmatch(re.escape(prefix) + r"[1-9]\d*-[1-9]\d*", matched)), "作者预热快照不符")


def counts(stats):
    for key in ("cache_read_errors", "cache_write_errors", "cache_timeouts"):
        check(number(stats[key]) == 0, "作者依赖缓存读写失败")
    check(not any(number(v) for v in stats["cache_errors"]["counts"].values()), "作者依赖缓存出错")
    hits, misses = (number(stats[k]["counts"].get("Rust", 0)) for k in ("cache_hits", "cache_misses"))
    check(0 < hits + misses <= number(stats["compile_requests"])
          and number(stats["cache_writes"]) >= misses, "作者依赖缓存统计不完整")
    return dict(hits=hits, misses=misses, writes=stats["cache_writes"], requests=stats["compile_requests"])


def prepare(checkout, report, env, size):
    start = time.monotonic()
    checkout = checkout.resolve()
    cli = checkout / "target/ci-workspace/debug/cargo-cm"
    tool = Path(env["CM_AUTHOR_SCCACHE"])
    cache = checkout / "target/ci-sccache"
    check(tool.is_file() and tool.name == "sccache" and tool.resolve() == tool
          and tool.parent.parent == checkout / "target/ci-tools"
          and cache.resolve() == cache and cli.resolve() == cli and cli.is_file(), "作者预热路径不符")
    proof = report["programs"]["aux-cargo-cm"]
    with cli.open("rb") as stream:
        check(cli.stat().st_size == proof["size"]
              and hashlib.file_digest(stream, "sha256").hexdigest() == proof["sha256"], "作者工具摘要不符")
    allowed = ("PATH", "HOME", "TMPDIR", "CARGO_HOME", "CARGO_BUILD_JOBS", "RUSTUP_HOME",
               "RUSTUP_TOOLCHAIN", "RUSTC", "RUSTDOC", "CARGO", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET")
    child = {k:env[k] for k in allowed if k in env}
    child.update(CARGO_INCREMENTAL="0", RUSTC_WRAPPER=str(tool), SCCACHE_DIR=str(cache),
                 SCCACHE_CACHE_SIZE=size, SCCACHE_IDLE_TIMEOUT="0")
    with tempfile.TemporaryDirectory(prefix="cm-author-warmup-") as tmp, ExitStack() as cleanup:
        root = Path(tmp)
        # 只固定预热的编译路径。独占创建成功后才登记清理，绝不沿用已有产物。
        target = checkout / "target/ci-author-warmup"
        target.mkdir(mode=0o700)
        cleanup.callback(shutil.rmtree, target)
        project = generate(root, cli, child, checkout / "crates/codex-modloader")
        child["CARGO_TARGET_DIR"] = str(target)

        def server(*args):
            output = subprocess.PIPE if args[0] == "--show-stats" else subprocess.DEVNULL
            return subprocess.run([tool, *args], cwd=root, env=child, check=True, stdout=output).stdout

        server("--start-server")
        try:
            generated, units = build_dependencies(project, child.get("CARGO", "cargo"), child)
            stats = json.loads(server("--show-stats", "--stats-format", "json"), object_pairs_hook=exact)
            result = counts(stats["stats"])
        finally:
            server("--stop-server")
        lock = hashlib.sha256((project / "Cargo.lock").read_bytes()).hexdigest()
    return dict(status="prepared", **result, lock=lock, cli=proof["sha256"], units=units,
                toolchain=child["RUSTUP_TOOLCHAIN"], generated_seconds=generated-start,
                build_and_cleanup_seconds=time.monotonic()-generated)
