"""仅在 macOS 托管验证副本中标记握手阶段，原始运行包保持只读。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ci = Path(__file__).resolve().parent
sys.path[:0] = [str(ci), str(ci.parents[2] / "integration/codex/tests")]
from management import seed_config
from runtime_files import inventory, record, verify_unpack
from security_checks import configure, project


def mark(label):
    return ('{ use std::io::Write as _; if let Ok(mut f) = std::fs::OpenOptions::new()'
            '.append(true).open("worker-stage.log") { let _ = writeln!(f, "' + label + '"); } }')


POINTS = {
    "bin/cm-mod-host.rs": {
        "fn run() -> protocol::Result<()> {": "entered",
        "let (package, id, version) = protocol::handshake(&mut input)?;": "handshake",
        "cm_runtime::package::bind_worker(&package.inventory)?;": "bound",
    },
    "runtime/shared/server.rs": {
        "let options: config::Options = serde_json::from_slice(&wire::body(&mut input, size)?)?;": "options",
        "let mut prepared = plan::build(&home, &options, plan::Source::Startup)?;": "plan",
        "validate_load(&prepared)?;": "verified",
        "let startup = Startup::Worker(channel.plan.dependency_edges.clone());": "generation",
        "let active = hub.extensions();": "active",
        "write_frame(&mut output, &(session, channel.worker, ready.len()), &ready)?;": "ready",
    },
}
LABELS = {label for file in POINTS.values() for label in file.values()} | {"lookup", "read_ok", "read_failed"}


def instrument():
    src = Path("crates/cm-runtime/src")
    for name, points in POINTS.items():
        path = src / name
        code = path.read_text()
        for line, label in points.items():
            assert code.count(line + "\n") == 1, label
            code = code.replace(line + "\n", line + "\n" + mark(label) + "\n")
        path.write_text(code)
    path = src / "fs/sys/keyring.rs"
    code = path.read_text()
    expr = "String::from_utf8(get_generic_password(SERVICE, id).ok()?).ok()"
    assert code.count(expr) == 1
    # 只区分查询是否成功。保留原来的错误和 UTF-8 处理。
    path.write_text(code.replace(expr, mark("lookup") + """
        let result = get_generic_password(SERVICE, id);
        if result.is_ok() """ + mark("read_ok") + " else " + mark("read_failed") + """
        String::from_utf8(result.ok()?).ok()"""))


def diagnose():
    receipt = Path("stages.json")
    results = {}
    def report(name, ok, steps=()):
        assert set(steps) <= LABELS
        results[name] = dict(ok=bool(ok), stages=list(steps))
        receipt.write_text(json.dumps(results, indent=2) + "\n")
        print("CM_STAGE", name, results[name], flush=True)

    data = Path("incoming")
    pins = json.loads(os.environ["CM_INPUTS"])
    for name, digest in pins.items():
        assert record(data / name)["sha256"] == digest
    proof = json.loads((data / "release.json").read_bytes())
    assert proof["binding"]["source"] == os.environ["CM_PROGRAM_SOURCE"]
    assert proof["binding"]["repository"] == os.environ["GITHUB_REPOSITORY"]
    assert proof["binding"]["target"] == os.environ["CM_TARGET"]
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp, project(short=True) as cwd:
        base = Path(tmp)
        cwd = cwd.resolve(strict=True)
        root = base / "pkg"
        verify_unpack(data / proof["runtime"]["name"], root, proof)
        cli, worker = root / "bin/cm", root / "bin/cm-mod-host"
        new = Path("target") / os.environ["CM_TARGET"] / "release/cm-mod-host"
        assert new.is_file() and not new.is_symlink()
        worker.unlink()
        shutil.copyfile(new, worker)
        worker.chmod(0o755)
        after = inventory(root)
        assert [a["path"] for a, b in zip(after["files"], proof["inventory"]["files"], strict=True)
                if a != b] == ["bin/cm-mod-host"]
        (root / "cm-runtime-files.json").write_text(json.dumps(after))
        assert record(cli) == proof["pairs"]["cm"]["program"]
        with tarfile.open(data / "fixtures.tar.gz") as tar:
            assert all(m.isfile() or m.isdir() for m in tar)
            tar.extractall(base / "fixtures", filter="data")
        home, cm, env, _ = configure(cli, base / "fixtures", cwd, "http://127.0.0.1:1/v1")
        supplied = cwd / "supplied"
        cm.rename(supplied)
        config, initial = seed_config(home, supplied)
        package = next(supplied.glob("translate-*.cmod"))
        package.chmod(0o600)
        log = worker.with_name("worker-stage.log")
        dummy = "cm-only-fixture-key"  # 与 example-tool 校验的固定测试输入一致。

        def invoke(*args, value="", limit=75):
            result = subprocess.run([cli, *args], cwd=cwd, env=env, input=value,
                                    text=True, capture_output=True, timeout=limit)
            assert dummy not in result.stdout + result.stderr and config.read_bytes() == initial
            return result

        def show(name, expected):
            log.write_text("")
            result = invoke("showsettings")
            steps = log.read_text().splitlines()
            ok = result.returncode == 0 and expected in result.stdout
            report(name, ok, steps)
            if not ok:
                report("worker_rejected", result.returncode != 0 and "CM preflight [worker]" in result.stderr)
            return ok and "ready" in steps

        version = invoke("--version", limit=300 if "x86_64" in os.environ["CM_TARGET"] else 120)
        assert version.returncode == 0 and version.stdout.strip() == proof["version"]
        report("identity", True)
        assert invoke("mod", "install", str(package), "--json").returncode == 0
        assert invoke("mod", "config", "translate", "target_lang=en").returncode == 0
        assert show("before", "CM-SETTINGS-en-false")
        args = ("mod", "config", "translate", "--stdin", "api_key")
        try:
            assert invoke(*args, value=dummy + "\n").returncode == 0
            doctor = invoke("mod", "doctor", "--json")
            assert doctor.returncode == 0
            assert json.loads(doctor.stdout)["secret_storage"]["translate"]["api_key"] == "macOS Keychain"
            assert dummy not in (cm / "secrets/translate.toml").read_text()
            assert "<redacted>" in invoke("mod", "config", "translate", "--json").stdout
            report("keychain_selected", True)
            success = show("with_entry", "CM-SETTINGS-en-true")
        finally:
            cleared = invoke(*args, value="\n")
            report("clear", cleared.returncode == 0)
            assert cleared.returncode == 0
        assert show("after", "CM-SETTINGS-en-false")
        assert success, "worker configuration unavailable"


if __name__ == "__main__":
    assert __debug__ and sys.platform == "darwin"
    if sys.argv[1:] == ["instrument"]:
        instrument()
    else:
        assert not sys.argv[1:]
        diagnose()
