"""Exercise the sealed Windows ARM64 Host through its managed terminal entry."""
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import tomllib
import unicodedata
import zipfile

import ci_progress
import host
import record_run
import windows_host_preflight as windows
from windows_runtime_preflight import GIT_CONFIG
from windows_x64_preflight import authority

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "fixtures/native-loader"))
import core_acceptance as core

STAGE = "native-host-tui"
PROMPT = "CM Windows ARM64 中文输入"
REPLY = "CM Windows ARM64 terminal reply"
TITLE = "Check Windows ARM64 terminal"
TITLE_SCHEMA = {"type": "object", "properties": {"title": {"type": "string", "minLength": 1, "maxLength": 36}},
    "required": ["title"], "additionalProperties": False}
MAX_OUTPUT = 8 * 1024 * 1024
PACKAGE_PATHS = ("bin/codex.exe", "bin/codex-code-mode-host.exe", "codex-resources/codex-command-runner.exe",
    "codex-resources/codex-windows-sandbox-setup.exe")


def package_host(work, bundle, identity, binaries, logs, run):
    if any(os.environ.get(name) != value for name, value in GIT_CONFIG.items()):
        raise RuntimeError("Host packaging requires the fixed per-process Git configuration")
    host.prepare(ROOT, logs)
    return package_prebuilt_host(work, ROOT / host.HOST, bundle / "bin", identity, binaries, run, target=windows.TARGET)


def package_prebuilt_host(work, upstream, built, identity, binaries, run, *, target):
    arch, machine, rg_platform = {
        windows.TARGET: ("arm64", 0xAA64, "windows-aarch64"),
        windows.native.X64_TARGET: ("x64", 0x8664, "windows-x86_64"),
    }[target]
    if identity["inputs"]["target"] != target:
        raise RuntimeError("Host package target differs from its embedded identity")
    phase = "host-tui" if arch == "arm64" else "host-package"
    rg_pin = json.loads((upstream / "scripts/codex_package/rg").read_text(encoding="utf-8").split("\n", 1)[1])
    rg = rg_pin["platforms"][rg_platform]
    url = rg["providers"][0]["url"]
    archive = work / "ripgrep.zip"
    download = windows.native.download(url, archive, rg["digest"], rg["size"])
    if download["bytes"] != rg["size"] or rg["format"] != "zip" or rg["hash"] != "sha256":
        raise RuntimeError("Ripgrep archive differs from the pinned package input")
    rg_exe = work / "rg.exe"
    rg_names = ("LICENSE-MIT", "UNLICENSE")
    with zipfile.ZipFile(archive) as zipped:
        directory = rg["path"].rsplit("/", 1)[0]
        for name, limit in (("rg.exe", 8 * 1024 * 1024), *((item, 65536) for item in rg_names)):
            entries = [entry for entry in zipped.infolist() if entry.filename == directory + "/" + name]
            if len(entries) != 1 or not 0 < entries[0].file_size <= limit:
                raise RuntimeError("Missing, duplicate or oversized pinned ripgrep file: " + name)
            (work / name).write_bytes(zipped.read(entries[0]))
    rg_binary = windows.host_binary_pe(rg_exe, machine=machine)
    package = work / "package"
    flags = ("--entrypoint-bin", "--code-mode-host-bin", "--codex-command-runner-bin",
        "--codex-windows-sandbox-setup-bin")
    prebuilt = [value for flag, name in zip(flags, windows.BINS, strict=True) for value in (flag, built / name)]
    run(phase + "-package", [sys.executable, "-B", upstream / "scripts/build_codex_package.py",
        "--target", target, "--package-dir", package, "--package-version", "0.3.0-p04",
        "--strip", "none", "--rg-bin", rg_exe, *prebuilt], 90, cwd=work,
        env={**os.environ, "CODEX_REPO_ROOT": str(upstream)})
    for path, name in zip(PACKAGE_PATHS, windows.BINS, strict=True):
        if host.sha(package / path) != binaries[name]["sha256"]:
            raise RuntimeError("Packaged Host material differs from its sealed input: " + path)
    if host.sha(package / "codex-path/rg.exe") != rg_binary["sha256"]:
        raise RuntimeError("Packaged rg.exe differs from its pinned archive")
    licenses = package / "licenses"
    licenses.mkdir()
    for name in ("LICENSE", "NOTICE"):
        shutil.copyfile(upstream / name, licenses / ("codex-" + name))
    for name in rg_names:
        shutil.copyfile(work / name, licenses / ("ripgrep-" + name))
    host.write(package / "cm-host.json", identity)
    dumpbin = Path(os.environ["VCToolsInstallDir"]) / "bin" / ("Host" + arch) / arch / "dumpbin.exe"
    system = Path(os.environ["SystemRoot"]) / "System32"
    system_files, imports = set(), {}
    for name in (*PACKAGE_PATHS, "codex-path/rg.exe"):
        output = run(phase + "-imports-" + Path(name).stem, [dumpbin, "/nologo", "/dependents", package / name],
            30, cwd=work)
        names = sorted(set(re.findall(r"(?mi)^ {4}([a-z0-9_.-]+\.dll)\s*$", output)))
        if not names:
            raise RuntimeError("Missing direct PE imports for " + name)
        for dll in names:
            path = system / dll
            if path.is_file():
                system_files.add(str(path))
            elif not dll.lower().startswith(("api-ms-win-", "ext-ms-win-")):
                raise RuntimeError("Unresolved direct Windows dependency: " + dll)
        imports[name] = names
    materials = {"format": "cm-windows-direct-runtime-inputs-v1", "target": target,
        "host_build_id": identity["host_build_id"], "lock_sha256": identity["inputs"]["lock"],
        "ripgrep": download, "direct_imports": imports, "present_system_files": sorted(system_files)}
    host.write(package / "dependency-inventory.json", materials)
    inventory = package / "cm-runtime-files.json"
    host.write(inventory, {"schema_version": 1, "files": host.manifest(package), "system_files": sorted(system_files)})
    return package, {"runtime_inventory_sha256": host.sha(inventory), "materials": materials}


def configuration(directory, endpoint, *, model="gpt-5.4"):
    arguments = core.cli_arguments("codex", directory, endpoint, sandboxed=True)
    flags = arguments[:arguments.index("exec")]
    settings = [flags[index + 1] for index, flag in enumerate(flags) if flag == "-c"]
    settings += ["model=" + json.dumps(model), 'sandbox_mode="read-only"', "check_for_update_on_startup=false",
                 'projects.' + json.dumps(str(directory)) + '.trust_level="trusted"']
    text = "\n".join(settings) + "\n"
    tomllib.loads(text)
    return text


def child_environment(work, profile):
    env = {key: value for key, value in os.environ.items() if key.upper() in {
        "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PATH", "PATHEXT", "COMSPEC", "PROGRAMDATA",
        "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "OS", "PROCESSOR_ARCHITECTURE"}}
    user = work / "user"
    local, roaming, temp = user / "Local", user / "Roaming", work / "temp"
    for path in (local, roaming, temp):
        path.mkdir(parents=True)
    return env | {"HOME": str(user), "USERPROFILE": str(user), "LOCALAPPDATA": str(local),
        "APPDATA": str(roaming), "CODEX_HOME": str(profile), "CODEX_SQLITE_HOME": str(profile),
        "TEMP": str(temp), "TMP": str(temp), "TERM": "xterm-256color", "NO_PROXY": "127.0.0.1,localhost"}


def request_kind(data):
    inputs = [part.get("text") for item in data.get("input", []) if item.get("role") == "user"
        for part in item.get("content", []) if part.get("type") == "input_text"]
    output_format = (data.get("text") or {}).get("format")
    if output_format is None and PROMPT in inputs:
        return "prompt"
    if (output_format and output_format.get("type") == "json_schema" and output_format.get("schema") == TITLE_SCHEMA
            and any(isinstance(value, str) and value.startswith("Generate a concise, single-line task title")
                and value.endswith("\n\nUser prompt:\n" + PROMPT) for value in inputs)):
        return "title"
    return "unexpected"


def provider(requests, errors, *, bind="127.0.0.1", canary=None):
    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args):
            pass

        def do_GET(self):
            if canary is None:
                self.send_error(501)
                return
            try:
                canary(self)
            except Exception as error:
                errors.append(repr(error))
            finally:
                self.close_connection = True

        def do_POST(self):
            try:
                self.connection.settimeout(10)
                if (self.client_address[0] != "127.0.0.1" or self.path != "/v1/responses"
                        or not 0 < int(self.headers["Content-Length"]) <= 2 ** 21):
                    raise RuntimeError("Unexpected local TUI provider request")
                data = core.decode_request(self)
                kind = request_kind(data)
                row = {"path": self.path, "kind": kind, "model": data.get("model"), "completed": False}
                requests.append(row)
                if (kind == "unexpected" or row["model"] != "gpt-5.4"
                        or sum(request["kind"] == kind for request in requests) != 1):
                    raise RuntimeError("Unexpected or duplicate terminal provider request")
                reply = REPLY if kind == "prompt" else json.dumps({"title": TITLE})
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                item = {"type": "message", "id": "wa-tui-message-" + kind, "role": "assistant", "content": []}
                response = {"id": "wa-tui-response-" + kind}
                for event in (
                    {"type": "response.created", "response": response},
                    {"type": "response.output_item.added", "output_index": 0, "item": item},
                    {"type": "response.output_text.delta", "item_id": item["id"], "output_index": 0,
                        "content_index": 0, "delta": reply},
                    {"type": "response.output_item.done", "output_index": 0,
                        "item": item | {"content": [{"type": "output_text", "text": reply}]}},
                    {"type": "response.completed", "response": response |
                        {"usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}},
                ):
                    self.wfile.write(("data: " + json.dumps(event) + "\n\n").encode())
                    self.wfile.flush()
                row["completed"] = True
            except Exception as error:
                errors.append(repr(error))
            finally:
                self.close_connection = True

    return http.server.ThreadingHTTPServer((bind, 0), Handler)


def visible(output, expected):
    text = re.sub(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)", "", bytes(output).decode("utf-8", errors="replace"))
    screen = {}
    row, column = 0, 0
    # ConPTY sends changed cells across frames, so the input must be present in the same rendered row.
    for parameters, intermediate, command, characters in re.findall(
            r"\x1b\[([0-?]*)([ -/]*)([@-~])|([^\x1b]+)|\x1b.", text):
        if command and not intermediate and re.fullmatch(r"[0-9;]*", parameters):
            values = [int(part or 0) for part in parameters.split(";") if len(part) <= 3]
            if not values:
                continue
            position = values[0] or 1
            if command in ("H", "f"):
                row, column = position - 1, (values[1] or 1) - 1 if len(values) > 1 else 0
            elif command == "C":
                column += position
            elif command == "D":
                column = max(0, column - position)
            elif command == "J":
                if values[0] in (2, 3):
                    screen.clear()
                elif values[0] == 0:
                    screen = {line: cells for line, cells in screen.items() if line <= row}
                    if row in screen:
                        screen[row] = {cell: char for cell, char in screen[row].items() if cell < column}
                elif values[0] == 1:
                    screen = {line: cells for line, cells in screen.items() if line >= row}
                    if row in screen:
                        screen[row] = {cell: char for cell, char in screen[row].items() if cell > column}
            elif command == "K" and row in screen:
                cells = screen[row]
                screen[row] = {cell: char for cell, char in cells.items()
                    if (values[0] == 0 and cell < column) or (values[0] == 1 and cell > column)}
            elif command == "X" and row in screen:
                screen[row] = {cell: char for cell, char in screen[row].items()
                    if cell < column or cell >= column + position}
        for char in characters:
            if char == "\r":
                column = 0
            elif char == "\n":
                row += 1
            elif char == "\b":
                column = max(0, column - 1)
            elif char.isprintable():
                if row < 128 and column < 256:
                    cells = screen.setdefault(row, {})
                    cells[column] = char
                    if unicodedata.east_asian_width(char) in ("F", "W"):
                        column += 1
                        cells.pop(column, None)
                column += 1
    wanted = re.sub(r"\s+", "", expected)
    return any(wanted in re.sub(r"\s+", "", "".join(cells.get(i, " ") for i in range(max(cells) + 1)))
        for cells in screen.values() if cells)


def terminal(command, directory, env, logs, requests, *, requires_review=False, interaction=None, machine=0xAA64):
    output, diagnostics = bytearray(), bytearray()
    overflow = threading.Event()

    def drain(pipe, destination, bound):
        while block := pipe.read1(8192):
            if len(destination) + len(block) > bound:
                overflow.set()
            else:
                destination.extend(block)

    with subprocess.Popen(command, cwd=directory, env=env, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
        threads = [threading.Thread(target=drain, args=(pipe, data, bound), daemon=True) for pipe, data, bound in
            ((process.stdout, output, MAX_OUTPUT), (process.stderr, diagnostics, 16384))]
        for thread in threads:
            thread.start()
        cursor_replies = 0

        def send(data):
            process.stdin.write(b"W" + data.hex().encode() + b"\n")
            process.stdin.flush()

        def wait_for(predicate, phase):
            nonlocal cursor_replies
            deadline = time.monotonic() + 45
            while process.poll() is None and not overflow.is_set() and time.monotonic() < deadline:
                cursor_requests = output.count(b"\x1b[6n")
                while cursor_replies < cursor_requests:
                    send(b"\x1b[1;1R")
                    cursor_replies += 1
                if predicate():
                    return
                time.sleep(0.05)
            raise RuntimeError(f"Host TUI did not reach {phase}")

        def confirm_review(number):
            trace = Path(env["CM_NATIVE_TRACE"])
            wait_for(lambda: sum(row["event"] == "tui-review-ready" for row in
                core.trace_rows(trace, waiting=True)) >= number, f"review {number} ready")
            if number == 1:
                time.sleep(0.35)
                if requests:
                    raise RuntimeError("The provider received a draft before confirmation")
            send(b"y")

        ok = False
        try:
            wait_for(lambda: b"\x1b[?2004h" in output, "bracketed paste")
            process.stdin.write(b"R\n")
            process.stdin.flush()
            wait_for(lambda: b"CM_RESIZED\n" in diagnostics.replace(b"\r\n", b"\n"), "ConPTY resize")
            if interaction is None:
                if requires_review:
                    # Bracketed paste is enabled before Codex can review a submitted draft.
                    wait_for(lambda: b"\x1b]7501;state=idle:app=codex\x1b\\" in output, "idle session")
                offset = len(output)
                send(b"\x1b[200~" + PROMPT.encode() + b"\x1b[201~")
                wait_for(lambda: visible(output[offset:], PROMPT), "complete rendered input")
                time.sleep(0.2)
                send(b"\r")
                if requires_review:
                    confirm_review(1)
                wait_for(lambda: visible(output[offset:], REPLY), "rendered model reply")
                wait_for(lambda: any(row["kind"] == "title" and row["completed"] for row in requests),
                    "session title response")
                business = {"input_rendered_after_resize": PROMPT, "reply_rendered": REPLY}
            else:
                business = interaction(output, send, wait_for)
            quit_offset = len(output)
            send(b"/quit")
            wait_for(lambda: visible(output[quit_offset:], "/quit"), "rendered quit command")
            time.sleep(0.2)
            send(b"\r")
            if requires_review:
                confirm_review(2)
            process.stdin.close()
            code = process.wait(timeout=55)
            for thread in threads:
                thread.join(timeout=5)
            lines = diagnostics.decode("utf-8", errors="strict").splitlines()
            result = json.loads(lines[-1]) if lines else {}
            if (code or overflow.is_set() or any(thread.is_alive() for thread in threads)
                    or result.get("status") != "pass" or result.get("native_machine") != machine
                    or result.get("resize_applied") is not True or result.get("child_exit_code") != 0
                    or result.get("active_processes") != 0 or result.get("total_processes", 0) < 2
                    or result.get("drain_error") != 109 or result.get("output_bytes") != len(output)):
                raise RuntimeError("Host TUI did not exit normally and drain its process tree and terminal")
            ok = True
            return {**result, **business, "bracketed_paste": True, "required_review_confirmed": requires_review,
                "output_sha256": hashlib.sha256(output).hexdigest()}
        finally:
            if not process.stdin.closed:
                try:
                    process.stdin.close()
                except BrokenPipeError:
                    pass
            if process.poll() is None:
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
            for thread in threads:
                thread.join(timeout=2)
            if not ok:
                host.write(logs / "host-tui-terminal-tail.json", {
                    "terminal": bytes(output[-16384:]).decode("utf-8", errors="replace"),
                    "bridge": bytes(diagnostics[-4096:]).decode("utf-8", errors="replace")})


def main():
    entry = record_run.require_hosted_worker(enabled=False)
    runner = Path(os.environ["RUNNER_TEMP"]).resolve()
    authority(host.read(runner / "cm-worker-preflight.json"), entry, os.environ, key=windows.KEY)
    logs = Path(os.environ["CM_CI_LOG_DIR"]).resolve()
    origin = windows.read_origin(os.environ.get("CM_PREFLIGHT_HOST_ORIGIN", ""))
    if (os.environ.get("CM_PREFLIGHT_STAGE") != STAGE or Path(os.environ["CM_SOURCE_DIR"]).resolve() != ROOT
            or not logs.is_relative_to(runner) or not origin or os.environ.get("CM_PREFLIGHT_NATIVE_ORIGIN")
            or os.environ.get("CM_PREFLIGHT_HOST_TESTS")):
        raise RuntimeError("The actual Host TUI stage requires its exact reviewed source and one sealed Host origin")
    report = {"schema_version": 1, "status": "running", "stage": STAGE, "host_origin": origin,
        "source_sha": os.environ["CM_SOURCE_SHA"], "workflow_sha": os.environ["GITHUB_WORKFLOW_SHA"],
        "run_id": int(os.environ["GITHUB_RUN_ID"]), "run_attempt": int(os.environ["GITHUB_RUN_ATTEMPT"]),
        "host_builds": 0, "cargo_tests": 0, "cache_writes": 0, "product_consumer": "not_run", "platform_enabled": False}

    def run(label, args, timeout, *, cwd, env=None, check=True):
        previous = Path.cwd()
        try:
            os.chdir(cwd)
            result = ci_progress.run(logs, label, [str(arg) for arg in args], timeout, env=env)
        finally:
            os.chdir(previous)
        if not check:
            return result.returncode
        if result.returncode:
            raise RuntimeError(label + " failed; see " + label + ".log")
        return (logs / (label + ".log")).read_text(encoding="utf-8")

    try:
        with windows.host_workspace(report) as work:
            bundle, receipt, job = windows.restore(origin, work)
            os.environ.pop("CM_POLICY_TOKEN", None)
            identity = receipt["identity"]
            if identity.get("inputs", {}).get("target") != windows.TARGET:
                raise RuntimeError("Restored Host identity has the wrong target")
            binaries = {name: windows.host_binary_pe(bundle / "bin" / name) for name in windows.BINS}
            report.update(original_job=job, host_id=identity["host_build_id"], arm64_binaries=binaries)
            package, package_evidence = package_host(work, bundle, identity, binaries, logs, run)
            report["runtime_package"] = package_evidence
            cli = package / "bin" / windows.BINS[0]
            profile, directory = work / "profile", work / "project"
            directory.mkdir()
            env = child_environment(work, profile)
            identity_env = env | {"CODEX_HOME": env["USERPROFILE"], "CODEX_SQLITE_HOME": env["USERPROFILE"]}
            with ci_progress.stage("host-tui-identity"):
                verified_sha = host.verify_binary(cli, identity, env=identity_env)
            if verified_sha != binaries[windows.BINS[0]]["sha256"]:
                raise RuntimeError("Verified TUI Host content differs from its PE inventory")
            report["embedded_host_sha256"] = verified_sha
            cm = [str(cli), "cm", "--home", str(profile)]
            launch = [*cm, "launch", "--"]
            report.update(command=launch, forwarded_arguments=[])
            diagnostics = (("host-tui-version", ["--version"]), ("host-tui-management-help", ["cm", "--help"]))
            report["prelaunch_controls"] = {label: run(label, [cli, *args], 25, cwd=directory, env=identity_env,
                check=False) for label, args in diagnostics}
            profile_exit = run("host-tui-profile-init", [*launch, "--version"], 60, cwd=directory, env=env,
                check=False)
            if profile_exit:
                # Capture progress before workspace cleanup without reading profile contents.
                paths = {"profile": profile, "marker": profile / ".cm-owner",
                         "writer_lock": profile / ".cm-write.lock", "inbox": profile / "mods",
                         "objects": profile / "store/objects", "generations": profile / "store/generations",
                         "descriptor": profile / "cm-profile.json", "snapshot_root": Path(env["TEMP"]) / "cm-snapshots"}
                report["profile_init_paths"] = {label: path.exists() for label, path in paths.items()}
                report["profile_init_paths"]["generation_published"] = any(
                    re.fullmatch(r"[0-9a-f]{64}", path.name) for path in paths["generations"].glob("*"))
                if paths["descriptor"].is_file():
                    report["profile_readback"] = {
                        name: run("host-tui-profile-" + name, [*cm, name], 45, cwd=directory, env=env,
                            check=False)
                        for name in ("list", "doctor")}
                raise RuntimeError("host-tui-profile-init failed; see host-tui-profile-init.log")
            bridge = work / "windows-host-tui.exe"
            source = ROOT / "fixtures/native-loader/windows-host-tui.c"
            compiler = Path(os.environ["VCToolsInstallDir"]) / "bin/Hostarm64/arm64/cl.exe"
            report["fixture_sha256"] = host.sha(source)
            report["compiler"] = windows.host_binary_pe(compiler)
            run("host-tui-bridge-build", [compiler, "/nologo", "/std:c17", "/O2", "/W4", "/WX", "/utf-8",
                f"/Fe:{bridge}", source], 60, cwd=work)
            report["bridge"] = windows.host_binary_pe(bridge)
            requests, errors = [], []
            trace = logs / "host-tui-native.jsonl"
            with provider(requests, errors) as server:
                (profile / "config.toml").write_text(
                    configuration(directory, f"http://127.0.0.1:{server.server_port}"), encoding="utf-8")
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    with ci_progress.stage("actual-host-tui"):
                        report["terminal"] = terminal([bridge, cli, profile], directory,
                            env | {"CM_NATIVE_TRACE": str(trace)}, logs, requests)
                finally:
                    server.shutdown()
                    thread.join(timeout=5)
                    report.update(provider_requests=requests, provider_errors=errors)
            events = core.trace_rows(trace)
            ready = [event["detail"] for event in events if event["event"] == "ready"]
            if (len(requests) != 2 or sorted(row["kind"] for row in requests if row["completed"]) != ["prompt", "title"]
                    or errors or len(ready) != 1
                    or ready[0]["plan"]["host"]["executable_sha256"] != binaries[windows.BINS[0]]["sha256"]
                    or ready[0]["mod_count"] != 0 or ready[0]["plan"]["mods"]
                    or not any(event["event"] == "backend-selected" and event["detail"]["transport"] == "InProcess"
                        for event in events) or not any(event["event"] == "stopped" for event in events)):
                raise RuntimeError("Actual zero-Mod managed TUI and provider trace evidence is incomplete")
            snapshots = Path(env["TEMP"]) / "cm-snapshots"
            if not snapshots.is_dir() or any(snapshots.iterdir()):
                raise RuntimeError("Managed TUI supervisor did not release its snapshots")
            if any(host.sha(package / path) != binaries[name]["sha256"]
                    for path, name in zip(PACKAGE_PATHS, windows.BINS, strict=True)):
                raise RuntimeError("Sealed Host file contents changed during the terminal case")
            report.update(native_stopped=True, owned_snapshots_released=True, host_content_unchanged=True)
        report.update(status="pass", actual_host_tui="passed", loaded_mods=0)
    except BaseException as error:
        report.update(status="failed", error=repr(error))
        raise
    finally:
        host.write(logs / "windows-host-tui.json", report)


def self_check():
    record_run.require_hosted_linux()
    directory = Path("C:/tui test")
    cfg = tomllib.loads(configuration(directory, "http://127.0.0.1:3210"))
    assert cfg["model_providers"]["cm_fixture"]["base_url"] == "http://127.0.0.1:3210/v1"
    assert cfg["projects"][str(directory)]["trust_level"] == "trusted"
    assert cfg["sandbox_mode"] == "read-only" and cfg["check_for_update_on_startup"] is False
    assert visible(b"\x1b[1mCM Windows\x1b[0m ARM64 " + "中文输入".encode(), PROMPT)
    assert not visible(b"\x1b]0;" + PROMPT.encode() + b"\x07", PROMPT)
    split = b"\x1b[37;3HC\x1b[K\x1b[3;6Hproject\x1b[37;4HM\x1b[1CWindows\x1b[1CARM64\x1b[1C" + "中文输入".encode()
    assert visible(split, PROMPT)
    assert not visible(split + b"\x1b[37;3H\x1b[K", PROMPT)
    part = {"type": "input_text", "text": PROMPT}
    data = {"input": [{"role": "user", "content": [part]}]}
    assert request_kind(data) == "prompt"
    part["text"] = "Generate a concise, single-line task title\n\nUser prompt:\n" + PROMPT
    assert request_kind(data) == "unexpected"
    data["text"] = {"format": {"type": "json_schema", "schema": TITLE_SCHEMA}}
    assert request_kind(data) == "title"
    part["text"] = "/quit"
    assert request_kind(data) == "unexpected"

    seen, errors = [], []
    response = b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok"

    def canary(handler):
        seen.append(handler.raw_requestline)
        handler.connection.sendall(response)

    with provider([], errors, canary=canary) as server:
        server.timeout = 3
        thread = threading.Thread(target=server.handle_request, daemon=True)
        thread.start()
        line = b"GET /control HTTP/1.0\r\n"
        with socket.create_connection(server.server_address, timeout=3) as client:
            client.sendall(line + b"\r\n")
            with client.makefile("rb") as reply:
                assert reply.read(len(response) + 1) == response
        thread.join(timeout=3)
    assert seen == [line] and not errors and not thread.is_alive()


if __name__ == "__main__":
    main()
