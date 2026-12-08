#!/usr/bin/env python3
"""Install and run independently sealed A/B/C on one Windows ARM64 Host."""
import json
import os
from pathlib import Path
import re
import tempfile
import threading
import zipfile

import ci_progress
import host
import record_run
import windows_host_preflight as windows
import windows_host_tui as tui
from windows_mod_author import MODS, STATE_OWNER, STATE_SCHEMA, STATE_VARIANTS
from windows_x64_preflight import authority

STAGE = "native-host-composition"


def mod_packages(directory, receipt, *, state=False, machine=0xAA64):
    mods = receipt["mods"]
    paths = set()
    result = {}
    roles = dict.fromkeys(STATE_VARIANTS, STATE_OWNER) if state else MODS
    if set(mods) != set(roles):
        raise RuntimeError("Independent Mod roles differ")
    for role, name in roles.items():
        key = STATE_OWNER if state else "org.example." + name
        mod = mods[role]
        relative = f"{role}/{name}.cmod"
        package = directory / relative
        payload = mod["payload"]
        if (mod["status"] != "pass" or mod["id"] != key or mod["package"] != relative
                or payload["machine"] != machine or not payload["dll"]
                or host.sha(package) != mod["package_sha256"]
                or host.sha(directory / role / "Cargo.lock") != mod["lock_sha256"]):
            raise RuntimeError("Independent Mod receipt differs: " + key)
        if state:
            version, schema_version = STATE_VARIANTS[role]
            if (mod["version"] != version or mod["state"] !=
                    {"owner": key, "schema": STATE_SCHEMA, "version": schema_version, "preserve": True}):
                raise RuntimeError("State variant declaration differs: " + role)
        with zipfile.ZipFile(package) as archive:
            if sorted(archive.namelist()) != ["mod.toml", "payload.dll"]:
                raise RuntimeError("Unexpected Mod package members: " + key)
            for member, limit, digest in (("mod.toml", 65536, mod["manifest_sha256"]),
                    ("payload.dll", 32 * 1024 * 1024, payload["sha256"])):
                item = archive.getinfo(member)
                if not 0 < item.file_size <= limit or host.digest(archive.read(item)) != digest:
                    raise RuntimeError("Mod member content differs: " + key + "/" + member)
        paths.update({relative, f"{role}/Cargo.lock", f"{role}/LICENSE"})
        result[role if state else key] = (package, mod)
    if paths != {entry["path"] for entry in receipt["files"]}:
        raise RuntimeError("Independent Mod artifact inventory differs")
    return result


def generation(profile, mods, enabled):
    descriptor = host.read(profile / "cm-profile.json")
    digest = descriptor["generation"]
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise RuntimeError("Invalid active generation identity")
    path = profile / "store/generations" / digest
    current = host.read(path)
    if host.sha(path) != digest or set(current["installed"]) != set(mods) or set(current["enabled"]) != enabled:
        raise RuntimeError("The committed Mod selection differs")
    for key, (_, mod) in mods.items():
        content = current["installed"][key]
        if not re.fullmatch(r"[0-9a-f]{64}", content):
            raise RuntimeError("Invalid installed Mod identity")
        directory = profile / "store/objects" / content
        if (host.sha(directory / "mod.toml") != mod["manifest_sha256"]
                or host.sha(directory / "payload.dll") != mod["payload"]["sha256"]):
            raise RuntimeError("Installed object differs from its author's artifact: " + key)
    return {"generation": digest, "installed": current["installed"], "enabled": sorted(enabled)}


def install_enabled(profile, mods, run):
    for key, (path, _) in mods.items():
        run("install-" + key, ["install", path])
    active = generation(profile, mods, set(mods))
    (profile / "cm-runtime.toml").write_text('format_version = 2\nenabled = []\n'
        '[mods."org.example.turn-budget".policy]\nmax_main_samples = 1\n'
        'session_sources = ["cli"]\nrequest_kinds = ["turn"]\n', encoding="utf-8")
    run("lock-product-profile", ["lock"])
    return active


def business(label, bridge, cli, profile, directory, env, logs, identity, executable_sha256, selected, *,
             machine=0xAA64):
    cases = logs / label
    cases.mkdir()
    native = cases / "native.jsonl"
    requests, errors = [], []
    try:
        with tui.provider(requests, errors) as server:
            config = tui.configuration(directory, f"http://127.0.0.1:{server.server_port}")
            if selected:
                config += "tool_concurrency=1\n"
            (profile / "config.toml").write_text(config, encoding="utf-8")
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with ci_progress.stage(label):
                    terminal = tui.terminal([bridge, cli, profile], directory, env | {"CM_NATIVE_TRACE": str(native)},
                        cases, requests, requires_review=bool(selected), machine=machine)
            finally:
                server.shutdown()
                thread.join(timeout=5)
    finally:
        host.write(cases / "provider.json", {"requests": requests, "errors": errors})
    return verify_business(cases, terminal, requests, errors, identity, executable_sha256, selected)


def verify_business(cases, terminal, requests, errors, identity, executable_sha256, selected):
    trace = tui.core.trace_rows(cases / "native.jsonl")
    ready = [row["detail"] for row in trace if row["event"] == "ready"]
    budget = [row["detail"] for row in trace if row["event"] == "sampling-budget-admission"]
    concurrency = [row["detail"] for row in trace if row["event"] == "tool-concurrency-turn"]
    loaded = {row["detail"]["mod"] for row in trace if row["event"] == "init-complete"}
    reviews = sum(row["event"] == "tui-review-ready" for row in trace)
    if (len(requests) != 2 or sorted(row["kind"] for row in requests if row["completed"]) != ["prompt", "title"]
            or errors or len(ready) != 1 or ready[0]["plan"]["host"]["build_id"] != identity["host_build_id"]
            or ready[0]["plan"]["host"]["executable_sha256"] != executable_sha256
            or ready[0]["mod_count"] != len(selected) or loaded != selected
            or reviews != (2 if selected else 0)
            or not any(row["event"] == "backend-selected" and row["detail"]["transport"] == "InProcess" for row in trace)
            or trace[-1]["event"] != "stopped"):
        raise RuntimeError("Actual composition trace differs: " + cases.name)
    budget_admitted = any(row.get("mod") == "org.example.turn-budget" for row in budget)
    concurrency_limited = any(row.get("effective") == 1 for row in concurrency)
    if budget_admitted != bool(selected) or concurrency_limited != bool(selected):
        raise RuntimeError("Runtime budget or concurrency policy differs: " + cases.name)
    return {"terminal": terminal, "loaded": sorted(loaded), "sampling_budget_applied": budget_admitted,
        "configured_concurrency_effective": concurrency_limited, "provider_requests": len(requests),
        "reviews_ready": reviews}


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
        raise RuntimeError("Composition requires the reviewed stage and two sealed origins")
    report = {"schema_version": 1, "status": "running", "stage": STAGE, "host_origin": host_origin,
        "mod_origin": mod_origin, "source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "host_builds": 0, "mod_builds": 0, "cache_writes": 0, "independent_consumer": "not_run"}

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
            bundle, receipt, report["host_job"] = windows.restore(host_origin, work)
            directory, mod_receipt, report["mod_job"] = windows.restore(mod_origin, work, "product-mods")
            os.environ.pop("CM_POLICY_TOKEN", None)
            mods = mod_packages(directory, mod_receipt)
            identity = receipt["identity"]
            binaries = {name: windows.host_binary_pe(bundle / "bin" / name) for name in windows.BINS}
            package, report["runtime_package"] = tui.package_host(work, bundle, identity, binaries, logs, run)
            cli = package / "bin" / windows.BINS[0]
            profile, project = work / "profile", work / "project"
            project.mkdir()
            env = tui.child_environment(work, profile)
            identity_env = env | {"CODEX_HOME": env["USERPROFILE"], "CODEX_SQLITE_HOME": env["USERPROFILE"]}
            verified = host.verify_binary(cli, identity, env=identity_env)
            if verified != binaries[windows.BINS[0]]["sha256"]:
                raise RuntimeError("Restored composition Host differs")
            report.update(host_id=identity["host_build_id"], embedded_host_sha256=verified)
            cm = [cli, "cm", "--home", profile]
            active = report["installed_selection"] = install_enabled(profile, mods,
                lambda label, args: run(label, [*cm, *args], 60, cwd=project, env=env))

            bridge = work / "windows-host-tui.exe"
            compiler = Path(os.environ["VCToolsInstallDir"]) / "bin/Hostarm64/arm64/cl.exe"
            run("host-composition-bridge", [compiler, "/nologo", "/std:c17", "/O2", "/W4", "/WX", "/utf-8",
                f"/Fe:{bridge}", tui.ROOT / "fixtures/native-loader/windows-host-tui.c"], 60, cwd=work)
            report["bridge"] = windows.host_binary_pe(bridge)
            report["combined"] = business("combined", bridge, cli, profile, project, env, logs, identity,
                verified, set(mods))
            for key in mods:
                run("disable-" + key, [*cm, "disable", key], 60, cwd=project, env=env)
            inactive = report["disabled_selection"] = generation(profile, mods, set())
            if inactive["installed"] != active["installed"]:
                raise RuntimeError("Disabling Mods changed their installed identities")
            report["disabled"] = business("disabled", bridge, cli, profile, project, env, logs, identity,
                verified, set())
            if any(host.sha(package / path) != binaries[name]["sha256"]
                    for path, name in zip(tui.PACKAGE_PATHS, windows.BINS, strict=True)):
                raise RuntimeError("The shared packaged Host changed during composition")
            snapshots = Path(env["TEMP"]) / "cm-snapshots"
            if not snapshots.is_dir() or any(snapshots.iterdir()):
                raise RuntimeError("Composition left owned native snapshots")
            report.update(host_content_unchanged=True, owned_snapshots_released=True)
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-host-composition.json", report)


def self_check():
    record_run.require_hosted_linux()
    with tempfile.TemporaryDirectory() as work:
        directory = Path(work)
        mods = {}
        for role, name in MODS.items():
            target = directory / role
            target.mkdir()
            (target / "Cargo.lock").write_bytes(b"fixture lock")
            (target / "LICENSE").write_bytes(b"fixture license")
            relative = f"{role}/{name}.cmod"
            path = directory / relative
            with zipfile.ZipFile(path, "w") as archive:
                archive.writestr("mod.toml", b"manifest")
                archive.writestr("payload.dll", b"dll")
            mods[role] = {"id": "org.example." + name, "status": "pass", "package": relative,
                "manifest_sha256": host.digest(b"manifest"), "package_sha256": host.sha(path),
                "lock_sha256": host.digest(b"fixture lock"),
                "payload": {"machine": 0xAA64, "dll": True, "sha256": host.digest(b"dll")}}
        receipt = {"mods": mods, "files": windows.files(directory)}
        restored = directory / "restored"
        bundle = directory / "producer.zip"
        with zipfile.ZipFile(bundle, "w") as archive:
            for row in receipt["files"]:
                archive.write(directory / row["path"], row["path"])
        with zipfile.ZipFile(bundle) as archive:
            windows.extract(archive, restored, kind="product-mods")
        assert set(mod_packages(restored, receipt)) == {mod["id"] for mod in mods.values()}
        mods["a"]["payload"]["sha256"] = "0" * 64
        try:
            mod_packages(restored, receipt)
        except RuntimeError as error:
            assert "Mod member content differs" in str(error)
        else:
            raise AssertionError("Mismatched author payload accepted")


if __name__ == "__main__":
    main()
