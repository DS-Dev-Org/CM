#!/usr/bin/env python3
"""Run the sealed Windows ARM64 Host under the native PSEC consumer."""
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
from contextlib import ExitStack, chdir, contextmanager

import ci_progress
import host
import record_run
import windows_host_preflight as windows
import windows_host_tui as tui
import windows_isolation_preflight as isolation
import windows_runtime_support as support
from windows_x64_preflight import authority

STAGE = "native-isolated-consumer"
TUI_STAGE = "native-isolated-host-tui"
VOLUME_FILES_STAGE = "native-isolation-volume-files"
SYSTEM_FILES_STAGE = "native-isolation-system-files"
ENUMERATE_FILES_STAGE = "native-isolation-enumerate-files"
ROOT = Path(__file__).resolve().parents[2]
VOLUME_LINE = "PSEC volume: "


@contextmanager
def owned_volume_root(drive):
    with tempfile.TemporaryDirectory(prefix="cm-psec-root-", dir=drive) as directory:
        root = Path(directory)
        if root.parent != drive or root.resolve(strict=True) != root:
            raise RuntimeError("The file fixture requires a direct owned directory on the selected volume")
        yield root


def copy_acl(source, target, cwd):
    command = (
        '$acl=Get-Acl -LiteralPath $env:CM_VOLUME_ACL_REFERENCE; '
        'if (-not $acl.AreAccessRulesCanonical) { throw "Noncanonical reference ACL" }; '
        '$acl.SetAccessRuleProtection($true,$true); '
        'Set-Acl -LiteralPath $env:CM_VOLUME_ACL_TARGET -AclObject $acl -ErrorAction Stop'
    )
    subprocess.run(["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=cwd, env={**os.environ, "CM_VOLUME_ACL_REFERENCE": str(source),
            "CM_VOLUME_ACL_TARGET": str(target)}, timeout=30, check=True)


def closed_tree(directory, expected):
    paths = {Path(name) for name in expected}
    parents = {parent for path in paths for parent in path.parents if parent != Path(".")}
    seen = set()
    for path in directory.rglob("*"):
        relative = path.relative_to(directory)
        info = path.lstat()
        if getattr(info, "st_file_attributes", 0) & 0x400 or not (
                relative in parents and stat.S_ISDIR(info.st_mode)
                or relative in paths and stat.S_ISREG(info.st_mode) and info.st_nlink == 1):
            raise RuntimeError("Unsealed Windows runtime input: " + relative.as_posix())
        seen.add(relative)
    if seen != paths | parents:
        raise RuntimeError("Incomplete Windows runtime input tree")


def protected_inputs(base, workspace):
    program_files = [Path(os.environ[name]) for name in ("ProgramFiles", "ProgramFiles(x86)")]
    compiler_dirs = sorted({path.parent.resolve() for root in program_files
        for path in (root / "Microsoft Visual Studio").glob("*/*/VC/Tools/MSVC/*/bin/Hostarm64/arm64/cl.exe")},
        key=lambda path: (tuple(map(int, path.parents[2].name.split("."))), str(path)))
    if not compiler_dirs:
        raise RuntimeError("No actual native ARM64 MSVC canaries on the consumer image")
    tools = [compiler_dirs[-1] / name for name in ("cl.exe", "link.exe", "lib.exe")]
    cache = base / "forbidden-cache"
    cache.mkdir()
    cache_file = cache / "cache-input.bin"
    cache_file.write_bytes(b"precompiled consumer cache control\n")
    reads = [workspace / ".github/scripts/worker_policy.py", Path(__file__).resolve(), cache_file]
    if any(not path.is_file() or not path.stat().st_size for path in reads + tools):
        raise RuntimeError("Missing actual ordinary file/tool control input")
    os.environ["PATH"] = str(compiler_dirs[-1]) + os.pathsep + os.environ["PATH"]
    roots = [workspace, ROOT, cache, *program_files, Path(os.environ["SystemRoot"]) / "Microsoft.NET",
        Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo"),
        Path(os.environ.get("RUSTUP_HOME") or Path.home() / ".rustup")]
    if os.environ.get("RUNNER_TOOL_CACHE"):
        roots.append(Path(os.environ["RUNNER_TOOL_CACHE"]))
    denied = []
    for path in sorted({path.resolve() for path in roots if path.exists()}, key=lambda path: (len(path.parts), str(path))):
        if not any(path.is_relative_to(parent) for parent in denied):
            denied.append(path)
    identities = [{"path": str(path), "sha256": host.sha(path)} for path in reads + tools]
    return {"reads": list(map(str, reads)), "tools": list(map(str, tools)),
        "deny_roots": list(map(str, denied))}, identities


def run_version(label, args, timeout, *, root, logs, ordinary=False, environment=None):
    with ci_progress.stage(label):
        env = {**(os.environ if environment is None else environment), "RUST_BACKTRACE": "0"}
        result = subprocess.run(args, cwd=root, env=env, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, input=b"", timeout=timeout, check=False)
        name = "ordinary-host" if ordinary else "isolated-host"
        (logs / (name + "-stdout.log")).write_bytes(result.stdout)
        (logs / (name + "-stderr.log")).write_bytes(result.stderr)
        if ordinary:
            diagnostic = root / "ordinary-work/child.paths.log"
            if diagnostic.is_file() and 0 < diagnostic.stat().st_size <= 8192:
                (logs / "ordinary-host-paths.json").write_bytes(diagnostic.read_bytes())
        if result.returncode or not re.fullmatch(rb"codex-cli [^\r\n]{1,100}[\r\n]*", result.stdout):
            raise RuntimeError(f"{name} did not report its managed version with a normal exit")
        if ordinary:
            return result.returncode, result.stdout.decode("utf-8").strip()
    return result.returncode, broker_evidence(root)


def broker_evidence(root):
    evidence = root / "work/psec-broker.json"
    if not 0 < evidence.stat().st_size <= 8192:
        raise RuntimeError("Unexpected PSEC broker evidence size")
    return evidence.read_text(encoding="utf-8")


def run_tui(probe, root, logs, inputs, executable, identity, mod_directory, mod_receipt, *,
            machine=0xAA64, consumer_roots=None, input_link_preparer=isolation.prepare_input_links):
    import windows_host_composition as composition

    mods = composition.mod_packages(mod_directory, mod_receipt, machine=machine)
    cases = logs / "isolated-tui"
    cases.mkdir()
    work = root / "work"
    profile, project, trace = work / "profile", work / "project", work / "native.jsonl"
    requests, errors = [], []
    terminal, installed = None, None

    def run(label, args, _timeout):
        nonlocal terminal, installed
        project.mkdir()
        env = tui.child_environment(work, profile)

        def install(name, command):
            values = [str(arg) for arg in (executable, "cm", "--home", profile, *command)]
            if ci_progress.run(cases, name, values, 60, env=env).returncode:
                raise RuntimeError(name + " failed; see " + name + ".log")

        with chdir(project):
            composition.install_enabled(profile, mods, install)
        installed = composition.generation(profile, mods, set(mods))
        port = host.read(root / "network.json")["provider_port"]
        (profile / "config.toml").write_text(
            tui.configuration(project, f"http://127.0.0.1:{port}") + "tool_concurrency=1\n", encoding="utf-8")
        roots = consumer_roots if consumer_roots is not None else {
            "GITHUB_WORKSPACE": os.environ["GITHUB_WORKSPACE"],
            "RUNNER_TEMP": os.environ["RUNNER_TEMP"],
        }
        broker_env = env | roots | {
            "CM_NATIVE_TRACE": str(trace),
        }
        with ci_progress.stage(label):
            terminal = tui.terminal(args, work, broker_env, cases, requests, requires_review=True, machine=machine)
        evidence = broker_evidence(root)
        (cases / "psec-broker.json").write_text(evidence, encoding="utf-8")
        return 0, evidence

    try:
        controls = isolation.network_controls(run, probe, root, logs, inputs=inputs, consumer_action="tui",
            input_link_preparer=input_link_preparer,
            provider_factory=lambda canary: tui.provider(requests, errors, bind="0.0.0.0", canary=canary))
    finally:
        host.write(cases / "provider.json", {"requests": requests, "errors": errors})
        if trace.is_file() and 0 < trace.stat().st_size <= 4 * 1024 * 1024:
            (cases / trace.name).write_bytes(trace.read_bytes())
    result = composition.verify_business(cases, terminal, requests, errors, identity, host.sha(executable), set(mods))
    if composition.generation(profile, mods, set(mods)) != installed:
        raise RuntimeError("PSEC interaction changed the installed Mod selection or payload")
    return {"controls": controls, "installed_selection": installed, "isolated_provider_tui": result}


def volume_observations(stderr, root):
    if len(stderr) > 16384:
        raise RuntimeError("Oversized PSEC volume diagnostics")
    rows = [json.loads(line.removeprefix(VOLUME_LINE))
        for line in stderr.decode("utf-8").splitlines() if line.startswith(VOLUME_LINE)]
    if len(rows) != 2 or [row["role"] for row in rows] != ["broker", "child"]:
        raise RuntimeError("Expected one ordinary and one PSEC volume observation")
    if (any(row["root"] != str(root) or type(row["pid"]) is not int or row["pid"] <= 0 for row in rows)
            or rows[0]["pid"] == rows[1]["pid"]):
        raise RuntimeError("Volume observations differ from the selected directory or processes")
    return {row["role"]: row for row in rows}


def volume_files(stage, runner, volume, logs, volume_receipt):
    origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_ISOLATION_ORIGIN"))
    if not origin or any(os.environ.get(name) for name in ("CM_PREFLIGHT_HOST_ORIGIN", "CM_PREFLIGHT_RUNTIME_ORIGIN",
            "CM_PREFLIGHT_MOD_ORIGIN", "CM_PREFLIGHT_NATIVE_ORIGIN", "CM_PREFLIGHT_HOST_TESTS")):
        raise RuntimeError("The volume file comparison requires exactly the already sealed isolation helper")
    report = {"schema_version": 1, "status": "running", "stage": stage, "helper_origin": origin,
        "source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "request_id": os.environ["CM_REQUEST_ID"], "volume": volume_receipt, "cases": {},
        "source_checkout": False, "host_builds": 0, "helper_builds": 0, "cache_writes": 0}
    try:
        with windows.host_workspace(report) as base, ExitStack() as temporary:
            helper, psec, report["helper_job"] = windows.restore(origin, base, "isolation-helper")
            os.environ.pop("CM_POLICY_TOKEN", None)
            probe = helper / "psec-probe.exe"
            if psec["image_version"] != os.environ["ImageVersion"] or windows.host_binary_pe(probe) != psec["native_probe"]:
                raise RuntimeError("Volume controls require the exact same-image native PSEC helper")
            system_only = stage == SYSTEM_FILES_STAGE
            enumerate_only = stage == ENUMERATE_FILES_STAGE
            parent = Path(os.environ["SystemRoot"]).resolve(strict=True) if system_only else runner
            drive = Path(parent.anchor).resolve(strict=True)
            if system_only and drive == Path(runner.anchor):
                raise RuntimeError("The runner and system volumes are the same on this image")
            direct = temporary.enter_context(owned_volume_root(drive))
            if system_only:
                roots = {"system-volume": direct}
            else:
                sibling = direct.with_suffix(".outside")
                with sibling.open("xb") as stream:
                    temporary.callback(sibling.unlink)
                    stream.write(b"psec-ungranted")
                roots = {"runner-volume": base / "file-control"}
                if enumerate_only:
                    roots["enumerate-root"] = direct
                else:
                    roots.update({"matched-acl": volume / "file-control-matched", "readonly-root": direct})
            for name, root in roots.items():
                with ci_progress.stage(name):
                    env = {**os.environ, "CM_SOURCE_DIR": str(ROOT)}
                    if name in ("matched-acl", "readonly-root", "enumerate-root"):
                        if name == "matched-acl":
                            root.mkdir()
                        reference = roots["runner-volume"]
                        pairs = [(reference, root)]
                        if name in ("readonly-root", "enumerate-root"):
                            pairs.append((reference / "work/input", sibling))
                        for source, target in pairs:
                            copy_acl(source, target, base)
                    mode = {"readonly-root": "--volume-root", "enumerate-root": "--volume-enumerate"}.get(
                        name, "--volume-broker")
                    result = subprocess.run([probe, mode, root], cwd=base, env=env, input=b"",
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=25, check=False)
                    (logs / (name + "-stdout.log")).write_bytes(result.stdout)
                    (logs / (name + "-stderr.log")).write_bytes(result.stderr)
                    case = report["cases"][name] = {"returncode": result.returncode, "root": str(root)}
                    case["observations"] = observations = volume_observations(result.stderr, root)
                    if not result.returncode:
                        case["controls"] = controls = isolation.process_record(result.stdout.decode("utf-8"), inherited_handles=3)
                        if (observations["broker"]["pid"], observations["child"]["pid"]) != (
                            controls["broker_pid"], controls["child_pid"]
                        ):
                            raise RuntimeError("Volume diagnostics did not come from the recorded PSEC tree")
            if system_only or enumerate_only:
                name = "enumerate-root" if enumerate_only else "system-volume"
                case = report["cases"][name]
                child = case["observations"]["child"]
                ancestors = child["ancestors"]
                ready = (
                    case["returncode"] == 0 and child["drive"] == str(drive) and child["input_error"] == 0
                    and [Path(row["path"]) for row in ancestors] == [drive, direct, direct / "work"]
                    and all(row["generic_read_hresult"] == 0 for row in ancestors)
                )
                if enumerate_only:
                    ready = (ready and report["cases"]["runner-volume"]["returncode"] == 0
                        and case["observations"]["broker"]["outside_error"] == 0
                        and child["outside_error"] == 5 and child["root_add_file_hresult"] == -2147024891)
                report[name.replace("-", "_") + "_ready"] = ready
                if not ready:
                    raise RuntimeError(f"{name} did not meet the directory access and isolation requirements")
                report["status"] = "pass"
                return
            paths = [runner.anchor, volume.anchor, str(sibling)]
            for root in roots.values():
                paths.extend(str(path) for path in (root, root / "work", root / "work/input"))
            command = (
                '$user=[Security.Principal.WindowsIdentity]::GetCurrent(); '
                '$paths=ConvertFrom-Json $env:CM_VOLUME_ACL_PATHS; '
                '@{observer_user_sid=$user.User.Value; observer_group_sids=@($user.Groups.Value); '
                'files=@(foreach($path in $paths){if(Test-Path -LiteralPath $path){'
                '@{path=$path;sddl=(Get-Acl -LiteralPath $path).Sddl}}})} | ConvertTo-Json -Depth 5 -Compress'
            )
            acl = subprocess.check_output(["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command],
                cwd=base, env={**os.environ, "CM_VOLUME_ACL_PATHS": json.dumps(paths)}, timeout=30)
            host.write(logs / "volume-file-acl.json", json.loads(acl))
            candidate = report["cases"]["readonly-root"]
            child = candidate["observations"]["child"]
            report["readonly_root_ready"] = (
                candidate["returncode"] == 0
                and candidate["observations"]["broker"]["outside_error"] == 0
                and child["drive"] == str(drive) and child["ancestors"][0]["generic_read_hresult"] == 0
                and child["ancestors"][1]["generic_read_hresult"] == 0
                and child["outside_error"] == 5 and child["root_add_file_hresult"] == -2147024891
            )
            if report["cases"]["runner-volume"]["returncode"] or (
                report["cases"]["matched-acl"]["returncode"] and not report["readonly_root_ready"]
            ):
                raise RuntimeError("PSEC file controls did not confirm a usable isolated volume layout")
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-volume-file-controls.json", report)


def main():
    entry = record_run.require_hosted_worker(enabled=False)
    runner = Path(os.environ["RUNNER_TEMP"]).resolve()
    authority(host.read(runner / "cm-worker-preflight.json"), entry, os.environ, key=windows.KEY)
    workspace = Path(os.environ["GITHUB_WORKSPACE"]).resolve()
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    stage = os.environ["CM_PREFLIGHT_STAGE"]
    if (stage not in (STAGE, TUI_STAGE, VOLUME_FILES_STAGE, SYSTEM_FILES_STAGE, ENUMERATE_FILES_STAGE)
            or os.environ.get("CM_SOURCE_DIR") is not None
            or (workspace / "cm-source").exists() or ROOT != runner / "cm-windows-consumer-harness"
            or not logs.is_relative_to(runner)):
        raise RuntimeError("The PSEC consumer requires a source-less named native job and an exact harness")
    if stage in (SYSTEM_FILES_STAGE, ENUMERATE_FILES_STAGE):
        if os.environ.get("CM_PREFLIGHT_RUNTIME_VOLUME"):
            raise RuntimeError("These volume file controls require the original runner filesystem")
        volume_files(stage, runner, None, logs, None)
        return
    if stage == VOLUME_FILES_STAGE:
        volume = Path(os.environ["CM_PREFLIGHT_RUNTIME_VOLUME"])
        volume_receipt = host.read(logs / "consumer-volume.json")
        if (not volume.is_absolute() or volume.parent != volume or volume != Path(volume_receipt["root"])
                or volume_receipt["filesystem"] != "NTFS"
                or any(path.drive.casefold() == volume.drive.casefold()
                    for path in (runner, workspace, Path(os.environ["SystemRoot"])))):
            raise RuntimeError("The attached-volume comparison requires its dedicated NTFS volume")
        volume_files(stage, runner, volume, logs, volume_receipt)
        return
    if os.environ.get("CM_PREFLIGHT_RUNTIME_VOLUME"):
        raise RuntimeError("The isolated Host requires its owned directory on the original runner volume")
    drive = Path(runner.anchor).resolve(strict=True)
    origins = {kind: windows.read_origin(os.environ.get(name)) for kind, name in (
        ("host-build", "CM_PREFLIGHT_HOST_ORIGIN"), ("runtime-support", "CM_PREFLIGHT_RUNTIME_ORIGIN"),
        ("isolation-helper", "CM_PREFLIGHT_ISOLATION_ORIGIN"))}
    interactive = stage == TUI_STAGE
    if interactive:
        origins["product-mods"] = windows.read_origin(os.environ.get("CM_PREFLIGHT_MOD_ORIGIN"))
    if not all(origins.values()):
        raise RuntimeError("The PSEC consumer requires the explicitly reviewed runtime and selected Mod origins")
    report = {"schema_version": 1, "status": "running", "stage": stage, "origins": origins,
        "source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "request_id": os.environ["CM_REQUEST_ID"], "job": os.environ["GITHUB_JOB"], "target": windows.TARGET,
        "runner": {key: os.environ[key] for key in ("RUNNER_OS", "RUNNER_ARCH", "ImageOS", "ImageVersion",
            "RUNNER_ENVIRONMENT", "ACTIONS_CACHE_MODE")},
        "source_checkout": False, "host_builds": 0, "mod_builds": 0, "helper_builds": 0, "cache_writes": 0,
        "platform_enabled": False, "release_ready": False,
        "volume": {"root": str(drive), "directory_access": "psec-enumerate"}}
    try:
        with windows.host_workspace(report) as base, owned_volume_root(drive) as root:
            report["runtime_directory"] = str(root)
            bundle, sealed, report["host_job"] = windows.restore(origins["host-build"], base)
            supplement, runtime, report["runtime_job"] = windows.restore(origins["runtime-support"], base, "runtime-support")
            helper, psec, report["helper_job"] = windows.restore(origins["isolation-helper"], base, "isolation-helper")
            if interactive:
                mod_directory, mod_receipt, report["mod_job"] = windows.restore(
                    origins["product-mods"], base, "product-mods")
            os.environ.pop("CM_POLICY_TOKEN", None)
            copy_acl(base, root, base)
            if (runtime["host_origin"] != origins["host-build"] or runtime["host_id"] != sealed["identity"]["host_build_id"]
                    or psec["image_version"] != os.environ["ImageVersion"]):
                raise RuntimeError("Runtime support and isolation helper must match the exact Host/image")
            report["host_id"] = runtime["host_id"]
            package = root / "runtime"
            support.assemble(supplement / "support", bundle, package, runtime["runtime_files"])
            bridge = root / "terminal/windows-host-tui.exe"
            support.copy_file(supplement / bridge.name, bridge)
            probe = root / "helper/psec-probe.exe"
            support.copy_file(helper / probe.name, probe)
            expected = ["runtime/" + row["path"] for row in runtime["runtime_files"]] + [
                bridge.relative_to(root).as_posix(), probe.relative_to(root).as_posix()]
            if "native_profile_probe" in psec:
                profile_probe = bridge.with_name("windows-profile-probe.exe")
                support.copy_file(helper / profile_probe.name, profile_probe)
                if windows.host_binary_pe(profile_probe) != psec["native_profile_probe"]:
                    raise RuntimeError("Independent consumer profile diagnostic PE changed")
                expected.append(profile_probe.relative_to(root).as_posix())
                report["native_profile_probe"] = psec["native_profile_probe"]
            closed_tree(root, expected)
            executable = package / "bin/codex.exe"
            fingerprint = windows.files(root)
            if (windows.host_binary_pe(executable)["sha256"] != runtime["executable_sha256"]
                    or windows.host_binary_pe(bridge) != runtime["terminal_fixture"]["bridge"]
                    or isolation.controlled_probe(probe.parent, psec["native_probe"]["sha256"])["entry_count"] != 1
                    or host.sha(package / "cm-runtime-files.json") != runtime["runtime_inventory_sha256"]):
                raise RuntimeError("Independent consumer input PE or runtime inventory changed")
            report["runtime_files"] = fingerprint
            inputs, report["ordinary_input_identities"] = protected_inputs(base, workspace)
            if any(Path(path).drive.casefold() != drive.drive.casefold() for path in inputs["reads"]):
                raise RuntimeError("Protected file and hardlink controls must share the runner volume")
            report["file_controls"] = {"worker_and_harness": "actual", "cache": "disposable_canary",
                "compilers": "installed_msvc", "hardlink_controls": "same_volume"}
            if interactive:
                report.update(run_tui(probe, root, logs, inputs, executable, sealed["identity"], mod_directory, mod_receipt))
            else:
                _, report["ordinary_version"] = run_version("ordinary-managed-version",
                    [probe, "--ordinary-version", root], 45, root=root, logs=logs, ordinary=True)
                report["controls"] = isolation.network_controls(
                    lambda label, args, timeout: run_version(label, args, timeout, root=root, logs=logs),
                    probe, root, logs, inputs=inputs, consumer_action="version")
                report.update(managed_version=True, isolated_provider_tui="not_run")
            snapshots = root / "work/temp/cm-snapshots"
            if (report["controls"]["job"]["total_processes"] < (5 if interactive else 4)
                    or (snapshots.is_dir() and any(snapshots.iterdir()))
                    or any(host.sha(Path(row["path"])) != row["sha256"] for row in report["ordinary_input_identities"])
                    or any(host.sha(root / row["path"]) != row["sha256"] for row in fingerprint)):
                raise RuntimeError("Managed Host did not stop cleanly or did not preserve its frozen inputs")
            for path in [package, probe.parent, bridge.parent]:
                closed_tree(path, [relative.relative_to(path).as_posix()
                    for name in expected if (relative := root / name).is_relative_to(path)])
            report.update(snapshot_cleanup=True, protected_inputs_unchanged=True, frozen_runtime_unchanged=True)
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        if "runtime_directory" in report:
            report["runtime_directory_removed"] = not Path(report["runtime_directory"]).exists()
        host.write(logs / "windows-isolated-consumer.json", report)


def self_check():
    record_run.require_hosted_linux()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        rows = [{"role": role, "root": str(root), "pid": pid} for pid, role in enumerate(("broker", "child"), 1)]
        stderr = "".join(VOLUME_LINE + json.dumps(row) + "\n" for row in rows).encode()
        assert volume_observations(stderr, root)["child"] == rows[1]
        try:
            volume_observations(stderr + stderr, root)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Duplicate volume observations were accepted")
        expected = root / "input"
        expected.write_bytes(b"closed")
        closed_tree(root, ["input"])
        alias = root / "alias"
        os.link(expected, alias)
        try:
            closed_tree(root, ["input", "alias"])
        except RuntimeError as error:
            assert "Unsealed Windows runtime input" in str(error)
        else:
            raise AssertionError("Runtime admitted a file with more than one link")


if __name__ == "__main__":
    main()
