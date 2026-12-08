#!/usr/bin/env python3
"""Build independent business and state Mods on native Windows workers."""
import json
import os
from pathlib import Path
import re
import shutil
import tomllib
import zipfile

import ci_progress
import host
import record_run
import windows_host_preflight as windows
from windows_runtime_preflight import GIT_CONFIG
from windows_native_inputs import X64_TARGET
from windows_x64_preflight import authority, pe_fixture

ROOT = Path(__file__).resolve().parents[2]
STAGE = "native-mods"
DOMAIN = "cm.windows-product-mods.v1"
MODS = {"a": "turn-budget", "b": "review-before-send", "c": "tool-concurrency"}
STATE_STAGE = "native-state-mods"
STATE_DOMAIN = "cm.windows-state-mods.v1"
STATE_OWNER = "example-tool"
STATE_SCHEMA = "fixture-state"
STATE_VARIANTS = {"v1": ("1.0.0", 1), "compatible": ("1.1.0", 1), "v2": ("2.0.0", 2)}
TARGET_PROPERTIES = {windows.TARGET: ("arm64", 0xAA64, "armv8-a"), X64_TARGET: ("x64", 0x8664, "x86-64")}


def windows_manifest(source, payload, revision, *, target=windows.TARGET):
    template = source.read_text(encoding="utf-8")
    fields = tomllib.loads(template)
    binary = fields["binary"]
    del binary["glibc_min"]
    binary.update(path="payload.dll", size=payload["size"], sha256=payload["sha256"],
        target=target, cpu=TARGET_PROPERTIES[target][2], windows_min="10.0.26100")
    fields["provenance"]["revision"] = revision
    binary_table = "[binary]\n" + "".join(f"{name} = {json.dumps(value)}\n" for name, value in binary.items())
    text, binary_count = re.subn(r"(?ms)^\[binary\]\n.*?(?=^\[|\Z)", lambda _: binary_table + "\n", template)
    text, revision_count = re.subn(r'(?m)^revision = "[0-9a-f]{40}"$', f'revision = "{revision}"', text)
    if binary_count != 1 or revision_count != 1 or tomllib.loads(text) != fields:
        raise RuntimeError("Windows manifest projection changed unrelated fields")
    return text


def state_manifest(role, payload, revision, *, target=windows.TARGET):
    version, schema_version = STATE_VARIANTS[role]
    return f'''format_version = 3
id = "{STATE_OWNER}"
version = "{version}"
kind = "sdk"
dependencies = []
conflicts = []
resources = []

[binary]
path = "payload.dll"
size = {payload["size"]}
sha256 = "{payload["sha256"]}"
target = "{target}"
entry = "cm_mod_entry_v2"
cpu = "{TARGET_PROPERTIES[target][2]}"
windows_min = "10.0.26100"

[compat]
abi_major = 2
abi_minor_min = 2
abi_minor_max = 2
host_api_min = "0.6.0"
required_capabilities = ["runtime.tool.v1", "runtime.context_section.v1", "state.files.v1"]

[[contributions]]
id = "echo"
kind = "tool"
capability = "runtime.tool.v1"
resource = "{STATE_OWNER}__echo"

[[contributions]]
id = "context"
kind = "context_section"
capability = "runtime.context_section.v1"
resource = "{STATE_OWNER}__context"

[state]
owner = "{STATE_OWNER}"
schema = "{STATE_SCHEMA}"
version = {schema_version}
preserve = true

[provenance]
repository = "https://github.com/DSLZL/CM"
revision = "{revision}"
release_notes = "Native file-state acceptance fixture."
license = "Apache-2.0"
'''


def build_mod(role, name, work, output, cargo, env, run, revision, *, target=windows.TARGET, state=False):
    source = ROOT / ("fixtures/mods" if state else "examples/mods") / name
    shared = [ROOT / "crates" / crate for crate in ("cm-abi", "cm-sdk")]
    paths = [*source.rglob("*"), *(path for crate in shared for path in crate.rglob("*"))]
    license_file = source / "LICENSE"
    package_name, mod_id = "cm-" + name, "org.example." + name
    flags = {}
    if state:
        license_file = ROOT / "examples/mods/turn-budget/LICENSE"
        paths.extend((ROOT / "fixtures/runtime-sdk/fixture.rs", license_file))
        package_name, mod_id = "cm-example-tool-fixture", STATE_OWNER
        flags = {"CM_FILE_STATE_VERSION": str(STATE_VARIANTS[role][1]), "CM_FILE_STATE_BUILD": role}
    sources = host.manifest(ROOT, paths)
    target_dir = work / ("target-" + role)
    build_env = env | flags | {"CARGO_TARGET_DIR": str(target_dir)}
    args = ["--manifest-path", source / "Cargo.toml", "--locked"]
    build_args = [*args, "--target", target, "--profile", "dev-small", "-j", "2"]
    if state:
        run(f"mod-{role}-clippy", [cargo, "clippy", *build_args, "--all-targets", "--", "-D", "warnings"],
            240, cwd=source, env=build_env)
    run(f"mod-{role}-unit", [cargo, "test", *build_args, "--lib"], 240, cwd=source, env=build_env)
    run(f"mod-{role}-build", [cargo, "build", *build_args], 240, cwd=source, env=build_env)
    metadata = json.loads(run(f"mod-{role}-metadata", [cargo, "metadata", *args, "--offline", "--format-version", "1",
        "--filter-platform", target], 60, cwd=source, env=build_env))
    workspace = {package["name"] for package in metadata["packages"] if package["source"] is None}
    if workspace != {"cm-abi", "cm-sdk", package_name} or host.manifest(ROOT, paths) != sources:
        raise RuntimeError(f"Mod {role} source graph or locked inputs differ")

    binary = target_dir / target / "dev-small" / (package_name.replace("-", "_") + ".dll")
    data = binary.read_bytes()
    payload = pe_fixture(data, True, expected_machine=TARGET_PROPERTIES[target][1])
    manifest = (state_manifest(role, payload, revision, target=target) if state
        else windows_manifest(source / "mod.toml", payload, revision, target=target))
    fields = tomllib.loads(manifest)
    if fields["id"] != mod_id or fields["binary"]["entry"] != "cm_mod_entry_v2":
        raise RuntimeError(f"Mod {role} identity or ABI entry differs")
    published = output / role
    published.mkdir()
    cmod = published / (name + ".cmod")
    with zipfile.ZipFile(cmod, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr("mod.toml", manifest)
        archive.writestr("payload.dll", data)
    shutil.copyfile(source / "Cargo.lock", published / "Cargo.lock")
    shutil.copyfile(license_file, published / "LICENSE")
    result = {"status": "pass", "id": fields["id"], "version": fields["version"], "payload": payload,
        "package": cmod.relative_to(output).as_posix(), "package_sha256": host.sha(cmod),
        "manifest_sha256": host.digest(manifest.encode("utf-8")), "lock_sha256": host.sha(source / "Cargo.lock"),
        "source_manifest_sha256": host.manifest_digest(sources), "source_files": len(sources),
        "workspace_packages": sorted(workspace), "build_target": str(target_dir)}
    if state:
        result.update(state=fields["state"], compile_env=flags)
    return result


def main():
    entry = record_run.require_hosted_worker(enabled=False)
    runner = Path(os.environ["RUNNER_TEMP"]).resolve()
    key, target = entry["key"], entry["target"]
    if key not in (windows.KEY, "windows-x64") or target not in TARGET_PROPERTIES:
        raise RuntimeError("Independent Mod authors require a native Windows target")
    arch, machine, _ = TARGET_PROPERTIES[target]
    if key != "windows-" + arch or entry["runner_arch"].lower() != arch:
        raise RuntimeError("Independent Mod author architecture differs from the target")
    authority(host.read(runner / "cm-worker-preflight.json"), entry, os.environ, key=key)
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    stage = os.environ["CM_PREFLIGHT_STAGE"]
    if (stage not in (STAGE, STATE_STAGE) or Path(os.environ["CM_SOURCE_DIR"]).resolve() != ROOT
            or not logs.is_relative_to(runner) or any(os.environ.get(name) != value for name, value in GIT_CONFIG.items())
            or any(os.environ.get(name) for name in
                ("CM_PREFLIGHT_HOST_ORIGIN", "CM_PREFLIGHT_NATIVE_ORIGIN", "CM_PREFLIGHT_MOD_ORIGIN",
                 "CM_PREFLIGHT_HOST_TESTS"))):
        raise RuntimeError("Independent Mod authors require the reviewed native stage")
    state = stage == STATE_STAGE
    kind = "state-mods" if state else "product-mods"
    roles = dict.fromkeys(STATE_VARIANTS, STATE_OWNER) if state else MODS
    identity = {"source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "job": "native-preflight", "repository": os.environ["GITHUB_REPOSITORY"],
        "source_repository": "DSLZL/CM", "target": target}
    report = {"schema_version": 1, "status": "running", "stage": stage, "origin": identity,
        "host_builds": 0, "cache_writes": 0, "composition": "not_run", "platform_enabled": False, "mods": {}}

    def run(label, args, timeout, *, cwd=ROOT, env=None):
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
        host.clean(ROOT)
        config = host.read(ROOT / ".github/cm-ci.json")
        toolchain = config["rust_toolchain"] + "-" + target
        ms_tools = Path(os.environ["VCToolsInstallDir"]) / "bin" / ("Host" + arch) / arch
        link = ms_tools / "link.exe"
        report["tools"] = {"link": windows.host_binary_pe(link, machine=machine)}
        components = ["--component", "clippy", "--component", "rustfmt"] if state else []
        run("mod-toolchain", ["rustup", "toolchain", "install", toolchain, "--profile", "minimal", *components], 180)
        cargo, rustc = (Path(run("mod-" + name + "-path", ["rustup", "which", "--toolchain", toolchain, name],
            30).strip()) for name in ("cargo", "rustc"))
        report["tools"].update(cargo=windows.host_binary_pe(cargo, machine=machine),
            rustc=windows.host_binary_pe(rustc, machine=machine))
        version = run("mod-rustc-version", [rustc, "-Vv"], 30)
        if "host: " + target not in version.splitlines():
            raise RuntimeError("Mod authors require a native compiler for " + target)
        report.update(toolchain=toolchain, rustc_version=version)
        publication = runner / f"cm-{key}-{kind}"
        with windows.host_workspace(report) as work:
            output = work / "mods"
            output.mkdir()
            env = {key: value for key, value in os.environ.items()
                if not key.upper().startswith(("CARGO_", "RUSTC", "RUSTFLAGS"))}
            env.update(CARGO_HOME=str(work / "cargo"), CARGO_INCREMENTAL="0", RUSTUP_TOOLCHAIN=toolchain,
                RUSTC=str(rustc), RUSTFLAGS="-Ctarget-feature=+crt-static",
                PATH=str(cargo.parent) + os.pathsep + env["PATH"], TEMP=str(work), TMP=str(work))
            env["CARGO_TARGET_" + target.upper().replace("-", "_") + "_LINKER"] = str(link)
            if state:
                run("mod-state-fmt", [cargo, "fmt", "--manifest-path",
                    ROOT / "fixtures/mods/example-tool/Cargo.toml", "--", "--check"], 60, env=env)
            for role, name in roles.items():
                try:
                    report["mods"][role] = build_mod(role, name, work, output, cargo, env, run,
                        identity["source_sha"], target=target, state=state)
                except Exception as error:
                    report["mods"][role] = {"status": "failed", "error": repr(error)}
            if any(row["status"] != "pass" for row in report["mods"].values()):
                raise RuntimeError("One or more independent Windows Mod authors failed")
            if state and len({row["payload"]["sha256"] for row in report["mods"].values()}) != len(roles):
                raise RuntimeError("State Mod variants must carry distinct native payloads")
            host.clean(ROOT)
            host.write(output / "build.json", {"schema_version": 1, "domain": STATE_DOMAIN if state else DOMAIN, "origin": identity,
                "mods": report["mods"], "tools": report["tools"], "toolchain": toolchain,
                "files": windows.files(output)})
            report["inventory"] = windows.files(output)
            output.rename(publication)
        report["status"] = "pass"
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / f"windows-{kind}.json", report)


def self_check():
    record_run.require_hosted_linux()
    for name in MODS.values():
        source = ROOT / "examples/mods" / name / "mod.toml"
        original = tomllib.loads(source.read_text(encoding="utf-8"))
        converted = tomllib.loads(windows_manifest(source, {"size": 1728, "sha256": "a" * 64}, "c" * 40))
        assert converted["binary"] == {"path": "payload.dll", "size": 1728, "sha256": "a" * 64,
            "target": windows.TARGET, "entry": "cm_mod_entry_v2", "cpu": "armv8-a", "windows_min": "10.0.26100"}
        assert all(converted[key] == original[key] for key in ("id", "compat", "contributions"))
        assert converted["provenance"]["revision"] == "c" * 40
        x64 = tomllib.loads(windows_manifest(source, {"size": 1728, "sha256": "a" * 64}, "c" * 40, target=X64_TARGET))
        assert x64["binary"] == converted["binary"] | {"target": X64_TARGET, "cpu": "x86-64"}
    for role, (version, schema_version) in STATE_VARIANTS.items():
        fields = tomllib.loads(state_manifest(role, {"size": 1728, "sha256": "a" * 64}, "c" * 40))
        assert fields["id"] == STATE_OWNER and fields["version"] == version
        assert fields["state"] == {"owner": STATE_OWNER, "schema": STATE_SCHEMA, "version": schema_version, "preserve": True}
        assert fields["binary"]["target"] == windows.TARGET and fields["binary"]["sha256"] == "a" * 64
        x64 = tomllib.loads(state_manifest(role, {"size": 1728, "sha256": "a" * 64}, "c" * 40, target=X64_TARGET))
        assert x64["binary"] == fields["binary"] | {"target": X64_TARGET, "cpu": "x86-64"}


if __name__ == "__main__":
    main()
