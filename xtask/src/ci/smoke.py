"""按固定套件运行本次检出的 Host 检查。可复用的只有同一 PR 的执行证据。"""
from contextlib import contextmanager
import argparse
import ast
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import sys
import time
import traceback

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from environment import execution_inputs
ROOT = HERE.parents[2]
TESTS = ROOT / "integration/codex/tests"
PTY = {"translation", "budget"}
MODEL = ("resume", "tools", "translation", "budget")
FULL = ("cli", "extensions", "model-io")
AUTHOR_TARGET = "x86_64-unknown-linux-musl"
AUTHOR_IMAGE = "rust:1.95.0-slim-bookworm@sha256:d7482085ff5b415f84dba5647ae71606650bdef00db7aeb69f4b3d170c3e4082"
AUTHOR_SOURCES = ("Cargo.toml", "Cargo.lock", "crates", "templates", "tests/support", "xtask")


def expand(names, posix, target=None):
    registered = set((HERE / "suites.txt").read_text(encoding="utf-8").splitlines())
    cases = []
    for name in names:
        if name not in registered or name == "artifact-probe":
            raise ValueError(f"未登记的 smoke 套件 {name}")
        if name == "model-io":
            cases.extend(case for case in MODEL if posix or case not in PTY)
        elif name in PTY and not posix:
            raise ValueError(f"{name} 需要 POSIX PTY")
        else:
            cases.append(name)
    if not cases:
        raise ValueError("未选择套件")
    cases = list(dict.fromkeys(cases))
    # 局部复核按名称排序，可能把 budget 放到 CLI 前面。Rosetta 沿用完整验收的顺序。
    if target == "x86_64-apple-darwin" and "cli" in cases and PTY.intersection(cases):
        cases.remove("cli")
        cases.insert(0, "cli")
    return cases


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def file_hash(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def reads(tree):
    result = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and node.args and ast.unparse(node.func) in (
                "os.getenv", "getenv", "os.environ.get", "environ.get"):
            arg = node.args[0]
        elif isinstance(node, ast.Subscript) and ast.unparse(node.value) in ("os.environ", "environ"):
            arg = node.slice
        else:
            continue
        if not isinstance(arg, ast.Constant):
            result.add("unknown")
        elif arg.value in ("ImageOS", "ImageVersion", "ImageRelease", "CM_CONTAINER_DIGEST"):
            result.add(arg.value)
    return result


def code_hash(path, omit, consumed=None):
    # 未分类的函数、导入及模块初始化总是计入。仅排除没有被本套件引用的其他用例。
    tree = ast.parse(path.read_bytes())
    other = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)
             and n.name in omit and not n.decorator_list and all(isinstance(v, ast.Constant) for v in n.args.defaults)}
    keep = [n for n in tree.body if n not in other.values()]
    while other:
        refs = {n.id for top in keep for n in ast.walk(top) if isinstance(n, ast.Name)}
        needed = refs.intersection(other)
        if not needed:
            break
        keep.extend(other.pop(k) for k in sorted(needed))
    tree.body = [n for n in tree.body if n not in other.values()]
    if consumed is not None:
        consumed.update(reads(tree))
    return digest(ast.dump(tree))


def scripts(case, tests, posix, consumed=None):
    if case == "cli":
        if consumed is not None:
            consumed.update(reads(ast.parse((tests / "host_smoke.py").read_bytes())))
        return {"cli": file_hash(tests / "host_smoke.py")}
    omit = set()
    if case != "extensions":
        omit.update(("verify_extensions", "advertised", "check_turn", "check_cli",
                     "check_combination", "check_search", "check_banners"))
    if case not in PTY and case != "extensions":
        omit.add("check_tui")
    scripts = {"extensions": code_hash(tests / "extensions.py", omit, consumed)}
    if case in MODEL:
        omit = {"verify_model_io", *("check_" + key for key in MODEL if key != case)}
        if case not in PTY:
            omit.add("submit")
        if case != "translation":
            omit.add("translation")
            if posix or case != "resume":
                omit.update(("transcript_frame", "check_transcript_redraw"))
        scripts["model-io"] = code_hash(tests / "model_io.py", omit, consumed)
    return scripts


def context(target, programs, fixtures):
    env = {k: os.getenv(k) for k in ("ImageOS", "ImageVersion", "RUNNER_ARCH", "RUNNER_OS",
                                     "LANG", "LC_ALL", "TERM", "AUDITWHEEL_POLICY")}
    env.update(python=sys.version, system=platform.system(), arch=platform.machine(),
               release=platform.release(), libc=platform.libc_ver())
    binaries = {key: ref["sha256"] for key, ref in programs.items()
                if key == "host" or key.startswith("mod-")}
    data = {p.relative_to(fixtures).as_posix(): file_hash(p)
            for p in sorted(fixtures.rglob("*")) if p.is_file()}
    if "host" not in binaries:
        raise ValueError("Host 摘要缺失")
    shared = {p.relative_to(TESTS).as_posix(): file_hash(p) for p in TESTS.rglob("*.py")
              if p.name not in {"host_smoke.py", "model_io.py", "extensions.py"}}
    return dict(environment=env, target=target, shared=shared, runner=file_hash(Path(__file__)),
                binaries=binaries, data=data, upstream=file_hash(ROOT / "upstream.toml"),
                workspace=file_hash(ROOT / "Cargo.toml"))


def inputs(case, ctx, tests=TESTS, posix=os.name == "posix"):
    record = {**ctx, "domain": "cm/execution/host/1", "case": case, "code": scripts(case, tests, posix)}
    if case == "cli":
        record["binaries"] = {"host": ctx["binaries"]["host"]}
        record["data"] = {}
        if ctx["target"] == AUTHOR_TARGET:
            record["code"]["author"] = author_inputs()
    elif not ctx["data"] or not any(key.startswith("mod-") for key in ctx["binaries"]):
        raise ValueError("测试 mod 或夹具缺失，请重新执行 test")
    if case == "translation" and ctx["target"].endswith("-apple-darwin"):
        record["code"]["author"] = author_inputs()
        record["code"]["example"] = {path: file_hash(ROOT / path) for path in
                                     ("examples/mods/translate/mod.toml", "examples/mods/translate/src/lib.rs")}
        record["code"]["cargo-cm"] = file_hash(Path(os.environ["CM_AUTHOR_BIN"]))
    if case == "extensions" and ctx["environment"].get("system") == "Linux":
        helper = shutil.which("bwrap")
        if not helper:
            raise ValueError("Linux 扩展套件需要系统 bwrap")
        path = Path(helper).resolve(strict=True)
        record["environment"] = dict(ctx["environment"], bwrap=str(path), bwrap_sha256=file_hash(path))
    return record


def previous(case, fingerprint, history, now):
    # 固定入口按新到旧核对报告。失败、缺项、摘要变化都是断点，不能越过它们找旧通过。
    for report in history:
        entry = report["suites"].get(case)
        if (not entry or entry.get("status") != "passed" or entry.get("fingerprint") != fingerprint
                or not report["created"] <= now < report["expires"]):
            return None
        if entry.get("action") == "executed":
            return report["origin"]
        if entry.get("action") != "reused":
            return None
    return None


def execute(cases, current, history, force, invoke, checkpoint=lambda data: None):
    results = {}
    for name in cases:
        start = time.monotonic()
        row = results[name] = {"status": "failed", "action": "executed", "starts": 0}
        try:
            record = current(name)
            key = digest(record)
            row.update(fingerprint=key, inputs=record, effective=digest(execution_inputs(record, name)))
            origin = None if name in force else previous(name, key, history, time.time())
            if origin:
                row.update(action="reused", source=origin)
            else:
                row.update(starts=1, status="running")
                checkpoint(results)
                invoke(name)
            row["status"] = "passed"
        except Exception as error:
            traceback.print_exc()
            row["status"] = "failed"
            row["error"] = f"{type(error).__name__}: {error}"
        row["seconds"] = time.monotonic() - start
        checkpoint(results)
        print(f"suite {name} {row['action']} {row['status']} {row.get('source', '')}", flush=True)
    return results


@contextmanager
def executable(binary, expected, windows):
    # Cargo 的 Windows 发布路径可能仍与 deps 共享文件。按打包方式从独立副本启动，
    # 保持 Cargo 的输出和已经恢复的单链接程序原样。
    links = binary.stat().st_nlink
    if not windows or links == 1:
        yield binary
        return
    with tempfile.TemporaryDirectory(prefix="cm-host-", dir=binary.parent) as tmp:
        copy = Path(tmp) / binary.name
        shutil.copyfile(binary, copy)
        if copy.stat().st_nlink != 1 or file_hash(copy) != expected:
            raise ValueError("Windows 执行副本与程序清单不一致")
        print(f"Host links={links}, running verified copy sha256={expected}", flush=True)
        yield copy


def author_inputs():
    files = {}
    for name in AUTHOR_SOURCES:
        source = ROOT / name
        for p in source.rglob("*") if source.is_dir() else [source]:
            if p.is_file() and "target" not in p.relative_to(ROOT).parts:
                files[p.relative_to(ROOT).as_posix()] = file_hash(p)
    return digest(files)


def author(cm):
    mounts = ["--volume", f"{cm}:/host/cm:ro"]
    for name in AUTHOR_SOURCES:
        mounts.extend(("--volume", f"{ROOT / name}:/src/{name}:ro"))
    subprocess.run(["docker", "run", "--rm", "--user", f"{os.getuid()}:{os.getgid()}",
                    "--cap-drop=ALL", "--security-opt=no-new-privileges", *mounts, AUTHOR_IMAGE,
                    "sh", "/src/xtask/src/ci/author.sh"], check=True, timeout=900)


def run_case(case, cm, target, fixtures):
    if case == "cli":
        subprocess.run([sys.executable, "-X", "utf8", "-I", str(TESTS / "host_smoke.py"),
                        "--target", target, str(cm)], check=True)
        if target == AUTHOR_TARGET:
            author(cm)
        return
    if case == "extensions":
        from extensions import verify_extensions
        verify_extensions(cm, fixtures)
        # 仅挂接独立验证分支的手动任务，保留完整旧套件。
        plan = json.loads(os.getenv("CM_PLAN", "{}"))
        if (plan.get("purpose") == "manual" and plan.get("platform") == "linux-x64"
                and plan.get("suites") == ["extensions"] and plan["cache"]["write"] is False):
            from test_extension_tiers import check
            check(cm, fixtures, target)
        return
    import model_io
    if case == "translation" or (case == "resume" and os.name != "posix"):
        model_io.check_transcript_redraw()
    # 局部验收时任一 PTY 套件都可能首次启动 Rosetta Host。只延长首屏等待。
    startup = {"startup_timeout": 120} if case in PTY and target == "x86_64-apple-darwin" else {}
    getattr(model_io, "check_" + case)(cm, fixtures, **startup)
    if case == "translation" and target.endswith("-apple-darwin"):
        from macos.translation import author_translation
        author_translation(ROOT, cm, target, fixtures)


def main():
    # Windows 重定向到 Actions 日志时继承的是本机代码页。用例和回溯都可能包含中文。
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    if not __debug__:
        raise RuntimeError("Host 套件需要启用 Python 断言")
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True)
    parser.add_argument("--fixtures", required=True, type=Path)
    parser.add_argument("--suites")
    parser.add_argument("cm", type=Path)
    args = parser.parse_args()
    sys.path.insert(0, str(TESTS))
    plan = json.loads(os.getenv("CM_PLAN", "{}"))
    names = plan.get("suites", FULL)
    output = ROOT / "target/ci-suites.json"
    if args.suites:
        if plan:
            raise ValueError("不能覆盖派发套件")
        names = args.suites.split(",")
    cases = expand(names, os.name == "posix", args.target)
    history = []
    force = set(cases)
    if plan.get("purpose") == "pr" and plan.get("reuse") == "auto":
        catalog = ROOT.parent / "cm-verified/sources.json"
        history = json.loads(catalog.read_text(encoding="utf-8")).get("history", [])
        # 路由器选组，单独点名的用例强制执行。完整路由允许复用 CLI 和扩展。
        force = set(names).intersection(MODEL)
        if len(names) == 1 and "model-io" not in names:
            force.update(names)
    programs = json.loads((ROOT / "target/ci-programs.json").read_text(encoding="utf-8"))
    ctx = context(args.target, programs, args.fixtures)
    def save(data):
        temp = output.with_suffix(".tmp")
        temp.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        temp.replace(output)

    with executable(args.cm.resolve(), ctx["binaries"]["host"], os.name == "nt") as cm:
        results = execute(cases, lambda case: inputs(case, ctx), history, force,
                          lambda case: run_case(case, cm, args.target, args.fixtures), save)
    return int(any(v["status"] != "passed" for v in results.values()))


if __name__ == "__main__":
    sys.exit(main())
