"""单独诊断作业。只在临时副本中插桩，只保存预先列出的阶段名。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release import elf, inventory, save, verify_unpack

markers = {
    "bin/cm-mod-host.rs": [
        ("fn run() -> protocol::Result<()> {", "entered"),
        ("    let (package, id, version) = protocol::handshake(&mut input)?;", "handshake"),
        ('    let open: wire::Open = wire::read(&mut input)?.ok_or("missing plan")?;', "open"),
        ("    cm_runtime::package::bind_worker(&package.inventory)?;", "bound"),
        ("        drop(output);", "shared"),
    ],
    "bin/cm-mod-host/protocol.rs": [
        ("    let package = Package::read(None)?;", "package"),
        ("    input.read_exact(&mut header)?;", "header"),
    ],
    "runtime/shared/server.rs": [
        ("    let size = wire::read(&mut input)?.ok_or_else(invalid)?;", "options_header"),
        ("    let options: config::Options = serde_json::from_slice(&wire::body(&mut input, size)?)?;", "options"),
        ("    let prepared = plan::build(&home, &options, plan::Source::Startup)?;", "plan"),
        ("    validate_load(&prepared)?;", "validated"),
        ("    let startup = Startup::Worker(channel.plan.dependency_edges.clone());", "generation"),
        ("    let active = hub.extensions();", "activated"),
        ("    write_frame(&mut output, &(session, channel.worker, ready.len()), &ready)?;", "ready"),
    ],
    "plan/mod.rs": [
        ("    let inventory = if managed.is_none() {", "inventory"),
        ('    let config_path = home.join("cm-runtime.toml");', "config"),
        ("    let disk = selection.runtime();", "selection"),
        ("        selection.resolve(&legacy, &manifests, managed.is_some())?;", "identity"),
        ("    let mut baseline_lock = None;", "baseline"),
        ("    let mut plan = make_plan(&enabled, &selection)?;", "resolved"),
        ("    let mut settings = crate::settings::Inputs::default();", "settings"),
    ],
}


def instrument():
    for name, steps in markers.items():
        path = Path("crates/cm-runtime/src") / name
        src = path.read_text()
        for line, step in steps:
            assert src.count(line + "\n") == 1, step
            marker = (' { use std::io::Write as _; if let Ok(mut f) = std::fs::OpenOptions::new()'
                      '.append(true).open("stage.log") { let _ = writeln!(f, "' + step + '"); } }')
            src = src.replace(line + "\n", line + "\n" + marker + "\n")
        path.write_text(src)


def diagnose():
    data = Path("incoming")
    for name, sha in json.loads(os.environ["PINNED"]).items():
        assert elf.digest(data / name) == sha
    report = json.loads((data / "release.json").read_bytes())
    allowed = {s for rows in markers.values() for _, s in rows}
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp:
        base = Path(tmp)
        root = base / "pkg"
        verify_unpack(data / "cm-linux-x64.tar.gz", root, report)
        cli, worker = root / "bin/cm", root / "bin/cm-mod-host"
        shutil.copyfile("target/worker", worker)
        worker.chmod(0o755)
        after = inventory(root)
        before = report["inventory"]
        assert [a["path"] for a, b in zip(after["files"], before["files"], strict=True)
                if a != b] == ["bin/cm-mod-host"]
        save(root / "cm-runtime-files.json", after)
        assert elf.digest(cli) == report["pairs"]["cm"]["program"]["sha256"]
        with tarfile.open(data / "fixtures.tar.gz") as tar:
            tar.extractall(base / "fixtures", filter="data")
        stages = worker.with_name("stage.log")
        out = {}
        for managed in (False, True):
            cwd = base / ("managed" if managed else "development")
            home = cwd / ".codex"
            home.mkdir(mode=0o700, parents=True)
            env = dict(HOME=str(cwd), CODEX_HOME=str(home), PATH="/usr/bin:/bin")
            def invoke(*args):
                return subprocess.run([cli, *args], cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=95).returncode
            if managed:
                archive = cwd / "translate-0.1.0-linux-x64.cmod"
                shutil.copyfile(data / "translate.cmod", archive)
                archive.chmod(0o600)
                assert invoke("mod", "install", archive, "--json") == 0
            else:
                from extensions import install_fixtures
                install_fixtures(home, base / "fixtures")
            stages.write_text("")
            success = invoke("--help" if managed else "hello") == 0
            steps = stages.read_text().splitlines()
            assert set(steps) <= allowed
            out[cwd.name] = dict(stages=steps, success=success)
            print(cwd.name, steps, success, flush=True)
        save(Path("stages.json"), out)


if __name__ == "__main__":
    sys.path.insert(0, str(Path("integration/codex/tests").resolve()))
    if sys.argv[1] == "instrument":
        instrument()
    else:
        diagnose()
