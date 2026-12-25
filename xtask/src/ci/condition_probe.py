"""核对缺失前置条件及同名管理副本模拟成功时的实际拒绝位置。"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile

SOURCE = "9e46cf910dfd8ef06db1bb02948877f1c44fbd3d"


def binaries():
    cmd = ["cargo", "test", "--locked", "--no-run", "-p", "cm-runtime", "--features",
           "fault-injection", "--lib", "--test", "state", "--test", "crash",
           "--message-format=json-render-diagnostics"]
    found = {}
    for line in subprocess.check_output(cmd).splitlines():
        row = json.loads(line)
        if row.get("executable") and row["profile"]["test"]:
            name = row["target"]["name"]
            if name in found:
                raise ValueError("ambiguous test target")
            found[name] = Path(row["executable"])
    if set(found) != {"cm_runtime", "state", "crash"}:
        raise ValueError("missing test target")
    return found


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def mock_success(state, env, report):
    mods = Path("target/cm-test-mods").resolve()
    subprocess.run(["cargo", "build", "--locked", "--lib", "--manifest-path",
                    "tests/mods/example-tool/Cargo.toml", "--target-dir", mods], check=True)
    library = mods / "debug" / ("example_tool.dll" if os.name == "nt" else "libexample_tool.so")
    name = "restart_and_rollback"

    def run(exe):
        return subprocess.run([exe, "--exact", name, "--nocapture"], stdin=subprocess.DEVNULL,
                              env={**env, "CM_TEST_MODS_TARGET_DIR": str(mods)}, timeout=60,
                              capture_output=True)

    passed = b"test result: ok. 1 passed; 0 failed; 0 ignored;"
    control = run(state)
    real = report["control"] = dict(
        exit=control.returncode, passed=control.stdout.count(passed),
        selected=b"test restart_and_rollback ... ok" in control.stdout,
        stderr_sha256=hashlib.sha256(control.stderr).hexdigest(),
        sites=re.findall(r"crates/cm-runtime/([a-z_/]+\.rs:\d+)",
                         control.stderr.decode(errors="replace").replace("\\", "/"))[:6],
    )
    if real["exit"] or real["passed"] != 1 or not real["selected"]:
        raise ValueError("missing real restart control")

    # 只让管理副本跳过真实工作。父进程、用例名和回执校验保持原样。
    src = Path("crates/cm-runtime/tests/state.rs")
    original = src.read_bytes()
    anchor = b"fn restart_and_rollback() {"
    if original.count(anchor) != 1:
        raise ValueError("ambiguous restart control")
    stub = b"""
    if std::env::var_os("CM_FIXTURE_HOME").is_some() {
        println!("cm-mock-skipped-restart");
        return;
    }"""
    try:
        src.write_bytes(original.replace(anchor, anchor + stub))
        changed = digest(src)
        mock = binaries()["state"]
        binary = digest(mock)
        result = run(mock)
    finally:
        src.write_bytes(original)
    err = result.stderr.replace(b"\\", b"/")
    checks = dict(selected=result.stdout.count(b"running 1 test") == 1
                  and b"test restart_and_rollback ... FAILED" in result.stdout,
                  child=err.count(b"cm-mock-skipped-restart") == 1 and err.count(passed) == 1,
                  parent=result.stdout.count(b"test result: FAILED. 0 passed; 1 failed;") == 1,
                  site=err.count(b"panicked at crates/cm-runtime/tests/fixture/receipt.rs:") == 1,
                  missing="restart_and_rollback 缺少有效的断言回执".encode() in err)
    return dict(test=name, control_exit=control.returncode, source=digest(src), library=digest(library),
                mutated_source=changed, mutated_binary=binary, exit=result.returncode, checks=checks,
                stderr_sha256=hashlib.sha256(result.stderr).hexdigest(),
                matched=result.returncode == 101 and all(checks.values()))


def main():
    job = {k: os.environ["GITHUB_" + k.upper()] for k in
           ("repository", "sha", "run_id", "run_attempt", "job")}
    if job["sha"] != os.environ["CONTROL_SHA"] or platform.machine().lower() not in ("amd64", "x86_64"):
        raise ValueError("unexpected workflow or machine")
    tests = binaries()
    report = dict(source=SOURCE, workflow=job, os=platform.system(), machine=platform.machine(),
                  binaries={name: digest(path) for name, path in tests.items()}, cases=[], complete=False)
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR",
                                     "HOME", "USERPROFILE") if k in os.environ}

    def reject(target, name, missing, site, reason, *, selected=False, **values):
        args = [tests[target], "--exact", name, "--nocapture"]
        if not selected:
            args.append("--ignored")
        proc = subprocess.run(args, env={**env, **values}, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=30)
        out = proc.stdout.decode(errors="replace").splitlines()
        err = proc.stderr.decode(errors="replace").replace("\\", "/")
        # managed::start launches a copy without --ignored when the profile is absent.
        nested = target == "crash"
        counts = dict(starts=out.count("running 1 test"),
                      failed=sum("test result: FAILED. 0 passed; 1 failed;" in line for line in out),
                      ignored=sum("test result: ok. 0 passed; 0 failed; 1 ignored;" in line for line in out),
                      panics=err.count("panicked at "))
        checks = dict(selected=any(line.startswith(f"test {name} ...") for line in out),
                      inner=not nested or any(f"test {name} ... ignored" in line for line in out),
                      site=f"panicked at crates/cm-runtime/{site}:" in err, reason=reason in err)
        ok = (proc.returncode == 101 and all(checks.values())
              and counts == dict(starts=1 + int(nested), failed=1, ignored=int(nested), panics=1))
        report["cases"].append(dict(target=target, name=name, missing=missing, exit=proc.returncode,
                                    expected_site=site, expected_reason=reason, matched=ok,
                                    counts=counts, checks=checks,
                                    stderr_sha256=hashlib.sha256(proc.stderr).hexdigest()))

    try:
        with tempfile.TemporaryDirectory() as tmp:
            receipt = Path(tmp) / "receipt.json"
            for test in ("restart_and_rollback", "stdio_lease_and_interruption", "terminal_lease"):
                reject("state", test, "home", "tests/state.rs:45", "left: false",
                       selected=True, CM_RUNTIME_TEST_RECEIPT=str(receipt))
                reject("state", test, "receipt", "tests/state.rs:45", "left: true",
                       selected=True, CM_FIXTURE_HOME=str(Path(tmp) / "profile"))
            if receipt.exists():
                raise ValueError("unexpected receipt")
        reject("state", "terminal_owner", "tty", "tests/state.rs:274", "assertion failed: tty")
        reject("cm_runtime", "state::tests::state_lease_child", "profile", "src/state/tests.rs:856", "child profile")
        reject("crash", "run_recovered", "home", "tests/crash.rs:99", "None")
        if os.name == "nt":
            child = "trust::windows::tests::controlled_child"
            reject("cm_runtime", child, "mode", "src/trust/windows.rs:225", "NotPresent")
            reject("cm_runtime", child, "quoted", "src/trust/windows.rs:227", "NotPresent",
                   CM_VERIFIER_TEST_MODE="ok")
        cases = report["cases"]
        if len(cases) != (11 if os.name == "nt" else 9) or not all(case["matched"] for case in cases):
            raise ValueError("unexpected prerequisite failure, see conditions.json")
        # 与 xtask 的 windows_temp 一样，把管理副本和嵌套临时 home 放在运行器临时根下。
        if os.name == "nt":
            with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as scratch:
                report["mock"] = mock_success(tests["state"], dict(env, TEMP=scratch, TMP=scratch), report)
        else:
            report["mock"] = mock_success(tests["state"], env, report)
        if not report["mock"]["matched"] or report["mock"]["mutated_binary"] == report["binaries"]["state"]:
            raise ValueError("mock did not reach the receipt check, see conditions.json")
        report["complete"] = True
    finally:
        Path("target/conditions.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
