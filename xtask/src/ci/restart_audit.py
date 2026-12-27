"""用同一份真实父测核对示例 DLL、重启和同名空跑的不同结果。"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from condition_probe import SOURCE, binaries, digest

TEST = "restart_and_rollback"
SOURCE_FILE = Path("crates/cm-runtime/tests/state.rs")
MOD = Path("tests/mods/example-tool").resolve()
TARGET = Path("target/cm-test-mods").resolve()
LIB = TARGET / "debug" / ("example_tool.dll" if os.name == "nt" else "libexample_tool.so")
PASSED = "test result: ok. 1 passed; 0 failed; 0 ignored;"


def build(cwd):
    subprocess.run(["cargo", "build", "--locked", "--lib", "--manifest-path", MOD / "Cargo.toml",
                    "--target-dir", TARGET], cwd=cwd, check=True)


def observe(exe, env):
    proc = subprocess.run([exe, "--exact", TEST, "--nocapture"], env=env, stdin=subprocess.DEVNULL,
                          capture_output=True, timeout=60)
    out = proc.stdout.decode(errors="replace")
    err = re.sub(r"\\+", "/", proc.stderr.decode(errors="replace"))
    return dict(binary=digest(exe), library=digest(LIB), exit=proc.returncode,
                selected=out.count("running 1 test") == 1,
                passed=out.count(PASSED) == 1 and f"test {TEST} ... ok" in out,
                failed="test result: FAILED. 0 passed; 1 failed;" in out and f"test {TEST} ... FAILED" in out,
                stub=err.count("cm-mock-skipped-restart") == 1 and err.count(PASSED) == 1,
                rejected=re.findall(r"(?:restart_and_rollback|read_after_restart) (子进程异常退出|缺少有效的断言回执|用例或断言结果不符)", err),
                status=re.findall(r"ExitStatus\((?:ExitStatus\()?(\d+)", err),
                sites=re.findall(r"crates/cm-runtime/([a-z_/]+\.rs:\d+)", err)[:8],
                dependency=re.findall(r"PE dependency is not a unique permitted system DLL: ([a-zA-Z0-9._-]+)", err),
                codes=re.findall(r'code: [^a-zA-Z0-9]*([a-z0-9_]+)', err)[:6],
                stderr_sha256=hashlib.sha256(proc.stderr).hexdigest())


def check(report, env):
    state = binaries()["state"]
    if os.name == "nt":
        build(Path.cwd())
        report["root"] = observe(state, env)
    # 和 cm_test_support::build_test_mod 一样从包目录启动，读取 tests/mods/.cargo/config.toml。
    build(MOD)
    real = report["control"] = observe(state, env)
    if real["exit"] or not real["selected"] or not real["passed"]:
        raise ValueError("真实重启未通过")
    original = SOURCE_FILE.read_bytes()
    anchor = b"fn restart_and_rollback() {"
    if original.count(anchor) != 1:
        raise ValueError("重启入口不唯一")
    stub = b"""
    if std::env::var_os("CM_FIXTURE_HOME").is_some() {
        println!("cm-mock-skipped-restart");
        return;
    }"""
    try:
        SOURCE_FILE.write_bytes(original.replace(anchor, anchor + stub))
        report["mutated_source"] = digest(SOURCE_FILE)
        mock = report["mock"] = observe(binaries()["state"], env)
    finally:
        SOURCE_FILE.write_bytes(original)
    if not (mock["binary"] != real["binary"] and mock["library"] == real["library"]
            and mock["selected"] and mock["stub"] and mock["failed"] and mock["exit"] == 101
            and mock["sites"] == ["tests/fixture/receipt.rs:51"] and mock["rejected"] == ["缺少有效的断言回执"]):
        raise ValueError("同名空跑未命中回执断言")
    if os.name == "nt":
        root = report["root"]
        if not (root["binary"] == real["binary"] and root["library"] != real["library"]
                and root["selected"] and root["failed"] and root["exit"] == 101
                and root["rejected"][:1] == ["子进程异常退出"] and "tests/fixture/receipt.rs:51" in root["sites"]):
            raise ValueError("未复现原 DLL 的子进程异常")
    report["complete"] = True


if __name__ == "__main__":
    job = {k: os.environ["GITHUB_" + k.upper()] for k in ("repository", "sha", "run_id", "run_attempt", "job")}
    if job["sha"] != os.environ["CONTROL_SHA"] or platform.machine().lower() not in ("amd64", "x86_64"):
        raise ValueError("unexpected workflow or machine")
    data = dict(source=SOURCE, workflow=job, os=platform.system(), machine=platform.machine(),
                state=digest(SOURCE_FILE), complete=False)
    values = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR",
                                        "HOME", "USERPROFILE") if k in os.environ}
    values["CM_TEST_MODS_TARGET_DIR"] = str(TARGET)
    try:
        with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as scratch:
            if os.name == "nt":
                values.update(TEMP=scratch, TMP=scratch)
            check(data, values)
    finally:
        Path("target/restart.json").write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
