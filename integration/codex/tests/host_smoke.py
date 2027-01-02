"""核对构建的 CM 与同版本官方 Codex 的 CLI 和 home 边界。"""

import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
from urllib.request import Request, urlopen
from zipfile import ZipFile


def invoke(binary, codex_directory, *args, timeout=30):
    env = {**os.environ, "CODEX_HOME": os.fspath(codex_directory), "NO_COLOR": "1"}
    env.pop("LD_LIBRARY_PATH", None)
    result = subprocess.run(
        [binary, *args], env=env, cwd=codex_directory.parent, text=True,
        encoding="utf-8", capture_output=True, timeout=timeout, check=False,
    )
    if result.returncode:
        raise RuntimeError(f"{binary.name} {args} exited {result.returncode}: {result.stderr}")
    return result.stdout


def files_under(directory):
    return {
        path.relative_to(directory): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in directory.rglob("*")
        if path.is_file() and not path.is_symlink()
    }


def seed_codex_directory(root):
    directory = root / ".codex"
    directory.mkdir(parents=True)
    (directory / "config.toml").write_bytes(b"# Shared config\n")
    (directory / "auth.json").write_bytes(b"{}\n")
    (directory / "sessions").mkdir()
    (directory / "sessions" / "existing.jsonl").write_bytes(b"{}\n")
    return directory


def verify_diagnostics(cm, codex_directory):
    home = codex_directory / "cm"
    home.mkdir(mode=0o700, exist_ok=True)
    mods = home / "mods"
    mods.mkdir(mode=0o700, exist_ok=True)
    archive = mods / "broken-1.0.0-any.cmod"
    secret = "private-fixture-value"
    with ZipFile(archive, "x") as package:
        package.writestr("mod.toml", f"format_version = 4\nid = 'broken'\ncm_api = 1\n# {secret}\n")
    env = {**os.environ, "CODEX_HOME": os.fspath(codex_directory), "NO_COLOR": "1", "CM_LOG": "debug"}
    env.pop("LD_LIBRARY_PATH", None)
    try:
        for flags in [[], ["--json"]]:
            result = subprocess.run(
                [cm, "mod", "list", *flags], env=env, cwd=codex_directory.parent,
                text=True, encoding="utf-8", capture_output=True, timeout=30, check=False,
            )
            if not result.returncode or secret in result.stdout + result.stderr:
                raise AssertionError("invalid manifest was accepted or private input was disclosed")
            relative = archive.relative_to(home).as_posix()
            if flags:
                error = json.loads(result.stdout)
                if (error.get("code") != "manifest_parse" or error.get("file") != relative
                        or error.get("field") != "cm_api" or os.fspath(home) in result.stdout):
                    raise AssertionError("incorrect public manifest diagnostic")
            elif relative not in result.stderr or "cm_api" not in result.stderr:
                raise AssertionError("missing manifest file or rule in CLI diagnostics")
    finally:
        archive.unlink()


def verify_cli(cm, official, cm_version, upstream_version, *, version_timeout=30):
    with tempfile.TemporaryDirectory(prefix="cm-host-test-") as temporary:
        root = Path(temporary)
        cm_root = root / "cm"
        reference_root = root / "reference"
        codex_directory = seed_codex_directory(cm_root)
        reference_directory = seed_codex_directory(reference_root)
        seed = files_under(cm_root)
        initial_reference = files_under(reference_root)

        def version(binary, directory):
            start = time.monotonic()
            result = invoke(binary, directory, "--version", timeout=version_timeout).strip()
            print(f"{binary.name} --version: {time.monotonic() - start:.2f}s", flush=True)
            return result

        actual_version = version(cm, codex_directory)
        if actual_version != f"cm {upstream_version}-{cm_version}":
            raise AssertionError(f"unexpected CM version {actual_version!r}")
        if version(official, reference_directory) != f"codex-cli {upstream_version}":
            raise AssertionError("official binary version differs from upstream.toml")

        official_help = invoke(official, reference_directory, "exec", "--help")
        cm_help = invoke(cm, codex_directory, "exec", "--help")
        expected = re.sub(r"\bcodex(?= exec\b)", "cm", official_help)
        if expected != cm_help:
            raise AssertionError("".join(difflib.unified_diff(
                expected.splitlines(keepends=True), cm_help.splitlines(keepends=True),
                fromfile="official", tofile="cm",
            )))
        for group in ["mod", "self"]:
            help_text = invoke(cm, codex_directory, group, "--help")
            if f"cm {group}" not in help_text:
                raise AssertionError(f"missing help for {group}")
        listing = json.loads(invoke(cm, codex_directory, "mod", "list", "--json"))
        if listing.get("command") != "list" or listing.get("mods") != {}:
            raise AssertionError("empty CODEX_HOME has unexpected mods")
        verify_diagnostics(cm, codex_directory)

        upstream_writes = set(files_under(reference_root)) - set(initial_reference)
        actual = files_under(cm_root)
        if any(actual.get(path) != digest for path, digest in seed.items()):
            raise AssertionError("CM changed seeded Codex config, auth, or sessions")
        unexpected = {
            path for path in actual.keys() - seed.keys() - upstream_writes
            if path.parts[:2] != (".codex", "cm")
        }
        if unexpected:
            raise AssertionError(f"CM created files outside .codex/cm: {sorted(unexpected)}")
    print(f"{actual_version}: upstream exec help, management help, diagnostics and home verified")


def compare_package_inputs(repository, cm):
    """仅供草稿验证。两个临时包共用本轮 CLI 的 Host，不提交交付回执。"""
    import importlib.util

    spec = importlib.util.spec_from_file_location("delivery", repository / "xtask/src/ci/delivery.py")
    delivery = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(delivery)
    # 绑定第 5 次正式推送已核对的 Linux x64 Host。没有正式请求、派发或凭据。
    host = "2022d0a4c427d6fa9efa997433d3111a467f05aeccdbb8856f2c9f234932c973"
    metadata = dict(sha256=host, size=cm.stat().st_size)
    inputs = dict(origins=[dict(id="fixture", programs=dict(host=metadata))],
                  pipeline="standard", platform="linux-x64", source=dict(sha=None),
                  request=None, worker=None, dispatch=None, evidence={})

    with tempfile.TemporaryDirectory(prefix="cm-package-input-") as directory:
        root = Path(directory)
        (root / "fixture").mkdir()
        shutil.copyfile(cm, root / "fixture/host.bin")
        baseline = delivery.DOCUMENTS
        assert baseline == ("LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE")
        samples = []
        for i, docs in enumerate((baseline, baseline + ("upstream.toml",))):
            delivery.DOCUMENTS = docs
            out = root / str(i)
            result = delivery.package(inputs, repository, root, out, None, None)
            assert result["compile_counts"] == {"host": 0} and result["test_starts"] == 0
            with tarfile.open(out / "cm-linux-x64.tar.gz", "r:gz") as archive:
                assert archive.getnames() == ["./cm", *("./" + name for name in docs)]
                hashes = {}
                for entry in archive.getmembers():
                    assert entry.isfile() and entry.mode == (0o755 if entry.name == "./cm" else 0o644)
                    with archive.extractfile(entry) as stream:
                        hashes[entry.name] = hashlib.file_digest(stream, "sha256").hexdigest()
            assert hashes["./cm"] == host
            samples.append(hashes)
            print("M1-14 package", i, result["package_sha256"], json.dumps(hashes), flush=True)
        extra = hashlib.sha256((repository / "upstream.toml").read_bytes()).hexdigest()
        assert samples[1] == {**samples[0], "./upstream.toml": extra}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("cm", type=Path)
    parser.add_argument("--fixtures", type=Path)
    reference = parser.add_mutually_exclusive_group(required=True)
    reference.add_argument("official", type=Path, nargs="?")
    reference.add_argument("--target")
    args = parser.parse_args()
    repository = Path(__file__).resolve().parents[3]
    # --target 对应官方 CLI 的发布目标。CM 的 Host 仍是 GNU 构建。
    if args.target == "x86_64-unknown-linux-musl":
        compare_package_inputs(repository, args.cm.resolve())
    upstream = tomllib.loads((repository / "upstream.toml").read_text(encoding="utf-8"))
    workspace = tomllib.loads((repository / "Cargo.toml").read_text(encoding="utf-8"))
    cm_version = workspace["workspace"]["package"]["version"]
    upstream_version = upstream["tag"].removeprefix("rust-v")
    if args.fixtures:
        from extensions import verify_extensions
        from model_io import verify_model_io
        verify_extensions(args.cm.resolve(), args.fixtures)
        verify_model_io(args.cm.resolve(), args.fixtures)
    if args.official:
        verify_cli(args.cm.resolve(), args.official.resolve(), cm_version, upstream_version)
        return
    with tempfile.TemporaryDirectory(prefix="cm-official-codex-") as temporary:
        official = fetch_reference(Path(temporary), upstream["tag"], args.target)
        # Rosetta 首次运行两个 x64 程序时可能超过 30 秒。后续命令保留原时限。
        verify_cli(args.cm.resolve(), official, cm_version, upstream_version,
                   version_timeout=120 if args.target == "x86_64-apple-darwin" else 30)


# 来自 openai/codex 的同名发行资产。锁定版本不再消耗共享 runner 的匿名 API 配额。
# 此表与 CLI 用例一起计入脚本指纹，更新摘要会触发重新验收。
REFERENCE_DIGESTS = {
    "rust-v0.175.0": {
        "codex-x86_64-unknown-linux-musl.tar.gz":
            "sha256:9ed2110b4f0a2792faa7ee5a6bec2c56c14204470affbdef0f03c4c184299c42",
        "codex-aarch64-unknown-linux-musl.tar.gz":
            "sha256:c0a23098ae235cb4336e04fe86a19dc0ffc81bcbcc07f7c1cc5e39dc88e11bad",
        "codex-x86_64-pc-windows-msvc.exe":
            "sha256:69d0b85808aac67e80670ac1ef90f608957f8fb0460ecbb3c88c16d100c39403",
        "codex-aarch64-pc-windows-msvc.exe":
            "sha256:db572c5dc7f3a45e53c6db7a88eabfde4190ca8af586e03e89ad99c484c5afa2",
        "codex-x86_64-apple-darwin.tar.gz":
            "sha256:35674209c472b04fb458ca4d02f46652b29de25d537cd7eea3cf21b8031e3356",
        "codex-aarch64-apple-darwin.tar.gz":
            "sha256:256570f8e2078e860bf28b03edd0f4494f30423a7ac87dfd6c4ea1263b263c3d",
    },
}


def reference_digest(tag, asset_name):
    if tag in REFERENCE_DIGESTS:
        return REFERENCE_DIGESTS[tag][asset_name]

    # 上游升级到新标签时仍按对应发行记录核对，不跨版本沿用旧摘要。
    api = Request(
        f"https://api.github.com/repos/openai/codex/releases/tags/{tag}",
        headers={"Accept": "application/vnd.github+json"},
    )
    if token := os.environ.get("GH_TOKEN"):
        api.add_header("Authorization", f"Bearer {token}")
    with urlopen(api, timeout=30) as response:
        release = json.load(response)
    asset = next(asset for asset in release["assets"] if asset["name"] == asset_name)
    return asset["digest"]


def fetch_reference(directory, tag, target):
    windows = target.endswith("-windows-msvc")
    binary = f"codex-{target}{'.exe' if windows else ''}"
    asset_name = binary if windows else f"{binary}.tar.gz"
    digest = reference_digest(tag, asset_name)
    url = f"https://github.com/openai/codex/releases/download/{tag}/{asset_name}"
    archive = directory / asset_name
    with urlopen(url, timeout=60) as response, archive.open("wb") as output:
        shutil.copyfileobj(response, output)
    with archive.open("rb") as source:
        if digest != f"sha256:{hashlib.file_digest(source, 'sha256').hexdigest()}":
            raise AssertionError(f"official asset digest differs for {asset_name}")
    executable = directory / binary
    if not windows:
        with tarfile.open(archive, "r:gz") as compressed:
            member = next(item for item in compressed if item.isfile()
                          and item.name.removeprefix("./") == binary)
            with compressed.extractfile(member) as source, executable.open("wb") as output:
                shutil.copyfileobj(source, output)
        executable.chmod(0o755)
    return executable


if __name__ == "__main__":
    main()
