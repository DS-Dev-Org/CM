"""标准推送交付当前提交。实验只保留内容清单与回执。两路均不启动恢复的程序。"""

from contextlib import contextmanager
import gzip
import hashlib
import json
import re
import subprocess
import tarfile
import tomllib
from datetime import datetime, timezone
from pathlib import Path

DOCUMENTS = ("LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE")


def linux_target(platform):
    return {"linux-x64": "x86_64", "linux-arm64": "aarch64"}[platform] + "-unknown-linux-musl"


def check_linux_program(path, platform):
    # 验收入口内联这份源码。禁止导入待验提交中的检查程序。
    machine = {"linux-x64": "Advanced Micro Devices X86-64", "linux-arm64": "AArch64"}[platform]
    raw = subprocess.check_output(["readelf", "-Whld", path], text=True)
    if not re.search(rf"Machine:\s+{machine}\s*$", raw, re.M) or re.search(
            r"\bINTERP\b|\((?:NEEDED|RPATH|RUNPATH)\)|ld-linux|libc\.so\.6", raw):
        raise ValueError("Linux 交付要求同架构静态程序")


def experiment(checkout, platform, host, recipe):
    """当前配方不嵌入 Git SHA。Host 内嵌信息的变化已体现在文件摘要中。"""
    documents = {}
    for name in DOCUMENTS:
        path = checkout / name
        if path.is_symlink() or not path.is_file():
            raise ValueError("实验包输入路径不符")
        documents[name] = hashlib.sha256(path.read_bytes()).hexdigest()
    version = tomllib.loads((checkout / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    return dict(purpose="verification-only", platform=platform, version=version, recipe=recipe,
                host=host, documents=documents, embedded={})


def index(plan):
    if plan["pipeline"] == "standard":
        return "packages", identity({k:v for k,v in plan.items() if k not in ("dispatch", "request")})
    if plan["pipeline"] == "mbx":
        return "experiments", identity([plan["worker"]["repository"], plan["scope"], plan["experiment"]])
    raise ValueError("未知的打包流水线")


def policy(plan):
    pipeline, platform = plan["pipeline"], plan["platform"]
    repo = f"DS-Dev-Org/CM-build-{platform}" + ("-mbx" if pipeline == "mbx" else "")
    return dict(source="DS-Dev-Org/CM", platform=platform, repository=repo, pipeline=pipeline,
                recipe=hashlib.sha256(Path(__file__).read_bytes()).hexdigest())


def identity(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def required(platform):
    names = {"rust", "cli", "extensions", "tools", "resume"}
    if platform.startswith(("linux-", "macos-")):
        names.update(("budget", "translation"))
    return names


def check(plan, fixed, contract):
    def ensure(ok):
        if not ok:
            raise ValueError("正式包的来源、范围或提交不符")

    ensure(
        plan["stages"] == ["package", "report"]
        and plan["role"] == "accept"
        and plan["purpose"] == "push"
        and plan["reuse"] == "auto"
        and plan["line"] == "main"
        and plan["pipeline"] == fixed.get("pipeline", "standard")
        and not plan["suites"]
        and plan["carry"] is None
        and plan["cache"]["write"] is False
    )
    ensure(plan["cache"].get("generation") == "g2")
    if plan["platform"].startswith("linux-"):
        ensure(plan["environment"]["target"] == linux_target(plan["platform"]))
    base = dict(plan)
    if plan["pipeline"] == "mbx":
        meta = base.pop("experiment")
        ensure(plan["worker"]["repository"].endswith("-mbx") and plan["sccache_version"] is None
               and isinstance(plan["mbx"], dict) and plan["mbx"]["generation"] == plan["cache"]["generation"]
               and re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", plan["mbx"]["version"])
               and set(meta) == {"purpose","platform","version","recipe","host","documents","embedded"}
               and meta["purpose"] == "verification-only" and meta["platform"] == plan["platform"]
               and meta["host"] == plan["origins"][0]["programs"]["host"]["sha256"]
               and meta["recipe"] == fixed["recipe"] and meta["version"] and meta["embedded"] == {}
               and set(meta["documents"]) == set(DOCUMENTS)
               and all(re.fullmatch("[a-f0-9]{64}", h) for h in [meta["recipe"], *meta["documents"].values()]))
    else:
        ensure(plan["pipeline"] == "standard" and plan["mbx"] is None
               and not plan["worker"]["repository"].endswith("-mbx"))
    proof = base.pop("evidence")
    ensure(identity({k:v for k,v in plan.items() if k != "request"}) == plan["request"])
    # 交付计划额外要求闭合的执行范围。恢复部分复用同一严格的第三版来源检查。
    contract(dict(base, stages=["setup", "compile", "test", "report"]))
    src = plan["source"]
    caller = plan["dispatch"]
    ensure(
        set(caller) == {"sha", "run_id", "attempt"}
        and re.fullmatch(r"[a-f0-9]{40}", caller["sha"])
        and all(type(caller[k]) is int and caller[k] > 0 for k in ("run_id", "attempt"))
    )
    ensure(
        src
        == dict(
            repository=fixed["source"],
            sha=caller["sha"],
            pr=None,
            base_ref=None,
            base_sha=None,
            head_sha=None,
        )
    )
    ensure(
        plan["platform"] == fixed["platform"]
        and plan["worker"]["branch"] == "main"
        and plan["worker"]["repository"] == fixed["repository"]
        and set(plan["units"]) == {"host"}
        and len(plan["origins"]) == 1
        and proof.keys() == required(plan["platform"])
    )
    for row in proof.values():
        ensure(
            set(row) == {"run", "attempt", "id", "digest", "key", "fingerprint", "expires"}
            and all(type(row[k]) is int and row[k] > 0 for k in ("id", "run", "attempt"))
            and re.fullmatch(r"sha256:[a-f0-9]{64}", row["digest"])
            and all(re.fullmatch(r"[a-f0-9]{64}", row[k]) for k in ("key", "fingerprint"))
        )
    return plan


def verify_reports(plan, query, actor, now):
    seen = {}
    for row in plan["evidence"].values():
        run, attempt, item = row["run"], row["attempt"], row["id"]
        if (run, attempt) not in seen:
            info = query(f"runs/{run}/attempts/{attempt}")
            if not (
                info["id"] == run
                and info["run_attempt"] == attempt
                and info["status"] == "completed"
                and info["conclusion"] == "success"
                and info["actor"]["id"] == actor
                and info["event"] == "workflow_dispatch"
                and info["head_branch"] in ("ci-test", "main")
                and info["path"] == plan["worker"]["path"]
                and info["repository"]["full_name"]
                == info["head_repository"]["full_name"]
                == plan["worker"]["repository"]
            ):
                raise ValueError("原始验收运行不符")
            seen[run, attempt] = info
        source = seen[run, attempt]
        ref = query(f"artifacts/{item}")
        if not (
            ref["id"] == item
            and ref["digest"] == row["digest"]
            and not ref["expired"]
            and ref["name"] == f"cm-test-report-{run}-{attempt}"
            and ref["workflow_run"]["id"] == run
            and ref["workflow_run"]["head_sha"] == source["head_sha"]
            and ref["workflow_run"]["head_branch"] == source["head_branch"]
            and now
            < min(
                datetime.fromisoformat(x.replace("Z", "+00:00")) for x in (row["expires"], ref["expires_at"])
            )
        ):
            raise ValueError("原始验收报告已失效")


@contextmanager
def archive(out, trial):
    if not trial:
        with tarfile.open(out, "x:gz") as tar:
            yield tar
        return
    with out.open("xb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as compressed, \
            tarfile.open(fileobj=compressed, mode="w") as tar:
        yield tar


def package(plan, checkout, verified, output, run, attempt):
    (origin,) = plan["origins"]
    host = verified / str(origin["id"]) / "host.bin"
    metadata = origin["programs"]["host"]
    if host.is_symlink() or not host.is_file() or host.stat().st_size != metadata["size"]:
        raise ValueError("缺少已核验的 Host")
    with host.open("rb") as handle:
        if hashlib.file_digest(handle, "sha256").hexdigest() != metadata["sha256"]:
            raise ValueError("Host 摘要不同")
    target = plan["platform"]
    if target.startswith("linux-"):
        check_linux_program(host, target)
    trial = plan["pipeline"] == "mbx"
    if trial and experiment(checkout, target, metadata["sha256"], plan["experiment"]["recipe"]) != plan["experiment"]:
        raise ValueError("实验包输入与计划不符")
    output.mkdir()
    out = output / f"cm-{target}.tar.gz"
    binary = "cm.exe" if target.startswith("windows-") else "cm"
    with archive(out, trial) as tar:
        for name, path in [(binary, host), *((v, checkout / v) for v in DOCUMENTS)]:
            if path.is_symlink() or not path.is_file():
                raise ValueError("打包输入路径不符")
            with path.open("rb") as stream:
                entry = tarfile.TarInfo("./" + name)
                entry.size = path.stat().st_size
                entry.mode = 0o755 if name == binary else 0o644
                tar.addfile(entry, stream)
    with out.open("rb") as stream:
        package_sha = hashlib.file_digest(stream, "sha256").hexdigest()
    report = dict(
        sha=plan["source"]["sha"],
        platform=target,
        trigger="push",
        line="main",
        pipeline="mbx" if trial else "sccache",
        request=plan["request"],
        worker=plan["worker"],
        dispatch=plan["dispatch"],
        run_id=run,
        attempt=attempt,
        package_sha256=package_sha,
        host_sha256=metadata["sha256"],
        evidence=plan["evidence"],
        tests="inherited",
        compile_counts={"host": 0},
        test_starts=0,
        cache_write=False,
        steps={
            "compile": {"status": "inherited"},
            "test": {"status": "inherited"},
            "smoke": {"status": "inherited"},
            "package": {"status": "passed"},
        },
    )
    if trial:
        out.unlink()
        report.update(experiment=plan["experiment"], mbx={"version":plan["mbx"]["version"]})
    return report
