#!/usr/bin/env python3
"""Sealed native Windows Host build candidate; product qualification stays separate."""
from contextlib import ExitStack, contextmanager
import hashlib
import inspect
import json
import mmap
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import zipfile

import ci_progress
import host
import record_run
import windows_native_inputs as native
import worker_policy
from windows_runtime_preflight import GIT_CONFIG, X64_HOST_TEST_GROUPS, host_test_group
from windows_x64_preflight import HOST_PE_MAXIMUM, authority, pe_fixture

KEY, TARGET = native.KEY, native.TARGET
BINS = ("codex.exe", "codex-code-mode-host.exe", "codex-command-runner.exe", "codex-windows-sandbox-setup.exe")
PACKAGES = ("codex-cli", "codex-code-mode-host", "cm-abi", "cm-runtime", "cm-sdk", "cm-host-adapter")
# Cargo's explicit --doc ignores the two upstream libraries' doctest = false.
DOC_PACKAGES = ("cm-abi", "cm-host-adapter", "cm-runtime", "cm-sdk")
HOST_TEST_OPTIONS = {"unit": ("--lib", "--bins"), "integration": ("--test", "*"), "doc": ("--doc",)}
HOST_TEST_PHASES = tuple("host-test-" + group for group in HOST_TEST_OPTIONS)
X64_HOST_TEST_PACKAGES = tuple(name for name in PACKAGES if name != "cm-runtime")
X64_DEFERRED_TESTS = {
    "unit": "cm_host_identity::tests::embedded_identity_is_complete",
    "integration": "sandbox_fetches_and_enforces_cloud_managed_permission_profile",
}
LEGACY_TEST_RUNNER_SHA256 = "a6672506ea968f21caaf45fc8ba77a96ad96e7454350bcc7ad90e526793efd37"
SCHEMA_CHECKS = ("g03-host-early-fmt", "g06-fixture-early-fmt", "g03-protocol-schema-0",
    "g03-protocol-schema-1", "g03-config-schema", "g03-protocol-contract-tests")
NATIVE_FILES = ("protoc.exe", "sccache.exe", "ninja.exe", "v8.gz", "v8.rs", "gh.exe")
PROTOC_CHECKS = ("native-cmake-version", "native-ninja-version",
    *("protoc-" + source + "-" + phase for source in ("protobuf", "absl")
        for phase in ("init", "fetch", "checkout", "identity")),
    "native-protoc-configure", "native-protoc-upb-input", "native-protoc-build",
    "native-built-protoc-version", "native-built-protoc-descriptor",
    "protoc-protobuf-pristine", "protoc-absl-pristine")
MAXIMUM = 2 * 1024 ** 3
PE_MAXIMUM = 256 * 1024 ** 2
SCCACHE_SHA = "205d613fa74a9a0525e41a5ace77b1c71907d5bd4a5e668bad79111776829290"


def host_test_selection(value):
    if not value:
        return None
    group, separator, package = value.partition(":")
    if group in HOST_TEST_OPTIONS:
        eligible = DOC_PACKAGES if group == "doc" else PACKAGES
        if separator and package not in eligible:
            raise RuntimeError(f"Unknown package for Host {group} tests: {package}")
        return group, (package,) if separator else eligible, ()
    targets = value.split(",")
    if len(targets) != len(set(targets)) or any(not re.fullmatch(r"[a-z][a-z0-9_-]*", name) for name in targets):
        raise RuntimeError("Select a Host test group, optionally with its package, or unique codex-cli integration targets")
    return "integration", ("codex-cli",), targets


def recipes(selection=None, *, legacy=False, target=TARGET):
    common = ["--locked", "--target", target, "--profile", "dev-small", "-j", "2"]

    def cargo_packages(names):
        return [arg for name in sorted(names) for arg in ("-p", name)]

    packages = cargo_packages(PACKAGES)
    extra = [arg for name in ("codex-app-server", "codex-core", "codex-tui") for arg in ("-p", name)]
    runner = f'target.{target}.runner=["python", "-P", "-B", "-m", "windows_host_preflight", "--host-test-runner"]'

    def test(names, options):
        return ["cargo", "test", "--no-fail-fast", "--config", runner, *common, *cargo_packages(names),
            *options, "--", "--test-threads=1"]

    formatting = ["cargo", "fmt", *packages, *extra, "-p", "codex-windows-sandbox", "--", "--check"]
    helpers = ["cargo", "build", *common, "-p", "codex-windows-sandbox",
        "--bin", "codex-command-runner", "--bin", "codex-windows-sandbox-setup"]
    if selection:
        group, names, targets = selection
        options = [arg for name in targets for arg in ("--test", name)] if targets else HOST_TEST_OPTIONS[group]
        return {"host-fmt": formatting, "helper-build": helpers, "host-test-" + group: test(names, options)}
    if legacy:
        tests = {"host-test": test(PACKAGES, ())}
    else:
        tests = {"host-test-" + group: test(DOC_PACKAGES if group == "doc" else PACKAGES, options)
            for group, options in HOST_TEST_OPTIONS.items()}
        # The original cargo test compiled examples in addition to its executable suites.
        tests["host-build-examples"] = ["cargo", "build", *common, *packages, "--examples"]
    return {
        "host-fmt": formatting,
        "helper-clippy": ["cargo", "clippy", *common, "-p", "codex-windows-sandbox", "--bins", "--", "-D", "warnings"],
        "helper-build": helpers,
        "host-clippy": ["cargo", "clippy", *common, *packages, *extra, "--all-targets", "--", "-D", "warnings"],
        **tests,
        "host-build": ["cargo", "build", *common, *packages],
    }


def quality_commands(quality):
    return recipes(legacy=isinstance(quality, dict) and "host-test" in quality)


def locked_file_users(path):
    import ctypes
    from ctypes import wintypes as win

    class ProcessIdentity(ctypes.Structure):
        _fields_ = [("pid", win.DWORD), ("created", win.FILETIME)]

    class ProcessInfo(ctypes.Structure):
        _fields_ = [("process", ProcessIdentity), ("name", win.WCHAR * 256),
            ("service", win.WCHAR * 64), ("app_type", ctypes.c_int), ("app_status", win.DWORD),
            ("session_id", win.DWORD), ("restartable", win.BOOL)]

    try:
        manager = ctypes.WinDLL("Rstrtmgr.dll", winmode=0x800)
        session = win.DWORD()
        code = manager.RmStartSession(ctypes.byref(session), 0, ctypes.create_unicode_buffer(33))
        if code:
            return {"operation": "RmStartSession", "winerror": code}
        try:
            paths = (win.LPCWSTR * 1)(str(path))
            code = manager.RmRegisterResources(session, 1, paths, 0, None, 0, None)
            if code:
                return {"operation": "RmRegisterResources", "winerror": code}
            holders = (ProcessInfo * 32)()
            needed, count, reboot = win.UINT(), win.UINT(len(holders)), win.DWORD()
            code = manager.RmGetList(session, ctypes.byref(needed), ctypes.byref(count), holders, ctypes.byref(reboot))
            if code:
                return {"operation": "RmGetList", "winerror": code, "processes_needed": needed.value}
            return {"processes": [{"pid": holder.process.pid, "name": holder.name}
                for holder in holders[:count.value]]}
        finally:
            manager.RmEndSession(session)
    except (OSError, AttributeError, ctypes.ArgumentError) as error:
        return {"error": repr(error)}


def stop_x64_test_cli(executable):
    info = executable.lstat()
    if (not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400
            or executable.resolve(strict=True) != executable):
        raise RuntimeError("Expected the original native test CLI path")
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    # Keep the handle open while matching the image and waiting for its process to exit.
    script = r"""
$ErrorActionPreference = 'Stop'
foreach ($process in [Diagnostics.Process]::GetProcessesByName('codex')) {
    try {
        try {
            $null = $process.SafeHandle
            $image = $process.MainModule.FileName
        } catch {
            continue
        }
        if (![string]::Equals($image, $env:CM_TEST_CLI_IMAGE, [StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        try { $process.Kill() } catch { if (!$process.HasExited) { throw } }
        if (!$process.WaitForExit(5000)) { throw "Test CLI $($process.Id) did not exit" }
        $process.Id
    } finally {
        $process.Dispose()
    }
}
"""
    result = subprocess.run([powershell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script],
        env={**os.environ, "CM_TEST_CLI_IMAGE": str(executable)}, capture_output=True, text=True,
        encoding="utf-8", errors="replace", timeout=20, check=False)
    if result.returncode:
        raise RuntimeError(f"Could not stop the test CLI: {result.stderr.strip()}")
    return [int(pid) for pid in result.stdout.split()]


@contextmanager
def host_workspace(report, *, x64_integration=False):
    directory = tempfile.TemporaryDirectory(prefix="cm-host-", dir=os.environ["RUNNER_TEMP"])
    root = Path(directory.name).resolve()
    cli = root / "t" / native.X64_TARGET / "dev-small" / BINS[0] if x64_integration else None
    try:
        yield root
    finally:
        work_error = sys.exception()
        cleanup = report["workspace_cleanup"] = {"attempts": 0, "sharing_violations": 0}
        # Windows can deny deletion until the final handle is closed.
        for delay in (1, 2, 4, 8, 15, 30, None):
            cleanup["attempts"] += 1
            try:
                directory.cleanup()
            except OSError as error:
                winerror = getattr(error, "winerror", None)
                test_cli_locked = (cli is not None and winerror in (5, 32)
                    and error.filename and Path(error.filename) == cli)
                if test_cli_locked and "test_cli" not in cleanup:
                    # Detached integration fixtures can keep the compiled CLI mapped after Cargo exits.
                    cleanup["test_cli"] = {"path": str(cli)}
                    try:
                        cleanup["test_cli"]["stopped_pids"] = stop_x64_test_cli(cli)
                    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as stop_error:
                        cleanup["test_cli"]["error"] = repr(stop_error)
                if winerror == 32:
                    cleanup["sharing_violations"] += 1
                    cleanup["locked_path"] = error.filename
                if delay is not None and (winerror == 32 or test_cli_locked):
                    time.sleep(delay)
                    continue
                cleanup.update(status="failed", winerror=winerror, path=error.filename, error=repr(error))
                if ((winerror == 32 or test_cli_locked) and os.name == "nt" and error.filename
                        and Path(error.filename).is_relative_to(directory.name)):
                    cleanup["file_users"] = locked_file_users(error.filename)
                if work_error is None:
                    raise
                work_error.add_note("Host workspace cleanup failed: " + repr(error))
            else:
                cleanup["status"] = "pass"
            break


def check_native_workspace_cleanup():
    from unittest.mock import patch

    probe = {}
    with ExitStack() as files, patch.object(time, "sleep") as pause:
        with host_workspace(probe) as temp:
            file = files.enter_context((temp / "held.tmp").open("xb"))

            def release(_delay):
                probe["file_users"] = locked_file_users(file.name)
                file.close()

            pause.side_effect = release
    cleanup = probe["workspace_cleanup"]
    if cleanup["attempts"] != 2 or cleanup["sharing_violations"] != 1 or temp.exists():
        raise RuntimeError("Host cleanup control did not observe and recover from a native sharing violation")
    return {**cleanup, "file_users": probe["file_users"], "holding_pid": os.getpid()}


def materialize_host_cli(executable):
    # Cargo hard-links its outputs; the Windows package preflight requires a single link.
    info = executable.lstat()
    if not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise RuntimeError("Host CLI output must be a regular non-reparse file")
    if info.st_nlink == 1:
        return None
    digest = host.sha(executable)
    with tempfile.TemporaryDirectory(dir=executable.parent) as directory:
        copy = Path(directory) / executable.name
        shutil.copyfile(executable, copy)
        if copy.stat().st_nlink != 1 or host.sha(copy) != digest:
            raise RuntimeError("Independent Host CLI output differs from Cargo output")
        copy.replace(executable)
    return {"links_before": info.st_nlink, "links_after": 1, "sha256": digest}


def host_test_runner(command):
    entry = record_run.require_hosted_worker(enabled=False)
    if entry["key"] != KEY or os.environ.get("CM_PREFLIGHT_STAGE") != "native-host" or not command:
        raise RuntimeError("Host test runner requires a Windows ARM64 Host test command")
    cli = Path(os.environ["CARGO_TARGET_DIR"]) / TARGET / "dev-small" / BINS[0]
    cli_optional = os.environ.get("CM_HOST_TEST_CLI_REQUIRED") == "0"
    materialized = materialize_host_cli(cli) if not cli_optional or os.path.lexists(cli) else None
    if materialized is not None:
        print(json.dumps({"host_test_cli_materialized": materialized}), flush=True)
    # The Host driver removes the directories after Cargo exits and records any remaining locks.
    temp = Path(tempfile.mkdtemp(dir=os.environ["TEMP"], prefix="t-"))
    print(json.dumps({"host_test_workspace": {"executable": Path(command[0]).name, "name": temp.name}}), flush=True)
    env = {**os.environ, "TEMP": str(temp), "TMP": str(temp)}
    return subprocess.run(command, check=False, env=env).returncode


def host_binary_pe(path, *, machine=0xAA64):
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400
            or not 128 <= info.st_size <= HOST_PE_MAXIMUM):
        raise RuntimeError(f"Expected a regular bounded Host executable: {path.name} ({info.st_size} bytes)")
    try:
        with path.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
            return pe_fixture(data, False, expected_machine=machine, maximum_bytes=HOST_PE_MAXIMUM)
    except RuntimeError as error:
        raise RuntimeError(f"Host executable {path.name} ({info.st_size} bytes): {error}") from error


def x64_host_test_runner(command):
    entry = record_run.require_hosted_worker(enabled=False)
    group = host_test_group(entry["key"], os.environ.get("CM_PREFLIGHT_STAGE"))
    if not group or entry["target"] != native.X64_TARGET or not command:
        raise RuntimeError("Expected a Windows x64 Host test command")
    binaries = Path(os.environ["CARGO_TARGET_DIR"]).resolve() / native.X64_TARGET / "dev-small"
    executable = Path(command[0]).resolve(strict=True)
    if not executable.is_relative_to(binaries):
        raise RuntimeError("Host test executable must come from the current native Cargo target")
    if group == "integration":
        materialize_host_cli(binaries / BINS[0])
    print(json.dumps({"test_executable": executable.name, **host_binary_pe(executable, machine=0x8664)}),
        flush=True)
    temp = tempfile.mkdtemp(dir=os.environ["TEMP"], prefix="t-")
    return subprocess.run(command, check=False, env={**os.environ, "TEMP": temp, "TMP": temp}).returncode


def x64_test_recipes(group):
    commands = recipes((group, X64_HOST_TEST_PACKAGES, ()), target=native.X64_TARGET)
    # The product identity and real sandbox cases require the product qualification environment.
    commands["host-test-" + group].extend(("--skip", X64_DEFERRED_TESTS[group]))
    return commands


def x64_host_environment(root, temp, logs, report, tools):
    from distribution_provenance import verifier

    if any(name in os.environ for name in ("CM_NATIVE_PROTOC", "CM_DISTRIBUTION_GH_SHA256", "LIBSQLITE3_FLAGS")):
        raise RuntimeError("Native Host builds forbid unregistered native input overrides")
    protoc_inputs = report["protoc_replacement"] = {}
    native.prepare_win64_protoc(temp, protoc_inputs)
    protoc = native.verified_protoc(temp, report, machine=0x8664)
    v8 = host.resolve_v8(root, native.X64_TARGET)
    clang = Path(shutil.which("clang-cl.exe") or "")
    if not clang.is_absolute() or not clang.is_file():
        raise RuntimeError("Native Host builds require x64 clang-cl")
    tools["clang-cl"] = {"path": str(clang), **host_binary_pe(clang, machine=0x8664)}
    with ci_progress.stage("host-native-distribution-verifier"):
        verified = verifier(root, logs)
    gh = Path(os.environ["RUNNER_TEMP"]) / "cm-distribution-verifier/gh.exe"
    if host_binary_pe(gh, machine=0x8664)["sha256"] != verified["sha256"]:
        raise RuntimeError("Native Host distribution verifier differs")
    report["distribution_verifier"] = verified
    report["native_inputs_sha256"] = {str(path): host.sha(Path(path)) for path in (*v8.values(), protoc, gh)}
    home = temp / "codex-home"
    home.mkdir()
    return {**os.environ, **v8, "CM_NATIVE_PROTOC": str(protoc), "CM_DISTRIBUTION_GH_SHA256": verified["sha256"],
        "CC": str(clang), "CXX": str(clang), "LIBSQLITE3_FLAGS": "SQLITE_DISABLE_INTRINSIC",
        "CODEX_HOME": str(home), "PYTHONPATH": str(root / "ci/scripts")}


def verify_x64_host_inputs(root, logs, report, tools):
    host.verify_sources(root, logs)
    if (any(host.sha(Path(path)) != digest for path, digest in report["native_inputs_sha256"].items())
            or any(host.sha(Path(row["path"])) != row["sha256"] for row in tools.values())):
        raise RuntimeError("Native Host inputs changed during execution")


def x64_host_tests(root, temp, logs, report, tools, run, group):
    env = x64_host_environment(root, temp, logs, report, tools)
    report["host_test_packages"] = X64_HOST_TEST_PACKAGES
    report["deferred_tests"] = {X64_DEFERRED_TESTS[group]: "not_run"}
    for label, command in x64_test_recipes(group).items():
        output = run(label, command, 9000, cwd=root / host.HOST / "codex-rs", env=env)
    counts = re.findall(r"^test result: ok\. ([0-9]+) passed; 0 failed; ([0-9]+) ignored;", output, re.M)
    passed = sum(int(count) for count, _ in counts)
    if not passed:
        raise RuntimeError("The native Host test group did not execute any tests")
    verify_x64_host_inputs(root, logs, report, tools)
    report.update(tests_passed=passed, tests_ignored=sum(int(count) for _, count in counts), source_inputs_unchanged=True)


def x64_validation_support(root, temp, report, cl, run, identity):
    from windows_isolation_preflight import compile_profile_probe

    support = temp / "validation-support"
    support.mkdir()
    source = root / "fixtures/native-loader/windows-host-tui.c"
    bridge = support / "windows-host-tui.exe"
    run("host-package-terminal-bridge", [cl, "/nologo", "/std:c17", "/O2", "/W4", "/WX", "/utf-8",
        "/Fo" + str(temp / "windows-host-tui.obj"), "/Fe" + str(bridge), source], 60, cwd=temp)
    profile = compile_profile_probe(root, temp, cl, report, run, machine=0x8664)
    shutil.copyfile(profile, support / profile.name)
    receipt = {"schema_version": 1, "domain": "cm.windows-x64-validation-support.v1",
        "host_build_id": identity["host_build_id"], "target": native.X64_TARGET,
        "terminal_source_sha256": host.sha(source), "terminal_bridge": host_binary_pe(bridge, machine=0x8664),
        "profile_probe_sources": report["profile_probe_sources"], "profile_probe": report["native_profile_probe"],
        "files": files(support), **{name: report[name] for name in ("source_sha", "workflow_sha", "run_id", "run_attempt")}}
    host.write(support / "build.json", receipt)
    support.rename(Path(os.environ["RUNNER_TEMP"]) / "cm-windows-x64-validation-support")
    return receipt


def x64_host_plan(root, logs, report, tools, run, cfg, env):
    target = native.X64_TARGET
    tree = root / host.HOST
    pin = host.target_pin(root)
    provenance = host.verify_sources(root, logs)
    recipe = recipes(target=target)
    commands = {phase: recipe[phase] for phase in ("helper-build", "host-build")}
    profiles = {name: cfg[name] for name in ("build_profile", "test_profile", "clippy_profile")}
    if profiles["build_profile"] != "dev-small":
        raise RuntimeError("Native x64 Host package requires the reviewed build profile")
    versions = {name: run("host-package-" + name + "-version", [tools[name]["path"], "-Vv"]).strip()
        for name in ("rustc", "cargo")}
    if any("host: " + target not in version.splitlines() for version in versions.values()):
        raise RuntimeError("Native x64 Host package requires the native Rust toolchain")
    native_inputs = report["native_inputs_sha256"]
    inputs = {"source": provenance["host_manifest_sha256"], "cm_inputs": host.manifest_digest(host.product_manifest(root)),
        "lock": provenance["host_lock_sha256"], "target": target,
        "toolchain": {"declared": cfg["rust_toolchain"], **versions}, "profiles": profiles,
        "units": [{"id": "host", "packages": list(PACKAGES)}, {"id": "windows-helper",
            "packages": ["codex-windows-sandbox"], "binaries": list(BINS[2:])}],
        "flags": {name: env[name] for name in ("RUSTFLAGS", "CARGO_INCREMENTAL", "LIBSQLITE3_FLAGS")},
        "cargo_configuration": {".cargo/config.toml": host.sha(tree / "codex-rs/.cargo/config.toml")},
        "native_tools": {name: {key: value for key, value in row.items() if key != "path"} for name, row in tools.items()},
        "native": {"image": {name: report["environment"][name] for name in
            ("ImageOS", "ImageVersion", "VCToolsVersion", "WindowsSDKVersion")},
            "inputs_sha256": {name: native_inputs[env[name]] for name in
                ("RUSTY_V8_ARCHIVE", "RUSTY_V8_SRC_BINDING_PATH", "CM_NATIVE_PROTOC")},
            "distribution_verifier_sha256": env["CM_DISTRIBUTION_GH_SHA256"]},
        "helper": {"package": "codex-windows-sandbox", "binaries": list(BINS[2:]), "commands": commands}}
    inputs["runtime_hooks"] = host.hook_map(root, inputs)
    protocol = host.manifest_digest(host.manifest(tree / pin["protocol_source"]))
    return host.build_identity(pin, inputs, protocol), commands


def x64_host_package(root, temp, logs, report, tools, run, cfg):
    from windows_host_tui import package_prebuilt_host

    target = native.X64_TARGET
    tree = root / host.HOST
    env = x64_host_environment(root, temp, logs, report, tools)
    identity, commands = x64_host_plan(root, logs, report, tools, run, cfg, env)
    identity_path = logs / "host-identity.json"
    host.write(identity_path, identity)
    env["CM_HOST_IDENTITY_JSON"] = str(identity_path)
    for phase, command in commands.items():
        run(phase, [tools["cargo"]["path"], *command[1:]], 9000, cwd=tree / "codex-rs", env=env)
    built = Path(env["CARGO_TARGET_DIR"]) / target / cfg["build_profile"]
    binaries = {name: host_binary_pe(built / name, machine=0x8664) for name in BINS}
    package, evidence = package_prebuilt_host(temp, tree, built, identity, binaries, run, target=target)
    cli = package / "bin" / BINS[0]
    if host.verify_binary(cli, identity, env=env) != binaries[BINS[0]]["sha256"]:
        raise RuntimeError("Packaged Host CLI differs from its build")
    version = run("host-package-cli-version", [cli, "--version"], cwd=temp, env=env).strip()
    if not version.startswith("codex-cli "):
        raise RuntimeError("Packaged Host CLI version was not reported")
    managed_version = run("host-package-managed-launch",
        [cli, "cm", "--home", temp / "managed-profile", "launch", "--", "--version"], 90, cwd=temp, env=env).strip()
    if managed_version != version:
        raise RuntimeError("Managed launch did not run the packaged Host")
    report["validation_support"] = x64_validation_support(root, temp, report, tools["cl"]["path"], run, identity)
    verify_x64_host_inputs(root, logs, report, tools)
    output = Path(os.environ["RUNNER_TEMP"]) / "cm-windows-x64-package"
    output.mkdir()
    archive = Path(shutil.make_archive(str(output / "CM-windows-x64"), "zip", package))
    report.update(packaged_host="pass", host_build_id=identity["host_build_id"], cli_version=version,
        source_inputs_unchanged=True, binaries=binaries, runtime_package=evidence,
        package={"name": archive.name, "sha256": host.sha(archive), "bytes": archive.stat().st_size})


def restore_x64_host_package(origin, temp):
    repo, artifact, job = native_artifact(origin, "package", key="windows-x64")
    run, attempt = origin["run_id"], origin["run_attempt"]
    listing = worker_policy.api(f"repos/{repo}/actions/runs/{run}/artifacts?per_page=100")["artifacts"]
    name = f"cm-windows-x64-mechanisms-{run}-{attempt}"
    text, = [row for row in listing if row["name"] == name]
    worker_policy.artifact_binding(text, text["id"], name, text["digest"].removeprefix("sha256:"), run)
    with worker_policy.download_origin_archive(repo, text, temp / "producer-text.zip",
            maximum=16 * 1024 ** 2) as archive:
        producer = worker_policy.archive_json(archive, "windows-x64-host-package.json")
    expected = {"stage": "host-package", "target": native.X64_TARGET, "status": "pass", "packaged_host": "pass",
        "cache_mode": "none", **{name: origin[name] for name in ("source_sha", "workflow_sha", "run_id", "run_attempt")}}
    if any(producer.get(key) != value for key, value in expected.items()):
        raise RuntimeError("The portable package does not have the exact successful producer receipt")
    package = producer["package"]
    path = temp / "CM-windows-x64.zip"
    with worker_policy.download_origin_archive(repo, artifact, temp / "producer-package.zip",
            maximum=MAXIMUM) as archive:
        entry, = archive.infolist()
        if (entry.filename != path.name or entry.is_dir() or stat.S_IFMT(entry.external_attr >> 16)
                not in (0, stat.S_IFREG) or not 0 < entry.file_size == package["bytes"] <= MAXIMUM):
            raise RuntimeError("Unexpected portable package archive member")
        with archive.open(entry) as stream, path.open("xb") as output:
            shutil.copyfileobj(stream, output)
    if host.sha(path) != package["sha256"]:
        raise RuntimeError("Restored portable package differs from the producer")
    return path, producer, job


def x64_host_audit(root, temp, logs, report, tools, run, cfg, origin):
    from windows_host_tui import PACKAGE_PATHS
    from windows_runtime_support import SUPPORT_FILES

    report.update(host_origin=origin, host_builds=0, host_uploads=0, business_case_executions=0)
    with ci_progress.stage("host-audit-restore"):
        package, producer, job = restore_x64_host_package(origin, temp)
    report["producer_job"] = job
    env = x64_host_environment(root, temp, logs, report, tools)
    env.pop("CM_POLICY_TOKEN", None)
    identity, _ = x64_host_plan(root, logs, report, tools, run, cfg, env)
    expected = {*SUPPORT_FILES, *PACKAGE_PATHS}
    runtime = temp / "runtime"
    with ci_progress.stage("host-audit-runtime"), zipfile.ZipFile(package) as archive:
        names = [entry.filename for entry in archive.infolist() if not entry.is_dir()]
        dirs = {parent.as_posix() + "/" for name in expected for parent in PurePosixPath(name).parents
            if parent != PurePosixPath(".")}
        if len(names) != len(expected) or set(names) != expected or any(
                entry.filename not in dirs for entry in archive.infolist() if entry.is_dir()):
            raise RuntimeError("Unexpected restored Windows runtime inventory")
        extract(archive, runtime, kind="portable-package")
    index = runtime / "cm-runtime-files.json"
    inventory = host.read(index)["files"]
    if (host.sha(index) != producer["runtime_package"]["runtime_inventory_sha256"]
            or inventory != host.manifest(runtime, [runtime / name for name in expected - {index.name}])
            or identity != host.read(runtime / "cm-host.json")
            or identity["host_build_id"] != producer["host_build_id"]):
        raise RuntimeError("Restored runtime or current Host input closure differs")
    cli = runtime / "bin/codex.exe"
    verified = host.verify_binary(cli, identity, env=env)
    if verified != producer["binaries"][cli.name]["sha256"]:
        raise RuntimeError("Restored CLI differs from the exact producer")
    version = run("host-audit-managed-version", [cli, "cm", "--home", temp / "profile", "launch", "--", "--version"],
        90, cwd=temp, env=env).strip()
    if version != producer["cli_version"]:
        raise RuntimeError("Restored CLI reported a different version")
    verify_x64_host_inputs(root, logs, report, tools)
    host.write(logs / "host-identity.json", identity)
    report.update(host_build_id=identity["host_build_id"], package=producer["package"], cli_version=version,
        executable_sha256=verified, source_inputs_unchanged=True, reused_host=True)


def files(directory):
    result = []
    for path in sorted(directory.rglob("*")):
        attributes = path.lstat()
        if stat.S_ISDIR(attributes.st_mode) and not getattr(attributes, "st_file_attributes", 0) & 0x400:
            continue
        if not stat.S_ISREG(attributes.st_mode) or getattr(attributes, "st_file_attributes", 0) & 0x400:
            raise RuntimeError("Host build material must be a regular non-reparse file: " + str(path))
        result.append({"path": path.relative_to(directory).as_posix(), "size": attributes.st_size, "sha256": host.sha(path)})
    return result


def archive_path(name, *, kind="host-build"):
    path = PurePosixPath(name)
    reserved = {"CON", "PRN", "AUX", "NUL", *(prefix + str(n) for prefix in ("COM", "LPT") for n in range(1, 10))}
    roots = {"product-mods": ("a", "b", "c"), "state-mods": ("v1", "compatible", "v2"),
        "portable-package": ("bin", "codex-path", "codex-resources", "licenses", "cm-host.json", "cm-runtime-files.json",
            "codex-package.json", "dependency-inventory.json"),
        "runtime-support": ("support", "windows-host-tui.exe"),
        "isolation-helper": ("psec-probe.exe", "SDK-LICENSE", "windows-profile-probe.exe")}.get(
        kind, ("bin", "native", "quality", "materials", "generated"))
    if (not name or path.is_absolute() or path.as_posix() != name or len(name) > 240
            or any(not part or part in (".", "..") or part != part.rstrip(" .")
                or any(char in part for char in '\\:*?"<>|') or any(ord(char) < 32 for char in part)
                or part.split(".")[0].upper() in reserved for part in path.parts)
            or (name != "build.json" and path.parts[0] not in roots)
            or (path.parts[0] == "generated" and name != "generated/codex-rs/core/config.schema.json"
                and name not in ("generated", "generated/codex-rs", "generated/codex-rs/core",
                    "generated/codex-rs/app-server-protocol", "generated/codex-rs/app-server-protocol/schema")
                and not name.startswith("generated/codex-rs/app-server-protocol/schema/"))):
        raise RuntimeError("Invalid Windows Host archive path: " + repr(name))
    return path


def extract(archive, destination, *, kind="host-build"):
    if destination.exists():
        raise RuntimeError("Host restore destination must be fresh")
    members, seen, total = archive.infolist(), set(), 0
    if not 1 <= len(members) <= 8192:
        raise RuntimeError("Host archive inventory exceeds its bound")
    for row in members:
        name = row.filename.removesuffix("/") if row.is_dir() else row.filename
        archive_path(name, kind=kind)
        key = name.casefold()
        file_kind = (row.external_attr >> 16) & 0o170000
        if key in seen or file_kind not in ((0, 0o040000) if row.is_dir() else (0, 0o100000)):
            raise RuntimeError("Duplicate, aliased or special Host archive member")
        seen.add(key)
        total += row.file_size
        executable = name.startswith(("bin/", "native/")) or (kind == "portable-package" and name.endswith(".exe"))
        limit = HOST_PE_MAXIMUM if executable else 16 * 1024 ** 2
        if not 0 <= row.file_size <= limit or total > MAXIMUM:
            raise RuntimeError("Host archive bytes exceed their bound")
    destination.mkdir()
    for row in members:
        path = destination.joinpath(*PurePosixPath(row.filename).parts)
        if row.is_dir():
            path.mkdir(parents=True, exist_ok=True)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(row) as source, path.open("xb") as output:
                shutil.copyfileobj(source, output)
            if path.stat().st_size != row.file_size:
                raise RuntimeError("Host archive extraction length differs")


def read_origin(raw):
    if not raw:
        return None
    if len(raw) > 4096:
        raise RuntimeError("Oversized explicit Host build origin")
    value = json.loads(raw)
    required = {"run_id", "run_attempt", "source_sha", "workflow_sha", "artifact_id", "artifact_sha256"}
    if (not isinstance(value, dict) or set(value) != required
            or any(type(value[key]) is not int or not 0 < value[key] < 2 ** 63 for key in ("run_id", "run_attempt", "artifact_id"))
            or any(not isinstance(value[key], str) or not re.fullmatch(r"[0-9a-f]{40}", value[key])
                for key in ("source_sha", "workflow_sha"))
            or not isinstance(value["artifact_sha256"], str) or not re.fullmatch(r"[0-9a-f]{64}", value["artifact_sha256"])):
        raise RuntimeError("Incomplete or invalid explicit Host build origin")
    return value


def read_test_origins(raw):
    if not raw:
        return {}
    if len(raw) > 8192:
        raise RuntimeError("Oversized Host test origins")
    data = json.loads(raw)
    if not isinstance(data, dict) or set(data) != {"unit", "integration"}:
        raise RuntimeError("Host test origins must supply unit and integration runs")
    result = {group: read_origin(json.dumps(data[group])) for group in ("unit", "integration")}
    if result["unit"]["run_id"] == result["integration"]["run_id"]:
        raise RuntimeError("Host test groups require independent runs")
    return result


def native_artifact(origin, kind, *, key=KEY):
    repo = "DSLZL/CM-build-" + key
    run = worker_policy.api(f"repos/{repo}/actions/runs/{origin['run_id']}")
    jobs = worker_policy.api(f"repos/{repo}/actions/runs/{origin['run_id']}/attempts/{origin['run_attempt']}/jobs?per_page=100")
    if (run.get("id") != origin["run_id"] or run.get("run_attempt") != origin["run_attempt"]
            or run.get("head_sha") != origin["workflow_sha"] or run.get("head_branch") != "main"
            or run.get("event") != "workflow_dispatch" or run.get("status") != "completed" or run.get("conclusion") != "success"
            or run.get("path") != ".github/workflows/native-preflight.yml"
            or jobs.get("total_count") != 1 or len(jobs.get("jobs", [])) != 1):
        raise RuntimeError("Explicit Host producer is not one complete successful exact native run")
    job = worker_policy.successful_job(jobs["jobs"], "native-preflight")
    comparison = worker_policy.api(f"repos/{repo}/compare/{origin['workflow_sha']}...{os.environ['GITHUB_WORKFLOW_SHA']}")
    if comparison.get("status") not in ("ahead", "identical"):
        raise RuntimeError("Host producer worker is not a trusted current ancestor")
    artifact = worker_policy.api(f"repos/{repo}/actions/artifacts/{origin['artifact_id']}")
    worker_policy.artifact_binding(artifact, origin["artifact_id"],
        f"cm-{key}-{kind}-{origin['run_id']}-{origin['run_attempt']}", origin["artifact_sha256"], origin["run_id"])
    return repo, artifact, job


def restore_test_group(origin, group, native_origin, identity, command, temp, logs):
    repo, artifact, job = native_artifact(origin, "mechanisms")
    phase = "host-test-" + group
    log = phase + ".log"
    names = {"windows-host-build.json", "host-identity.json", log}
    with worker_policy.download_origin_archive(repo, artifact, temp / (phase + "-origin.zip"),
            maximum=64 * 1024 ** 2) as archive:
        members = {}
        for row in archive.infolist():
            if row.filename not in names:
                continue
            file_kind = (row.external_attr >> 16) & 0o170000
            if (row.filename in members or row.is_dir() or not 0 < row.file_size <= 16 * 1024 ** 2
                    or file_kind not in (0, 0o100000)):
                raise RuntimeError("Invalid Host test evidence member: " + row.filename)
            members[row.filename] = row
        if set(members) != names:
            raise RuntimeError("Missing Host test evidence for " + group)
        observed = json.loads(archive.read(members["host-identity.json"]))
        report = json.loads(archive.read(members["windows-host-build.json"]))
        content = archive.read(members[log])
    expected = {"schema_version": 1, "stage": "native-host", "platform": KEY, "target": TARGET,
        "status": "pass", "cache_mode": "none", "cache_writes": 0, "source_inputs_unchanged": True,
        "host_test_group": group, "host_test_packages": list(PACKAGES), "host_test_targets": [],
        "native_origin": native_origin,
        **{name: origin[name] for name in ("run_id", "run_attempt", "source_sha", "workflow_sha")}}
    if (observed != identity or not isinstance(report, dict)
            or any(report.get(name) != value for name, value in expected.items())):
        raise RuntimeError("Host test group identity or full scope differs: " + group)
    passed = report.get("selected_tests_passed")
    quality = report.get("quality")
    check = quality.get(phase) if isinstance(quality, dict) else None
    if (type(passed) is not int or passed < 1 or not isinstance(check, dict) or check.get("command") != command
            or check.get("return_code") != 0 or check.get("log_sha256") != hashlib.sha256(content).hexdigest()):
        raise RuntimeError("Host test result, recipe or log differs: " + group)
    (logs / log).write_bytes(content)
    return check, {**origin, "job_id": job["job_id"], "selected_tests_passed": passed}


def restore(origin, temp, kind="host-build"):
    domains = {"host-build": "cm.windows-host-build.v2", "native-inputs": "cm.windows-native-inputs.v1",
        "product-mods": "cm.windows-product-mods.v1", "state-mods": "cm.windows-state-mods.v1",
        "runtime-support": "cm.windows-runtime-support.v1", "isolation-helper": "cm.windows-isolation-helper.v1"}
    if kind not in domains:
        raise RuntimeError("Unknown native artifact role")
    repo, artifact, job = native_artifact(origin, kind)
    destination = temp / ("restored-" + kind)
    mods = kind in ("product-mods", "state-mods")
    supplemental = kind in ("runtime-support", "isolation-helper")
    maximum = 16 * 1024 ** 2 if supplemental else 128 * 1024 ** 2 if mods else MAXIMUM
    with worker_policy.download_origin_archive(repo, artifact, temp / (kind + "-origin.zip"), maximum=maximum) as archive:
        extract(archive, destination, kind=kind)
    receipt = host.read(destination / "build.json")
    expected = {"source_sha": origin["source_sha"], "workflow_sha": origin["workflow_sha"],
        "run_id": origin["run_id"], "run_attempt": origin["run_attempt"], "job": "native-preflight",
        "repository": repo, "source_repository": "DSLZL/CM", "target": TARGET}
    receipt_origin = receipt if kind == "isolation-helper" else receipt.get("origin", {})
    if supplemental:
        receipt_origin = {key: receipt_origin.get(key) for key in expected}
    if (receipt.get("schema_version") != (2 if kind == "host-build" else 1)
            or receipt.get("domain") != domains[kind]
            or receipt_origin != expected or receipt.get("files") != [row for row in files(destination) if row["path"] != "build.json"]):
        raise RuntimeError("Host producer receipt or complete file inventory differs")
    if mods or supplemental:
        return destination, receipt, job
    if kind == "host-build":
        checks = (*quality_commands(receipt.get("quality")), *SCHEMA_CHECKS)
        required = {"bin/" + name for name in BINS} | {"quality/" + name + ".log" for name in checks}
    else:
        required = ({"native/" + name for name in NATIVE_FILES} | {"native/inputs.json", "native/verifier.json"}
            | {"quality/" + name + ".log" for name in PROTOC_CHECKS})
    actual = {row["path"] for row in receipt["files"]}
    extra = "generated/" if kind == "host-build" else "materials/"
    if not required <= actual or any(name not in required and not name.startswith(extra) for name in actual):
        raise RuntimeError("Host origin has missing or unexpected build inputs")
    if kind == "host-build":
        if read_origin(json.dumps(receipt.get("native_origin"))) is None:
            raise RuntimeError("Host lacks its independently qualified native component")
        checked_quality(receipt, destination)
    else:
        if not any(name.startswith("materials/") for name in actual):
            raise RuntimeError("Native component lacks its verified license materials")
        checked_native(receipt, destination)
    return destination, receipt, job


def sdk_inventory(inputs):
    result, seen, total = [], set(), 0
    for variable, roots in inputs.items():
        for index, name in enumerate(roots):
            if not name:
                continue
            root = Path(name)
            if (not root.is_absolute() or not root.is_dir() or not stat.S_ISDIR(root.lstat().st_mode)
                    or getattr(root.lstat(), "st_file_attributes", 0) & 0x400):
                raise RuntimeError("SDK input root must be a non-reparse directory")
            root = root.resolve()
            for directory, dirs, names in os.walk(root, followlinks=False):
                for entry in dirs + names:
                    path = Path(directory) / entry
                    data = path.lstat()
                    if getattr(data, "st_file_attributes", 0) & 0x400 or not (stat.S_ISDIR(data.st_mode) or stat.S_ISREG(data.st_mode)):
                        raise RuntimeError("Unsupported native SDK input: " + str(path))
                for entry in sorted(names):
                    path = Path(directory) / entry
                    key = str(path).casefold()
                    if key in seen:
                        continue
                    seen.add(key)
                    total += path.stat().st_size
                    if len(seen) > 100000 or total > 16 * 1024 ** 3:
                        raise RuntimeError("Native SDK input inventory exceeds its bound")
                    result.append({"path": str(path), "link": None, "sha256": host.sha(path),
                        "input": f"{variable}/{index}/" + path.relative_to(root).as_posix()})
    if not result:
        raise RuntimeError("Native SDK input inventory is empty")
    return sorted(result, key=lambda row: row["input"])


def sccache_tool(temp, run):
    archive = temp / "sccache.zip"
    native.download("https://github.com/mozilla/sccache/releases/download/v0.18.0/"
        "sccache-v0.18.0-aarch64-pc-windows-msvc.zip", archive, SCCACHE_SHA, 16 * 1024 ** 2)
    import zipfile
    with zipfile.ZipFile(archive) as stream:
        members = stream.infolist()
        selected = [row for row in members if PurePosixPath(row.filename).name == "sccache.exe"]
        if (not 0 < len(members) <= 64 or sum(row.file_size for row in members) > 64 * 1024 ** 2
                or len(selected) != 1 or selected[0].is_dir()
                or (selected[0].external_attr >> 16) & 0o170000 not in (0, 0o100000)
                or not 0 < selected[0].file_size <= 32 * 1024 ** 2):
            raise RuntimeError("Expected one bounded native sccache executable")
        data = stream.read(selected[0])
    path = temp / "sccache.exe"
    path.write_bytes(data)
    identity = {"path": str(path), **pe_fixture(data, False, expected_machine=0xAA64)}
    if run("host-sccache-version", [path, "--version"]).strip() != "sccache 0.18.0":
        raise RuntimeError("Native sccache version differs")
    return identity


def schema_recipe():
    from linux_ci import cargo_args
    return host.digest("".join(inspect.getsource(function) for function in
        (host.generate_schemas, host.record_schema_sources, host.build_commands, cargo_args)))


def checked_quality(receipt, directory):
    quality = receipt.get("quality")
    commands = quality_commands(quality)
    if not isinstance(quality, dict) or set(quality) != set(commands):
        raise RuntimeError("Host lacks its complete original successful quality checks")
    for name, command in commands.items():
        row = quality[name]
        if (row.get("command") != command or row.get("return_code") != 0
                or row.get("log_sha256") != host.sha(directory / "quality" / (name + ".log"))):
            raise RuntimeError("Original Host recipe, result or log differs: " + name)
    schema = receipt.get("schema", {})
    if (schema.get("recipe") != schema_recipe() or not isinstance(schema.get("checks"), list)
            or [row.get("phase") for row in schema["checks"]] != list(SCHEMA_CHECKS)
            or not schema.get("files") or schema["files"] != sorted(set(schema["files"]))
            or {"generated/" + name for name in schema["files"]} !=
                {row["path"] for row in receipt.get("files", []) if row["path"].startswith("generated/")}):
        raise RuntimeError("Original schema generator, checks or output inventory differs")
    for row in schema["checks"]:
        if (row.get("return_code") != 0 or row.get("log") != row["phase"] + ".log"
                or row.get("log_sha256") != host.sha(directory / "quality" / row["log"])):
            raise RuntimeError("Original schema generation check or log differs")


def component_identity(sdk, tools, proto, verifier, v8):
    return {"target": TARGET, "image": {name: os.environ[name] for name in ("ImageOS", "ImageVersion")},
        "protoc_recipe": host.digest(inspect.getsource(native.native_protoc)
            + inspect.getsource(native.protoc_tools)),
        "sources": {name: {"repository": repo, "commit": revision} for name, repo, revision in native.PROTOC_SOURCES},
        "sdk": host.digest([{key: row[key] for key in ("input", "sha256")} for row in sdk
            if not row["input"].startswith("LLVM/")]),
        "tools": {name: tools[name]["sha256"] for name in ("cl", "link", "lib", "rc", "mt", "cmake", "ninja", "sccache")},
        "protoc": {name: proto[name] for name in ("sources", "version", "cxx_standard", "binary")},
        "verifier": {name: verifier[name] for name in ("pin", "sha256", "policy_sha256", "root_sha256")},
        "v8": {name: host.sha(Path(path)) for name, path in v8.items()}}


def compatible_component_identity(producer, current):
    producer_image = producer.get("image")
    version = producer_image.get("ImageVersion") if isinstance(producer_image, dict) else None
    return (isinstance(version, str) and bool(version)
            and producer == {**current, "image": {**current["image"], "ImageVersion": version}})


def checked_native(receipt, directory):
    quality = receipt.get("quality")
    if (not isinstance(quality, list) or [row.get("phase") for row in quality] != list(PROTOC_CHECKS)
            or any(row.get("return_code") != 0 or row.get("log") != row["phase"] + ".log"
                or not isinstance(row.get("command"), list) or not row["command"]
                or not all(isinstance(arg, str) and arg for arg in row["command"])
                or row.get("log_sha256") != host.sha(directory / "quality" / row["log"]) for row in quality)):
        raise RuntimeError("Native component lacks its original complete successful protoc checks")
    proto = host.read(directory / "native/inputs.json")["protoc"]
    if (proto.get("native") is not True or proto.get("executed") is not True or proto.get("cxx_standard") != 17
            or proto.get("version") != "libprotoc 31.1"
            or proto.get("sources") != receipt.get("identity", {}).get("sources")
            or proto.get("sources") != {name: {"repository": repo, "commit": revision}
                for name, repo, revision in native.PROTOC_SOURCES}
            or receipt.get("identity", {}).get("protoc") != {name: proto.get(name)
                for name in ("sources", "version", "cxx_standard", "binary")}
            or proto.get("binary", {}).get("sha256") != host.sha(directory / "native/protoc.exe")):
        raise RuntimeError("Native component protoc proof or actual binary differs")
    identity = receipt["identity"]
    verifier = host.read(directory / "native/verifier.json")
    if (any(host.sha(directory / "native" / (name + ".exe")) != identity["tools"][name] for name in ("ninja", "sccache"))
            or {name: verifier.get(name) for name in identity["verifier"]} != identity["verifier"]
            or host.sha(directory / "native/gh.exe") != identity["verifier"]["sha256"]
            or identity["v8"] != {"RUSTY_V8_ARCHIVE": host.sha(directory / "native/v8.gz"),
                "RUSTY_V8_SRC_BINDING_PATH": host.sha(directory / "native/v8.rs")}):
        raise RuntimeError("Native component portable tools, V8 or verifier proof differs")


def main():
    root = Path(__file__).resolve().parents[2]
    entry = record_run.require_hosted_worker(enabled=False)
    authority(host.read(Path(os.environ["RUNNER_TEMP"]) / "cm-worker-preflight.json"), entry, os.environ, key=KEY)
    stage = os.environ.get("CM_PREFLIGHT_STAGE")
    if stage not in ("native-host", "native-components") or Path(os.environ["CM_SOURCE_DIR"]).resolve() != root:
        raise RuntimeError("Host candidate requires its exact reviewed native stage and source")
    if any(os.environ.get(name) != value for name, value in GIT_CONFIG.items()):
        raise RuntimeError("Host source preparation requires the fixed per-process Git configuration")
    if any(os.environ.get(name) for name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC", "RUSTDOC",
            "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CC", "CXX", "AR", "CFLAGS", "CXXFLAGS", "CL", "_CL_",
            "CM_NATIVE_PROTOC", "CM_DISTRIBUTION_GH_SHA256", "CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER")):
        raise RuntimeError("Host candidate forbids unregistered compiler/native overrides")
    host.reject_native_overrides()
    origin = read_origin(os.environ.get("CM_PREFLIGHT_HOST_ORIGIN", ""))
    native_origin = read_origin(os.environ.get("CM_PREFLIGHT_NATIVE_ORIGIN", ""))
    selection = host_test_selection(os.environ.get("CM_PREFLIGHT_HOST_TESTS", ""))
    test_origins = read_test_origins(os.environ.get("CM_PREFLIGHT_HOST_TEST_ORIGINS", ""))
    if ((stage == "native-components" and origin) or (origin and native_origin)
            or (stage == "native-host" and not (origin or native_origin))):
        raise RuntimeError("Host requires exactly one qualified Host or native-component origin; native stage forbids Host origins")
    if selection and (stage != "native-host" or origin):
        raise RuntimeError("Selected Host tests require the native-host stage with a native component origin")
    if test_origins and (stage != "native-host" or origin or selection):
        raise RuntimeError("Host test origins require a new Host build with independent native inputs")
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    if not logs.is_relative_to(Path(os.environ["RUNNER_TEMP"]).resolve()):
        raise RuntimeError("Host evidence must remain in runner temporary storage")
    output = Path(os.environ["RUNNER_TEMP"]) / ("cm-windows-arm64-native-inputs" if stage == "native-components" else "cm-windows-arm64-host-build")
    if output.exists():
        raise RuntimeError("Host build export must start empty")
    report = {"schema_version": 1, "status": "running", "stage": stage, "platform": KEY, "target": TARGET,
        "source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "cache_mode": "none", "cache_writes": 0, "cache_deletes": 0, "platform_enabled": False,
        "full_qualification": "not_run", "product_consumer": "not_run", "actual_host_tui": "not_run",
        "helper_setup_execution": "not_run", "cli_builds": 0, "quality": {}, "host_build_origin": origin,
        "native_origin": native_origin, "native_quality": []}
    report.update(native_protoc_builds=0, native_protoc_build_attempts=0,
        schema_generation="not_run", host_compilation="not_run")
    if selection:
        group, packages, targets = selection
        report.update(host_test_group=group, host_test_packages=packages, host_test_targets=targets)
    tools, started = {}, False

    def run(label, args, timeout=60, *, cwd=root, quality=False):
        previous = Path.cwd()
        values = [str(value) for value in args]
        try:
            os.chdir(cwd)
            with (logs / "commands.jsonl").open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"stage": label, "command": values, "cwd": str(cwd)}) + "\n")
            env = None
            if label in HOST_TEST_PHASES:
                cli_required = label == "host-test-integration" and "codex-cli" in values
                env = {**os.environ, "PYTHONPATH": str(root / "ci/scripts"),
                    "CM_HOST_TEST_CLI_REQUIRED": "1" if cli_required else "0"}
            result = ci_progress.run(logs, label, values, timeout, env=env)
        finally:
            os.chdir(previous)
        log = logs / (label + ".log")
        if quality:
            report["quality"][label] = {"command": values, "return_code": result.returncode, "log_sha256": host.sha(log)}
        if result.returncode and (not quality or label not in HOST_TEST_PHASES):
            raise RuntimeError(label + " failed; see " + label + ".log")
        if label in PROTOC_CHECKS:
            report["native_quality"].append({"phase": label, "command": values, "return_code": 0,
                "log": label + ".log", "log_sha256": host.sha(logs / (label + ".log"))})
        return log.read_text(encoding="utf-8", errors="strict").strip()

    try:
        cfg = host.read(root / ".github/cm-ci.json")
        pin = host.read(root / host.ADAPTER / "source.json")
        host.slot_descriptor(root, TARGET)
        host.product_manifest(root)
        if cfg["rust_toolchain"] != "1.95.0" or cfg["upstream"]["commit"] != native.REVISION or host.TARGET != TARGET:
            raise RuntimeError("Host toolchain, target or upstream pins differ")
        if (cfg["task_id"] != "CM-S03" or len(cfg["units"]) != 1 or cfg["units"][0]["id"] != "host"
                or cfg["units"][0]["packages"] != list(PACKAGES) or cfg["units"][0].get("features") != []
                or cfg["units"][0].get("no_default_features") is not False
                or any(cfg[name] != "dev-small" for name in ("build_profile", "test_profile", "clippy_profile"))):
            raise RuntimeError("Host candidate requires its exact original quality and schema configuration")
        report["source_sha256"] = {row["path"]: row["sha256"] for row in host.cm_manifest(root)}
        report["environment"] = {name: os.environ[name] for name in (
            "ImageOS", "ImageVersion", "VCToolsVersion", "WindowsSDKVersion", "VCToolsInstallDir", "WindowsSdkDir")}
        cl = Path(shutil.which("cl.exe") or "")
        if not cl.is_absolute() or tuple(part.lower() for part in cl.parts[-3:]) != ("hostarm64", "arm64", "cl.exe"):
            raise RuntimeError("Host requires installed native ARM64 MSVC")
        llvm_root = Path(os.environ["VCToolsInstallDir"]).parents[1] / "Llvm/ARM64"
        for name, path in (("cl", cl), ("link", cl.with_name("link.exe")), ("lib", cl.with_name("lib.exe")),
                ("clang-cl", llvm_root / "bin/clang-cl.exe"), ("go", Path(shutil.which("go.exe") or ""))):
            tools[name] = {"path": str(path), **pe_fixture(path.read_bytes(), False, expected_machine=0xAA64,
                maximum_bytes=PE_MAXIMUM)}
        report["tools"] = tools
        tools["clang-cl"]["version"] = run("host-clang-cl-version", [tools["clang-cl"]["path"], "--version"])
        if "Target: " + TARGET not in tools["clang-cl"]["version"].splitlines():
            raise RuntimeError("Host requires native ARM64 clang-cl targeting the MSVC ABI")

        if selection or (stage == "native-components" and native_origin):
            report["workspace_cleanup_control"] = check_native_workspace_cleanup()
        with host_workspace(report) as temp:
            try:
                toolchain = cfg["rust_toolchain"] + "-" + TARGET
                run("host-native-toolchain", ["rustup", "toolchain", "install", toolchain, "--profile", "minimal"], 180)
                run("host-native-components", ["rustup", "component", "add", "rustfmt", "clippy", "--toolchain", toolchain], 180)
                for name in ("rustc", "cargo", "rustfmt", "cargo-clippy", "clippy-driver"):
                    path = Path(run("host-" + name + "-path", ["rustup", "which", "--toolchain", toolchain, name]))
                    tools[name] = {"path": str(path), **pe_fixture(path.read_bytes(), False, expected_machine=0xAA64,
                        maximum_bytes=PE_MAXIMUM)}
                rust_tools = {name: {"sha256": tools[name]["sha256"],
                    "version": run("host-" + name + "-version", [tools[name]["path"], "-Vv"])} for name in ("rustc", "cargo")}
                if any("host: " + TARGET not in row["version"].splitlines() for row in rust_tools.values()):
                    raise RuntimeError("Host requires native ARM64 Rust compiler and Cargo")
                tools["sccache"] = sccache_tool(temp, run)
                os.environ.update({"TEMP": str(temp), "TMP": str(temp), "CARGO_HOME": str(temp / "cargo"),
                    "CARGO_TARGET_DIR": str(temp / "target"),
                    "CM_HOST_PRISTINE": str(Path(os.environ["RUNNER_TEMP"]) / "cm-upstream-pristine"),
                    "RUSTUP_TOOLCHAIN": toolchain, "PATH": str(Path(tools["cargo"]["path"]).parent) + os.pathsep + os.environ["PATH"]})
                with ci_progress.stage("host-fixed-source-prepare"):
                    host.prepare(root, logs)
                provenance = host.verify_sources(root, logs)
                tree = root / host.HOST
                if selection and any(not (tree / "codex-rs/cli/tests" / (name + ".rs")).is_file() for name in selection[2]):
                    raise RuntimeError("Unknown codex-cli integration test target")
                sdk_roots = {name: os.environ[name].split(";") for name in ("INCLUDE", "LIB")}
                sdk_roots.update({"LLVM": [str(llvm_root)], "MSVC": [str(cl.parent)],
                    "CMAKE": [str(Path(os.environ["VSINSTALLDIR"]) / "Common7/IDE/CommonExtensions/Microsoft/CMake")],
                    "SDK_TOOLS": [str(Path(os.environ["WindowsSdkDir"]) / "bin"
                        / os.environ["WindowsSDKVersion"].strip("\\/") / "arm64")]})
                with ci_progress.stage("host-native-sdk-inventory"):
                    sdk = sdk_inventory(sdk_roots)
                host.write(logs / "native-files.json", sdk)
                if origin:
                    restored, receipt, original_job = restore(origin, temp)
                    native_origin = read_origin(json.dumps(receipt["native_origin"]))
                    report["original_job"] = original_job
                if native_origin:
                    component, native_receipt, native_job = restore(native_origin, temp, "native-inputs")
                    native.protoc_tools(temp, tools, report, run)
                    (temp / "protoc-build").mkdir()
                    shutil.copyfile(component / "native/protoc.exe", temp / "protoc-build/protoc.exe")
                    native_inputs = host.read(component / "native/inputs.json")
                    report["protoc_replacement"] = native_inputs["protoc"]
                    verifier_dir = Path(os.environ["RUNNER_TEMP"]) / "cm-distribution-verifier"
                    verifier_dir.mkdir()
                    shutil.copyfile(component / "native/gh.exe", verifier_dir / "gh.exe")
                    shutil.copyfile(component / "native/verifier.json", verifier_dir / "verifier.json")
                    shutil.copytree(component / "materials", verifier_dir / "licenses")
                    verifier = host.read(verifier_dir / "verifier.json")
                    v8 = {"RUSTY_V8_ARCHIVE": str(component / "native/v8.gz"),
                        "RUSTY_V8_SRC_BINDING_PATH": str(component / "native/v8.rs")}
                    report["native_original_job"] = native_job
                    report["native_producer_image"] = native_receipt["identity"].get("image")
                    report["native_quality"] = native_receipt["quality"]
                else:
                    report["native_protoc_build_attempts"] = 1
                    native.native_protoc(temp, tools, report, run)
                    report["native_protoc_builds"] = 1
                    v8 = host.resolve_v8(root, TARGET)
                    import distribution_provenance
                    with ci_progress.stage("host-native-distribution-verifier"):
                        verifier = distribution_provenance.verifier(root, logs)
                protoc = native.verified_protoc(temp, report)
                policy = host.read(root / "crates/cm/src/distribution-policy-windows-arm64.json")
                if (verifier["pin"] != policy["verifier"]
                        or verifier["policy_sha256"] != host.sha(root / "crates/cm/src/distribution-policy-windows-arm64.json")
                        or verifier["root_sha256"] != host.sha(root / "crates/cm/src/distribution-root.jsonl")):
                    raise RuntimeError("Host verifier policy or trust root differs")
                verifier_path = Path(os.environ["RUNNER_TEMP"]) / "cm-distribution-verifier/gh.exe"
                if pe_fixture(verifier_path.read_bytes(), False, expected_machine=0xAA64,
                        maximum_bytes=PE_MAXIMUM)["sha256"] != verifier["sha256"]:
                    raise RuntimeError("Native verifier executable differs")
                proto = report["protoc_replacement"]
                component_inputs = component_identity(sdk, tools, proto, verifier, v8)
                if native_origin and not compatible_component_identity(native_receipt["identity"], component_inputs):
                    raise RuntimeError("Native component differs from current native recipe/compiler/SDK/pins")
                report.update(native_origin=native_origin, native_compilation="reused_original" if native_origin else "executed_current",
                    native_identity=component_inputs)
                if stage == "native-components":
                    if not native_origin:
                        for name in ("native", "quality"):
                            (output / name).mkdir(parents=True)
                        native_paths = {"protoc.exe": protoc, "sccache.exe": Path(tools["sccache"]["path"]),
                            "ninja.exe": Path(tools["ninja"]["path"]), "v8.gz": Path(v8["RUSTY_V8_ARCHIVE"]),
                            "v8.rs": Path(v8["RUSTY_V8_SRC_BINDING_PATH"]), "gh.exe": verifier_path}
                        for name, path in native_paths.items():
                            shutil.copyfile(path, output / "native" / name)
                        host.write(output / "native/inputs.json", {"protoc": proto})
                        host.write(output / "native/verifier.json", verifier)
                        shutil.copytree(verifier_path.parent / "licenses", output / "materials")
                        for name in PROTOC_CHECKS:
                            shutil.copyfile(logs / (name + ".log"), output / "quality" / (name + ".log"))
                        native_receipt = {"schema_version": 1, "domain": "cm.windows-native-inputs.v1",
                            "identity": component_inputs, "quality": report["native_quality"], "files": files(output),
                            "origin": {"source_sha": report["source_sha"], "workflow_sha": report["workflow_sha"],
                                "run_id": report["run_id"], "run_attempt": report["run_attempt"], "job": "native-preflight",
                                "repository": "DSLZL/CM-build-" + KEY, "source_repository": "DSLZL/CM", "target": TARGET}}
                        host.write(output / "build.json", native_receipt)
                        checked_native(native_receipt, output)
                    host.verify_sources(root, logs)
                    if sdk_inventory(sdk_roots) != sdk or any(host.sha(Path(row["path"])) != row["sha256"] for row in tools.values()):
                        raise RuntimeError("Native inputs changed during component qualification")
                    report.update(status="pass", source_inputs_unchanged=True, tools_unchanged=True)
                    producer = native_origin or report
                    report["artifact_name"] = f"cm-{KEY}-native-inputs-{producer['run_id']}-{producer['run_attempt']}"
                    worker_policy.output({"native_reused": "true" if native_origin else "false"})
                    return
                native_identity = {"rust_tools": rust_tools, "distribution_verifier": verifier,
                    "image": {name: os.environ[name] for name in ("ImageOS", "ImageVersion")},
                    "schema_recipe": schema_recipe(),
                    "v8": {name: {"name": "v8.gz" if name == "RUSTY_V8_ARCHIVE" else "v8.rs", "sha256": host.sha(Path(path))}
                        for name, path in v8.items()},
                    "sdk_sha256": host.digest([{key: row[key] for key in ("input", "sha256")} for row in sdk]),
                    "protoc": {name: proto[name] for name in ("sources", "version", "cxx_standard", "binary")},
                    "protoc_recipe": host.digest(inspect.getsource(native.native_protoc) + inspect.getsource(native.protoc_tools))}

                codex_home = temp / "codex-home"
                codex_home.mkdir()
                os.environ.update({**v8, "CM_NATIVE_PROTOC": str(protoc), "CM_DISTRIBUTION_GH_SHA256": verifier["sha256"],
                    "CARGO_INCREMENTAL": "0", "RUSTC": tools["rustc"]["path"], "RUSTC_WRAPPER": tools["sccache"]["path"],
                    "RUSTFLAGS": "-Ctarget-feature=+crt-static", "CC": tools["clang-cl"]["path"], "CXX": tools["clang-cl"]["path"],
                    "AR": tools["lib"]["path"], "CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER": tools["link"]["path"],
                    "SCCACHE_DIR": str(temp / "sccache"), "SCCACHE_GHA_ENABLED": "false", "SCCACHE_CACHE_SIZE": "2G",
                    "SCCACHE_IDLE_TIMEOUT": "0", "SCCACHE_BASEDIRS": str(root), "CODEX_HOME": str(codex_home)})
                host.write(root / host.ADAPTER / "inputs/native.json", native_identity)
                if origin:
                    before = {row["path"]: row for row in host.manifest(tree)}
                    for name in receipt["schema"]["files"]:
                        shutil.copyfile(restored / "generated" / name, tree / name)
                    changed = host.record_schema_sources(root, logs, before)
                    if changed != receipt["schema"]["files"]:
                        raise RuntimeError("Restored generated schema changes differ")
                    schema = receipt["schema"]
                    report["schema_generation"] = "reused_original"
                else:
                    started = True
                    run("host-sccache-zero", [tools["sccache"]["path"], "--zero-stats"])
                    changed = host.generate_schemas(root, logs, {**cfg, "target": TARGET}, Path(os.environ["CARGO_TARGET_DIR"]))
                    checks = [row for row in map(json.loads, (logs / "phase-results.jsonl").read_text().splitlines())
                        if row["phase"] in SCHEMA_CHECKS]
                    for row in checks:
                        row["log_sha256"] = host.sha(logs / row["log"])
                    schema = {"recipe": schema_recipe(), "checks": checks, "files": changed}
                    report["schema_generation"] = "executed_current"
                provenance = host.verify_sources(root, logs)
                full_commands = quality_commands(receipt.get("quality")) if origin else recipes()
                # Legacy artifacts bind the original runner implementation and are restored without running Cargo.
                test_runner_sha256 = LEGACY_TEST_RUNNER_SHA256 if "host-test" in full_commands else host.digest(
                    inspect.getsource(host_test_runner) + inspect.getsource(materialize_host_cli))
                profiles = {name: "dev-small" for name in ("build_profile", "test_profile", "clippy_profile")}
                compile_tools = {name: {key: value for key, value in tools[name].items() if key != "path"}
                    for name in ("cl", "clang-cl", "link", "lib", "rc", "mt", "rustc", "cargo", "sccache")}
                inputs = {"source": provenance["host_manifest_sha256"], "cm_inputs": host.manifest_digest(host.product_manifest(root)),
                    "lock": provenance["host_lock_sha256"], "target": TARGET,
                    "toolchain": {"declared": cfg["rust_toolchain"], **{name: row["version"] for name, row in rust_tools.items()}},
                    "profiles": profiles, "units": [{"id": "host", "packages": list(PACKAGES)}, {"id": "windows-helper",
                        "packages": ["codex-windows-sandbox"], "binaries": list(BINS[2:])}],
                    "flags": {"RUSTFLAGS": os.environ["RUSTFLAGS"], "CARGO_INCREMENTAL": "0", "RUSTC_WRAPPER": "sccache",
                        "native_compilers": {name: host.sha(Path(os.environ[name])) for name in
                            ("CC", "CXX", "AR", "CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER")}},
                    "cargo_configuration": {".cargo/config.toml": host.sha(tree / "codex-rs/.cargo/config.toml")},
                    "native_tools": compile_tools, "native": native_identity,
                    "helper": {"package": "codex-windows-sandbox", "binaries": list(BINS[2:]), "build": "same sealed source/target",
                        "commands": full_commands, "test_runner_sha256": test_runner_sha256}}
                inputs["runtime_hooks"] = host.hook_map(root, inputs)
                protocol = host.manifest_digest(host.manifest(tree / pin["protocol_source"]))
                identity = host.build_identity(pin, inputs, protocol)
                host.write(logs / "host-identity.json", identity)
                os.environ["CM_HOST_IDENTITY_JSON"] = str(logs / "host-identity.json")
                for group, test_origin in test_origins.items():
                    phase = "host-test-" + group
                    check, original = restore_test_group(test_origin, group, native_origin, identity,
                        full_commands[phase], temp, logs)
                    report["quality"][phase] = check
                    report.setdefault("test_group_origins", {})[group] = original
                    print(f"{phase} reused from run {original['run_id']} job {original['job_id']}", flush=True)
                os.environ.pop("CM_POLICY_TOKEN", None)
                binaries = Path(os.environ["CARGO_TARGET_DIR"]) / TARGET / "dev-small"
                if origin:
                    checked_quality(receipt, restored)
                    if receipt.get("identity") != identity:
                        raise RuntimeError("Explicit Host origin differs from current sealed production/native/compiler inputs")
                    binaries.mkdir(parents=True)
                    for name in BINS:
                        shutil.copyfile(restored / "bin" / name, binaries / name)
                    report["quality"] = receipt["quality"]
                    if "test_group_origins" in receipt:
                        report["test_group_origins"] = receipt["test_group_origins"]
                    report["host_compilation"] = "reused_original"
                else:
                    commands = recipes(selection) if selection else full_commands
                    reused_phases = {"host-test-" + group for group in test_origins}
                    for name, command in commands.items():
                        if name == "host-build" or name in reused_phases:
                            continue
                        if name in HOST_TEST_PHASES and (not selection or "codex-cli" in selection[1]):
                            report["cli_builds"] = 1
                        output_text = run(name, command, 5400, cwd=tree / "codex-rs", quality=True)
                    failed = [name for name in HOST_TEST_PHASES if report["quality"].get(name, {}).get("return_code")]
                    if failed:
                        raise RuntimeError("Host test groups failed: " + ", ".join(failed))
                    if selection:
                        passed_counts = [int(count) for count in re.findall(
                            r"^test result: ok\. ([0-9]+) passed; 0 failed;", output_text, re.M)]
                        if targets and (len(passed_counts) != len(targets) or not all(passed_counts)):
                            raise RuntimeError("Each selected Host test target must execute a nonempty suite")
                        if not passed_counts or (group != "doc" and not sum(passed_counts)):
                            raise RuntimeError("The selected Host test group did not execute its tests")
                        host.verify_sources(root, logs)
                        report.update(status="pass", source_inputs_unchanged=True, selected_tests_passed=sum(passed_counts))
                        return
                    report["cli_builds"] = 1
                    run("host-build", full_commands["host-build"], 5400, cwd=tree / "codex-rs", quality=True)
                    report["host_compilation"] = "executed_current"
                    run("host-sccache-stats", [tools["sccache"]["path"], "--show-stats", "--stats-format=json"])
                report["binary_sizes"] = {name: (binaries / name).stat().st_size for name in BINS}
                report["binaries"] = {}
                for name in BINS:
                    report["binaries"][name] = host_binary_pe(binaries / name)
                cli = binaries / BINS[0]
                report["host_cli_materialized"] = materialize_host_cli(cli)
                host.verify_binary(cli, identity)
                run("host-cli-version", [cli, "--version"])
                host.verify_sources(root, logs)
                if any(host.sha(Path(row["path"])) != row["sha256"] for row in tools.values()):
                    raise RuntimeError("Native Host tools changed during construction")
                report["host_identity"] = identity["host_build_id"]

                if not origin:
                    for name in ("bin", "quality"):
                        (output / name).mkdir(parents=True)
                    for name in BINS:
                        shutil.copyfile(binaries / name, output / "bin" / name)
                    for name in (*full_commands, *SCHEMA_CHECKS):
                        shutil.copyfile(logs / (name + ".log"), output / "quality" / (name + ".log"))
                    for name in schema["files"]:
                        destination = output / "generated" / name
                        destination.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copyfile(tree / name, destination)
                    receipt = {"schema_version": 2, "domain": "cm.windows-host-build.v2", "identity": identity,
                        "native_origin": native_origin,
                        "quality": report["quality"], "schema": schema, "files": files(output),
                        "origin": {"source_sha": report["source_sha"], "workflow_sha": report["workflow_sha"],
                            "run_id": report["run_id"], "run_attempt": report["run_attempt"], "job": "native-preflight",
                            "repository": "DSLZL/CM-build-" + KEY, "source_repository": "DSLZL/CM", "target": TARGET}}
                    if test_origins:
                        receipt["test_group_origins"] = report["test_group_origins"]
                    host.write(output / "build.json", receipt)
                    checked_quality(receipt, output)
                report.update(status="pass", source_inputs_unchanged=True, tools_unchanged=True)
                report["tools"] = tools
                report["artifact_name"] = f"cm-{KEY}-host-build-{report['run_id']}-{report['run_attempt']}" if not origin else (
                    f"cm-{KEY}-host-build-{origin['run_id']}-{origin['run_attempt']}")
                worker_policy.output({"host_reused": "true" if origin else "false",
                    "host_build_artifact_id": origin["artifact_id"] if origin else "",
                    "host_build_artifact_sha256": origin["artifact_sha256"] if origin else ""})
            finally:
                if started:
                    run("host-sccache-stop", [tools["sccache"]["path"], "--stop-server"])
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-host-build.json", report)


def self_check():
    record_run.require_hosted_linux()
    import io
    from unittest.mock import patch

    for winerror, attempts, work_error in ((32, 7, None), (5, 1, None), (32, 7, ValueError("Host work failed"))):
        report = {}
        cleanup_error = PermissionError(13, "Fixture cleanup failure", "held.tmp")
        cleanup_error.winerror = winerror
        with patch.object(tempfile, "TemporaryDirectory") as factory, patch.object(time, "sleep") as pause:
            workspace = factory.return_value
            workspace.name = os.environ["RUNNER_TEMP"]
            workspace.cleanup.side_effect = cleanup_error
            try:
                with host_workspace(report):
                    if work_error is not None:
                        raise work_error
            except (PermissionError, ValueError) as error:
                assert error is (work_error or cleanup_error)
            else:
                raise AssertionError("Host workspace cleanup failure was ignored")
            assert report["workspace_cleanup"]["status"] == "failed"
            assert workspace.cleanup.call_count == attempts and pause.call_count == attempts - 1
            assert sum(call.args[0] for call in pause.call_args_list) <= 60

    for locked, failures in ((True, 1), (True, 7), (False, 1)):
        report = {}
        with patch.object(tempfile, "TemporaryDirectory") as factory, patch.object(time, "sleep") as pause, \
                patch(f"{__name__}.stop_x64_test_cli", return_value=[1234]) as stop:
            workspace = factory.return_value
            workspace.name = os.environ["RUNNER_TEMP"]
            cli = Path(workspace.name).resolve() / "t" / native.X64_TARGET / "dev-small" / BINS[0]
            cleanup_error = PermissionError(13, "Fixture cleanup failure", str(cli if locked else cli.with_name("other.exe")))
            cleanup_error.winerror = 5
            workspace.cleanup.side_effect = [cleanup_error] * failures + [None]
            try:
                with host_workspace(report, x64_integration=True):
                    pass
            except PermissionError as error:
                assert error is cleanup_error and (not locked or failures == 7)
            else:
                assert locked and failures == 1
            cleanup = report["workspace_cleanup"]
            assert cleanup["status"] == ("pass" if locked and failures == 1 else "failed")
            if locked:
                stop.assert_called_once_with(cli)
                assert cleanup["test_cli"]["stopped_pids"] == [1234]
            else:
                stop.assert_not_called()
            assert pause.call_count == (min(failures, 6) if locked else 0)

    root = Path(__file__).resolve().parents[2]
    assert host.slot_descriptor(root, TARGET)["target"] == TARGET
    selected = host_test_selection("exec_server,mcp_list")
    assert recipes(selected)["host-test-integration"][-8:] == [
        "-p", "codex-cli", "--test", "exec_server", "--test", "mcp_list", "--", "--test-threads=1"]
    full = recipes()
    assert host_test_selection("") is None and set(HOST_TEST_PHASES) <= full.keys()
    assert full["host-test-unit"][-4:] == ["--lib", "--bins", "--", "--test-threads=1"]
    assert full["host-test-integration"][-4:] == ["--test", "*", "--", "--test-threads=1"]
    assert "--doc" in full["host-test-doc"] and not set(PACKAGES).difference(DOC_PACKAGES).intersection(full["host-test-doc"])
    assert full["host-build-examples"][-1:] == ["--examples"]
    unit = recipes(host_test_selection("unit:cm-runtime"))
    assert set(unit) == {"host-fmt", "helper-build", "host-test-unit"}
    assert unit["host-test-unit"][-6:] == ["-p", "cm-runtime", "--lib", "--bins", "--", "--test-threads=1"]
    integration = recipes(host_test_selection("integration:codex-code-mode-host"))
    assert integration["host-test-integration"][-6:] == [
        "-p", "codex-code-mode-host", "--test", "*", "--", "--test-threads=1"]
    for group, deferred in X64_DEFERRED_TESTS.items():
        x64 = x64_test_recipes(group)["host-test-" + group]
        assert native.X64_TARGET in x64 and "codex-cli" in x64 and "cm-runtime" not in x64
        assert x64[-2:] == ["--skip", deferred] and x64.count("--skip") == 1
        assert "--skip" not in full["host-test-" + group]
    legacy = recipes(legacy=True)
    assert legacy["host-test"] == [*full["host-test-unit"][:-4], "--", "--test-threads=1"]
    assert legacy["host-build"] == full["host-build"] and "host-build-examples" not in legacy
    for invalid in ("--lib", "exec_server,exec_server", "exec_server,", "../exec_server", "unit:", "unit:../cm-runtime",
            "doc:codex-cli", "integration:codex-cli,cm-sdk"):
        try:
            host_test_selection(invalid)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Invalid Host test target list accepted")
    windows_patches = {host.ADAPTER + "/" + name for name in ("windows-arm64-cli-tests.patch", "windows-arm64-cli.patch")}
    for target in (TARGET, "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"):
        with patch.object(host, "TARGET", target):
            paths = {entry["path"] for entry in host.product_manifest(root)}
            assert (windows_patches & paths) == (windows_patches if target == TARGET else set())
            assert host.ADAPTER + "/windows-x64-cli.patch" not in paths
    with patch.object(host, "TARGET", native.X64_TARGET):
        adapter = root / host.ADAPTER
        pin = host.target_pin(root)
        patch_name = "windows-x64-cli.patch"
        assert pin["patches"][-1] == patch_name
        base_paths = set(host.read(adapter / "source.json")["patched_paths"])
        patched_paths = {line.removeprefix("+++ b/") for line in (adapter / patch_name).read_text(encoding="utf-8").splitlines()
            if line.startswith("+++ b/")}
        assert "codex-rs/cli/src/main.rs" in patched_paths
        assert set(pin["patched_paths"]) == base_paths | patched_paths
        assert host.slot_descriptor(root, native.X64_TARGET)["target"] == native.X64_TARGET
    try:
        host.slot_descriptor(root, "aarch64-apple-darwin")
    except RuntimeError:
        pass
    else:
        raise AssertionError("Unsupported prepared-slot target accepted")
    cfg = {"task_id": "CM-S03"}
    with patch.object(host, "load_config", return_value=cfg), patch.object(host, "generate_schemas") as generate, \
            patch.dict(os.environ, {"CARGO_TARGET_DIR": str(Path(os.environ["RUNNER_TEMP"]) / "schema-check-target")}):
        host.schemas(Path.cwd(), Path("logs"))
        generate.assert_called_once_with(Path.cwd(), Path("logs"), cfg, Path(os.environ["CARGO_TARGET_DIR"]) / "g03-schema")
    try:
        pe_fixture(b"", False, expected_machine=0xAA64, maximum_bytes=PE_MAXIMUM)
    except RuntimeError as error:
        assert str(error) == "Expected bounded native PE fixture"
    else:
        raise AssertionError("Empty Host PE accepted")
    assert read_origin("") is None
    valid = {"run_id": 1, "run_attempt": 1, "source_sha": "a" * 40, "workflow_sha": "b" * 40,
        "artifact_id": 2, "artifact_sha256": "c" * 64}
    assert read_origin(json.dumps(valid)) == valid
    paired = {"unit": valid, "integration": {**valid, "run_id": 2}}
    assert read_test_origins("") == {} and read_test_origins(json.dumps(paired)) == paired
    for bad in ({"unit": valid}, {"unit": valid, "integration": valid}, {**paired, "doc": valid}):
        try:
            read_test_origins(json.dumps(bad))
        except RuntimeError:
            pass
        else:
            raise AssertionError("Invalid independent Host test origins accepted")
    for bad in (None, [], {}, {**valid, "extra": 1}, {**valid, "run_id": True}, {**valid, "run_attempt": 0},
            {**valid, "source_sha": "main"}, {**valid, "artifact_sha256": "c" * 63}):
        try:
            read_origin(json.dumps(bad))
        except RuntimeError:
            pass
        else:
            raise AssertionError("Invalid Host build origin accepted")
    for name in ("bin/codex.exe", "native/gh.exe", "quality/host-build.log", "materials/gh/LICENSE", "build.json",
            "generated/codex-rs/core/config.schema.json"):
        assert archive_path(name).as_posix() == name
    from windows_host_tui import PACKAGE_PATHS
    from windows_runtime_support import SUPPORT_FILES

    for name in (*PACKAGE_PATHS, *SUPPORT_FILES):
        assert archive_path(name, kind="portable-package").as_posix() == name
    for name in ("../outside", "/bin/codex.exe", "bin/../codex.exe", "bin\\codex.exe", "bin/CON.exe",
            "bin/name:stream", "bin/name.", "bin/name ", "bin//name", "unknown/file", "bin/\x00", "generated/evil.py"):
        try:
            archive_path(name)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Invalid Windows Host path accepted")

    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as directory:
        temp = Path(directory)
        cli, linked = temp / BINS[0], temp / "cargo-output.exe"
        cli.write_bytes(b"host CLI fixture")
        os.link(cli, linked)
        assert materialize_host_cli(cli) == {"links_before": 2, "links_after": 1, "sha256": host.sha(linked)}
        assert cli.read_bytes() == linked.read_bytes() == b"host CLI fixture"
        assert not cli.samefile(linked)
        assert materialize_host_cli(cli) is None
        try:
            host_binary_pe(cli)
        except RuntimeError as error:
            assert f"{BINS[0]} ({cli.stat().st_size} bytes)" in str(error)
        else:
            raise AssertionError("Malformed Host binary accepted")
        with patch.dict(os.environ, {"TEMP": directory, "CARGO_TARGET_DIR": directory,
                "CM_PREFLIGHT_STAGE": "native-host", "CM_HOST_TEST_CLI_REQUIRED": "0"}), \
                patch.object(record_run, "require_hosted_worker", return_value={"key": KEY}), patch.object(subprocess, "run") as run:
            run.return_value.returncode = 101
            assert host_test_runner(["test-a.exe"]) == host_test_runner(["test-b.exe"]) == 101
            first, second = (call.kwargs["env"] for call in run.call_args_list)
            assert first["TEMP"] != second["TEMP"] and os.environ["TEMP"] == directory
            for env in (first, second):
                assert env["TEMP"] == env["TMP"] and Path(env["TEMP"]).parent == temp
            with patch.dict(os.environ, {"CM_HOST_TEST_CLI_REQUIRED": "1"}):
                try:
                    host_test_runner(["integration-test.exe"])
                except FileNotFoundError as error:
                    assert Path(error.filename).name == BINS[0]
                else:
                    raise AssertionError("CLI integration ran without its compiled executable")
            assert run.call_count == 2
        sdk, llvm = temp / "sdk", temp / "llvm"
        sdk.mkdir()
        llvm.mkdir()
        (sdk / "header.h").write_bytes(b"sdk")
        resource = llvm / "intrinsics.h"
        resource.write_bytes(b"compiler resource")
        with patch.dict(os.environ, {"INCLUDE": str(sdk), "LIB": str(sdk)}):
            roots = {"INCLUDE": [str(sdk)], "LIB": [str(sdk)], "LLVM": [str(llvm)]}
            original = sdk_inventory(roots)
            assert [row["input"] for row in original] == ["INCLUDE/0/header.h", "LLVM/0/intrinsics.h"]
            resource.write_bytes(b"changed compiler resource")
            assert sdk_inventory(roots) != original
            try:
                sdk_inventory({"LLVM": [str(resource)]})
            except RuntimeError:
                pass
            else:
                raise AssertionError("Non-directory compiler resource root accepted")
        fixture = temp / "fixture"
        for name in BINS:
            (fixture / "bin").mkdir(parents=True, exist_ok=True)
            (fixture / "bin" / name).write_bytes(b"native-fixture")
        quality = {}
        (fixture / "quality").mkdir()
        for name, command in recipes().items():
            log = fixture / "quality" / (name + ".log")
            log.write_text("original successful check\n", encoding="utf-8")
            quality[name] = {"command": command, "return_code": 0, "log_sha256": host.sha(log)}
        generated = "codex-rs/core/config.schema.json"
        (fixture / "generated" / generated).parent.mkdir(parents=True)
        (fixture / "generated" / generated).write_text('{"fixture": true}\n', encoding="utf-8")
        checks = []
        for name in SCHEMA_CHECKS:
            log = fixture / "quality" / (name + ".log")
            log.write_text("original generated contract check\n", encoding="utf-8")
            checks.append({"phase": name, "return_code": 0, "log": log.name, "log_sha256": host.sha(log)})
        proof = {"quality": quality, "schema": {"recipe": schema_recipe(), "checks": checks, "files": [generated]},
            "files": files(fixture)}
        checked_quality(proof, fixture)
        try:
            checked_quality({**proof, "quality": {name: row for name, row in quality.items()
                if name != "host-test-integration"}}, fixture)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Incomplete split Host quality reused")
        bad_schema = json.loads(json.dumps(proof))
        bad_schema["schema"]["checks"][-1]["return_code"] = 1
        try:
            checked_quality(bad_schema, fixture)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Failed original schema contract reused")
        for changed in ("command", "return_code", "log_sha256"):
            bad = json.loads(json.dumps(quality))
            bad["host-build"][changed] = [] if changed == "command" else 1
            try:
                checked_quality({**proof, "quality": bad}, fixture)
            except RuntimeError:
                pass
            else:
                raise AssertionError("Changed original Host quality was reused")
        repo = "DSLZL/CM-build-" + KEY
        receipt = {"schema_version": 2, "domain": "cm.windows-host-build.v2", **proof, "native_origin": valid,
            "identity": {"host_build_id": "fixture"},
            "origin": {"source_sha": valid["source_sha"], "workflow_sha": valid["workflow_sha"],
                "run_id": 1, "run_attempt": 1, "job": "native-preflight", "repository": repo,
                "source_repository": "DSLZL/CM", "target": TARGET}}
        host.write(fixture / "build.json", receipt)
        archive = temp / "fixture.zip"
        with zipfile.ZipFile(archive, "w") as stream:
            for row in files(fixture):
                stream.write(fixture / row["path"], row["path"])
        run = {"id": 1, "run_attempt": 1, "head_sha": valid["workflow_sha"], "head_branch": "main",
            "event": "workflow_dispatch", "status": "completed", "conclusion": "success",
            "path": ".github/workflows/native-preflight.yml"}
        job = {"name": "native-preflight", "id": 3, "status": "completed", "conclusion": "success"}
        artifact = {"id": 2, "name": f"cm-{KEY}-host-build-1-1", "expired": False,
            "digest": "sha256:" + valid["artifact_sha256"], "workflow_run": {"id": 1}}
        def api(path):
            if "/attempts/" in path:
                return {"total_count": 1, "jobs": [job]}
            if "/compare/" in path:
                return {"status": "ahead"}
            return artifact if "/artifacts/" in path else run
        with patch.object(worker_policy, "api", side_effect=api), patch.object(worker_policy,
                "download_origin_archive", side_effect=lambda *args, **kwargs: zipfile.ZipFile(archive)):
            restored, actual, original_job = restore(valid, temp)
            assert actual == receipt and original_job == {"job": "native-preflight", "job_id": 3,
                "job_conclusion": "success"} and files(restored) == files(fixture)
        phase = "host-test-unit"
        identity = receipt["identity"]
        group_report = {"schema_version": 1, "stage": "native-host", "platform": KEY, "target": TARGET,
            "status": "pass", "cache_mode": "none", "cache_writes": 0, "source_inputs_unchanged": True,
            "host_test_group": "unit", "host_test_packages": list(PACKAGES), "host_test_targets": [],
            "native_origin": valid, "selected_tests_passed": 1, "quality": {phase: quality[phase]},
            **{name: valid[name] for name in ("run_id", "run_attempt", "source_sha", "workflow_sha")}}
        group_archive = temp / "unit.zip"
        group_log = fixture / "quality" / (phase + ".log")
        with zipfile.ZipFile(group_archive, "w") as stream:
            stream.writestr("host-identity.json", json.dumps(identity))
            stream.writestr("windows-host-build.json", json.dumps(group_report))
            stream.write(group_log, group_log.name)
        with patch.dict(artifact, {"name": f"cm-{KEY}-mechanisms-1-1"}), \
                patch.object(worker_policy, "api", side_effect=api), patch.object(worker_policy,
                    "download_origin_archive", side_effect=lambda *args, **kwargs: zipfile.ZipFile(group_archive)):
            check, origin = restore_test_group(valid, "unit", valid, identity, quality[phase]["command"], temp, temp)
        assert check == quality[phase] and origin == {**valid, "job_id": 3, "selected_tests_passed": 1}
        assert (temp / group_log.name).read_bytes() == group_log.read_bytes()
        legacy_log = fixture / "quality/host-test.log"
        (fixture / "quality/host-test-unit.log").rename(legacy_log)
        for name in ("host-test-integration", "host-test-doc", "host-build-examples"):
            (fixture / "quality" / (name + ".log")).unlink()
        legacy_quality = {name: {"command": command, "return_code": 0,
            "log_sha256": host.sha(fixture / "quality" / (name + ".log"))} for name, command in legacy.items()}
        legacy_receipt = {**receipt, "quality": legacy_quality,
            "files": [row for row in files(fixture) if row["path"] != "build.json"]}
        host.write(fixture / "build.json", legacy_receipt)
        legacy_archive = temp / "legacy-fixture.zip"
        with zipfile.ZipFile(legacy_archive, "w") as stream:
            for row in files(fixture):
                stream.write(fixture / row["path"], row["path"])
        legacy_temp = temp / "legacy-restore"
        legacy_temp.mkdir()
        with patch.object(worker_policy, "api", side_effect=api), patch.object(worker_policy,
                "download_origin_archive", side_effect=lambda *args, **kwargs: zipfile.ZipFile(legacy_archive)):
            restored, actual, original_job = restore(valid, legacy_temp)
            assert actual == legacy_receipt and files(restored) == files(fixture)
        component = temp / "component"
        for name in NATIVE_FILES:
            (component / "native").mkdir(parents=True, exist_ok=True)
            (component / "native" / name).write_bytes(b"native-input-fixture")
        proto = {"sources": {name: {"repository": repo, "commit": revision}
                for name, repo, revision in native.PROTOC_SOURCES}, "version": "libprotoc 31.1", "cxx_standard": 17,
            "binary": {"sha256": host.sha(component / "native/protoc.exe")}, "native": True, "executed": True}
        host.write(component / "native/inputs.json", {"protoc": proto})
        host.write(component / "native/verifier.json", {})
        (component / "materials").mkdir()
        (component / "materials/LICENSE").write_text("original verified license material\n", encoding="utf-8")
        native_quality = []
        (component / "quality").mkdir()
        for name in PROTOC_CHECKS:
            path = component / "quality" / (name + ".log")
            path.write_text("original native check passed\n", encoding="utf-8")
            native_quality.append({"phase": name, "command": ["native-tool", name], "return_code": 0,
                "log": path.name, "log_sha256": host.sha(path)})
        native_tools = {name: {"sha256": "a" * 64} for name in ("cl", "link", "lib", "rc", "mt", "cmake", "ninja", "sccache")}
        native_tools.update({name: {"sha256": host.sha(component / "native" / (name + ".exe"))}
            for name in ("ninja", "sccache")})
        verifier = {name: "b" * 64 for name in ("pin", "sha256", "policy_sha256", "root_sha256")}
        verifier["sha256"] = host.sha(component / "native/gh.exe")
        host.write(component / "native/verifier.json", verifier)
        v8 = {"RUSTY_V8_ARCHIVE": component / "native/v8.gz", "RUSTY_V8_SRC_BINDING_PATH": component / "native/v8.rs"}
        component_inputs = component_identity(original, native_tools, proto, verifier, v8)
        with patch.dict(os.environ, {"RUSTUP_TOOLCHAIN": "changed-rust", "RUSTFLAGS": "changed-rust-flags",
                "ImageVersion": component_inputs["image"]["ImageVersion"] + "-updated"}):
            current_component = component_identity(sdk_inventory(roots), native_tools, proto, verifier, v8)
            (sdk / "header.h").write_bytes(b"changed actual native header")
            changed_sdk = component_identity(sdk_inventory(roots), native_tools, proto, verifier, v8)
            changed_tools = {**native_tools, "cl": {"sha256": "c" * 64}}
            changed_compiler = component_identity(original, changed_tools, proto, verifier, v8)
        for incompatible in (changed_sdk, changed_compiler, {**current_component, "target": "x86_64-pc-windows-msvc"},
                {**current_component, "image": {**current_component["image"], "ImageOS": "different-runner-family"}}):
            assert not compatible_component_identity(component_inputs, incompatible)
        assert not compatible_component_identity(
            {**component_inputs, "image": {"ImageOS": component_inputs["image"]["ImageOS"]}}, current_component)
        native_proof = {"schema_version": 1, "domain": "cm.windows-native-inputs.v1", "identity": component_inputs,
            "quality": native_quality, "files": files(component), "origin": receipt["origin"]}
        host.write(component / "build.json", native_proof)
        checked_native(native_proof, component)
        for bad_quality in (native_quality[:-1], [{**row, "return_code": 1} if i == 0 else row
                for i, row in enumerate(native_quality)]):
            try:
                checked_native({**native_proof, "quality": bad_quality}, component)
            except RuntimeError:
                pass
            else:
                raise AssertionError("Incomplete or failed native component reused")
        native_archive = temp / "native.zip"
        with zipfile.ZipFile(native_archive, "w") as stream:
            for row in files(component):
                stream.write(component / row["path"], row["path"])
        native_artifact = {**artifact, "name": f"cm-{KEY}-native-inputs-1-1"}
        def native_api(path):
            return native_artifact if "/artifacts/" in path else api(path)
        with patch.object(worker_policy, "api", side_effect=native_api), patch.object(worker_policy,
                "download_origin_archive", side_effect=lambda *args, **kwargs: zipfile.ZipFile(native_archive)):
            reused_component, actual_component, _ = restore(valid, temp, "native-inputs")
            assert actual_component == native_proof and files(reused_component) == files(component)
            assert actual_component["identity"]["image"]["ImageVersion"] != current_component["image"]["ImageVersion"]
            assert compatible_component_identity(actual_component["identity"], current_component)
        (temp / "failed-producer").mkdir()
        with patch.object(worker_policy, "api", side_effect=lambda path:
                {**run, "conclusion": "failure"} if path.endswith("/actions/runs/1") else native_api(path)):
            try:
                restore(valid, temp / "failed-producer", "native-inputs")
            except RuntimeError:
                pass
            else:
                raise AssertionError("Failed native producer was reused")
        with zipfile.ZipFile(archive, "a") as stream:
            stream.writestr("bin/unexpected.exe", b"unregistered")
        (temp / "changed").mkdir()
        with patch.object(worker_policy, "api", side_effect=api), patch.object(worker_policy,
                "download_origin_archive", side_effect=lambda *args, **kwargs: zipfile.ZipFile(archive)):
            try:
                restore(valid, temp / "changed")
            except RuntimeError:
                pass
            else:
                raise AssertionError("Changed Host archive reused")
        for names, mode in ((("bin/name", "bin/NAME"), 0o100644), (("../outside",), 0o100644),
                (("bin/link",), 0o120777)):
            data = io.BytesIO()
            with zipfile.ZipFile(data, "w") as stream:
                for name in names:
                    row = zipfile.ZipInfo(name)
                    row.external_attr = mode << 16
                    stream.writestr(row, b"fixture")
            data.seek(0)
            with zipfile.ZipFile(data) as stream:
                try:
                    extract(stream, temp / "invalid")
                except RuntimeError:
                    pass
                else:
                    raise AssertionError("Unsafe Host archive accepted")
            assert not (temp / "invalid").exists()


if __name__ == "__main__":
    if sys.argv[1:2] == ["--host-test-runner"]:
        runner = x64_host_test_runner if os.environ.get("CM_PREFLIGHT_STAGE") in X64_HOST_TEST_GROUPS else host_test_runner
        sys.exit(runner(sys.argv[2:]))
    main()
