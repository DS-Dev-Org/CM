"""核对构建的 CM 与同版本官方 Codex 的 CLI 和 home 边界。"""

import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib


def invoke(binary, codex_directory, *args):
    env = {**os.environ, "CODEX_HOME": os.fspath(codex_directory), "NO_COLOR": "1"}
    result = subprocess.run(
        [binary, *args], env=env, cwd=codex_directory.parent, text=True,
        encoding="utf-8", capture_output=True, timeout=30, check=False,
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


def verify_cli(cm, official, cm_version, upstream_version):
    with tempfile.TemporaryDirectory(prefix="cm-host-test-") as temporary:
        root = Path(temporary)
        cm_root = root / "cm"
        reference_root = root / "reference"
        codex_directory = seed_codex_directory(cm_root)
        reference_directory = seed_codex_directory(reference_root)
        seed = files_under(cm_root)
        initial_reference = files_under(reference_root)

        actual_version = invoke(cm, codex_directory, "--version").strip()
        if actual_version != f"cm {upstream_version}-{cm_version}":
            raise AssertionError(f"unexpected CM version {actual_version!r}")
        if invoke(official, reference_directory, "--version").strip() != f"codex-cli {upstream_version}":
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
        listing = json.loads(invoke(cm, codex_directory, "mod", "list"))
        if listing.get("command") != "list" or listing.get("mods") != {}:
            raise AssertionError("empty CODEX_HOME has unexpected mods")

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
    print(f"{actual_version}: upstream exec help, management help and home verified")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("cm", type=Path)
    parser.add_argument("official", type=Path)
    args = parser.parse_args()
    repository = Path(__file__).resolve().parents[3]
    upstream = tomllib.loads((repository / "upstream.toml").read_text(encoding="utf-8"))
    workspace = tomllib.loads((repository / "Cargo.toml").read_text(encoding="utf-8"))
    verify_cli(
        args.cm.resolve(), args.official.resolve(), workspace["workspace"]["package"]["version"],
        upstream["tag"].removeprefix("rust-v"),
    )


if __name__ == "__main__":
    main()
