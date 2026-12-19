"""托管对照只改变两条作者用例的依赖准备，阶段时长包括复制与末尾校验。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path.cwd()
OUT = ROOT / "target/ci-study"
TARGET = ROOT / "target"
CASES = {"cargo": "template_without_nextest", "nextest": "new_test_pack_update_and_rejections"}


def measure(platform, triple):
    assert os.environ["GITHUB_EVENT_NAME"] == "pull_request" and os.environ["GITHUB_ACTIONS"] == "true"
    assert platform in ("linux-x64", "macos-x64")
    version = subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
    assert "host: " + triple in version
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET), CARGO_INCREMENTAL="0",
               CARGO_PROFILE_DEV_DEBUG="line-tables-only", CARGO_PROFILE_TEST_DEBUG="line-tables-only")
    subprocess.run(["cargo", "build", "--locked", "-p", "xtask"], env=env, check=True)
    meter = TARGET / "debug/xtask"
    tool = TARGET / "ci-tools/nextest/cargo-nextest"
    subprocess.run([meter, "ci", "nextest", platform], env=env, check=True)
    args = ["--locked", "-p", "cargo-cm", "--test", "author"]
    subprocess.run(["cargo", "test", "--no-run", *args], env=env, check=True)
    env.update(CM_TEST_NEXTEST=str(tool), CM_TEST_METER=str(meter),
               CM_AUTHOR_COMPILE_SLOTS=env["CARGO_BUILD_JOBS"])
    OUT.mkdir(parents=True, exist_ok=True)
    samples = []
    result = dict(sha=env["GITHUB_SHA"], platform=platform, triple=triple, host=env["RUNNER_ARCH"],
                  run=env["GITHUB_RUN_ID"], attempt=env["GITHUB_RUN_ATTEMPT"], rust=version[0],
                  jobs=int(env["CARGO_BUILD_JOBS"]), samples=samples, complete=False)
    if platform == "macos-x64":
        slices = [subprocess.check_output(["lipo", "-archs", p], text=True).strip()
                  for p in (tool, meter, TARGET / "debug/cargo-cm")]
        assert slices == ["x86_64"] * 3, slices
        result["slices"] = slices

    def save():
        (OUT / "authors.json").write_text(json.dumps(result, indent=2, sort_keys=True), encoding="utf-8")

    save()
    for toggle in ("off", "pilot"):
        destination = TARGET / "author-comparison" / toggle
        env["CM_CI_AUTHOR_DEPS"] = toggle
        start = time.monotonic()
        subprocess.run([sys.executable, "-I", "-B", "xtask/src/ci/nextest.py", tool,
                        "sdk", platform, destination, *args], env=env, check=True)
        elapsed = time.monotonic() - start
        row = json.loads((destination / "result.json").read_bytes())
        trace, prep = row["trace"], row["author_dependencies"]
        cases = [v for v in row["cases_ms"] if v[0] == "cargo-cm::author" and v[1] in CASES.values()]
        assert len(cases) == 2 and row["starts"] == 1 and row["retries"] == row["exit"] == 0
        assert row["evidence"]["passed"] and not row["failures"] and not row["counts"]["unrun"]
        commands = {name: trace["commands"][name] for name in CASES}
        for name, items in commands.items():
            assert [r["success"] for r in items if r["action"] == "test"] == [True, False]
            assert all(any(r["action"] == action and r["success"] for r in items) for action in ("new", "pack"))
        measured = dict(mode=toggle, elapsed=elapsed, enumerated=row["list_seconds"],
                        execution=row["wall_seconds"], preparation=prep, attempts=row["starts"],
                        counts=row["counts"], selected=row["selection"], fingerprint=row["fingerprint"],
                        helper=row["pack_helper"], uuid=row["uuid"], junit=row["sha256"],
                        overlap=trace["command_overlap"], cases=cases, jobs=trace["jobs"],
                        commands=commands, costs=trace["author"])
        samples.append(measured)
        save()
        assert prep["status"] == ("disabled" if toggle == "off" else "prepared")
        assert measured["overlap"] > 0 and 0 < measured["jobs"]["peak"] <= result["jobs"]
        assert all(measured[k] == samples[0][k] for k in ("selected", "counts", "helper", "fingerprint"))
        print(platform, toggle, elapsed, prep, trace["jobs"], flush=True)
    assert prep["copied_bytes"] == 2 * prep["bytes"] > 0 and "verify_seconds" in prep
    assert samples[0]["uuid"] != samples[1]["uuid"]
    result["complete"] = True
    save()


if __name__ == "__main__":
    measure(*sys.argv[1:])
