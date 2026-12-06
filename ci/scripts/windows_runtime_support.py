#!/usr/bin/env python3
"""Seal the runtime files and terminal helper absent from the original ARM64 Host build."""
import os
from pathlib import Path
import shutil
import tempfile

import ci_progress
import host
import record_run
import windows_host_preflight as windows
import windows_host_tui as tui
from windows_x64_preflight import authority

STAGE = "native-runtime-support"
DOMAIN = "cm.windows-runtime-support.v1"
SUPPORT_FILES = ("cm-host.json", "cm-runtime-files.json", "codex-package.json", "dependency-inventory.json",
    "codex-path/rg.exe", "licenses/codex-LICENSE", "licenses/codex-NOTICE",
    "licenses/ripgrep-LICENSE-MIT", "licenses/ripgrep-UNLICENSE")


def copy_file(source, destination):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)


def assemble(support, bundle, destination, expected):
    if {row["path"] for row in windows.files(support)} != set(SUPPORT_FILES):
        raise RuntimeError("Unexpected runtime support inventory")
    destination.mkdir()
    for name in SUPPORT_FILES:
        copy_file(support / name, destination / name)
    for name, path in zip(windows.BINS, tui.PACKAGE_PATHS, strict=True):
        copy_file(bundle / "bin" / name, destination / path)
    if windows.files(destination) != expected:
        raise RuntimeError("Reassembled runtime differs from its exact receipt")


def restore_terminal(previous, receipt, bridge, inputs):
    source = previous / bridge.name
    terminal = {**inputs, "bridge": windows.host_binary_pe(source)}
    if receipt.get("terminal_fixture") != terminal:
        raise RuntimeError("Sealed terminal fixture source, compiler or executable differs")
    copy_file(source, bridge)
    if host.sha(bridge) != terminal["bridge"]["sha256"]:
        raise RuntimeError("Restored terminal fixture bytes changed")
    return terminal


def main():
    entry = record_run.require_hosted_worker(enabled=False)
    runner = Path(os.environ["RUNNER_TEMP"]).resolve()
    authority(host.read(runner / "cm-worker-preflight.json"), entry, os.environ, key=windows.KEY)
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_HOST_ORIGIN"))
    previous_origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_RUNTIME_ORIGIN"))
    if (os.environ["CM_PREFLIGHT_STAGE"] != STAGE or Path(os.environ["CM_SOURCE_DIR"]).resolve() != tui.ROOT
            or not logs.is_relative_to(runner) or not origin
            or any(os.environ.get(name) for name in ("CM_PREFLIGHT_NATIVE_ORIGIN", "CM_PREFLIGHT_MOD_ORIGIN",
                "CM_PREFLIGHT_HOST_TESTS"))):
        raise RuntimeError("Runtime support requires its reviewed stage and one sealed Host")
    identity = {"source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "request_id": os.environ["CM_REQUEST_ID"], "job": "native-preflight",
        "repository": os.environ["GITHUB_REPOSITORY"], "source_repository": "DSLZL/CM", "target": windows.TARGET}
    report = {"schema_version": 1, "status": "running", "stage": STAGE, "origin": identity,
        "host_origin": origin, "host_builds": 0, "mod_builds": 0, "cache_writes": 0,
        "terminal_fixture_compilations": 0, "terminal_fixture_origin": previous_origin, "isolated_consumer": "not_run"}

    def run(label, args, timeout, *, cwd, env=None):
        previous = Path.cwd()
        try:
            os.chdir(cwd)
            result = ci_progress.run(logs, label, [str(arg) for arg in args], timeout, env=env)
        finally:
            os.chdir(previous)
        if result.returncode:
            raise RuntimeError(label + " failed; see " + label + ".log")
        return (logs / (label + ".log")).read_text(encoding="utf-8")

    try:
        with windows.host_workspace(report) as work:
            bundle, sealed, report["host_job"] = windows.restore(origin, work)
            if previous_origin:
                previous, previous_receipt, report["terminal_fixture_job"] = windows.restore(
                    previous_origin, work, "runtime-support")
            os.environ.pop("CM_POLICY_TOKEN", None)
            binaries = {name: windows.host_binary_pe(bundle / "bin" / name) for name in windows.BINS}
            package, report["runtime_package"] = tui.package_host(work, bundle, sealed["identity"], binaries, logs, run)
            runtime = windows.files(package)
            if {row["path"] for row in runtime} != {*SUPPORT_FILES, *tui.PACKAGE_PATHS}:
                raise RuntimeError("Unexpected runtime package members")
            output = work / "runtime-support"
            support = output / "support"
            for name in SUPPORT_FILES:
                copy_file(package / name, support / name)
            if any((support / name).stat().st_nlink != 1 for name in SUPPORT_FILES):
                raise RuntimeError("The runtime support inputs must be independent regular files")

            bridge = output / "windows-host-tui.exe"
            compiler = Path(os.environ["VCToolsInstallDir"]) / "bin/Hostarm64/arm64/cl.exe"
            source = tui.ROOT / "fixtures/native-loader/windows-host-tui.c"
            inputs = {"source_sha256": host.sha(source), "compiler": windows.host_binary_pe(compiler),
                "compiler_version": os.environ.get("VCToolsVersion")}
            if previous_origin:
                with ci_progress.stage("reuse-sealed-terminal-fixture"):
                    terminal = restore_terminal(previous, previous_receipt, bridge, inputs)
            else:
                run("runtime-support-terminal-build", [compiler, "/nologo", "/std:c17", "/O2", "/W4", "/WX", "/utf-8",
                    f"/Fe:{bridge}", source], 60, cwd=work)
                terminal = {**inputs, "bridge": windows.host_binary_pe(bridge)}
                report["terminal_fixture_compilations"] = 1
            report["terminal_fixture"] = terminal

            rebuilt = work / "reassembled"
            assemble(support, bundle, rebuilt, runtime)
            env = tui.child_environment(work, work / "unused-profile")
            cli = rebuilt / tui.PACKAGE_PATHS[0]
            verified = host.verify_binary(cli, sealed["identity"],
                env=env | {"CODEX_HOME": env["USERPROFILE"], "CODEX_SQLITE_HOME": env["USERPROFILE"]})
            if verified != binaries[windows.BINS[0]]["sha256"] or windows.files(rebuilt) != runtime:
                raise RuntimeError("Reassembly or Host verification changed the sealed inputs")
            report.update(reassembly_verified=True, runtime_files=runtime, executable_sha256=verified,
                host_id=sealed["identity"]["host_build_id"])
            host.write(output / "build.json", {"schema_version": 1, "domain": DOMAIN, "origin": identity,
                "host_origin": origin, "host_id": report["host_id"], "executable_sha256": verified,
                "runtime_files": runtime, "runtime_inventory_sha256": report["runtime_package"]["runtime_inventory_sha256"],
                "terminal_fixture": terminal, "terminal_fixture_origin": previous_origin, "files": windows.files(output)})
            report["sealed_files"] = windows.files(output)
            output.rename(runner / "cm-windows-arm64-runtime-support")
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-runtime-support.json", report)


def self_check():
    record_run.require_hosted_linux()
    from unittest.mock import patch

    with tempfile.TemporaryDirectory() as path:
        root = Path(path)
        support, bundle = root / "support", root / "bundle"
        for name in SUPPORT_FILES:
            file = support / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(name.encode())
        (bundle / "bin").mkdir(parents=True)
        for name in windows.BINS:
            (bundle / "bin" / name).write_bytes(name.encode())
        expected = windows.files(support)
        destinations = dict(zip(windows.BINS, tui.PACKAGE_PATHS, strict=True))
        expected.extend({**row, "path": destinations[Path(row["path"]).name]} for row in windows.files(bundle))
        expected.sort(key=lambda row: row["path"])
        assemble(support, bundle, root / "assembled", expected)
        (bundle / "bin" / windows.BINS[0]).write_bytes(b"different")
        try:
            assemble(support, bundle, root / "changed", expected)
        except RuntimeError as error:
            assert "Reassembled runtime differs" in str(error)
        else:
            raise AssertionError("Changed Host bytes passed runtime reassembly")
        old = root / "windows-host-tui.exe"
        old.write_bytes(b"sealed bridge")
        bridge = root / "restored" / old.name
        fixture_pe = {"sha256": host.sha(old)}
        recipe = {"source_sha256": "original-source", "compiler": {"sha256": "original-compiler"},
            "compiler_version": "fixture"}
        receipt = {"terminal_fixture": {**recipe, "bridge": fixture_pe}}
        with patch.object(windows, "host_binary_pe", return_value=fixture_pe):
            assert restore_terminal(root, receipt, bridge, recipe) == receipt["terminal_fixture"]
            assert bridge.read_bytes() == old.read_bytes()
            try:
                restore_terminal(root, receipt, bridge, {**recipe, "source_sha256": "changed-source"})
            except RuntimeError:
                pass
            else:
                raise AssertionError("A changed bridge source accepted the previous terminal fixture")


if __name__ == "__main__":
    main()
