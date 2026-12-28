"""在临时检出中复核真实上游标记与 Host 输入，不执行 Host 编译。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib


def rust(*args, reject=None, **changes):
    result = subprocess.run(["cargo", "xtask", *args], text=True, capture_output=True,
                            env={**os.environ, **changes})
    if reject:
        if not result.returncode or reject not in result.stderr:
            raise ValueError(f"未拒绝 {reject}")
    elif result.returncode:
        raise RuntimeError(result.stderr[-1500:])
    return result.stdout.splitlines()


def source(rev):
    return subprocess.check_output(["git", "-C", "target/upstream/codex", "rev-parse", rev], text=True).strip()


def preview(**changes):
    data = json.loads(rust("ci", "fingerprints", "linux-x64", **changes)[-1])
    return next(unit for unit in data if unit["unit"]["kind"] == "host")


def check():
    pin = tomllib.loads(Path("upstream.toml").read_text())["commit"]
    rows = []
    for _ in range(2):
        rust("upstream", "sync")
        current = preview()
        inputs = current["inputs"]
        commit, tree = source("HEAD"), source("HEAD^{tree}")
        assert commit == source("refs/cm/materialized") == inputs["upstream/STABLE_GIT_COMMIT"]
        assert tree == inputs["upstream/tree"] and commit != pin
        command = json.loads(inputs["upstream/command"])
        assert command["effective_profile"] == {"debug": "line-tables-only", "lto": "thin",
                "strip": False, "split-debuginfo": "off", "codegen-units": 4}
        rows.append(dict(commit=commit, tree=tree, fingerprint=current["digest"], command=command,
                         link=json.loads(inputs["upstream/link"]), config=inputs["upstream/.cargo/config.toml"]))
    assert rows[0] == rows[1]
    def lld_digest(channel):
        path = subprocess.check_output(["rustc", "+" + channel, "--print", "target-libdir"], text=True)
        with (Path(path.strip()).parent / "bin/rust-lld").open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest()

    cm = tomllib.loads(Path("rust-toolchain.toml").read_text())["toolchain"]["channel"]
    lld = {channel: lld_digest(channel) for channel in (cm, command["rustup_channel"])}
    assert rows[0]["link"]["rust-lld"] == lld[command["rustup_channel"]]
    assert current == preview(CARGO_PROFILE_TEST_DEBUG="0", CM_CI_METRICS="off")
    home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    with tempfile.TemporaryDirectory() as temp:
        alias = Path(temp) / "cm-cold-cargo"
        alias.symlink_to(home.absolute(), target_is_directory=True)
        cold = preview(CARGO_HOME=str(alias))
        assert cold["digest"] != current["digest"]
        key = "upstream/cargo_home"
        assert inputs[key] == hashlib.sha256(os.fsencode(home)).hexdigest()
        assert cold["inputs"] == {**inputs, key: hashlib.sha256(os.fsencode(alias)).hexdigest()}
    rust("ci", "fingerprints", "linux-x64", reject="继承的发行", CARGO_PROFILE_RELEASE_LTO="false")
    subprocess.run(["git", "-C", "target/upstream/codex", "update-ref", "refs/cm/materialized", pin], check=True)
    try:
        rust("ci", "fingerprints", "linux-x64", reject="与同步提交不符")
    finally:
        subprocess.run(["git", "-C", "target/upstream/codex", "update-ref", "refs/cm/materialized", commit], check=True)
    Path("target/host-inputs.json").write_text(json.dumps(dict(source=os.environ["GITHUB_SHA"],
        upstream=pin, sync=rows, test_profile_isolated=True, cargo_home=[inputs[key], cold["inputs"][key]],
        cold_fingerprint=cold["digest"], rust_lld=lld, rejected=["release override", "wrong commit"])))


if __name__ == "__main__":
    check()
