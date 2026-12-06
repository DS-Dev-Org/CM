#!/usr/bin/env python3
"""Verify direct tool concurrency on a sealed Windows ARM64 Host and C."""
import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tomllib

import ci_progress
import host
import record_run
import windows_host_composition as composition
import windows_host_preflight as windows
import windows_host_tui as tui
from windows_x64_preflight import authority

STAGE = "native-host-concurrency"
OWNER = "org.example.tool-concurrency"
CELLS = 4
MODEL = "gpt-5.5"


def permits(trace, limit, expected):
    waiting, running, released, turns = set(), set(), set(), set()
    peak = 0
    for row in trace:
        event = row["event"]
        if event not in ("tool-concurrency-wait", "tool-concurrency-acquired", "tool-concurrency-released"):
            continue
        call = row["detail"]["call_id"]
        turns.add(row["detail"]["turn"])
        if event == "tool-concurrency-wait" and call in expected - waiting:
            waiting.add(call)
        elif event == "tool-concurrency-acquired" and call in waiting - running - released:
            running.add(call)
            peak = max(peak, len(running))
        elif event == "tool-concurrency-released" and call in running:
            running.remove(call)
            released.add(call)
        else:
            raise RuntimeError("Unexpected permit transition: " + event + " " + call)
    if running or released != expected or len(turns) != 1 or peak != limit:
        raise RuntimeError(f"Direct leaf permits: expected peak {limit}, observed {peak}, completed {len(released)}")
    return peak, turns.pop()


def direct_case(fixture, cli, profile, project, catalog, env, work, logs, verified, mod, limit):
    name = f"direct-{limit}"
    evidence = logs / name
    evidence.mkdir()
    leaves = work / name
    leaves.mkdir()
    release = leaves / "release"
    trace_path = evidence / "native.jsonl"
    expected_names = {f"{name}-{i}.entered" for i in range(CELLS)}
    call_ids = {f"g03-leaf-{i}" for i in range(CELLS)}
    provider = fixture.Provider(cells=CELLS)

    def entered():
        markers = list(leaves.glob("*.entered"))
        for path in markers:
            info = path.lstat()
            if (path.name not in expected_names or not stat.S_ISREG(info.st_mode) or info.st_size
                    or info.st_nlink != 1 or getattr(info, "st_file_attributes", 0) & 0x400):
                raise RuntimeError("Unexpected MCP leaf marker: " + path.name)
        return {path.name for path in markers}

    try:
        python_args = ["-B", os.fspath(tui.ROOT / "fixtures/tool-concurrency/driver.py"), "mcp", str(leaves)]
        config = tui.configuration(project, provider.endpoint) + (
            f"tool_concurrency={limit}\nmodel_catalog_json={json.dumps(str(catalog))}\n"
            f"mcp_servers.g03.command={json.dumps(sys.executable)}\n"
            f"mcp_servers.g03.args={json.dumps(python_args)}\n"
            "mcp_servers.g03.required=true\n"
            "mcp_servers.g03.startup_timeout_sec=30\nmcp_servers.g03.tool_timeout_sec=90\n")
        tomllib.loads(config)
        (profile / "config.toml").write_text(config, encoding="utf-8")
        args = tui.core.cli_arguments(cli, project, provider.endpoint, sandboxed=True)[1:]
        args[args.index("--sandbox") + 1] = "read-only"
        args[args.index("-m") + 1] = MODEL
        args[-1] = "CM_M02_" + name
        command = [str(cli), "cm", "--home", str(profile), "launch", "--", *args]
        host.write(evidence / "command.json", {"command": command, "mcp_args": python_args})
        child_env = env | {"CM_NATIVE_TRACE": str(trace_path)}
        with ci_progress.stage(name), (evidence / "stdout.log").open("wb") as stdout, \
                (evidence / "stderr.log").open("wb") as stderr:
            with subprocess.Popen(command, cwd=project, env=child_env, stdin=subprocess.DEVNULL,
                    stdout=stdout, stderr=stderr) as process:
                def barrier():
                    waiters = [row for row in tui.core.trace_rows(trace_path, waiting=True)
                        if row["event"] == "tool-concurrency-wait"]
                    return len(entered()) == limit and len(waiters) > limit

                try:
                    tui.core.await_barrier(barrier, process, "held MCP leaves and another actual waiter", timeout=60)
                    held = sorted(entered())
                    release.touch()
                    if process.wait(timeout=90):
                        raise RuntimeError(name + " did not exit successfully")
                finally:
                    release.touch(exist_ok=True)
                    if process.poll() is None:
                        try:
                            process.wait(timeout=8)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=10)
    finally:
        try:
            provider.close()
        finally:
            host.write(evidence / "provider.json", {"requests": provider.requests, "errors": provider.errors})

    rows = tui.core.trace_rows(trace_path)
    peak, turn = permits(rows, limit, call_ids)
    ready = [row["detail"] for row in rows if row["event"] == "ready"]
    settings = [row["detail"] for row in rows if row["event"] == "tool-concurrency-turn"
        and row["detail"]["turn"] == turn]
    outputs = {item["call_id"]: item["output"] for request in provider.requests
        for item in request["outputs"] if item["call_id"] in call_ids}
    observed = fixture.module("runtime-sdk/driver.py").text_values
    if (provider.errors or len(held) != limit or entered() != expected_names or set(outputs) != call_ids
            or any(f"leaf complete {name}-{i}" not in observed(outputs[f"g03-leaf-{i}"]) for i in range(CELLS))
            or len(ready) != 1 or ready[0]["mod_count"] != 1
            or ready[0]["plan"]["host"]["executable_sha256"] != verified
            or ready[0]["plan"]["mods"][OWNER]["payload_sha256"] != mod["payload"]["sha256"]
            or len(settings) != 1 or settings[0]["configured"] != limit or settings[0]["effective"] != limit
            or rows[-1]["event"] != "stopped"):
        raise RuntimeError("Actual direct tool concurrency proof differs: " + name)
    return {"limit": limit, "peak": peak, "turn": turn, "held_before_release": held,
        "completed_leaf_count": len(outputs), "native_stopped": True}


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
        raise RuntimeError("Native tool concurrency requires its stage and sealed origins")
    fixture_path = tui.ROOT / "fixtures/tool-concurrency/driver.py"
    fixture_spec = importlib.util.spec_from_file_location("cm_tool_concurrency_fixture", fixture_path)
    fixture = importlib.util.module_from_spec(fixture_spec)
    fixture_spec.loader.exec_module(fixture)
    report = {"schema_version": 1, "status": "running", "stage": STAGE,
        "host_origin": host_origin, "mod_origin": mod_origin, "source_sha": os.environ["CM_SOURCE_SHA"],
        "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"], "request_id": os.environ["CM_REQUEST_ID"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "host_builds": 0, "mod_builds": 0, "cache_writes": 0, "independent_consumer": "not_run",
        "cases": {}, "mcp_fixture_sha256": host.sha(fixture_path)}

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
            inputs, mod_receipt, report["mod_job"] = windows.restore(mod_origin, work, "product-mods")
            os.environ.pop("CM_POLICY_TOKEN", None)
            mods = composition.mod_packages(inputs, mod_receipt)
            cmod, mod = mods[OWNER]
            identity = receipt["identity"]
            binaries = {name: windows.host_binary_pe(bundle / "bin" / name) for name in windows.BINS}
            package, report["runtime_package"] = tui.package_host(work, bundle, identity, binaries, logs, run)
            cli = package / "bin" / windows.BINS[0]
            profile, project = work / "profile", work / "project"
            project.mkdir()
            env = tui.child_environment(work, profile)
            verified = host.verify_binary(cli, identity,
                env=env | {"CODEX_HOME": env["USERPROFILE"], "CODEX_SQLITE_HOME": env["USERPROFILE"]})
            if verified != binaries[windows.BINS[0]]["sha256"]:
                raise RuntimeError("The restored concurrency Host differs")
            report.update(host_id=identity["host_build_id"], executable_sha256=verified,
                mod_artifact_payload_sha256=mod["payload"]["sha256"])
            run("install-tool-concurrency", [cli, "cm", "--home", profile, "install", cmod], 60,
                cwd=project, env=env)
            selection = {OWNER: (cmod, mod)}
            report["selection"] = composition.generation(profile, selection, {OWNER})
            pinned_catalog = tui.ROOT / host.HOST / "codex-rs/models-manager/models.json"
            models = host.read(pinned_catalog)
            model, = [row for row in models["models"] if row["slug"] == MODEL]
            if model["supports_parallel_tool_calls"] is not True or model.get("tool_mode") is not None:
                raise RuntimeError("The pinned fixture model does not permit direct parallel tool calls")
            # The controlled provider sends direct tool calls in the first response.
            model["supports_search_tool"] = False
            catalog = work / "direct-models.json"
            host.write(catalog, models)
            report.update(model=MODEL, pinned_model_catalog_sha256=host.sha(pinned_catalog),
                model_catalog_sha256=host.sha(catalog))
            for limit in (1, 2):
                report["cases"][f"direct-{limit}"] = direct_case(fixture, cli, profile, project, catalog,
                    env, work, logs, verified, mod, limit)
            if (composition.generation(profile, selection, {OWNER}) != report["selection"]
                    or any(host.sha(package / path) != binaries[name]["sha256"]
                        for path, name in zip(tui.PACKAGE_PATHS, windows.BINS, strict=True))):
                raise RuntimeError("Host or selected Mod changed during tool concurrency")
            snapshots = Path(env["TEMP"]) / "cm-snapshots"
            if not snapshots.is_dir() or any(snapshots.iterdir()):
                raise RuntimeError("Tool concurrency left owned native snapshots")
            report.update(host_content_unchanged=True, owned_snapshots_released=True)
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-host-concurrency.json", report)


def self_check():
    record_run.require_hosted_linux()
    trace = [{"event": "tool-concurrency-" + event, "detail": {"call_id": call, "turn": "x"}}
        for event, call in (("wait", "a"), ("wait", "b"), ("acquired", "a"), ("acquired", "b"),
                            ("released", "b"), ("released", "a"))]
    assert permits(trace, 2, {"a", "b"}) == (2, "x")
    for bad, limit in ((trace, 1), (trace[:-1], 2)):
        try:
            permits(bad, limit, {"a", "b"})
        except RuntimeError:
            pass
        else:
            raise AssertionError("Invalid direct leaf permit trace accepted")


if __name__ == "__main__":
    main()
