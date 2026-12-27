"""隔离验证分支专用。用已核对的 Host 和临时脚本副本检查真实断言。"""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import extension_tiers as suites
import smoke
from review import require

# 每次仅改一处预期。偏移指向该条件对应的 raise。
EDITS = {
    "management": ("management", 'install.stderr.count("source is unverified") == 1',
                   'install.stderr.count("source is unverified") == 2', 0),
    "lifecycle": ("lifecycle", "assert len(responses) == 4", "assert len(responses) == 5", 0),
    "security": ("security_checks", "assert len(approvals) == 1", "assert len(approvals) == 2", 0),
    "statusbar": ("statusbar", 'slot["owner"] == "meter"', 'slot["owner"] == "other"', 0),
    "cli-extension": ("extensions", '"CM extension active" not in', '"bad extension" not in', 1),
    "search": ("extensions", '"filtered-hit" in', '"missing-hit" in', 3),
    "tui": ("extensions", 'if "logoutofCodex" in display()', 'if "logoutofCodex" not in display()', 1),
    "multi-mod": ("extensions", '"Hello!" not in str(outputs[0])', '"Goodbye!" not in str(outputs[0])', 1),
}


def hashes(tests, common):
    return {case: smoke.digest(suites.inputs(case, common, tests)) for case in suites.CASES}


def check(binary, fixtures, target):
    programs = json.loads((smoke.ROOT / "target/ci-programs.json").read_bytes())
    ctx = smoke.context(target, programs, fixtures)
    common = smoke.inputs("extensions", ctx)
    cases = suites.expand(["extensions"], True)
    require(smoke.file_hash(binary) == common["binaries"]["host"] and cases == list(EDITS), "Host 或清单不符")
    require(set(suites.expand(["extensions"], False)) == set(cases) - {"tui"}, "非 POSIX 入口")
    with tempfile.TemporaryDirectory() as tmp:
        tests = Path(tmp) / "integration/codex/tests"
        shutil.copytree(smoke.TESTS, tests)
        (Path(tmp) / "target").mkdir()
        base = hashes(tests, common)
        require(base == hashes(smoke.TESTS, common), "脚本副本漂移")

        def run(case, version, keys, site=None):
            before = time.monotonic()
            proc = subprocess.run([sys.executable, "-I", "-B", __file__, tests, case, binary, fixtures],
                                  env={k: v for k, v in os.environ.items() if k not in
                                       ("GH_TOKEN", "GITHUB_TOKEN", "CODEX_API_KEY", "OPENAI_API_KEY")},
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=480)
            elapsed = time.monotonic() - before
            err = proc.stderr.decode(errors="replace")
            starts = re.findall(rb"^CM_HOST_STARTS=(\d+)$", proc.stdout, re.M)
            sites = re.findall(r'File "[^"]*/([a-z_]+\.py)", line (\d+)', err)
            changed = sorted(k for k in keys if keys[k] != base[k])
            expected = site is not None
            ok = proc.returncode == 0 if not expected else (
                proc.returncode == 1 and site in sites and err.count("Traceback (most recent call last)") ==
                (2 if case == "security" else 1) and "AssertionError" in err and case in changed)
            if case == "security" and expected:
                ok = ok and "CM security checks failed: ['git status approval']" in err
            count = int(starts[0]) if len(starts) == 1 else 0
            row = dict(case=case, version=version, fingerprint=keys[case], changed=changed,
                       seconds=round(elapsed, 4), exit=proc.returncode, starts=1, host_starts=count,
                       expected=site, sites=sites[-12:], matched=ok and count > 0)
            print("CM_EXTENSION " + json.dumps(row, sort_keys=True), flush=True)
            require(row["matched"], f"扩展入口未命中预期 {case} {version}")

        for case in cases:
            run(case, "control", base)
            module, old, new, offset = EDITS[case]
            file = tests / (module + ".py")
            source = file.read_text(encoding="utf-8")
            require(source.count(old) == 1, f"断言位置不唯一 {case}")
            line = source[:source.index(old)].count("\n") + 1 + offset
            try:
                file.write_text(source.replace(old, new), encoding="utf-8")
                keys = hashes(tests, common)
                if case == "statusbar":
                    require([k for k in keys if keys[k] != base[k]] == [case], "状态栏输入范围")
                run(case, "assertion", keys, (file.name, str(line)))
            finally:
                file.write_text(source, encoding="utf-8")
        shared = tests / "extensions.py"
        source = shared.read_text(encoding="utf-8")
        shared.write_text(source.replace("home.mkdir(mode=0o700)", "home.mkdir(mode=0o700, exist_ok=False)"),
                          encoding="utf-8")
        keys = hashes(tests, common)
        require(all(keys[k] != base[k] for k in cases), "共用夹具未覆盖全部消费者")
        run("multi-mod", "fixture", keys)


if __name__ == "__main__":
    tests, case, binary, fixtures = sys.argv[1:]
    sys.path.insert(0, tests)
    launches = []

    def count(event, args):
        if event == "subprocess.Popen" and Path(os.fsdecode(args[0])).name == Path(binary).name:
            launches.append(1)

    sys.addaudithook(count)
    try:
        suites.run(case, Path(binary), Path(fixtures))
    finally:
        print("CM_HOST_STARTS=" + str(len(launches)), flush=True)
