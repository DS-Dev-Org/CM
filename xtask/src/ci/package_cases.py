"""M1-18 的离线目录和拒绝样本，供索引、目录选择与作者发布验收复用。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

OUT = Path("target/package-cases").resolve()
INPUT = Path("target/inputs").resolve()
NATIVE = {
    "linux-x64": "x86_64-unknown-linux-musl",
    "windows-x64": "x86_64-pc-windows-msvc",
    "windows-arm64": "aarch64-pc-windows-msvc",
}
SUPPORT = {"meter": ["windows-arm64"], "relay": ["linux-x64", "windows-x64"], "ink": ["any"]}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def save(path, obj):
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def unpack(path):
    with zipfile.ZipFile(path) as z:
        assert len(z.namelist()) == len(set(z.namelist()))
        return {name: z.read(name) for name in z.namelist()}


def build():
    OUT.mkdir(parents=True, exist_ok=True)
    source = os.environ["CM_SOURCE"]
    (OUT / "source").write_text(source + "\n")
    all_files = list(INPUT.glob("*/*.cmod"))
    assert len(all_files) == sum(map(len, SUPPORT.values()))
    native = {}
    names = {}
    for name, platforms in SUPPORT.items():
        dst = OUT / name
        dst.mkdir()
        version = {"version": "1.0.0", "cm_api": "^1.0", "files": []}
        for platform in platforms:
            file = f"{name}-1.0.0-{platform}.cmod"
            package, = [p for p in all_files if p.name == file]
            assert (package.parent / "source").read_text().strip() == source
            contents = unpack(package)
            mod = tomllib.loads(contents["mod.toml"].decode())
            assert (mod["id"], mod["version"], mod["cm_api"]) == (name, "1.0.0", version["cm_api"])
            assert set(contents) == {"mod.toml", "LICENSE", "NOTICE"} | (
                {mod["binary"]["path"]} if "binary" in mod else set()
            )
            if platform == "any":
                assert "binary" not in mod and mod["contributions"][0]["kind"] == "theme"
                theme = contents
            else:
                b = mod["binary"]
                assert b["target"] == NATIVE[platform] and "glibc_min" not in b
                assert sha(contents[b["path"]]) == b["sha256"]
                native[platform] = contents
                names[platform] = package
            shutil.copyfile(package, dst / file)
            version["files"].append({
                "name": file, "platform": platform, "target": NATIVE.get(platform),
                "url": f"https://fixtures.invalid/{name}/{file}",
                "size": package.stat().st_size, "sha256": sha(package.read_bytes()),
            })
        save(dst / "catalog.json", {"id": name, "versions": [version]})

    rejected = []

    def reject(case, name, target, error, files):
        path = OUT / "reject" / case / name
        path.parent.mkdir(parents=True)
        if isinstance(files, Path):
            shutil.copyfile(files, path)
        else:
            with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
                for key, data in files.items():
                    z.writestr(key, data)
        rejected.append({"case": case, "path": path.relative_to(OUT).as_posix(),
                         "target": target, "error": error, "sha256": sha(path.read_bytes())})

    x64 = native["windows-x64"]
    arm = native["windows-arm64"]
    assert x64["payload.dll"] != arm["payload.dll"]
    reject("two-architectures", "relay-1.0.0-windows-x64.cmod", NATIVE["windows-x64"],
           "undeclared native library", {**x64, "arm64.dll": arm["payload.dll"]})
    # 纯数据包中夹带真实 DLL，即使资源名、大小与摘要都合法，仍须拒绝。
    body = arm["payload.dll"]
    extra = f'\n[[resources]]\npath = "image.bin"\nsize = {len(body)}\nsha256 = "{sha(body)}"\n'
    reject("hidden-library", "ink-1.0.0-any.cmod", None, "executable attachment",
           {**theme, "mod.toml": theme["mod.toml"] + extra.encode(), "image.bin": body})
    for platform, contents in native.items():
        name = tomllib.loads(contents["mod.toml"].decode())["id"]
        reject("fake-any-" + platform, f"{name}-1.0.0-any.cmod", NATIVE[platform],
               "-any.cmod is reserved", names[platform])
    save(OUT / "reject.json", rejected)
    print("catalogs", SUPPORT, "rejections", [case["case"] for case in rejected])

def packaged_cli(root, program, *, capabilities=("runtime.tool.v1", "ui.theme"), bundle=None):
    # 沿用 cm-runtime/tests/fixture/managed.rs 的临时清单。
    suffix = program.suffix
    exe = root / "bin" / ("cm" + suffix)
    exe.parent.mkdir(parents=True)
    shutil.copy2(program, exe)
    release = "package-cases"
    executables = {exe}
    if bundle is not None:
        release = os.environ["CM_SOURCE"]
        for name in ("cm-mod-host", f"ld-musl-{os.uname().machine}.so.1", "libgcc_s.so.1"):
            member = exe.parent / name
            shutil.copy2(bundle / name, member)
            executables.add(member)
    save(root / "cm-host.json", {
        "host_build_id": release, "host_api_version": "0.1.0", "codex_version": "0.175.0",
        "host_release_id": release, "capabilities": capabilities, "abis": [],
    })
    files = ["bin/codex-code-mode-host" + suffix, "codex-path/rg" + suffix,
             "dependency-inventory.json", "licenses/test"]
    if suffix:
        files += ["codex-resources/codex-command-runner.exe", "codex-resources/codex-windows-sandbox-setup.exe"]
    elif sys.platform == "darwin":
        files += ["bin/codex-exec-server", "codex-resources/voice/bin/codex-voice-host"]
    elif sys.platform == "linux":
        files.append("codex-resources/bwrap")
    for name in files:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"fixture")
    members = [{"path": f.relative_to(root).as_posix(), "mode": "100755" if f in executables else "100644",
                "sha256": sha(f.read_bytes())} for f in root.rglob("*") if f.is_file()]
    save(root / "cm-runtime-files.json", {"schema_version": 1, "files": members, "system_files": []})
    return exe


def snapshot(home):
    state = {"current": sha((home / "current").read_bytes())}
    for folder in ["store", "generations"]:
        assert (home / folder).is_dir()
        for entry in (home / folder).rglob("*"):
            assert not entry.is_symlink()
            state[entry.relative_to(home).as_posix()] = sha(entry.read_bytes()) if entry.is_file() else None
    return sha(json.dumps(state, sort_keys=True).encode())


def verify(work, program):
    target = os.environ["CM_TARGET"]
    assert (INPUT / "source").read_text().strip() == os.environ["CM_SOURCE"]
    cli = packaged_cli(work / "package", program)
    home = work / "profile"
    drop = work / "incoming"
    drop.mkdir()
    env = dict(os.environ, CM_FIXTURE_HOME=str(home), CODEX_HOME=str(work / "codex"))
    for key in ("LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT", "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH"):
        env.pop(key, None)

    def mod(*args, ok=True):
        proc = subprocess.run([cli, "mod", *args, "--json"], env=env, cwd=work, capture_output=True, text=True)
        assert proc.returncode == (0 if ok else 1), (args, proc)
        obj = json.loads(proc.stdout)
        assert obj["already_native_executed"] is False, obj
        return obj

    report = {"target": target, "cli": sha(cli.read_bytes()), "installed": {}, "missing": {},
              "rejected": []}

    def stage(src, digest):
        path = drop / src.name
        shutil.copyfile(src, path)
        assert list(drop.iterdir()) == [path] and sha(path.read_bytes()) == digest
        return path

    foreign = []
    for name, platforms in SUPPORT.items():
        catalog = read(INPUT / name / "catalog.json")
        version, = catalog["versions"]
        assert catalog["id"] == name and version["cm_api"] == "^1.0"
        assert [f["platform"] for f in version["files"]] == platforms
        wanted = None if platforms == ["any"] else target
        selected = [f for f in version["files"] if f["target"] == wanted]
        foreign.extend((name, f) for f in version["files"] if f["target"] and f["target"] != target)
        if not selected:
            assert target not in [NATIVE[p] for p in platforms]
            report["missing"][name] = platforms
            assert not list(drop.iterdir())
            continue
        item, = selected
        path = stage(INPUT / name / item["name"], item["sha256"])
        assert path.stat().st_size == item["size"]
        subprocess.run(["cargo", "cm", "check", str(path)], check=True)
        receipt = mod("install", path)
        assert receipt["committed"] and name in receipt["installed"], receipt
        path.unlink()
        listing = mod("list")
        row = listing["mods"][name]
        assert listing["generation"] == receipt["generation"] and row["enabled"], listing
        assert row["version"] == version["version"], row
        assert any(e["resource"] == ("ui.theme" if name == "ink" else "greet") for e in row["extensions"]), row
        report["installed"][name] = {"file": item["name"], "sha256": item["sha256"],
                                     "generation": receipt["generation"]}
    assert "ink" in report["installed"] and set(report["installed"]) == set(listing["mods"])
    before = snapshot(home)

    def reject(case, src, digest, messages):
        path = stage(src, digest)
        check = subprocess.run(["cargo", "cm", "check", str(path)], capture_output=True, text=True)
        assert check.returncode == 1, check
        failure = mod("install", path, ok=False)
        assert failure["reason"] == "input_rejected", failure
        for message in messages:
            assert message in check.stderr and message in failure["message"], (case, check, failure)
        path.unlink()
        assert snapshot(home) == before and mod("list") == listing, case
        report["rejected"].append({"case": case, "sha256": digest, "check": check.stderr.strip(),
                                    "install": failure["message"], "unchanged": before})

    for name, f in foreign:
        reject("foreign-" + f["platform"], INPUT / name / f["name"], f["sha256"],
               ["binary.target", target, f["target"]])
    for item in read(INPUT / "reject.json"):
        if item["target"] in (None, target):
            reject(item["case"], INPUT / item["path"], item["sha256"], [item["error"]])
    # 项目入口也要在产出归档前拒绝载荷，保留上次的合法打包结果。
    project = work / "bad-source"
    shutil.copytree(Path(__file__).parent / "fixtures/package-cases/ink", project)
    output = project / "ink-1.0.0-any.cmod"
    clean = INPUT / "ink" / output.name
    shutil.copyfile(clean, output)
    hidden = unpack(INPUT / "reject/hidden-library" / output.name)
    (project / "image.bin").write_bytes(hidden["image.bin"])
    with (project / "mod.toml").open("a", encoding="utf-8") as manifest:
        manifest.write('\n[[resources]]\npath = "image.bin"\n')
    for verb in ("check", "pack"):
        failed = subprocess.run(["cargo", "cm", verb], cwd=project, capture_output=True, text=True)
        assert failed.returncode == 1 and "executable attachment" in failed.stderr, failed
        assert output.read_bytes() == clean.read_bytes()
    report["source_rejected"] = ["check", "pack"]
    assert snapshot(home) == before
    report["snapshot"] = before
    save(OUT / "verified.json", report)
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    if sys.argv[1] == "build":
        build()
    elif sys.argv[1] == "install":
        with tempfile.TemporaryDirectory() as tmp:
            verify(Path(tmp).resolve(), Path(sys.argv[2]).resolve())
    else:
        raise ValueError("unknown package fixture command")
