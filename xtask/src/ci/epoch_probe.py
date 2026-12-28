"""只读构建小样本。固定 proc macro 和包装器，验证编译进资源的时间。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request

PIN = "1796775034"
VERSIONS = {"rust-embed":"04113cb9355a377d83f06ef1f0a45b8ab8cd7d8b1288160717d66df5c7988d27","rust-embed-impl":"da0902e4c7c8e997159ab384e6d0fc91c221375f6894346ae107f47dd0f3ccaa","rust-embed-utils":"5bcdef0be6fe7f6fa333b1073c949729274b05f123a0ad7efcb8efd878e5c3b1"}
CACHE = "sccache-v0.21.0-x86_64-unknown-linux-musl"
PLATFORM = "x86_64-unknown-linux-gnu"


def run(root, env, *cmd):
    return subprocess.check_output(cmd, cwd=root, env=env, text=True).strip()


def exercise(root):
    base = dict(os.environ, CARGO_INCREMENTAL="0", SCCACHE_DIR=str(root / "cache"), SCCACHE_IDLE_TIMEOUT="0")
    base.pop("SOURCE_DATE_EPOCH", None)
    archive = root / "sccache.tar.gz"
    urllib.request.urlretrieve(f"https://github.com/mozilla/sccache/releases/download/v0.21.0/{CACHE}.tar.gz", archive)
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == "178e37c0b0d48f8f95f72b6ea9e1f2c1327be93822dc98de36d25c851dc65c80"
    with tarfile.open(archive) as tar:
        tar.extract(CACHE + "/sccache", root, filter="data")
    wrapper = str(root / CACHE / "sccache")
    (root / "Cargo.toml").write_text("""[package]
name = "sample"
version = "0.1.0"
edition = "2024"
[dependencies]
rust-embed = "=8.11.0"
[profile.release]
lto = "thin"
debug = "line-tables-only"
strip = false
codegen-units = 4
split-debuginfo = "off"
""")
    (root / "src").mkdir()
    (root / "src/lib.rs").write_text('''use rust_embed::RustEmbed;
#[derive(RustEmbed)]
#[folder = "i18n/"]
struct Translations;
pub fn stamp() -> (u64, u64) {
    let f = Translations::get("en").unwrap();
    (f.metadata.last_modified().unwrap_or(0), f.metadata.created().unwrap_or(0))
}
''')
    (root / "src/main.rs").write_text('fn main() {let (m,c) = sample::stamp(); println!("[{},{}]",m,c);}\n')
    (root / "i18n").mkdir()
    fixture = root / "i18n/en"
    fixture.write_text("immutable")
    os.utime(fixture, (1600000000, 1600000000))
    run(root, base, "cargo", "generate-lockfile")
    for dependency in ("rust-embed-impl", "rust-embed-utils"):
        run(root, base, "cargo", "update", "-p", dependency, "--precise", "8.11.0")
    deps = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    assert {d["name"]:d["checksum"] for d in deps if d["name"] in VERSIONS} == VERSIONS
    rows = []
    for mode, server, epoch in [("plain", None, PIN), ("wrapped", None, PIN),
                                ("primed", PIN, PIN), ("changed", PIN, "1700000011"),
                                ("fixed", None, PIN), ("fixed_again", None, "1700000011")]:
        env = dict(base, SOURCE_DATE_EPOCH=epoch, CARGO_TARGET_DIR=str(root / mode))
        if mode != "plain":
            env["RUSTC_WRAPPER"] = wrapper
            if mode.startswith("fixed"):
                env["CM_HOST_SCCACHE"] = wrapper
                env["RUSTC_WRAPPER"] = str(Path(__file__).resolve().parent / "build/recipe/host-sccache.sh")
            host = dict(base, SOURCE_DATE_EPOCH=server) if server else base
            run(root, host, wrapper, "--start-server")
        try:
            run(root, env, "cargo", "build", "--locked", "--release", "--target", PLATFORM)
            actual = json.loads(run(root, base, root / mode / PLATFORM / "release/sample"))
            rows.append(dict(mode=mode, server=server, asked=epoch, observed=actual))
            print(json.dumps(rows[-1]), flush=True)
        finally:
            if mode != "plain":
                run(root, base, wrapper, "--stop-server")
    assert rows[0]["observed"] == [int(PIN)] * 2
    assert all(row["observed"] == [int(row["asked"])] * 2 for row in rows[-2:])
    return rows


with tempfile.TemporaryDirectory() as folder:
    report = exercise(Path(folder))
Path("epoch.json").write_text(json.dumps(dict(sha=os.environ["GITHUB_SHA"], probes=report, locked=VERSIONS)))
