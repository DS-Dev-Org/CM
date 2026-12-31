"""Windows 和 macOS 构建库的独立候选。按作业原件校验两份程序与两份调试档。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from delivery import DOCUMENTS
from runtime_files import inventory, seal, verify_unpack
from symbols import pair, record, require, symbolize

incoming = Path("incoming")
out = Path("target/desktop")
suffix = ".exe" if os.name == "nt" else ""


def save(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def add_tools(root, origin):
    package = incoming / "codex.tar.gz"
    pin = tomllib.loads(Path("upstream.toml").read_text())
    require(record(package)["sha256"] == origin["codex"], "upstream digest")
    with tarfile.open(package) as tar:
        layout = json.load(tar.extractfile("codex-package.json"))
        require(layout["target"] == origin["target"] and layout["version"] == pin["tag"].removeprefix("rust-v")
                and layout["entrypoint"] == "bin/codex" + suffix
                and layout["execServer"] == "bin/codex-exec-server" + suffix, "upstream layout")
        names = {"bin/codex-code-mode-host" + suffix, layout["execServer"], "codex-path/rg" + suffix}
        if suffix:
            names.update({"codex-resources/codex-command-runner.exe",
                          "codex-resources/codex-windows-sandbox-setup.exe"})
        else:
            names.add("codex-resources/voice/bin/codex-voice-host")
        helpers = [m for m in tar if m.name in names or m.name.startswith("codex-resources/voice/")]
        paths = [m.name for m in helpers]
        require(names <= set(paths) and len(paths) == len(set(paths))
                and all(m.isfile() or m.isdir() for m in helpers), "upstream helpers")
        tar.extractall(root, members=helpers, filter="data")
        if not suffix:
            require(all((root / n).is_file() and os.access(root / n, os.X_OK) for n in names),
                    "unusable upstream helper")
    layout["entrypoint"] = "bin/cm" + suffix
    save(root / "codex-package.json", layout)
    licenses = root / "licenses"
    licenses.mkdir()
    for name in DOCUMENTS:
        shutil.copyfile(name, licenses / name)
    for name in ("LICENSE", "NOTICE"):
        source = incoming / ("codex-" + name)
        require(record(source)["sha256"] == origin[name], "codex license")
        shutil.copyfile(source, licenses / source.name)
    rg = subprocess.check_output([root / ("codex-path/rg" + suffix), "--version"], text=True).splitlines()[0]
    require(rg.startswith("ripgrep 16.0.0 ") and record(incoming / "ripgrep.tar.gz")["sha256"] == origin["rg"],
            "ripgrep license source")
    with tarfile.open(incoming / "ripgrep.tar.gz") as tar:
        for name in ("LICENSE-MIT", "UNLICENSE"):
            text = tar.extractfile(f"ripgrep-16.0.0-x86_64-unknown-linux-musl/{name}").read()
            require(len(text) > 500, "missing license")
            (licenses / ("ripgrep-" + name)).write_bytes(text)
    return dict(upstream=pin, version=layout["version"], rg=rg, package=record(package))


def verify_symbols(root, origin):
    pairs = origin["pairs"]
    target = origin["target"]
    names = {"cm" + suffix, "cm-mod-host" + suffix}
    require(set(pairs) == names, "program selection")
    for name in sorted(names):
        binary = root / "bin" / name
        proof = pairs[name]
        archive = incoming / proof["symbols"]["name"]
        require(record(archive) == proof["symbols"] and proof["target"] == target, "wrong archive")
        require(record(incoming / name) == proof["program"], "program changed in transfer")
        shutil.copyfile(incoming / name, binary)
        binary.chmod(0o755)
        with tempfile.TemporaryDirectory(dir=out) as temp:
            with tarfile.open(archive) as tar:
                require(all(m.isfile() or m.isdir() for m in tar), "linked symbols")
                tar.extractall(temp, filter="data")
            debug, = Path(temp).iterdir()
            require(pair(binary, debug, target) == proof["identity"], "wrong debug identity")
            require(symbolize(binary, debug, target, binary) == proof["address"], "main address changed")
            other, = names - {name}
            try:
                pair(incoming / other, debug, target)
            except ValueError as exc:
                require("不匹配" in str(exc), str(exc))
            else:
                raise ValueError("accepted swapped debug file")


def assemble():
    origin = json.loads(os.environ["CM_ORIGIN"])
    platform = origin["platform"]
    lane = origin["lane"]
    repo = "DS-Dev-Org/CM-build-" + platform + {"standard": "", "mbx": "-mbx"}[lane]
    require(repo == os.environ["GITHUB_REPOSITORY"] == origin["repository"], "wrong build repository")
    require(origin["host_run"] != origin["worker_run"], "missing independent origins")
    require(origin["target"].endswith("-pc-windows-msvc" if suffix else "-apple-darwin"), "wrong native OS")
    out.mkdir(parents=True)
    root = out / "stage"
    root.mkdir()
    vendor = add_tools(root, origin)
    verify_symbols(root, origin)
    caps = incoming / "cases/capabilities.json"
    require(record(caps)["sha256"] == origin["cases"]["capabilities.json"], "capability digest")
    capabilities = json.loads(caps.read_bytes())
    require(capabilities and capabilities == sorted(set(capabilities)), "capabilities")
    save(root / "cm-host.json", dict(host_build_id=origin["source"], host_api_version="0.1.0",
         host_release_id="cm-" + origin["source"], codex_version=vendor["version"], capabilities=capabilities, abis=[]))
    save(root / "dependency-inventory.json", dict(software=vendor, target=origin["target"], pipeline=lane,
         host=origin["host_run"], worker=origin["worker_run"]))
    files = inventory(root)
    save(root / "cm-runtime-files.json", files)
    package = out / ("cm-" + platform + ".tar.gz")
    seal(root, package, files)
    report = dict(binding=origin, runtime=record(package), inventory=files, pairs=origin["pairs"],
                  rejected_swapped_symbols=True, tools=vendor)
    dest = out / "restored"
    verify_unpack(package, dest, report)
    exe = (dest / "bin" / ("cm" + suffix)).resolve()
    home = out / "isolated-home"
    home.mkdir(mode=0o700)
    start = time.monotonic_ns()
    line = subprocess.check_output([exe, "--version"], cwd=home, text=True,
                                   env=dict(os.environ, CODEX_HOME=str(home.resolve())),
                                   timeout=300 if platform == "macos-x64" else 120)
    report["first_start_us"] = (time.monotonic_ns() - start) // 1000
    report["version"] = line.strip()
    require(report["version"] == "cm " + vendor["version"] + "-0.1.0", "wrong version")
    save(out / "release.json", report)
    print(platform, lane, report["version"], report["runtime"])


if __name__ == "__main__":
    assemble()
