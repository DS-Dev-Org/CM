"""执行一个 nextest 范围，按 (binary-id, name) 对照实际终态。"""
import collections
import datetime
import hashlib
import html
import json
import math
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
import author_deps
from environment import execution_inputs
from measurements import traces
from timeline import intervals


def digest(value):
    raw = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
    return hashlib.sha256(raw).hexdigest()


def checksum(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def execution(tool, scope, target, config, args, data, selection):
    # 不把本次候选、工作目录或运行号混入可比较的执行输入。
    suites = data["rust-suites"]
    binaries = {name: checksum(suite["binary-path"]) for name, suite in suites.items()}
    if os.getenv("CM_AUTHOR_BIN"):
        binaries["aux-cargo-cm"] = checksum(os.environ["CM_AUTHOR_BIN"])
    if scope == "mod-host":
        binaries["aux-cm-mod-host"] = mod_host_digest(data, selection)
    ignored = []
    for name, case, status in selection:
        if status != "selected":
            item = suites[name]["testcases"][case]
            ignored.append([name, case, item.get("ignore-reason") or item["filter-match"].get("reason", status)])
    env = {key: os.getenv(key) for key in ("ImageOS", "ImageVersion", "RUNNER_OS", "RUNNER_ARCH",
                                           "AUDITWHEEL_POLICY", "LANG", "LC_ALL", "RUST_BACKTRACE",
                                           "NEXTEST_TEST_THREADS", "RUST_MIN_STACK")}
    env.update(machine=platform.machine(), os=platform.system(), release=platform.release(),
               libc=platform.libc_ver(), python=sys.version)
    mods = {}
    if scope == "worker":
        directory = Path(os.environ["CM_TEST_MODS_TARGET_DIR"]) / "debug"
        if directory.exists():
            mods = {file.name: checksum(file) for file in directory.iterdir()
                    if file.is_file() and file.suffix.lower() in (".dll", ".so", ".dylib")}
    return dict(domain="cm/execution/rust/1", scope=scope, platform=target, profile="ci",
                nextest=checksum(tool), runner=checksum(__file__), config=config,
                environment=env, arguments=args, retries=0, fail_fast=False,
                binaries=binaries, mods=mods, selection=digest(selection), exclusions=ignored)


def evidence(result):
    # 这是待核对的原始记录，可信控制端还需对照计划和 GitHub 工件。
    return dict(domain="cm/evidence/rust/1", execution=result.get("fingerprint"),
                repository=os.getenv("GITHUB_REPOSITORY"), run=os.getenv("GITHUB_RUN_ID"),
                attempt=os.getenv("GITHUB_RUN_ATTEMPT"), workflow=os.getenv("GITHUB_WORKFLOW_SHA"),
                junit=result.get("sha256"), uuid=result.get("uuid"), exit=result["exit"],
                passed=passed(result))


def inventory(data):
    result = {}
    for target, suite in data["rust-suites"].items():
        if suite["binary-id"] != target or suite["status"] != "listed":
            raise ValueError("unlisted binary")
        for name, case in suite["testcases"].items():
            if case["ignored"]:
                state = "ignored"
            elif case["filter-match"]["status"] != "matches":
                state = "filtered"
            else:
                state = "selected"
            result[target, name] = state
    if "selected" not in result.values():  # 空库允许，整个必需范围为空则拒绝
        raise ValueError("empty selection")
    return result


def group(target, name, windows):
    # 与 .config/nextest.toml 的 windows-home 范围保持一致。
    shared = ("state::", "trust::windows::", "store::mod_install::", "store::profile::",
              "plan::lock::", "loader::dl::windows::")
    native_temp = name.startswith(shared) or name == "loader::tests::seals_pin_bytes_and_disallow_writes"
    if windows and (target in ("cm-runtime::state", "cm-runtime::upgrade") or
                    target == "cm-runtime" and native_temp):
        return "windows-home"
    if target in ("cargo-cm::author", "cm-runtime::runtime", "cm-runtime::reload",
                  "cm-runtime::crash", "cm-runtime::store"):
        return "heavy"
    return "ordinary"


def peak(events):
    running = maximum = 0
    for _, delta in sorted(events):
        running += delta
        maximum = max(maximum, running)
    return maximum


def parse(raw, expected, windows):
    tree = ET.fromstring(raw)
    if tree.tag != "testsuites" or not tree.get("uuid"):
        raise ValueError("missing run identity")
    cases, executed, failures, spans = {}, [], [], []
    events = collections.defaultdict(list)
    counts = dict.fromkeys(("passed", "failed", "timeout", "abort", "ignored", "filtered", "unrun"), 0)
    for suite in tree.findall("testsuite"):
        for node in suite.findall("testcase"):
            target, name = node.attrib["classname"], node.attrib["name"]
            key = target, name
            if key in cases or key not in expected or target != suite.attrib["name"]:
                raise ValueError("duplicate or unexpected case")
            status = expected[key]
            duration = float(node.attrib["time"])
            if not math.isfinite(duration) or duration < 0:
                raise ValueError("invalid test duration")
            if node.find("skipped") is not None:
                if status == "selected":
                    status = "unrun"
            else:
                if status != "selected":
                    raise ValueError("executed excluded case")
                status = "passed"
                for problem in [*node.findall("failure"), *node.findall("error")]:
                    kind = problem.attrib.get("type", "")
                    status = {"test timeout": "timeout", "test abort": "abort"}.get(kind, "failed")
                    failures.append([target, name, status])
                if node.find("rerunFailure") is not None or node.find("flakyFailure") is not None:
                    raise ValueError("unexpected retry")
                executed.append([target, name, duration])
                if node.get("timestamp"):
                    begin = round(datetime.datetime.fromisoformat(node.attrib["timestamp"]).timestamp()*1000)
                    spans.append([target, name, begin, round(duration*1000)])
                # 时间戳和持续时间分别精确到毫秒。只统计可证实重叠的完整毫秒。
                if duration >= 0.002:
                    start = datetime.datetime.fromisoformat(node.attrib["timestamp"]).timestamp()
                    start = round(start * 1000)
                    events[group(target, name, windows)] += [(start, 1), (start + round(duration * 1000) - 1, -1)]
            cases[key] = status
            counts[status] += 1
    if (len(cases) != int(tree.attrib["tests"]) or len(failures) !=
            int(tree.attrib["failures"]) + int(tree.attrib["errors"]) or
            len(cases) - len(executed) != int(tree.attrib["skipped"])):
        raise ValueError("inconsistent JUnit counts")
    counts["unrun"] += len(expected.keys() - cases.keys())
    return dict(uuid=tree.attrib["uuid"], seconds=float(tree.attrib["time"]), counts=counts,
                cases_ms=spans, missing_timestamps=len(executed)-len(spans),
                overlap_ms=intervals((start, start+length) for _,_,start,length in spans)["overlap"],
                failures=failures, slowest=sorted(executed, key=lambda c: (-c[2], c[0], c[1]))[:10],
                peaks={name: peak(timeline) for name, timeline in events.items()},
                sha256=hashlib.sha256(raw).hexdigest())


def passed(result):
    return (result.get("exit") == 0 and not result.get("error") and
            not result["failures"] and not result["counts"]["unrun"] and result["counts"]["passed"] > 0)


def emit(result, stream):
    def label(text):
        return html.escape(str(text).replace("\n", " ").replace("\r", " ")[:300]).replace("|", "&#124;").replace("@", "&#64;")
    print("### Rust ·", label(result["platform"]), "·", label(result["scope"]), file=stream)
    print("**通过**" if passed(result) else "**失败或证据不完整**", file=stream)
    if "error" in result:
        print("未完成", label(result["error"]), file=stream)
    if "counts" not in result:
        return
    c = result["counts"]
    print(f"\n通过 {c['passed']}，失败 {len(result['failures'])}，跳过 {c['ignored'] + c['filtered']}"
          f"（忽略 {c['ignored']}，过滤 {c['filtered']}），未执行 {c['unrun']}。"
          f"执行墙钟 {result['seconds']:.3f} s，退出码 {result['exit']}。", file=stream)
    for target, name, reason in result["failures"]:
        print(f"\n- {reason} <code>{label(target)} · {label(name)}</code>", file=stream)
    print("\n最慢的已执行用例\n", file=stream)
    for target, name, seconds in result["slowest"]:
        print(f"- {seconds:.3f} s <code>{label(target)} · {label(name)}</code>", file=stream)


def binary_manifest(data):
    # 锁定版本的 list 在每个 suite 中同时给出 binaries-only 所需的全部字段。
    fields = ("binary-id", "binary-name", "package-id", "kind", "binary-path", "build-platform")
    return {"rust-build-meta":data["rust-build-meta"],
            "rust-binaries":{k:{field:v[field] for field in fields}
                             for k,v in data["rust-suites"].items()}}


def quick_inputs(directory, args, result):
    metadata = directory / "cargo.json"
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if "--features" in args:
        cmd.extend(["--features", args[args.index("--features") + 1]])
    with metadata.open("wb") as output:
        status = subprocess.run(cmd, stdout=output, check=False)
    result["metadata_exit"] = status.returncode
    if status.returncode:
        raise ValueError("cargo metadata failed")
    return ["--cargo-metadata", str(metadata)]


def listed_tool(data, suite, name):
    target = data["rust-suites"].get(suite)
    if not target:
        return None
    meta = data["rust-build-meta"]
    helpers = meta["non-test-binaries"].get(target["package-id"], [])
    binary = "debug/" + name + (".exe" if os.name == "nt" else "")
    for row in helpers:
        if (row["name"] == name and row["kind"] == "bin-exe" and row["build-platform"] == "target"
                and Path(row["path"]) == Path(binary)):
            return (Path(meta["target-directory"]) / binary).resolve()
    return None


def mod_host_digest(data, selection):
    suite = "cm-runtime::mod_host"
    cases = {case for name, case, status in selection if name == suite and status == "selected"}
    if (set(data["rust-suites"]) != {suite}
            or not {"worker_requires_package", "native_plans_have_separate_workers"} <= cases):
        raise ValueError("missing mod host cases")
    package = data["rust-suites"][suite]["package-id"]
    helpers = data["rust-build-meta"]["non-test-binaries"]
    path = listed_tool(data, suite, "cm-mod-host")
    expected = Path(os.environ["CARGO_TARGET_DIR"]).resolve() / "debug"
    if (set(helpers) != {package} or len(helpers[package]) != 1
            or path != expected / ("cm-mod-host.exe" if os.name == "nt" else "cm-mod-host")
            or not path.is_file()):
        raise ValueError("invalid mod host helper")
    return checksum(path)


def author_tool(data):
    return listed_tool(data, "cargo-cm::author", "cargo-cm")


def listed_author(data):
    path = author_tool(data)
    return checksum(path) if path else None


def run(tool, scope, platform, dest, args):
    with tempfile.TemporaryDirectory(prefix="cm-nextest-") as tmp:
        return execute(tool, scope, platform, dest, args, Path(tmp))


def execute(tool, scope, platform, dest, args, tmp):
    dest.mkdir(parents=True, exist_ok=True)
    junit = Path("target/nextest/ci/junit.xml")
    output = dest / "junit.xml"
    result = dict(scope=scope, platform=platform, exit=None, starts=0)
    config = Path(".config/nextest.toml")
    base = [tool, "nextest"]
    common = ["--profile", "ci", "--config-file", str(config.resolve())]
    quick = scope in ("workspace", "abi", "sdk", "runtime", "examples", "mod-host") and "--locked" in args
    try:
        junit.unlink(missing_ok=True)
        output.unlink(missing_ok=True)
        result["config_sha256"] = hashlib.sha256(config.read_bytes()).hexdigest()
        result["list_started_ms"] = time.time_ns() // 1_000_000
        start = time.monotonic()
        if quick:
            common.extend(quick_inputs(tmp, args, result))
        listed = subprocess.run([*base, "list", "--message-format", "json", *common, *args],
                                stdout=subprocess.PIPE, check=False)
        result["list_exit"] = listed.returncode
        result["list_seconds"] = time.monotonic() - start
        if listed.returncode:
            raise ValueError("nextest list failed")
        data = json.loads(listed.stdout)
        expected = inventory(data)
        result["selection"] = [[*key, status] for key, status in sorted(expected.items())]
        result["targets"] = sorted(data["rust-suites"])
        result["inputs"] = execution(tool, scope, platform, result["config_sha256"], args, data, result["selection"])
        result["fingerprint"] = digest(result["inputs"])
        result["effective"] = digest(execution_inputs(result["inputs"], "rust"))
        if quick:
            manifest = tmp / "binaries.json"
            manifest.write_text(json.dumps(binary_manifest(data)), encoding="utf-8")
            result["pack_helper"] = listed_author(data)
            result["listed_binaries"] = len(data["rust-suites"])
            common.extend(["--binaries-metadata", str(manifest)])
        else:
            common.extend(args)
        with tempfile.TemporaryDirectory(prefix="cm-timing-") as trace:
            env = dict(os.environ, CM_TEST_TRACES=trace)
            env.pop("CM_AUTHOR_PROJECTS",None)
            env.pop("CM_TEST_MOD_HOST_SHA256", None)
            if scope == "mod-host":
                env["CM_TEST_MOD_HOST_SHA256"] = result["inputs"]["binaries"]["aux-cm-mod-host"]
            mode = author_deps.selection(platform, expected, env)
            result["author_dependencies"] = dict(status=mode)
            if mode == "prepare":
                tool_path = Path(env["CM_AUTHOR_BIN"]) if env.get("CM_AUTHOR_BIN") else author_tool(data)
                if tool_path is None or not tool_path.is_absolute() or not tool_path.is_file():
                    raise ValueError("author tool missing")
                prepared = tmp / "authors"
                result["author_dependencies"] = author_deps.prepare(prepared, tool_path, Path(trace))
                env["CM_AUTHOR_PROJECTS"] = str(prepared)
            result["run_started_ms"] = time.time_ns() // 1_000_000
            start = time.monotonic()
            with subprocess.Popen([*base, "run", "--retries", "0", "--no-fail-fast", *common],
                                  env=env) as proc:
                result["starts"] = 1
                (dest / "result.json").write_text(json.dumps(result), encoding="utf-8")
                result["exit"] = proc.wait()
            result["wall_seconds"] = time.monotonic() - start
            result["trace"] = traces(trace)
            if mode == "prepare" and result["exit"] == 0:
                author_deps.verify(prepared, result["author_dependencies"])
        result["retries"] = 0
        raw = junit.read_bytes()
        output.write_bytes(raw)
        result.update(parse(raw, expected, platform.startswith("windows-")))
        if scope == "mod-host" and mod_host_digest(data, result["selection"]) != env["CM_TEST_MOD_HOST_SHA256"]:
            raise ValueError("mod host helper changed during execution")
    except (OSError, ValueError, KeyError, TypeError, ET.ParseError, subprocess.CalledProcessError) as exc:
        result["error"] = f"{type(exc).__name__} during list/run/JUnit validation"
        print(exc, file=sys.stderr)
    result["evidence"] = evidence(result)
    result["evidence_sha256"] = digest(result["evidence"])
    (dest / "result.json").write_text(json.dumps(result), encoding="utf-8")
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            emit(result, stream)
    return 0 if passed(result) else result.get("exit") or 1


if __name__ == "__main__":
    sys.exit(run(sys.argv[1], sys.argv[2], sys.argv[3], Path(sys.argv[4]), sys.argv[5:]))
