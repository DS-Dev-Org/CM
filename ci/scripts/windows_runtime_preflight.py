#!/usr/bin/env python3
"""Native Windows library, x64 Host test and x64 Host package stages."""
import hashlib
import difflib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import ci_progress
import record_run
from linux_arm64_preflight import test_executables
from windows_x64_preflight import authority, pe_fixture

KEY = "windows-arm64"
TARGET = "aarch64-pc-windows-msvc"
GIT_CONFIG = {"GIT_CONFIG_COUNT": "3", "GIT_CONFIG_KEY_0": "core.autocrlf", "GIT_CONFIG_VALUE_0": "false",
    "GIT_CONFIG_KEY_1": "core.longpaths", "GIT_CONFIG_VALUE_1": "true",
    "GIT_CONFIG_KEY_2": "core.hooksPath", "GIT_CONFIG_VALUE_2": "NUL"}
X64_HOST_TEST_GROUPS = {"host-unit": "unit", "host-integration": "integration"}
X64_HOST_PACKAGE_STAGE = "host-package"
X64_HOST_AUDIT_STAGE = "host-audit"


def host_test_group(key, stage):
    if stage == "runtime-library":
        return None
    if key == "windows-x64" and stage in X64_HOST_TEST_GROUPS:
        return X64_HOST_TEST_GROUPS[stage]
    raise RuntimeError("Expected the reviewed Windows library or x64 Host test stage")


def passed_tests(text):
    matches = re.findall(r"^test result: ok\. ([1-9][0-9]*) passed; 0 failed;", text, re.M)
    if len(matches) != 1:
        raise RuntimeError("Expected one successful nonempty native test result")
    return int(matches[0])


def formatting_patch(root, formatted):
    patch = []
    for package in ("cm", "cm-abi"):
        for original in sorted((root / "crates" / package).rglob("*.rs")):
            relative = original.relative_to(root)
            before = original.read_text(encoding="utf-8").splitlines(keepends=True)
            after = (formatted / relative).read_text(encoding="utf-8").splitlines(keepends=True)
            patch.extend(difflib.unified_diff(before, after,
                fromfile="a/" + relative.as_posix(), tofile="b/" + relative.as_posix()))
    return "".join(patch)


def main():
    root = Path(__file__).resolve().parents[2]
    entry = record_run.require_hosted_worker(enabled=False)
    policy = json.loads((Path(os.environ["RUNNER_TEMP"]) / "cm-worker-preflight.json").read_text())
    key = entry["key"]
    if key == KEY:
        target_triple, arch, machine = TARGET, "arm64", 0xAA64
    elif key == "windows-x64":
        target_triple, arch, machine = "x86_64-pc-windows-msvc", "x64", 0x8664
    else:
        raise RuntimeError("Runtime library requires a reviewed Windows platform")
    authority(policy, entry, os.environ, key=key)
    stage = os.environ.get("CM_PREFLIGHT_STAGE")
    package = key == "windows-x64" and stage == X64_HOST_PACKAGE_STAGE
    audit = key == "windows-x64" and stage == X64_HOST_AUDIT_STAGE
    group = None if package or audit else host_test_group(key, stage)
    if entry["target"] != target_triple or Path(os.environ["CM_SOURCE_DIR"]).resolve() != root:
        raise RuntimeError("Native Windows tests require their exact target and source")
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    if not logs.is_relative_to(Path(os.environ["RUNNER_TEMP"]).resolve()):
        raise RuntimeError("Library text evidence must stay in runner temporary storage")
    logs.mkdir(parents=True, exist_ok=True)
    report = {"schema_version": 1, "status": "running", "stage": stage,
        "scope": ("actual cm-abi and complete cm-runtime library, not a projection fixture" if key == KEY
            else "actual cm-runtime library only"),
        "platform": key, "target": target_triple, "source_sha": os.environ["CM_SOURCE_SHA"],
        "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"], "run_id": int(os.environ["GITHUB_RUN_ID"]),
        "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]), "request_id": os.environ["CM_REQUEST_ID"],
        "cache_mode": "none", "cache_writes": 0, "cache_deletes": 0, "cli_builds": 0,
        "v8_builds": 0, "protoc_builds": 0, "platform_enabled": False,
        "full_qualification": "not_run", "packaged_host": "not_run", "gates": {}}
    if group or package or audit:
        del report["cli_builds"]
    if package:
        report.update(scope="native x64 Host portable package", isolation="not_run")
    elif group:
        report.update(scope="native Host tests with a private test identity", host_test_group=group,
            isolation="not_run")
    elif audit:
        report.update(scope="native x64 frozen Host audit", host_builds=0, host_uploads=0)

    def run(label, args, timeout=60, *, cwd=root, env=None):
        previous = Path.cwd()
        try:
            os.chdir(cwd)
            values = [str(value) for value in args]
            with (logs / "commands.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"stage": label, "command": values, "cwd": str(cwd)}) + "\n")
            result = ci_progress.run(logs, label, values, timeout, env=env)
        finally:
            os.chdir(previous)
        text = (logs / (label + ".log")).read_text(encoding="utf-8", errors="strict")
        if result.returncode:
            raise RuntimeError(label + " failed; see " + label + ".log")
        return text

    try:
        from windows_host_preflight import read_origin

        origin = read_origin(os.environ.get("CM_PREFLIGHT_HOST_ORIGIN"))
        if audit != bool(origin):
            raise RuntimeError("Only the x64 Host audit requires a frozen portable package origin")
        target_env = target_triple.replace("-", "_")
        linker_env = "CARGO_TARGET_" + target_env.upper() + "_LINKER"
        if any(os.environ.get(name) for name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTDOC",
                "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CFLAGS", "CXXFLAGS", "CL", "_CL_", "CC", "CXX", "AR",
                "CC_" + target_env, "AR_" + target_env, "CFLAGS_" + target_env,
                "CRATE_CC_NO_DEFAULTS", "CC_FORCE_DISABLE", linker_env)):
            raise RuntimeError("Library requires native baseline compilers without overrides")
        if any(os.environ.get(name) != value for name, value in GIT_CONFIG.items()):
            raise RuntimeError("Library source preparation requires the fixed per-process Git configuration")
        import host

        cfg = host.read(root / ".github/cm-ci.json")
        pin = host.read(root / host.ADAPTER / "source.json")
        if cfg["rust_toolchain"] != "1.95.0" or cfg["upstream"]["commit"] != pin["commit"] or host.TARGET != target_triple:
            raise RuntimeError("Library toolchain, target or upstream pins differ")
        report["source_sha256"] = {row["path"]: row["sha256"] for row in host.cm_manifest(root)}
        report["environment"] = {name: os.environ[name] for name in (
            "ImageOS", "ImageVersion", "VCToolsVersion", "WindowsSDKVersion", "VCToolsInstallDir", "WindowsSdkDir")}
        cl = Path(shutil.which("cl.exe") or "")
        if not cl.is_absolute() or tuple(part.lower() for part in cl.parts[-3:]) != ("host" + arch, arch, "cl.exe"):
            raise RuntimeError("Library requires installed native MSVC for " + target_triple)
        link = Path(shutil.which("link.exe") or "")
        if not link.is_absolute() or link.parent != cl.parent:
            raise RuntimeError("Library requires the matching installed native linker")
        tools = report["tools"] = {}
        for name, path in (("cl", cl), ("link", link), ("lib", cl.with_name("lib.exe"))):
            tools[name] = {"path": str(path), **pe_fixture(path.read_bytes(), False, expected_machine=machine)}
        if group or package or audit:
            from windows_host_preflight import host_workspace, x64_host_audit, x64_host_package, x64_host_tests

            workspace = host_workspace(report, x64_integration=group == "integration")
            os.environ["CM_HOST_PRISTINE"] = str(Path(os.environ["RUNNER_TEMP"]) / "cm-upstream-pristine")
        else:
            workspace = tempfile.TemporaryDirectory(prefix="cm-runtime-", dir=os.environ["RUNNER_TEMP"])
        with workspace as directory:
            temp = Path(directory).resolve()
            report["temporary_root"] = str(temp)
            toolchain = cfg["rust_toolchain"] + "-" + target_triple
            run("library-native-toolchain", ["rustup", "toolchain", "install", toolchain, "--profile", "minimal"], 180)
            run("library-native-components", ["rustup", "component", "add", "rustfmt", "clippy", "--toolchain", toolchain], 180)
            for name in ("rustc", "cargo", "rustfmt", "cargo-clippy", "clippy-driver"):
                path = Path(run("library-" + name + "-path", ["rustup", "which", "--toolchain", toolchain, name]).strip())
                tools[name] = {"path": str(path), **pe_fixture(path.read_bytes(), False, expected_machine=machine)}
            version = run("library-rustc-version", [tools["rustc"]["path"], "-Vv"])
            if "host: " + target_triple not in version.splitlines():
                raise RuntimeError("Library Rust compiler is not native for " + target_triple)
            os.environ.update({"TEMP": str(temp), "TMP": str(temp),
                "CARGO_HOME": str(temp / "c"), "CARGO_TARGET_DIR": str(temp / "t"),
                "CARGO_INCREMENTAL": "0", "RUSTUP_TOOLCHAIN": toolchain, "RUSTC": tools["rustc"]["path"],
                "RUSTFLAGS": "-Ctarget-feature=+crt-static", "CC": str(cl), "AR": tools["lib"]["path"],
                linker_env: str(link)})
            with ci_progress.stage("library-fixed-source-prepare"):
                host.prepare(root, logs)
            tree = root / host.HOST
            provenance = host.read(logs / "host-source-provenance.json")
            if provenance["source_sha"] != report["source_sha"] or provenance["upstream_commit"] != pin["commit"]:
                raise RuntimeError("Library prepared source provenance differs")
            report["source_preparation"] = {"status": "pass", "upstream_commit": pin["commit"],
                "original_manifest_sha256": provenance["original_manifest_sha256"],
                "host_manifest_sha256": provenance["host_manifest_sha256"],
                "original_lock_sha256": provenance["original_lock_sha256"], "host_lock_sha256": provenance["host_lock_sha256"],
                "overlay_files": len(provenance["overlay"]), "production_host": package}
            if package:
                x64_host_package(root, temp, logs, report, tools, run, cfg)
                report.update(status="pass", tools_unchanged=True)
                return
            if audit:
                x64_host_audit(root, temp, logs, report, tools, run, cfg, origin)
                report.update(status="pass", tools_unchanged=True)
                return
            identity = temp / "private-library-identity.json"
            host.write(identity, {"domain": "cm.native-mechanism-probe.v1", "target": target_triple,
                "host_build_id": "sha256:" + hashlib.sha256((report["source_sha"] + target_triple).encode()).hexdigest(),
                "host_api_version": pin["host_api_version"], "capabilities": pin["capabilities"],
                "abis": pin["abis"], "production_host": False})
            os.environ["CM_HOST_IDENTITY_JSON"] = str(identity)
            report["private_identity_sha256"] = host.sha(identity)
            if group:
                x64_host_tests(root, temp, logs, report, tools, run, group)
                report.update(status="pass", tools_unchanged=True)
                return
            format_files = [Path("crates/cm/src/lib.rs"), Path("crates/cm/build.rs")]
            if key == KEY:
                format_files.append(Path("crates/cm-abi/src/lib.rs"))
            report["gates"]["format"] = "pass"
            try:
                run("library-format-check", [tools["rustfmt"]["path"], "--edition", "2024", "--check",
                    *(root / path for path in format_files)])
            except RuntimeError:
                report["gates"]["format"] = "failed"
                formatted = temp / "formatted"
                for package in ("cm", "cm-abi"):
                    shutil.copytree(root / "crates" / package, formatted / "crates" / package)
                run("library-format-candidate", [tools["rustfmt"]["path"], "--edition", "2024",
                    *(formatted / path for path in format_files)])
                (logs / "library-format.patch.log").write_text(formatting_patch(root, formatted), encoding="utf-8")
            cargo = [tools["cargo"]["path"]]
            packages = ["-p", "cm-abi", "-p", "cm-runtime"] if key == KEY else ["-p", "cm-runtime"]
            common = ["--locked", "--target", target_triple, "--profile", "dev-small", *packages, "--lib", "-j", "2"]
            run("library-clippy", [*cargo, "clippy", *common, "--tests", "--", "-D", "warnings"], 600, cwd=tree / "codex-rs")
            report["gates"]["actual_library_clippy"] = "pass"
            text = run("library-test-build", [*cargo, "test", *common, "--no-run", "--message-format=json"], 600, cwd=tree / "codex-rs")
            expected = ("cm_abi", "cm_runtime") if key == KEY else ("cm_runtime",)
            executables = test_executables(text, temp / "t", expected=expected)
            report["test_binaries"] = {name: pe_fixture(path.read_bytes(), False, expected_machine=machine)
                for name, path in executables.items()}
            report["gates"]["actual_test_build"] = "pass"
            suites = (("loader", "loader::"),
                    ("profile", "profile::tests::"), ("mod-install", "mod_install::tests::"), ("state", "state::tests::"),
                    ("manifest", "manifest::tests::"), ("package", "package::tests::"),
                    ("index", "index::"), ("mod-lock", "mod_lock::tests::"),
                    ("upgrade", "upgrade::tests::"), ("provenance", "provenance::"),
                    ("runtime", "runtime::tests::"), ("runtime-plan", "runtime_plan::tests::"))
            if key == KEY:
                suites = (("abi", ""), *suites)
            for name, scope in suites:
                executable = executables["cm_abi" if name == "abi" else "cm_runtime"]
                args = [executable, *([scope] if scope else []), "--test-threads=1"]
                try:
                    report["gates"][name + "_tests"] = {"status": "pass",
                        "passed": passed_tests(run("library-" + name + "-tests", args, 180))}
                except RuntimeError as error:
                    report["gates"][name + "_tests"] = {"status": "failed", "error": str(error)}
            if any(pe_fixture(Path(row["path"]).read_bytes(), False, expected_machine=machine) !=
                    {key: value for key, value in row.items() if key != "path"} for row in tools.values()):
                raise RuntimeError("Native library tools changed")
            if (host.manifest_digest(host.manifest(tree)) != provenance["host_manifest_sha256"] or
                    {row["path"]: row["sha256"] for row in host.cm_manifest(root)} != report["source_sha256"]):
                raise RuntimeError("Library source inputs changed during compilation")
            if report["gates"]["format"] != "pass":
                raise RuntimeError("Source requires the hosted formatting patch")
            if any(isinstance(value, dict) and value.get("status") != "pass" for value in report["gates"].values()):
                raise RuntimeError("Actual library test failures; see the individual suite logs")
            report.update(status="pass", tools_unchanged=True)
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        name = ("windows-x64-host-package.json" if package else "windows-x64-host-audit.json" if audit else
            "windows-x64-host-tests.json" if group else "windows-runtime-library.json")
        (logs / name).write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


def self_check():
    assert host_test_group(KEY, "runtime-library") is None
    assert host_test_group("windows-x64", "host-unit") == "unit"
    assert host_test_group("windows-x64", "host-integration") == "integration"
    for key, stage in ((KEY, "host-unit"), ("windows-x64", "native-host"), ("windows-x64", "isolation-availability"),
            ("windows-x64", X64_HOST_PACKAGE_STAGE)):
        try:
            host_test_group(key, stage)
        except RuntimeError:
            pass
        else:
            raise AssertionError("An unrelated stage reached x64 Host tests")
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory) / "source"
        formatted = Path(directory) / "formatted"
        for tree, text in ((root, "fn main(){}\n"), (formatted, "fn main() {}\n")):
            (tree / "crates/cm/src").mkdir(parents=True)
            (tree / "crates/cm/src/lib.rs").write_text(text, encoding="utf-8")
        patch = formatting_patch(root, formatted)
        assert patch.startswith("--- a/crates/cm/src/lib.rs\n+++ b/crates/cm/src/lib.rs\n")
        assert "-fn main(){}\n+fn main() {}\n" in patch
    assert passed_tests("test result: ok. 17 passed; 0 failed; 2 ignored; 0 measured\n") == 17
    for text in ("", "test result: ok. 0 passed; 0 failed;", "test result: ok. 1 passed; 1 failed;",
            "test result: ok. 1 passed; 0 failed;\ntest result: ok. 1 passed; 0 failed;"):
        try:
            passed_tests(text)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Empty, failed or ambiguous test result accepted")
    script = ("import os, host, linux_ci\nfrom pathlib import Path\n"
        "assert host.TARGET == os.environ['CM_TARGET']\n"
        "try:\n linux_ci.load_config(Path.cwd())\n"
        "except RuntimeError as error:\n assert 'Unsupported native GNU Linux target' in str(error)\n"
        "else:\n raise AssertionError('Windows must not enter Linux production phases')\n")
    root = Path(__file__).resolve().parents[2]
    for key, target_triple in ((KEY, TARGET), ("windows-x64", "x86_64-pc-windows-msvc")):
        result = subprocess.run([sys.executable, "-B", "-c", script], cwd=root,
            env={**os.environ, "CM_TARGET": target_triple, "CM_PLATFORM": key, "PYTHONPATH": str(root / "ci/scripts")},
            capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stderr
    print("Windows actual library gate self-check: nonempty results and Linux execution guard passed")


if __name__ == "__main__":
    main()
