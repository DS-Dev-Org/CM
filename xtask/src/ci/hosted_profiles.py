"""只读草稿作业。在 cm-runtime 的独立目标上逐项改变编译输入。"""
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

ROOT = Path.cwd()
OUT = ROOT / "target/ci-study"
PROBE = "study_profile"
# 与 40322a9 的 Host 配方、工作区、Cargo 别名和依赖逐字对照。
PINS = {
    "xtask/src/ci/build/recipe/host.rs": "475f2dd5184eb7f00d51877ecb82627e46f64e0fcc92e38d2daf5b322f08e0bb",
    "xtask/src/ci/build/recipe.rs": "832839981e7cccfa35a32e0bb9d57300e357d5fbc95baac43dcad2b02ea18ad9",
    ".cargo/config.toml": "0ceaac7648fdebb968781add7270051dd6762650fe23afaaeb10818767602b1c",
    "Cargo.toml": "be4762392a6db2664d837ac4ea09e4d640a1d502efedc8537cf97f289df78e1c",
    "Cargo.lock": "e8f5f5dfabd6f7fc93f5cb35c3bfc6b37fa6e4899c5d1c795cafd6bbea78e48c",
}
RUST = """use sha2::{Digest, Sha256};
#[test]
fn smoke() {
    assert!(cfg!(debug_assertions));
    assert!(cm_runtime::ext::security::Settings::default().summary().is_none());
    let bytes = std::hint::black_box(vec![7u8; 1024 * 1024]);
    let start = std::time::Instant::now();
    let mut value = [0u8; 32];
    for _ in 0..8 {
        value = Sha256::new().chain_update(value).chain_update(&bytes).finalize().into();
    }
    println!("profile {:?} {} {}", value, std::env::consts::ARCH, start.elapsed().as_micros());
}
#[test]
fn assertion() {
    assert_eq!(std::hint::black_box(7), 8, "study assertion");
}
#[test]
fn overflow() {
    std::hint::black_box(std::hint::black_box(u8::MAX) + 1);
}
"""


def save(row):
    (OUT / "profiles.json").write_text(json.dumps(row, sort_keys=True, indent=2), encoding="utf-8")


def pins():
    for file, pin in PINS.items():
        assert hashlib.sha256(Path(file).read_bytes().replace(b"\r\n", b"\n")).hexdigest() == pin, file


def alternate(root, triple):
    if triple == "x86_64-unknown-linux-gnu":
        return "bfd", ["-Clink-arg=-fuse-ld=bfd"]
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    exe = ".exe" if os.name == "nt" else ""
    bundled = Path(sysroot) / "lib/rustlib" / triple / "bin" / ("rust-lld" + exe)
    name = "lld-link.exe" if exe else "ld64.lld" if sys.platform == "darwin" else "ld.lld"
    tool = root / name
    if not bundled.is_file():
        found = shutil.which(name)
        if not found:
            return name, None
        tool = Path(found)
    elif exe:
        shutil.copyfile(bundled, tool)
    else:
        tool.symlink_to(bundled)
    if exe:
        return name, ["-Clinker=" + str(tool)]
    if sys.platform == "darwin":
        return name, ["-Clink-arg=-fuse-ld=" + str(tool)]
    return name, ["-Clink-arg=-B" + str(tool.parent), "-Clink-arg=-fuse-ld=lld"]


def execute(binary, arch):
    cases = {}
    for name, token in (("smoke", None), ("assertion", "study assertion"), ("overflow", "overflow")):
        proc = subprocess.run([binary, name, "--exact", "--nocapture"], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, errors="replace", timeout=90)
        body = proc.stdout
        assert "running 1 test" in body, name
        if token:
            code = "assert_eq!(" if name == "assertion" else "u8::MAX"
            line = next(i for i, src in enumerate(RUST.splitlines(), 1) if code in src)
            assert proc.returncode and token in body and f"{PROBE}.rs:{line}:" in body, body[-900:]
            cases[name] = dict(exit=proc.returncode, line=line)
        else:
            match = re.search(r"profile (\[[0-9, ]+\]) (\w+) (\d+)", body)
            assert proc.returncode == 0 and match and match[2] == arch, body[-900:]
            digest = bytes(json.loads(match[1])).hex()
            cases[name] = dict(exit=0, sha256=digest, arch=match[2], micros=int(match[3]))
    return cases


def compile_case(dest, triple, label, args, flags, options, record):
    cmd = ["cargo", "test", "--no-run", "--locked", "-p", "cm-runtime", "--test", PROBE,
           "--message-format=json", "--target", triple, *args]
    env = dict(os.environ, CARGO_TARGET_DIR=str(dest), CARGO_INCREMENTAL="0",
               CARGO_PROFILE_TEST_DEBUG="line-tables-only", CARGO_PROFILE_DEV_DEBUG="line-tables-only",
               CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags), **options)
    for phase in ("cold", "warm"):
        start = time.monotonic()
        run = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        seconds = time.monotonic() - start
        messages = [json.loads(line) for line in run.stdout.splitlines() if line]
        if run.returncode:
            errors = [m["message"]["rendered"] for m in messages if m["reason"] == "compiler-message"
                      and m["message"]["level"] == "error"]
            print(run.stderr.decode(errors="replace")[-800:], file=sys.stderr)
            for reason in errors[-2:]:
                print(reason[-1200:], file=sys.stderr)
            if label == "linker" and phase == "cold" and any(
                    re.search(r"linking with .* failed|linker .* not found", e) for e in errors):
                record["rejected"] = dict(reason="alternative-link-failed", exit=run.returncode)
                return
            run.check_returncode()
        units = [m for m in messages if m["reason"] == "compiler-artifact"]
        selected, = [m for m in units if m["target"]["name"] == PROBE]
        deps = [u for u in units if u["target"]["name"] == "sha2"]
        assert deps and all(x["profile"]["opt_level"] == ("0" if label == "sha2_0" else "3") for x in deps)
        changed = sum(not u["fresh"] for u in units)
        assert selected["profile"]["debug_assertions"] and selected["fresh"] == (phase == "warm")
        assert (changed == 0) == (phase == "warm")
        binary = Path(selected["executable"])
        assert dest.resolve() in binary.resolve().parents
        tests = execute(binary, triple.split("-")[0])
        record[phase] = dict(seconds=seconds, changed=changed, units=len(units), size=binary.stat().st_size,
                             profile=selected["profile"], features=selected["features"],
                             sha2_opt=deps[0]["profile"]["opt_level"], tests=tests)
        print(label, phase, round(seconds, 3), changed, tests, flush=True)


def main(triple):
    assert os.environ["GITHUB_EVENT_NAME"] == "pull_request" and os.environ["GITHUB_ACTIONS"] == "true"
    pins()
    rust = subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
    assert "host: " + triple in rust
    OUT.mkdir(parents=True, exist_ok=True)
    evidence = dict(sha=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                    attempt=os.environ["GITHUB_RUN_ATTEMPT"], host=os.environ["RUNNER_ARCH"],
                    triple=triple, compiler=rust[0], jobs=int(os.environ["CARGO_BUILD_JOBS"]),
                    recipe=PINS, cases={}, complete=False)
    save(evidence)
    source = ROOT / "crates/cm-runtime/tests" / (PROBE + ".rs")
    with source.open("x", encoding="utf-8") as file:
        file.write(RUST)
    try:
        with tempfile.TemporaryDirectory() as tmp:
            linker, flags = alternate(Path(tmp), triple)
            evidence["alternate"] = linker
            cases = evidence["cases"]
            for label, args, opts in (("baseline", [], {}), ("codegen16", [], {"CARGO_PROFILE_TEST_CODEGEN_UNITS":"16"}),
                                     ("sha2_0", ["--config", "profile.test.package.sha2.opt-level=0"], {}),
                                     ("linker", [], {})):
                if label == "linker" and flags is None:
                    cases[label] = dict(rejected=dict(reason="alternative-unavailable"))
                else:
                    with tempfile.TemporaryDirectory(dir=tmp) as folder:
                        cases[label] = dict(args=args, options=opts)
                        compile_case(Path(folder), triple, label, args, flags if label == "linker" else [], opts,
                                     cases[label])
                save(evidence)
                if "rejected" not in cases[label]:
                    for phase in ("cold", "warm"):
                        row = cases[label][phase]
                        expected = cases["baseline"]["cold"]
                        assert row["features"] == expected["features"]
                        assert row["tests"]["smoke"]["sha256"] == expected["tests"]["smoke"]["sha256"]
    finally:
        source.unlink()
    pins()
    evidence["complete"] = True
    save(evidence)


if __name__ == "__main__":
    main(sys.argv[1])
