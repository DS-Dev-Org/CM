"""在同一托管作业内对照 cm-runtime 的四个扩展测试目标，保留原 checkout。"""
from pathlib import Path
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import nextest
from hosted_study import ROOT, VERSION, PLATFORM, EXE, checksum, digest, run, save

SOURCE = Path("crates/cm-runtime/tests")
CASES = ("ext_commands", "ext_model_io", "ext_model_request", "ext_tools")
ORIGINAL = 'assert!(command("exec").await.is_err());'
BROKEN = 'assert!(command("exec").await.is_ok());'


def mark_processes(project):
    # 记录每个实际执行的进程，不改变断言位置。探针只存在于临时源码副本中。
    for name in CASES:
        path = project / SOURCE / (name + ".rs")
        body = path.read_text(encoding="utf-8")
        def marker(m):
            return (m[0] + ' std::fs::write(std::path::PathBuf::from(std::env::var_os("CM_CASE_IDS").unwrap())'
                    '.join("' + name + '.' + m[1] + '"), std::process::id().to_string()).unwrap();')
        marked, count = re.subn(r"#\[test\]\nfn (\w+)\(\) \{", marker, body)
        assert count == body.count("#[test]") > 0
        path.write_text(marked, encoding="utf-8")


def join(project):
    tests = project / SOURCE
    children = 0
    modules = ['mod fixture;', '#[path = "fixture/extensions.rs"] mod extensions;',
               '#[path = "fixture/model_io.rs"] mod model_io;']
    for name in CASES:
        source = (tests / (name + ".rs")).read_text(encoding="utf-8")
        source = source.replace('mod fixture;', 'use crate::fixture;')
        for m in ("extensions", "model_io"):
            source = source.replace(f'#[path = "fixture/{m}.rs"]\nmod {m};', f'\nuse crate::{m};')
        # 留在原目录，保留 include_str! 的相对路径。隔离子进程也按模块全名 --exact。
        source, count = re.subn(r'(?m)^(    run\(\s*")(\w+)(" *,)',
                                lambda m: m[1] + name + "::" + m[2] + m[3], source)
        children += count
        (tests / (name + ".rs")).write_text(source, encoding="utf-8")
        modules.append(f'#[path = "{name}.rs"] mod {name};')
    assert children == 20, children
    (tests / "study_joined.rs").write_text("\n".join(modules), encoding="utf-8")


def canonical(data, joined):
    expected = nextest.inventory(data)
    mapped = []
    for (target, case), status in expected.items():
        suite = data["rust-suites"][target]
        desc = suite["testcases"][case]
        reason = desc.get("ignore-reason") or desc["filter-match"].get("reason")
        if joined:
            assert target == "cm-runtime::study_joined"
            module, original = case.split("::", 1)
            assert module in CASES
            key = "cm-runtime::" + module
        else:
            key, original = target, case
        mapped.append([key, original, status, reason, nextest.group(target, case, False)])
    assert len({(k, n) for k, n, *_ in mapped}) == len(mapped)
    return sorted(mapped), expected


def profile(project, label, changes, results):
    joined = label == "joined"
    # 原脚本在非 Windows 上没有声明输入。只在本次试验副本中收窄输入。
    build = project / "crates/cm-runtime/build.rs"
    if label != "baseline":
        source = build.read_text(encoding="utf-8")
        assert source.count("fn main() {") == 1 and sys.platform == "linux"
        build.write_text(source.replace("fn main() {", 'fn main() {\n    println!("cargo:rerun-if-changed=build.rs");'),
                         encoding="utf-8")
    names = ("study_joined",) if joined else CASES
    args = ["--locked", "-p", "cm-runtime", *[v for name in names for v in ("--test", name)]]
    tool = ROOT / "target/ci-tools/nextest" / ("cargo-nextest" + EXE)
    base = [str(tool), "nextest"]
    env = {**os.environ, "RUSTUP_TOOLCHAIN": VERSION, "CM_TEST_MODS_TARGET_DIR": str(ROOT/"target/cm-test-mods"),
           "CM_TEST_NEXTEST": str(tool), "CARGO_TARGET_DIR": str(project/"target"), **changes}
    if joined:
        join(project)
    path = project / SOURCE / "ext_commands.rs"
    content = path.read_text(encoding="utf-8")
    assert content.count(ORIGINAL) == 1
    line = content[:content.index(ORIGINAL)].count("\n") + 1
    results[label] = series = {}
    for phase in ("cold", "warm", "edited"):
        if phase == "edited":
            path.write_text(content.replace(ORIGINAL, BROKEN), encoding="utf-8")
        start = time.monotonic()
        build_run = subprocess.run(["cargo", "test", "--no-run", "--message-format=json", *args],
                                   cwd=project, env=env, stdout=subprocess.PIPE)
        compiled = time.monotonic() - start
        artifacts = [json.loads(line) for line in build_run.stdout.splitlines() if line]
        if build_run.returncode:
            for message in artifacts:
                if message["reason"] == "compiler-message" and message["message"]["level"] == "error":
                    print(message["message"]["rendered"], file=sys.stderr)
            build_run.check_returncode()
        units = [a for a in artifacts if a["reason"] == "compiler-artifact"]
        tests = {a["target"]["name"]: a for a in units if a["target"]["kind"] == ["test"]}
        assert set(tests) == set(names)
        rebuilt = sorted(k for k, u in tests.items() if not u["fresh"])
        touched = "study_joined" if joined else "ext_commands"
        expected_rebuild = sorted(names) if phase == "cold" else [touched] if phase == "edited" else []
        reran = [u["target"]["name"] for u in units if not u["fresh"] and
                 ("cm-runtime" in u["package_id"] or "cm_runtime" in u["package_id"])]
        print(label, phase, "rebuilt", rebuilt, "changed units", reran, flush=True)
        series[phase] = dict(rebuild=rebuilt, units=reran, expected=expected_rebuild)
        save("targets.json", results)
        if label == "baseline" and phase == "edited":
            assert touched in rebuilt, (label, phase, rebuilt)
        else:
            assert rebuilt == expected_rebuild, (label, phase, rebuilt, expected_rebuild)
        assert all(u["profile"]["debug_assertions"] for u in tests.values())
        launched = time.monotonic()
        listed = subprocess.check_output([*base, "list", "--profile", "ci", "--message-format", "json", *args],
                                         cwd=project, env=env)
        data = json.loads(listed)
        cases, expected = canonical(data, joined)
        assert cases == results["baseline"]["cold"].get("cases", cases)
        features = next(iter(tests.values()))["features"]
        assert all(u["features"] == features for u in tests.values())
        assert features == results["baseline"]["cold"].get("features", features)
        junit = project / "target/nextest/ci/junit.xml"
        junit.unlink(missing_ok=True)
        pids = project / ("ids-" + phase)
        pids.mkdir()
        env["CM_CASE_IDS"] = str(pids)
        proc = subprocess.run([*base, "run", "--profile", "ci", "--no-fail-fast", "--retries", "0", *args],
                              cwd=project, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        report = nextest.parse(junit.read_bytes(), expected, False)
        counts = report["counts"]
        assert counts["unrun"] == counts["filtered"] == counts["abort"] == counts["timeout"] == 0
        observed = {p.name:p.read_text() for p in pids.iterdir()}
        assert set(observed) == {target.split("::")[-1] + "." + case for target, case, state, *_ in cases
                                if state == "selected"}
        assert len(set(observed.values())) == counts["passed"] + counts["failed"]
        site = f"ext_commands.rs:{line}:".encode()
        if phase == "edited":
            if proc.returncode == 0 or len(report["failures"]) != 1 or site not in proc.stdout:
                sys.stderr.buffer.write(proc.stdout[-3000:])
                raise ValueError(f"{label}: edited case missing or source location lost")
            target, test, state = report["failures"][0]
            assert target == ("cm-runtime::study_joined" if joined else "cm-runtime::ext_commands")
            assert test == ("ext_commands::" if joined else "") + "slash_and_cli_share_interception_and_ownership"
            assert state == "failed"
        elif proc.returncode:
            sys.stderr.buffer.write(proc.stdout[-3000:])
            raise ValueError("unexpected extension failure")
        series[phase] = dict(compilation_seconds=compiled, list_and_run_seconds=time.monotonic()-launched,
                             process_seconds=time.monotonic()-start, tests=counts, cases=cases,
                             source_line=line if phase == "edited" else None, failures=report["failures"],
                             rebuild=rebuilt, units=reran, features=features, build_script=checksum(build),
                             coverage_invalidated=sum(1 for key, *_ in cases
                                 if joined or key.split("::")[-1] in rebuilt) if phase == "edited" else None,
                             distinct_processes=len(set(observed.values())),
                             config=checksum(project / ".config/nextest.toml"), changes=changes,
                             feature_sets={name:u["features"] for name,u in tests.items()},
                             profile=next(iter(tests.values()))["profile"], junit=report["sha256"],
                             uuid=report["uuid"], programs={k:checksum(v["executable"]) for k,v in tests.items()})
        save("targets.json", results)
        print(label, phase, rebuilt, counts, flush=True)


def measure():
    run("cargo", "xtask", "ci", "test-mods", PLATFORM)
    run("cargo", "xtask", "ci", "nextest", PLATFORM)
    tracked = run("git", "ls-files", "-z").decode().split("\0")
    results = {}
    host = Path("xtask/src/ci/build/recipe/host.rs")
    for label, changes in [("baseline", {}), ("independent", {}), ("joined", {}),
                           ("debug0", {"CARGO_PROFILE_TEST_DEBUG":"0"}), ("incremental0", {"CARGO_INCREMENTAL":"0"})]:
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp)
            for name in tracked:
                if name and (ROOT / name).is_file():
                    (project / name).parent.mkdir(exist_ok=True, parents=True)
                    shutil.copyfile(ROOT / name, project / name)
            mark_processes(project)
            profile(project, label, changes, results)
            assert checksum(project / host) == checksum(ROOT / host)
            assert checksum(project / "Cargo.lock") == checksum(ROOT / "Cargo.lock")
            assert checksum(project / "Cargo.toml") == checksum(ROOT / "Cargo.toml")
    assert results["independent"]["edited"]["coverage_invalidated"] < results["joined"]["edited"]["coverage_invalidated"]
    save("identity-checks.json", dict(host=checksum(host), profile=checksum("Cargo.toml"),
         rust=VERSION, nextest=checksum(ROOT / "target/ci-tools/nextest" / ("cargo-nextest" + EXE)),
         inventory=digest(json.dumps(results["independent"]["cold"]["cases"]).encode())))
