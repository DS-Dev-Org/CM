"""在原生运行器加载已核对的双程序包。按项保存结果，失败时不降低验收条件。"""
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time
import traceback

ci = Path(__file__).resolve().parent
repo = ci.parents[2]
sys.path[:0] = [str(ci), str(repo / "integration/codex/tests")]
from desktop_release import incoming, out, save, suffix
from lifecycle import hot_reload, restart
from macos.translation import author_translation
from management import check_management
from model_io import check_budget, check_resume, check_tools, check_translation, messages, session
from runtime_files import inventory, verify_unpack
from security_checks import check_security, configure, enable, project
from statusbar import check_statusbar
from symbols import record


def cli(binary, fixtures):
    with project() as root:
        _, cm, _, run = configure(binary, fixtures, root, "http://127.0.0.1:1/v1")
        enable(cm, ["editor"])
        samples = []
        for _ in range(7):
            start = time.monotonic_ns()
            result = run("hello")
            samples.append((time.monotonic_ns() - start) // 1000)
            assert "CM extension active" in result.stdout and "command finished" in result.stderr
        if os.name == "nt":
            state = subprocess.check_output(["tasklist.exe", "/FI", "IMAGENAME eq cm-mod-host.exe", "/FO", "CSV"])
            assert b"cm-mod-host.exe" not in state.lower()
        return dict(samples_us=samples, median_us=statistics.median(samples))


def windows_translation(binary, fixtures, packages):
    with session(binary, fixtures, []) as (root, home, _, requests, run, _):
        (home / "cm").rename(root / "unused-fixtures")
        generations = []
        for idx, (prompt, expected) in enumerate((("你好世界", "Hello world"), ("早上好", "Morning version two"))):
            if idx:
                run("mod", "remove", "translate", "--json")
            run("mod", "install", str(packages[idx]), "--json")
            listing = json.loads(run("mod", "list", "--json").stdout)
            mod = listing["mods"]["translate"]
            assert mod["enabled"] and mod["version"] == f"0.1.{idx}"
            generations.append(listing["generation"])
            run("exec", "--skip-git-repo-check", prompt)
            assert len(requests) == idx + 1
            assert expected in messages(requests[idx]["input"], "user")
            assert prompt not in str(requests)
        assert generations[0] != generations[1]
        return dict(versions=["0.1.0", "0.1.1"], requests=len(requests))


def verify():
    assert __debug__
    report = json.loads((out / "release.json").read_bytes())
    origin = json.loads(os.environ["CM_ORIGIN"])
    assert origin == report["binding"]
    platform, target = origin["platform"], origin["target"]
    cases = incoming / "cases"
    for name, digest in origin["cases"].items():
        assert record(cases / name)["sha256"] == digest, name
    packages = [(cases / f"translate-0.1.{i}-{platform}.cmod").resolve() for i in range(2)]
    for path in packages:
        path.chmod(0o600)
    root = (out / "tested").resolve()
    verify_unpack(out / report["runtime"]["name"], root, report)
    binary = root / "bin" / ("cm" + suffix)
    fixtures = (out / "fixtures").resolve()
    with tarfile.open(cases / "fixtures.tar.gz") as tar:
        assert all(m.isfile() or m.isdir() for m in tar)
        tar.extractall(fixtures, filter="data")
    if os.name == "nt":
        private = (out / "private").resolve()
        private.mkdir()
        os.environ.update(TEMP=str(private), TMP=str(private), TMPDIR=str(private))
        tempfile.tempdir = str(private)
    limit = 300 if platform == "macos-x64" else 120
    checks = {}
    def run(name, fn):
        start = time.monotonic_ns()
        try:
            checks[name] = dict(status="pass", result=fn())
        except Exception as error:
            checks[name] = dict(status="fail", error=type(error).__name__)
            traceback.print_exc()
        checks[name]["elapsed_us"] = (time.monotonic_ns() - start) // 1000
        save(out / "checks.json", checks)
        print("CM_CHECK", name, checks[name]["status"], checks[name]["elapsed_us"], flush=True)

    def version():
        result = subprocess.check_output([binary, "--version"], timeout=limit, text=True).strip()
        assert result == report["version"]
        return result
    run("version", version)
    run("cli", lambda: cli(binary, fixtures))
    for test in [check_management, check_resume, check_tools, hot_reload]:
        run(test.__name__, lambda: test(binary, fixtures))
    run("restart", lambda: restart(binary, fixtures, shared=True))
    run("security", lambda: check_security(binary, fixtures, package=root, copy_timeout=limit))
    if os.name == "nt":
        run("author", lambda: windows_translation(binary, fixtures, packages))
    else:
        run("author", lambda: author_translation(repo, binary, target, fixtures, prepared=packages))
        for test in [check_translation, check_budget, check_statusbar]:
            run(test.__name__, lambda: test(binary, fixtures))
    assert inventory(root) == report["inventory"]
    failed = [k for k, v in checks.items() if v["status"] != "pass"]
    assert not failed and len(checks) == (9 if os.name == "nt" else 12), failed


if __name__ == "__main__":
    verify()
