"""只在独立 PR 的只读作业运行。每项保留原始计数、身份与退出状态。"""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

ROOT = Path.cwd()
OUT = ROOT / "target/ci-study"
PLATFORM = "windows-x64" if os.name == "nt" else "linux-x64"
EXE = ".exe" if os.name == "nt" else ""
VERSION = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"]["channel"]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checksum(path):
    return digest(Path(path).read_bytes())


def save(name, record):
    (OUT / name).write_text(json.dumps(record, sort_keys=True, indent=2, allow_nan=False), encoding="utf-8")


def run(*cmd, cwd=ROOT, **env):
    variables = {**os.environ, "RUSTUP_TOOLCHAIN": VERSION, **{k: str(v) for k, v in env.items()}}
    return subprocess.check_output(cmd, cwd=cwd, env=variables)


def cache_cases():
    pin = "d1527c8f67ef9af357290475d4af4b0fab8f12e0"
    checksums = {
        "action.yml": "0bf18e525796c2e43b4cccbc5c914e745de700a4e56735f53a8f1b0e6504aa2a",
        "src/save.ts": "0dfac139ac1aad8de71c01e01614c6d510ffe4bcd63b2dbadb7a72e4d46f037b",
        "src/restore.ts": "d96cec28aaa5037982403768e5145eb55539acc97c930da648d7b60b95f5d8f2",
    }
    texts = {}
    for name, expected in checksums.items():
        raw = (ROOT / "target/cache-action" / name).read_bytes().replace(b"\r\n", b"\n")
        assert digest(raw) == expected, name
        texts[name] = raw.decode()
    assert "success() || env.CACHE_ON_FAILURE == 'true'" in texts["action.yml"]
    assert 'core.getInput("cache-on-failure").toLowerCase()' in texts["src/restore.ts"]
    assert 'core.exportVariable("CACHE_ON_FAILURE", cacheOnFailure)' in texts["src/restore.ts"]
    assert 'core.getInput("save-if").toLowerCase()' in texts["src/save.ts"]
    guard = 'if (!(cacheProvider.cache.isFeatureAvailable() && save === "true"))'
    assert texts["src/save.ts"].index(guard) < texts["src/save.ts"].index("cacheProvider.cache.saveCache(")
    workflow = Path(".github/workflows/cm-quick.yml").read_text(encoding="utf-8")
    rows = []
    for name, job in zip(("cm-workspace", "cm-windows-x64-workspace"),
                         workflow.split("\n  abi-layout-windows:"), strict=True):
        assert job.count("uses: Swatinem/rust-cache@" + pin) == 1
        config = job.split("uses: Swatinem/rust-cache@" + pin)[1].split("\n      - ")[0]
        assert "shared-key: " + name in config and 'cache-on-failure: "false"' in config
        assert "github.event_name == 'push' && github.ref == 'refs/heads/main'" in config
        for event, ref in (("push", "refs/heads/main"), ("pull_request", "refs/pull/1/merge"),
                           ("push", "refs/heads/other")):
            for status in ("success", "failure", "cancelled"):
                post = status == "success" or 'cache-on-failure: "true"' in config
                enabled = event == "push" and ref == "refs/heads/main"
                # 在可写提供方、未命中的条件下只核对保存资格，不调用保存 API。
                rows.append(dict(key=name, event=event, ref=ref, status=status, post=post,
                                 save_if=enabled, eligible=post and enabled))
    assert sum(r["eligible"] for r in rows) == 2
    assert not any(r["eligible"] for r in rows if r["status"] != "success" or r["event"] != "push")
    save("gates.json", dict(pin=pin, files=checksums, mode="controlled", writes=0, rows=rows))


def tree():
    root = str(ROOT.resolve())
    for name, args in (("duplicates", ["-d"]), ("features", ["-e", "features"])):
        data = run("cargo", "tree", "--locked", "--workspace", "--charset", "ascii", *args).decode()
        data = data.replace(root, ".").replace(root.replace("\\", "/"), ".")
        data = re.sub(r" \((?:[A-Za-z]:[\\/]|/)[^)\n]*\)", " (workspace)", data)
        assert "syn " in data
        (OUT / (name + ".txt")).write_text(data, encoding="utf-8")


def bootstrap(root):
    # 除引导目录外，锁文件、profile、选择和命令一致。各路径先冷再热。
    results = {}
    for layout in ("separate", "shared"):
        results[layout] = {}
        for cycle in ("cold", "warm"):
            rows = results[layout][cycle] = {}
            for key, verb, extra in (("clippy", "clippy", ["--all-targets"]),
                                     ("bootstrap", "build", []), ("tests", "test", ["--no-run"])):
                separate = layout == "separate" and key == "bootstrap"
                dest = root / layout / ("bootstrap" if separate else "workspace")
                cmd = ["cargo", verb, "-p", "xtask", "--locked", "--message-format=json", *extra]
                if key == "clippy":
                    cmd.extend(["--", "-D", "warnings"])
                start = time.monotonic()
                raw = run(*cmd, CARGO_TARGET_DIR=str(dest))
                seconds = time.monotonic() - start
                messages = [json.loads(line) for line in raw.splitlines() if line]
                units = [v for v in messages if v["reason"] == "compiler-artifact"]
                assert units and any(v["target"]["name"] == "xtask" for v in units)
                def identity(unit):
                    return json.dumps([unit["package_id"], unit["target"]["name"], unit["target"]["kind"],
                                       unit["features"], unit["profile"]], sort_keys=True)
                coverage = digest("\n".join(sorted(map(identity, units))).encode())
                built = [v["target"]["name"] for v in units if not v["fresh"]]
                rows[key] = dict(command=cmd, seconds=seconds, units=len(units), fresh=len(units)-len(built),
                                 compiled=len(built), rebuilt=sorted(built), coverage=coverage)
                save("preparation.json", results)
                assert results["separate"]["cold"][key]["coverage"] == coverage, (layout, cycle, key)
    print("引导", {k: [r["compiled"] for r in v["cold"].values()] for k, v in results.items()})


def batches(root):
    # 完全隔离的 20 个集成目标，一个需要配套的作者命令行程序。
    project = root / "cargo-cm"
    (project / "tests").mkdir(parents=True)
    (project / "Cargo.toml").write_text(
        '[workspace]\n[package]\nname="cargo-cm"\nversion="0.1.0"\nedition="2021"\n'
        '[features]\nalternate=[]\n[[bin]]\nname="cargo-cm"\npath="main.rs"\ntest=false\n')
    (project / "main.rs").write_text('fn main(){println!("{}", cfg!(feature="alternate"));}\n')
    names = ["author"] + [f"case{i}" for i in range(1, 20)]
    for i, name in enumerate(names):
        (project / "tests" / (name + ".rs")).write_text(
            '#[test] fn check(){assert_eq!(' + str(i) + ',' + str(i) + ');}\n')
    run("cargo", "generate-lockfile", "--offline", cwd=project)
    run("cargo", "xtask", "ci", "nextest", PLATFORM)
    tool = ROOT / "target/ci-tools/nextest" / ("cargo-nextest" + EXE)
    rows = {}
    sources = {}

    def compile_group(label, selected, feature=False):
        dest = root / label
        args = ["--locked", "--offline", "--list-type", "binaries-only", "--message-format", "json", "--timings"]
        if selected == names:
            args.append("--workspace")
        else:
            args.extend(["-p", "cargo-cm"])
            for name in selected:
                args.extend(["--test", name])
        if feature:
            args.extend(["--features", "alternate"])
        raw = run(tool, "nextest", "list", *args, CARGO_TARGET_DIR=str(dest), cwd=project)
        listing = json.loads(raw)
        bins, meta = listing["rust-binaries"], listing["rust-build-meta"]
        assert set(bins) == {"cargo-cm::" + k for k in selected}, sorted(bins)
        helper = dest / "debug" / ("cargo-cm" + EXE)
        aux = [r for entries in meta["non-test-binaries"].values() for r in entries
               if r["name"] == "cargo-cm" and r["kind"] == "bin-exe"]
        assert len(aux) == 1 and (dest / aux[0]["path"]).resolve() == helper.resolve()
        assert run(helper, cwd=project).strip() == (b"true" if feature else b"false")
        programs = {}
        for key, info in bins.items():
            path = Path(info["binary-path"]).resolve()
            assert path.is_relative_to(dest.resolve()) and info["binary-id"] == key
            programs[key] = checksum(path)
            sources[label, key] = path
        sources[label, "helper"] = helper
        rows[label] = dict(args=args, programs=programs, helper=checksum(helper), requests=1)
        save("batches.json", rows)

    compile_group("full", names)
    compile_group("gaps", names[:8])
    compile_group("ordinary", names[:4])
    compile_group("alternate", names[4:8], True)
    for scenario, batches in (("complete", []), ("partial", ["gaps"]), ("mixed", ["ordinary", "alternate"])):
        chosen = {}
        for name in names:
            key = "cargo-cm::" + name
            matches = [label for label in batches if key in rows[label]["programs"]]
            assert len(matches) <= 1
            label = matches[0] if matches else "full"
            chosen[key] = label
            source = sources[label, key]
            path = root / scenario / source.name
            path.parent.mkdir(exist_ok=True)
            shutil.copyfile(source, path)
            assert checksum(path) == rows[label]["programs"][key]
        label = chosen["cargo-cm::author"]
        path = root / scenario / ("cargo-cm" + EXE)
        shutil.copyfile(sources[label, "helper"], path)
        assert checksum(path) == rows[label]["helper"]
        assert sum(v != "full" for v in chosen.values()) == (8 if batches else 0)
        rows[scenario] = dict(program_sources=chosen, helper_source=label, requests=len(batches))
    save("batches.json", rows)


def collection():
    path = ROOT / "target/rust-tests" / PLATFORM
    samples = []
    for i, mode in enumerate(("off", "off", "on", "on", "off", "on")):
        # 第一轮预热不计入配对，最后一轮单独测量作者依赖复制。
        env = dict(CM_CI_METRICS=mode, CM_CI_AUTHOR_DEPS="off" if i < 5 else "pilot")
        start = time.monotonic()
        for stage in ("test-mods", "rust-tests"):
            run("cargo", "xtask", "ci", stage, PLATFORM, **env)
        elapsed = time.monotonic()-start
        measured = [json.loads(f.read_bytes()) for f in sorted(path.glob("resource-*.json"))]
        assert len(measured) == 2 and all(m["success"] for m in measured)
        report = json.loads((path / "performance.json").read_bytes())
        tests = {}
        for f in sorted(path.glob("*/result.json")):
            test = json.loads(f.read_bytes())
            assert test["exit"] == 0 and test["starts"] == 1 and test["retries"] == 0
            assert test["evidence"]["passed"] and test["sha256"] == checksum(f.with_name("junit.xml"))
            inp = test["inputs"]
            tests[test["scope"]] = {k:inp[k] for k in ("arguments","nextest","config","selection","exclusions")}
        current = dict(mode=mode, index=i, elapsed=elapsed, stage=report["rust_seconds"],
                       collection=sum(m["collection_seconds"] for m in measured),
                       samples=[m["resources"].get("samples") for m in measured],
                       report_bytes=(path / "performance.json").stat().st_size,
                       summary_bytes=(ROOT/"target/ci-performance/summary.json").stat().st_size,
                       commands=checksum(path / "commands.json"), cases=tests,
                       generated=report["compilation"]["generated"],
                       preparation=report["compilation"].get("author_preparation"))
        samples.append(current)
        save("measurements.json", samples)
        assert (mode == "on") == all(current["samples"]), current["samples"]
        assert current["cases"] == samples[0]["cases"] and current["commands"] == samples[0]["commands"]
        print(f"采集 {mode} 序号 {i}，阶段 {current['stage']} 秒，报告 {current['report_bytes']} 字节", flush=True)
    assert samples[-1]["preparation"]
    save("overhead.json", [dict(off=a, on=b, **{k:samples[b][k]-samples[a][k] for k in
          ("elapsed","stage","collection","report_bytes","summary_bytes")}) for a,b in [(1,2),(4,3)]])


def main(study):
    assert os.environ["GITHUB_EVENT_NAME"] == "pull_request" and os.getenv("GITHUB_ACTIONS") == "true"
    OUT.mkdir(parents=True, exist_ok=True)
    identity = dict(study=study, platform=PLATFORM, run=os.environ["GITHUB_RUN_ID"],
                    attempt=os.environ["GITHUB_RUN_ATTEMPT"], sha=os.environ["GITHUB_SHA"],
                    jobs=os.environ["CARGO_BUILD_JOBS"], compiler=run("rustc", "-V").decode().strip(),
                    lock=checksum("Cargo.lock"))
    save("identity.json", identity)
    if study == "inputs":
        cache_cases()
        tree()
        with tempfile.TemporaryDirectory() as root:
            bootstrap(Path(root))
            batches(Path(root))
    elif study == "collection":
        collection()
    elif study == "targets":
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import hosted_targets
        hosted_targets.measure()
    else:
        raise ValueError("unknown study")
    assert checksum("Cargo.lock") == identity["lock"]
    save("identity.json", dict(identity, complete=True))


if __name__ == "__main__":
    main(sys.argv[1])
