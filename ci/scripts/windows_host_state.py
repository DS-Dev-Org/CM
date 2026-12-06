#!/usr/bin/env python3
"""Exercise current Mod replacement and file state using a sealed ARM64 Host."""
import importlib.util
import json
import os
from pathlib import Path
import re

import ci_progress
import host
import record_run
import windows_host_composition as composition
import windows_host_preflight as windows
import windows_host_tui as tui
from windows_mod_author import STATE_OWNER, STATE_SCHEMA, STATE_VARIANTS
from windows_x64_preflight import authority

STAGE = "native-host-state"


def action_record(log, label, error):
    records = [json.loads(line) for line in log.splitlines() if line.startswith("{")]
    if (len(records) != 1 or records[0].get("already_native_executed") is not False
            or (error is not None and records[0].get("code") != error)):
        raise RuntimeError(f"Unexpected static result for {label}; see its phase log")
    return records[0]


def business(sdk, label, cm, project, env, logs, run, identity, executable, role, mod,
             *, previous, value=None):
    directory = logs / label
    directory.mkdir()
    events, trace = directory / "events.jsonl", directory / "native.jsonl"
    expected = f"v{STATE_VARIANTS[role][1]}:{value}" if value is not None else previous
    operation = "write" if value is not None else "read"
    child_env = env | {"CM_NATIVE_TRACE": str(trace), "CM_RUNTIME_EVENTS": str(events),
        "CM_FILE_STATE_ACTION": operation}
    if value is not None:
        child_env["CM_FILE_STATE_VALUE"] = value
    provider = sdk.Provider()
    try:
        args = tui.core.cli_arguments(cm[0], project, provider.endpoint, sandboxed=True)[1:]
        args[args.index("--sandbox") + 1] = "read-only"
        args[-1] = "CM_M02_" + label
        run(label, [*cm, "launch", "--", "-c", "check_for_update_on_startup=false", *args],
            90, cwd=project, env=child_env)
    finally:
        provider.close()
        host.write(directory / "provider.json", {"requests": provider.requests, "errors": provider.errors})
    events = [row for row in sdk.rows(events) if row["event"] == "file-state"]
    rows = tui.core.trace_rows(trace)
    ready = [row["detail"] for row in rows if row["event"] == "ready"]
    leases = [row["detail"] for row in rows if row["event"] == "state-lease"]
    loaded = [row["detail"]["mod"] for row in rows if row["event"] == "init-complete"]
    requests = [row for row in provider.requests if row["purpose"] == "business"]
    outputs = [json.loads(item["output"]) for row in requests for item in row["outputs"]]
    if (provider.errors or len(requests) != 2 or len(outputs) != 1 or outputs[0]["file_state"] != expected
            or len(events) != 1 or events[0]["owner"] != STATE_OWNER or events[0]["build"] != role
            or events[0]["version"] != str(STATE_VARIANTS[role][1]) or events[0]["operation"] != operation
            or events[0]["before"] != previous or events[0]["value"] != expected
            or len(ready) != 1 or ready[0]["mod_count"] != 1 or loaded != [STATE_OWNER]
            or ready[0]["plan"]["host"]["build_id"] != identity["host_build_id"]
            or ready[0]["plan"]["host"]["executable_sha256"] != executable
            or ready[0]["plan"]["mods"][STATE_OWNER]["payload_sha256"] != mod["payload"]["sha256"]
            or leases != [{"shared": True, "process_lifetime": True, "persistent": True}]
            or rows[-1]["event"] != "stopped"):
        raise RuntimeError("Actual native State business proof differs: " + label)
    return {"role": role, "event": events[0], "provider_business_requests": len(requests),
        "payload_sha256": mod["payload"]["sha256"], "state_lease": leases[0]}


def main():
    entry = record_run.require_hosted_worker(enabled=False)
    runner = Path(os.environ["RUNNER_TEMP"]).resolve()
    authority(host.read(runner / "cm-worker-preflight.json"), entry, os.environ, key=windows.KEY)
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    host_origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_HOST_ORIGIN"))
    mod_origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_MOD_ORIGIN"))
    if (os.environ["CM_PREFLIGHT_STAGE"] != STAGE or Path(os.environ["CM_SOURCE_DIR"]).resolve() != tui.ROOT
            or not logs.is_relative_to(runner) or not host_origin or not mod_origin
            or any(os.environ.get(name) for name in ("CM_PREFLIGHT_NATIVE_ORIGIN", "CM_PREFLIGHT_HOST_TESTS"))):
        raise RuntimeError("Native State requires a sealed Host and sealed State variants")
    sdk_spec = importlib.util.spec_from_file_location("cm_state_sdk_fixture",
        tui.ROOT / "fixtures/runtime-sdk/driver.py")
    sdk = importlib.util.module_from_spec(sdk_spec)
    sdk_spec.loader.exec_module(sdk)
    report = {"schema_version": 1, "status": "running", "stage": STAGE,
        "host_origin": host_origin, "mod_origin": mod_origin, "source_sha": os.environ["CM_SOURCE_SHA"],
        "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"], "request_id": os.environ["CM_REQUEST_ID"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "host_builds": 0, "mod_builds": 0, "cache_writes": 0, "independent_consumer": "not_run",
        "actions": {}, "business": {}, "selections": {}}

    def run(label, args, timeout, *, cwd, env=None, exit_code=0):
        previous = Path.cwd()
        try:
            os.chdir(cwd)
            result = ci_progress.run(logs, label, [str(arg) for arg in args], timeout, env=env)
        finally:
            os.chdir(previous)
        if result.returncode != exit_code:
            raise RuntimeError(f"{label} exited {result.returncode}; see {label}.log")
        return (logs / (label + ".log")).read_text(encoding="utf-8")

    try:
        with windows.host_workspace(report) as work:
            bundle, receipt, report["host_job"] = windows.restore(host_origin, work)
            inputs, mod_receipt, report["mod_job"] = windows.restore(mod_origin, work, "state-mods")
            os.environ.pop("CM_POLICY_TOKEN", None)
            variants = composition.mod_packages(inputs, mod_receipt, state=True)
            identity = receipt["identity"]
            binaries = {name: windows.host_binary_pe(bundle / "bin" / name) for name in windows.BINS}
            package, report["runtime_package"] = tui.package_host(work, bundle, identity, binaries, logs, run)
            cli = package / "bin" / windows.BINS[0]
            profile, project = work / "profile", work / "project"
            project.mkdir()
            env = tui.child_environment(work, profile)
            identity_env = env | {"CODEX_HOME": env["USERPROFILE"], "CODEX_SQLITE_HOME": env["USERPROFILE"]}
            executable = host.verify_binary(cli, identity, env=identity_env)
            if executable != binaries[windows.BINS[0]]["sha256"]:
                raise RuntimeError("Restored State Host differs")
            report.update(host_id=identity["host_build_id"], executable_sha256=executable)
            cm = [cli, "cm", "--home", profile]

            def active():
                return host.sha(profile / "cm-profile.json")

            def action(label, *args, error=None):
                if error:
                    before = active(), windows.files(profile / "state/cm-files-v1/trees")
                output = run(label, [*cm, *args], 60, cwd=project, env=env, exit_code=1 if error else 0)
                result = action_record(output, label, error)
                if error and (active(), windows.files(profile / "state/cm-files-v1/trees")) != before:
                    raise RuntimeError("Rejected operation changed the active descriptor or State files: " + label)
                report["actions"][label] = result
                return result

            def selected(label, role):
                record = composition.generation(profile, {STATE_OWNER: variants[role]}, {STATE_OWNER})
                report["selections"][label] = record
                return record

            def state_file(label, schema_version):
                result = action(label, "state", "path", STATE_OWNER)
                path, root = Path(result["path"]), Path(result["root"])
                if (root.parent != profile / "state/cm-files-v1/trees"
                        or not re.fullmatch("[0-9a-f]{64}", root.name)
                        or path != root / STATE_OWNER / STATE_SCHEMA / str(schema_version)):
                    raise RuntimeError("Managed State path differs: " + label)
                return path / "值 value.json"

            def run_business(label, role, *, previous, value=None):
                report["business"][label] = business(sdk, label, cm, project, env, logs, run,
                    identity, executable, role, variants[role][1], previous=previous, value=value)

            action("state-install-v1", "install", variants["v1"][0])
            initial = selected("initial", "v1")
            old_object = initial["installed"][STATE_OWNER]
            original = state_file("state-path-v1", 1)
            run_business("state-v1-write", "v1", previous="", value="original-值")
            if original.read_text(encoding="utf-8") != "v1:original-值":
                raise RuntimeError("Native Mod did not write the initial State file")
            before = active()
            checkpoint = action("state-checkpoint", "state", "checkpoint")
            saved = checkpoint["checkpoint"]
            if (not re.fullmatch("[0-9a-f]{64}", saved) or checkpoint["generation"] != initial["generation"]
                    or not checkpoint["complete"] or checkpoint["owners"] != [STATE_OWNER] or active() != before):
                raise RuntimeError("Native checkpoint does not match the committed profile")
            checkpoint_dir = profile / "state/cm-files-v1/checkpoints" / saved
            checkpoint_files = windows.files(checkpoint_dir)
            if (host.sha(checkpoint_dir / "checkpoint.json") != saved
                    or (checkpoint_dir / "data" / STATE_OWNER / STATE_SCHEMA / "1" / original.name).read_bytes()
                    != original.read_bytes()):
                raise RuntimeError("Native checkpoint did not preserve the initial State bytes")

            compatible = variants["compatible"][0]
            action("state-install-conflict", "install", compatible, error="installation_conflict")
            action("state-replace-stale", "replace", STATE_OWNER, compatible, "--from", "0" * 64, error="input_drift")
            action("state-replace-compatible", "replace", STATE_OWNER, compatible, "--from", old_object)
            updated = selected("compatible", "compatible")
            new_object = updated["installed"][STATE_OWNER]
            if new_object == old_object or original != state_file("state-path-compatible", 1):
                raise RuntimeError("Compatible replacement did not preserve the owner tree and switch object identity")
            run_business("state-compatible-write", "compatible", previous="v1:original-值", value="changed-值")
            run_business("state-compatible-read", "compatible", previous="v1:changed-值")
            action("state-replace-incompatible", "replace", STATE_OWNER, variants["v2"][0], "--from", new_object,
                error="state_compatibility")
            action("state-rollback-unknown-checkpoint", "rollback", initial["generation"], "--restore", "0" * 64,
                error="state_checkpoint")
            rollback = action("state-rollback", "rollback", initial["generation"], "--restore", saved)
            restored = selected("restored", "v1")
            recovered = state_file("state-path-restored", 1)
            if (rollback["restored_checkpoint"] != saved or rollback["rollback_target"] != initial["generation"]
                    or restored["installed"][STATE_OWNER] != old_object or recovered == original
                    or recovered.read_text(encoding="utf-8") != "v1:original-值"
                    or windows.files(checkpoint_dir) != checkpoint_files):
                raise RuntimeError("Rollback differs from the sealed checkpoint and original Mod")
            run_business("state-restored-read", "v1", previous="v1:original-值")
            report["checkpoint_files"] = checkpoint_files
            if any(host.sha(package / path) != binaries[name]["sha256"]
                    for path, name in zip(tui.PACKAGE_PATHS, windows.BINS, strict=True)):
                raise RuntimeError("The packaged Host changed during State operations")
            snapshots = Path(env["TEMP"]) / "cm-snapshots"
            if not snapshots.is_dir() or any(snapshots.iterdir()):
                raise RuntimeError("Native State runtime left owned snapshots")
            report.update(host_content_unchanged=True, owned_snapshots_released=True)
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-host-state.json", report)


def self_check():
    record_run.require_hosted_linux()
    actual = action_record('fixture log\n{"already_native_executed":false,"code":"input_drift"}\n',
        "state-replace-stale", "input_drift")
    assert actual["code"] == "input_drift"
    for entry, kind in (("a/turn-budget.cmod", "state-mods"), ("v1/example-tool.cmod", "product-mods")):
        try:
            windows.archive_path(entry, kind=kind)
        except RuntimeError:
            pass
        else:
            raise AssertionError("Wrong artifact role accepted")
    for role in STATE_VARIANTS:
        assert windows.archive_path(f"{role}/example-tool.cmod", kind="state-mods").parts[0] == role
    try:
        action_record('{"already_native_executed":true,"code":"input_drift"}', "fixture", "input_drift")
    except RuntimeError:
        pass
    else:
        raise AssertionError("A successful native execution was accepted as a static rejection")


if __name__ == "__main__":
    main()
