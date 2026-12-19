"""只复用生成项目的依赖。两个用例各自生成源码、运行断言并打包。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import time

CASES = {"template_without_nextest":"cargo", "new_test_pack_update_and_rejections":"nextest"}


def selection(target, cases, env):
    if any(cases.get(("cargo-cm::author",case)) != "selected" for case in CASES):
        return "not-selected"
    plan = json.loads(env.get("CM_PLAN") or "{}")
    if (env.get("CM_TEST_COLD","").lower() == "true" or plan.get("reuse") in ("cold","clean")
            or plan.get("line","").startswith("release/")):
        return "cold"
    if env.get("CM_CI_AUTHOR_DEPS") == "off" or not env.get("CM_TEST_METER"):
        return "disabled"
    # Windows 本机的复制成本未能抵消节省的编译，保留显式对照入口。
    if target == "windows-x64" and env.get("CM_CI_AUTHOR_DEPS") == "pilot":
        return "prepare"
    if target not in ("linux-x64", "macos-x64"):
        return "not-piloted"
    return "prepare"


def fingerprint(directory, seal=False):
    entries = {}
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError("untrusted author target")
    for item in directory.rglob("*"):
        info = item.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info,"st_file_attributes",0) & getattr(stat,"FILE_ATTRIBUTE_REPARSE_POINT",0):
            raise ValueError("linked author dependency")
        if stat.S_ISDIR(info.st_mode):
            continue
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("non-file author dependency")
        name = item.relative_to(directory).as_posix()
        if seal:
            item.chmod(stat.S_IMODE(info.st_mode) & ~0o222)
        with item.open("rb") as stream:
            entries[name] = (info.st_size, hashlib.file_digest(stream,"sha256").hexdigest())
    if not entries:
        raise ValueError("no author dependencies")
    return entries


def copies(source, root):
    original = fingerprint(source, seal=True)
    for key in CASES.values():
        dest = root / key
        shutil.copytree(source, dest, symlinks=True, copy_function=shutil.copy2)
        for name in original:
            item = dest / name
            info = item.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ValueError("author dependency copy not private")
            item.chmod(stat.S_IMODE(info.st_mode) | stat.S_IWUSR)
        if fingerprint(dest) != original:
            raise ValueError("author dependency copy mismatch")
    return original


def generate(root, cli, env, sdk):
    env.update(CM_SDK_PATH=str(sdk), CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(root/"seed"))
    subprocess.run([cli,"cm","new","hello"], cwd=root, env=env, stdout=subprocess.DEVNULL, check=True)
    return root / "hello"


def build_dependencies(project, tool, env):
    subprocess.run([tool,"generate-lockfile","--offline"], cwd=project, env=env,
                   stdout=subprocess.DEVNULL, check=True)
    generated = time.monotonic()
    output = subprocess.run([tool,"build","--offline","--locked","--package","codex-modloader",
                             "--message-format=json-render-diagnostics"], cwd=project,
                            env=env, stdout=subprocess.PIPE, check=True)
    records = (json.loads(line) for line in output.stdout.splitlines())
    items = [row for row in records if row["reason"] == "compiler-artifact"]
    sdk = (Path(env["CM_SDK_PATH"]) / "Cargo.toml").resolve()
    if not any(row["target"]["name"] == "codex_modloader" and Path(row["manifest_path"]).resolve() == sdk
               for row in items) or any(
            Path(row["manifest_path"]).resolve() == (project/"Cargo.toml").resolve() for row in items):
        raise ValueError("expected dependencies without generated project")
    return generated, len(items)


def prepare(root, cli, trace):
    start = time.monotonic()
    root.mkdir()
    target = root / "seed"
    env = {k:v for k,v in os.environ.items() if not k.startswith("NEXTEST")}
    project = generate(root, cli, env, Path("crates/codex-modloader").resolve())
    if env.get("RUSTC_WRAPPER"):
        env["CM_PREVIOUS_WRAPPER"] = env["RUSTC_WRAPPER"]
    tool = env["CM_TEST_METER"]
    env.update(CM_GENERATED_PROJECT_TRACE=str(trace / f"author-prepare-{os.getpid()}.csv"),
               CM_GENERATED_CARGO=env.get("CARGO") or "cargo", RUSTC_WRAPPER=tool)
    generated, units = build_dependencies(project, tool, env)
    built = time.monotonic()
    original = copies(target,root)
    size = sum(entry[0] for entry in original.values())
    identity = hashlib.sha256(json.dumps(original,sort_keys=True).encode()).hexdigest()
    return dict(status="prepared", generated_seconds=generated-start, compile_seconds=built-generated,
                copy_verify_seconds=time.monotonic()-built, units=units, files=len(original),
                bytes=size, copied_bytes=2*size, dependencies=identity)


def verify(root, record):
    """退出时复核原始依赖，两个目录都必须真的编译了生成项目。"""
    start = time.monotonic()
    original = fingerprint(root/"seed")
    if hashlib.sha256(json.dumps(original,sort_keys=True).encode()).hexdigest() != record["dependencies"]:
        raise ValueError("author dependency source changed")
    for key in CASES.values():
        if not any((root/key/"debug/deps").glob("hello-*.d")):
            raise ValueError("missing generated author compilation")
    record["verify_seconds"] = time.monotonic()-start
