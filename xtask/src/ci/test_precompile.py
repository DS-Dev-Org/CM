"""在标准 Linux x64 的隔离检出实跑。普通 CI 不加载实验入口。"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

TARGET = Path("target")
OUT = Path("../evidence")
XTASK = ["../audit/target-xtask/debug/xtask", "ci", "linux-x64", "--audit-precompile"]
EMPTY = "test-cargo-cm-bin-cargo-cm"
SUITE = "cargo-cm::bin/cargo-cm"
SOURCE = "c2814a93527add2a45bce8b3f07f26730bffe93e"


def save(name, result):
    (OUT / (name + ".json")).write_text(json.dumps(result, ensure_ascii=False), encoding="utf-8")


@contextmanager
def replace(file, old, new):
    path = Path(file)
    original = path.read_text()
    assert original.count(old) == 1
    try:
        path.write_text(original.replace(old, new))
        yield
    finally:
        path.write_text(original)


def linked_outputs():
    # rustc 的 --emit=link 也包括 rlib。单独核对系统链接器成功输出的测试文件。
    cc = OUT.resolve() / "cc"
    cc.write_text("""#!/bin/bash
set -eu
"$REAL_CC" "$@"
while (( $# > 1 )); do
  if [[ $1 = -o && $2 == */target/ci-workspace/debug/deps/* ]]; then
    printf '%s\\n' "${2##*/}" >> "$LINK_LOG"
    break
  fi
  shift
done
""")
    cc.chmod(0o755)
    return dict(os.environ, PATH=str(cc.parent) + os.pathsep + os.environ["PATH"],
                REAL_CC=shutil.which("cc"), LINK_LOG=str(TARGET.resolve() / "linked.txt"))


def build(label):
    assert not (TARGET / "ci-workspace").exists() and not (TARGET / "cm-test-mods").exists()
    start = time.monotonic()
    mode = "full" if label == "full" else "trial"
    proc = subprocess.run([*XTASK, mode], env=linked_outputs())
    report = json.loads((TARGET / "cache-report.json").read_bytes())
    report.update(audit_exit=proc.returncode, audit_seconds=time.monotonic() - start)
    save(label, report)
    assert report["source"] == SOURCE and report["omit"] == (label == "selected")
    test, = report["rust_tests"]
    assert test["list_exit"] == 0 and test["starts"] == 1 and test["retries"] == 0
    assert test["counts"]["unrun"] == 0 and test["inputs"]["binaries"]["aux-cargo-cm"]
    if label == "first":
        assert proc.returncode and test["exit"] and test["failures"] == [[SUITE, "first_failure", "failed"]]
    else:
        assert proc.returncode == test["exit"] == 0 and not test["failures"]
    manifest = json.loads((TARGET / "ci-programs.json").read_bytes())
    assert all(r["exit"] == 0 for r in report["compiler_runs"])
    assert all(p["restored"] is None for p in manifest.values())
    expected = {k: Path(p["file"]).name for k, p in manifest.items() if k.startswith("test-")}
    links = (TARGET / "linked.txt").read_text().splitlines()
    report.update(linker_outputs=links, test_outputs=expected)
    save(label, report)
    assert all(links.count(name) == 1 for name in expected.values()), (expected, links)
    print(label, test["counts"], len(expected), "linked test programs", flush=True)
    return report, test


def reject(label, name, *args):
    dest = TARGET / label / name
    cmd = [sys.executable, "-I", "-B", "xtask/src/ci/nextest.py", str(TARGET.resolve() / "ci-tools/nextest/cargo-nextest"),
           "worker", "linux-x64", str(dest), "--cargo-metadata", "target/ci-cargo.json",
           "--binaries-metadata", "target/ci-binaries.json", *args]
    proc = subprocess.run(cmd, env=dict(os.environ, CM_TEST_MODS_TARGET_DIR=str(TARGET.resolve() / "cm-test-mods")))
    record = json.loads((dest / "result.json").read_bytes())
    record["driver_exit"] = proc.returncode
    save(label + "-" + name, record)
    assert proc.returncode and not record["evidence"]["passed"]
    if name == "abi":
        assert record["list_exit"] == 0 and record["starts"] == 1 and record["exit"] == proc.returncode
        assert record["failures"] == [["codex-modloader-abi::c_layout", "c_header_matches_each_rust_field", "failed"]]
    else:
        assert record["starts"] == 0 and record["exit"] is None
        assert (record["list_exit"] == 0) == (name == "empty")


def negatives(label):
    with replace("crates/codex-modloader-abi/include/cm_mod.h", "Status_InvalidArgument = 1,",
                 "Status_InvalidArgument = 137,"):
        reject(label, "abi", "-E", "test(=c_header_matches_each_rust_field)")
    reject(label, "empty", "-E", "none()")
    binaries = TARGET / "ci-binaries.json"
    with replace(binaries, binaries.read_text(), "{"):
        reject(label, "discovery")
    cli = TARGET / "ci-workspace/debug/cargo-cm"
    saved = cli.rename(TARGET / "missing-cli")
    try:
        proc = subprocess.run([*XTASK, "verify"], stderr=subprocess.PIPE, text=True)
        assert proc.returncode and "os error 2" in proc.stderr
        save(label + "-helper", dict(driver_exit=proc.returncode, error="ENOENT", file=str(cli)))
    finally:
        saved.rename(cli)


def rotate(label):
    # 保留完整原件，每次仅带入已校验的 nextest 工具。
    archive = TARGET.rename(Path("..") / label)
    shutil.copytree(archive / "ci-tools/nextest", TARGET / "ci-tools/nextest")


def main():
    OUT.mkdir()
    full, before = build("full")
    negatives("full")
    rotate("full")
    selected, after = build("selected")
    negatives("selected")
    assert set(full["programs"]) - set(selected["programs"]) == {EMPTY}
    assert selected["programs"].keys() < full["programs"].keys()
    assert full["test_outputs"][EMPTY] not in selected["linker_outputs"]
    assert after["targets"] == [key for key in before["targets"] if key != SUITE]
    for key in ("selection", "counts", "failures", "list_exit", "exit", "starts", "retries"):
        assert after[key] == before[key], key
    assert after["inputs"]["exclusions"] == before["inputs"]["exclusions"]
    assert after["inputs"]["mods"] == before["inputs"]["mods"]
    assert after["inputs"]["binaries"] == {k: v for k, v in before["inputs"]["binaries"].items() if k != SUITE}
    for key, data in selected["programs"].items():
        assert data["fingerprint"] == full["programs"][key]["fingerprint"], key
    rotate("selected")
    with replace("crates/cargo-cm/src/main.rs", "fn main()", '#[test]\nfn first_failure() { panic!("first") }\n\nfn main()'):
        _, first = build("first")
        assert first["targets"] == before["targets"]
        assert first["selection"] == sorted(before["selection"] + [[SUITE, "first_failure", "selected"]])
    rotate("first")
    with replace("crates/codex-modloader/Cargo.toml", "testing = []", 'testing = []\ndefault = ["testing"]'):
        _, feature = build("testing")
        assert feature["targets"] == before["targets"]
        added = [row for row in feature["selection"] if row not in before["selection"]]
        assert len(added) == 4 and all(t == "codex-modloader::author" and s == "selected" for t, _, s in added)
        assert feature["selection"] == sorted(before["selection"] + added)
    assert not subprocess.check_output(["git", "status", "--porcelain"])
    print("完整与选择等价，原失败、首条断言、特性变化和三类拒绝均已核对")


if __name__ == "__main__":
    main()
