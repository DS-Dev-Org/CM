"""在单独作业中移除一个前置条件。只接受固定测试程序在指定断言上的失败。"""
import hashlib
import json
import os
from pathlib import Path
import platform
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


def main():
    job = {k: os.environ["GITHUB_" + k.upper()] for k in
           ("repository", "sha", "run_id", "run_attempt", "job")}
    if job["sha"] != os.environ["CONTROL_SHA"] or platform.machine().lower() not in ("amd64", "x86_64"):
        raise ValueError("unexpected workflow or machine")
    tests = binaries()
    report = dict(source=SOURCE, workflow=job, os=platform.system(), machine=platform.machine(),
                  binaries={}, cases=[], complete=False)
    for name, path in tests.items():
        with path.open("rb") as stream:
            report["binaries"][name] = hashlib.file_digest(stream, "sha256").hexdigest()

    def reject(target, name, missing, site, reason, *, selected=False, **values):
        env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR",
                                         "HOME", "USERPROFILE") if k in os.environ}
        args = [tests[target], "--exact", name, "--nocapture"]
        if not selected:
            args.append("--ignored")
        proc = subprocess.run(args, env={**env, **values}, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=30)
        out = proc.stdout.decode(errors="replace").splitlines()
        err = proc.stderr.decode(errors="replace").replace("\\", "/")
        # The crash helper can start a nested libtest before printing its own result.
        ok = (proc.returncode == 101 and out.count("running 1 test") == 1
              and any(line.startswith(f"test {name} ...") for line in out)
              and sum("test result: FAILED. 0 passed; 1 failed;" in line for line in out) == 1
              and err.count("panicked at ") == 1
              and f"panicked at crates/cm-runtime/{site}:" in err and reason in err)
        report["cases"].append(dict(target=target, name=name, missing=missing, exit=proc.returncode,
                                    expected_site=site, expected_reason=reason, matched=ok,
                                    stderr_sha256=hashlib.sha256(proc.stderr).hexdigest()))
        if not ok:
            raise ValueError(f"unexpected failure for {name} without {missing}")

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
        report["complete"] = True
    finally:
        Path("target/conditions.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
