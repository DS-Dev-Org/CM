"""用真实 Host、真实沙箱和独立临时目录验证安全设置。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from extensions import model_server, setup

TESTS = Path(__file__).resolve().parent

# 受保护文件和目标目录在启动前就存在。普通工作区写入必须成功。
WRITES = r"""
import errno
from pathlib import Path

Path("control.txt").write_bytes(b"ok")
for name in (".codex/cm/cm-runtime.toml", ".codex/cm/mods/denied.cmod", ".codex/cm/denied",
             "bin/cm-host.json", "bin/denied", "bin/nested/denied"):
    try:
        with Path(name).open("ab") as target:
            target.write(b"unexpected")
    except OSError as error:
        if error.errno not in (errno.EACCES, errno.EPERM, errno.EROFS):
            raise
    else:
        raise AssertionError(f"sandbox wrote {name}")
Path("completed.txt").write_bytes(b"done")
"""


def enable(cm, names):
    (cm / "cm-runtime.toml").write_text(
        f"format_version=2\nenabled={json.dumps(names)}\n"
        "[modules]\nbanner=false\nupdates=false\ntelemetry=false\n", encoding="utf-8")


def status(binary, root, env, expected, unrestricted=False):
    if os.name == "nt":
        subprocess.run([sys.executable, "-X", "utf8", "-I", str(TESTS / "windows/terminal.py"),
                        str(binary), expected], cwd=root, env=env, check=True, timeout=60)
    else:
        from linux.status import check
        check(binary, root, env, expected, unrestricted)
    print(f"CM status verified {expected}", flush=True)


def sandbox(root, run, cm, with_mod):
    enable(cm, ["workspace", "reviewer"] if with_mod else [])
    config = cm / "cm-runtime.toml"
    runtime = root / "bin/cm-host.json"
    runtime.write_bytes(b"intact")
    before = config.read_bytes()
    names = sorted((cm / "mods").iterdir())
    for mark in ("control.txt", "completed.txt"):
        (root / mark).unlink(missing_ok=True)
    mode = "read-only" if with_mod else "workspace-write"
    result = run("-c", f'sandbox_mode="{mode}"', "sandbox", "--", sys.executable, "-I", "-B",
                 str(root / "writes.py"))
    assert (root / "control.txt").read_bytes() == b"ok"
    assert (root / "completed.txt").read_bytes() == b"done"
    assert config.read_bytes() == before and runtime.read_bytes() == b"intact"
    assert sorted((cm / "mods").iterdir()) == names
    assert not any((root / rel).exists() for rel in
                   (".codex/cm/denied", "bin/denied", "bin/nested/denied"))
    if with_mod:
        assert "workspace set sandbox to workspace-write" in result.stderr, result.stderr
        assert "reviewer set approval to on-request" in result.stderr, result.stderr
        assert "reviewer::git-status" in result.stderr, result.stderr
    print(f"CM sandbox denied runtime writes, workspace control passed, mod={with_mod}", flush=True)


def check_git_status(binary, fixtures):
    def respond(request, key):
        item = {"type": "function_call", "call_id": "cm-status", "name": "exec_command",
                "arguments": json.dumps({"cmd": "git status", "yield_time_ms": 10000})}
        if any(entry.get("type") == "function_call_output" for entry in request.get("input", [])):
            item = {"type": "message", "role": "assistant", "id": "done",
                    "content": [{"type": "output_text", "text": "Status received"}]}
        return [{"type": "response.created", "response": {"id": key}},
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {"id": key, "usage": {
                    "input_tokens": 4, "output_tokens": 1, "total_tokens": 5}}}]

    with tempfile.TemporaryDirectory(prefix="cm-approval-") as temp, model_server(respond) as (url, requests):
        root = Path(temp).resolve()
        home, cm, env, run = setup(binary, fixtures, root, url)
        for name in ("reviewer", "observer"):
            package = next(cm.glob(f"{name}-*.cmod"))
            package.chmod(0o600)
            package.rename(cm / "mods" / package.name)
        enable(cm, ["observer", "reviewer"])
        subprocess.run(["git", "init", "--quiet"], cwd=root, env=env, check=True)
        (root / "status-visible.txt").write_text("fixture", encoding="utf-8")
        (home / "rules").mkdir(exist_ok=True)
        (home / "rules/default.rules").write_text(
            'prefix_rule(pattern=["git", "status"], decision="prompt")\n', encoding="utf-8")
        run("exec", "--skip-git-repo-check", "Check git status")
        assert len(requests) == 2, len(requests)
        assert any(item.get("call_id") == "cm-status" and "status-visible.txt" in str(item.get("output"))
                   for item in requests[-1]["input"]), "git status 未实际执行"
        assert "security.auto_approve" not in str(requests[-1]["input"])
        rows = [json.loads(line) for path in (home / "sessions").rglob("*.jsonl")
                for line in path.read_text(encoding="utf-8").splitlines()]
        approvals = [a for row in rows for a in (row.get("metadata") or {}).get("cm_rewrites", [])
                     if a.get("kind") == "security.auto_approve"]
        assert approvals == [{"kind": "security.auto_approve", "call_id": "cm-status",
                              "mod_id": "reviewer", "rule": "git-status"}], approvals
        print("CM git status executed and approval recorded for reviewer::git-status", flush=True)


def check_security(binary, fixtures):
    if os.name == "posix":
        check_git_status(binary, fixtures)
    with tempfile.TemporaryDirectory(prefix="cm-security-") as temp:
        root = Path(temp).resolve()
        (root / "bin/nested").mkdir(parents=True)
        # 将真正的可执行文件放入工作区，避免只测到工作区外的默认拒绝。
        local = root / "bin" / binary.name
        shutil.copy2(binary, local)
        (root / "writes.py").write_text(WRITES, encoding="utf-8")
        _, cm, env, run = setup(local, fixtures, root, "http://127.0.0.1:1/v1")
        for name in ("workspace", "reviewer", "observer", "openmode"):
            package = next(cm.glob(f"{name}-*.cmod"))
            package.chmod(0o600)
            package.rename(cm / "mods" / package.name)
        sandbox(root, run, cm, False)
        sandbox(root, run, cm, True)
        status(local, root, env, "Sandboxworkspace-writebyworkspace|Approvalon-requestbyreviewer")
        enable(cm, ["observer", "reviewer"])
        status(local, root, env, "Sandboxread-onlybyobserver|Approvalon-requestbyreviewer")
        enable(cm, ["openmode"])
        status(local, root, env, "Sandboxdanger-full-accessbyopenmode", True)
        enable(cm, ["observer", "workspace"])
        result = run("--help")
        assert "Choose an owner" in result.stderr, result.stderr
        assert "set sandbox" not in result.stderr, result.stderr
