"""One linked worktree per revision and one edit per job. No Host or remote cache."""
from hashlib import sha256
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import time

BASE = "271b476b9fd194f3cf88adf6024bb7ce9abd0c80"
CANDIDATE = "301869ef30680813a43f7384441852daaa094cad"
WINDOWS = sys.platform == "win32"
CASE = sys.argv[1]
SCRIPT = "crates/cm-runtime/build.rs"
TEST = "input_drift_preserves_old_lock_and_removes_temporary_file"
UNIT = "test-cm-runtime-lib-cm_runtime"
MARK = "cm_input_probe_" + CASE
FILE = "crates/cm-runtime/" + {
    "test": "src/plan/lock_tests.rs", "rust": "src/lib.rs", "script": "build.rs",
    "c": "native/windows-loader.c", "header": "native/windows-loader.h",
}[CASE]
BUILD = ["cargo", "test" if WINDOWS else "build", "--locked", "-p", "cm-runtime"]
if WINDOWS:
    BUILD += ["--test", "settings", "--no-run"]
BUILD += ["-vv", "--message-format=json"]
REPORT = Path.cwd() / "inputs.json"


def read(*args):
    return subprocess.check_output(args, encoding="utf-8").strip()


def change():
    file = Path(FILE)
    old = file.read_bytes()
    if CASE in ("c", "header"):
        # Let the final PE prove it consumed this exact object, even with dead stripping.
        new = old + f'\n__declspec(dllexport) const char *cm_probe(void) {{ return "{MARK}"; }}\n'.encode()
    else:
        before, after = {
            "test": (b'original);', b'original, "lock changed");'),
            "rust": (b'!owner.is_empty()).then(|| owner.to_string())',
                     b'!owner.is_empty()).then(|| owner.to_owned())'),
            "script": (b'fn main() {', b'fn main() {\n    println!("cargo:warning=changed script");'),
        }[CASE]
        assert old.count(before) == 1
        new = old.replace(before, after)
    time.sleep(1.1)
    file.write_bytes(new)
    read("git", "add", "--", FILE)
    read("git", "-c", "user.name=CM CI", "-c", "user.email=ci@example.invalid",
         "commit", "-qm", CASE)
    assert read("git", "diff", "--name-only", "HEAD^", "HEAD") == FILE


def inputs():
    rev = read("git", "rev-parse", "HEAD")
    cli = Path("target/debug/xtask.exe" if WINDOWS else "target/debug/xtask").resolve()
    data = json.loads(read(cli, "ci", "source-inputs", rev))
    assert data["sha"] == rev and data["version"] == 2
    return {key: data["units"][key] for key in ("host", UNIT)}


def measure():
    p = subprocess.run(BUILD, capture_output=True, encoding="utf-8", errors="replace")
    messages = [json.loads(line) for line in p.stdout.splitlines() if line.startswith("{")]
    if p.returncode:
        for msg in messages:
            if msg["reason"] == "compiler-message":
                print(msg["message"]["rendered"])
        print("\n".join(s for s in p.stderr.splitlines() if s.strip().startswith("error:")))
        p.check_returncode()
    artifacts = [m for m in messages if m["reason"] == "compiler-artifact"
                 and Path(m["target"]["src_path"]).is_relative_to(Path.cwd() / "crates/cm-runtime")]
    def compiled(kind):
        return sum(not m["fresh"] for m in artifacts if kind in m["target"]["kind"])

    # Cargo also replays build-script-executed JSON for fresh units. Count real launches.
    runs = sum(bool(re.search(r"/cm-runtime-[0-9a-f]+/build-script-build\b", line.replace("\\", "/")))
               for line in p.stderr.splitlines() if line.lstrip().startswith("Running "))
    output, = Path("target/debug/build").glob("cm-runtime-*/output")
    result = dict(script_rustc=compiled("custom-build"), script_runs=runs, lib_rustc=compiled("lib"),
                  output_ns=output.stat().st_mtime_ns)
    if WINDOWS:
        exe, = (Path(m["executable"]) for m in artifacts if m["target"]["name"] == "settings")
        out = output.parent / "out"
        obj, = [f for f in out.glob("*windows-loader.*") if f.suffix in (".o", ".obj")]
        result["links"] = compiled("test")
        for key, file in (("object", obj), ("archive", out / "cm_windows_loader.lib"), ("pe", exe)):
            content = file.read_bytes()
            result[key] = dict(file=file.name, sha256=sha256(content).hexdigest(),
                               ns=file.stat().st_mtime_ns, marker=MARK.encode() in content)
        assert "settings_apply_between_turns_without_public_values" in read(exe, "--list")
    print("CM build", result, flush=True)
    return result


def compare(row):
    parent = row["parent"]
    print("CM parent", parent, FILE, flush=True)
    subprocess.run(["cargo", "build", "--locked", "-q", "-p", "xtask"], check=True)
    if parent == CANDIDATE and CASE == "script":
        subprocess.run(["cargo", "fmt", "--all", "--check"], check=True)
        tests = read("cargo", "test", "--locked", "-p", "xtask", "ci::fingerprint")
        assert "input_scope_and_unknown_build_scripts ... ok" in tests
        row["regressions"] = tests.splitlines()
    script_sha = sha256(Path(SCRIPT).read_bytes()).hexdigest()
    original = inputs()
    row["seed"] = seed = measure()
    row["unchanged"] = control = measure()
    change()
    row["child"] = read("git", "rev-parse", "HEAD")
    assert read("git", "rev-parse", "HEAD^") == parent
    row["changed"] = changed = measure()
    current = inputs()
    row["units"] = {}
    for key, first in original.items():
        last = current[key]
        delta = {f: [first["files"].get(f), last["files"].get(f)]
                 for f in first["files"].keys() | last["files"].keys()
                 if first["files"].get(f) != last["files"].get(f)}
        row["units"][key] = dict(script=first["files"][SCRIPT], delta=delta,
                                 before=first["unknown"], after=last["unknown"])
        assert not first["unknown"] and first["files"][SCRIPT] == script_sha
        assert last["unknown"] == ([SCRIPT] if CASE == "script" else [])
        if CASE == "test" and key == "host":
            assert first == last
        else:
            assert list(delta) == [FILE] and delta[FILE][1] == sha256(Path(FILE).read_bytes()).hexdigest()
    if CASE == "test":
        result = read("cargo", "test", "--locked", "-p", "cm-runtime", "--lib", TEST)
        print(result)
        assert TEST + " ... ok" in result and "1 passed" in result
        row["test"] = result.splitlines()

    def counts(step):
        return step["script_rustc"], step["script_runs"], step["lib_rustc"]
    runs = int(parent == BASE or WINDOWS or CASE == "script")
    assert counts(seed) == (1, 1, 1) and counts(control) == (0, 0, 0)
    assert counts(changed) == (int(CASE == "script"), runs, int(runs or CASE == "rust"))
    assert seed["output_ns"] == control["output_ns"]
    assert (changed["output_ns"] > control["output_ns"]) == bool(runs)
    if WINDOWS:
        assert [s["links"] for s in (seed, control, changed)] == [1, 0, 1]
        for k in ("object", "archive", "pe"):
            assert seed[k] == control[k] and not control[k]["marker"]
            assert changed[k]["ns"] > control[k]["ns"]
            if CASE != "script":
                assert changed[k]["marker"] and changed[k]["sha256"] != control[k]["sha256"]
    row["passed"] = True


env = os.environ
report = dict(case=CASE, path=FILE, build=BUILD, os=platform.platform(), arch=platform.machine(),
              run=env["GITHUB_RUN_ID"], attempt=env["GITHUB_RUN_ATTEMPT"], sha=env["GITHUB_SHA"],
              runner=env["RUNNER_OS"], rustc=read("rustc", "-vV"), cargo=read("cargo", "-V"), rows=[])
assert __debug__ and env["RUNNER_ARCH"] == "X64" and report["arch"].lower() in ("x86_64", "amd64")
if not WINDOWS:
    os_info = platform.freedesktop_os_release()
    assert os_info["ID"] == "ubuntu" and os_info["VERSION_ID"] == "26.04"
    report["os"] = os_info["PRETTY_NAME"]
assert read("git", "rev-parse", CANDIDATE + "^") == BASE
for label, parent in (("baseline", BASE), ("candidate", CANDIDATE)):
    os.chdir(REPORT.parent)
    root = Path(env["RUNNER_TEMP"]) / label
    read("git", "-c", "core.autocrlf=false", "worktree", "add", "--detach", root, parent)
    os.chdir(root)
    report["rows"].append(dict(parent=parent))
    try:
        compare(report["rows"][-1])
    finally:
        REPORT.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
