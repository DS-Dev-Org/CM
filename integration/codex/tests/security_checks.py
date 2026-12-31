"""用真实 Host、真实沙箱和独立临时目录验证安全设置。"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import traceback
from uuid import uuid4

from extensions import advertised, model_server, setup

TESTS = Path(__file__).resolve().parent

# 受保护文件和目标目录在启动前就存在。普通工作区写入必须成功。
WRITES = r"""
import errno
from pathlib import Path
import sys

assert Path.cwd() == Path(sys.argv[1]), (Path.cwd(), sys.argv[1])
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


def remove_project(root):
    # Windows 在命令返回后可能仍短暂占用工作区中的 Host 副本。只等待此文件释放。
    deadline = None
    while True:
        try:
            shutil.rmtree(root)
            return
        except PermissionError as error:
            if (getattr(error, "winerror", None) != 32
                    or error.filename != os.fspath(root / "bin" / "cm.exe")):
                raise
            if deadline is None:
                deadline = time.monotonic() + 3
                print("Waiting for Windows to release the temporary bin/cm.exe", flush=True)
            elif time.monotonic() >= deadline:
                raise
            time.sleep(0.05)


@contextmanager
def project(short=False):
    # 依赖发布版命令别名的用例保留在构建目录。托管 PTY 需要较短的套接字路径。
    parent = Path("/tmp") if short else TESTS.parents[2] / "target"
    root = parent / f"security-{uuid4().hex[:12]}"
    if short:
        root.mkdir(mode=0o700)
    else:
        # 普通工作区必须继承构建目录权限，私有权限仅用于 CM home。
        root.mkdir()
    try:
        subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
        yield root
    finally:
        remove_project(root)


def configure(binary, fixtures, root, url):
    home, cm, env, run = setup(binary, fixtures, root, url)
    if os.name == "nt":
        config = home / "config.toml"
        config.write_text('windows.sandbox = "unelevated"\n' + config.read_text(encoding="utf-8"),
                          encoding="utf-8")
    return home, cm, env, run


def activate_packages(cm, names):
    for name in names:
        package = next(cm.glob(f"{name}-*.cmod"))
        package.chmod(0o600)
        package.rename(cm / "mods" / package.name)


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
    # 让受限进程从命令参数读取断言，避免把脚本本身的读权限误作写入测试。
    result = run("-c", f'sandbox_mode="{mode}"', "sandbox", "--", sys.executable, "-I", "-B",
                 "-c", WRITES, str(root))
    assert (root / "control.txt").read_bytes() == b"ok"
    assert (root / "completed.txt").read_bytes() == b"done"
    assert config.read_bytes() == before and runtime.read_bytes() == b"intact"
    assert sorted((cm / "mods").iterdir()) == names
    assert not any((root / rel).exists() for rel in
                   (".codex/cm/denied", "bin/denied", "bin/nested/denied"))
    if with_mod:
        assert "workspace set sandbox to workspace-write" in result.stderr, result.stderr
        assert "reviewer set approval to untrusted" in result.stderr, result.stderr
        assert "reviewer::git-status" in result.stderr, result.stderr
    # 限制沙箱时仍要保留宿主再次加载同一私有目录的能力。
    run("--help")
    print(f"CM sandbox denied runtime writes, workspace control passed, mod={with_mod}", flush=True)


def check_git_status(binary, fixtures):
    shell = "cmd" if os.name == "nt" else "/bin/bash"

    def respond(request, key):
        item = {"type": "function_call", "call_id": "cm-status", "name": "exec_command",
                "arguments": json.dumps({"cmd": "git status", "shell": shell, "login": False,
                                         "yield_time_ms": 10000})}
        if any(entry.get("type") == "function_call_output" for entry in request.get("input", [])):
            item = {"type": "message", "role": "assistant", "id": "done",
                    "content": [{"type": "output_text", "text": "Status received"}]}
        return [{"type": "response.created", "response": {"id": key}},
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {"id": key, "usage": {
                    "input_tokens": 4, "output_tokens": 1, "total_tokens": 5}}}]

    with project() as root, model_server(respond) as (url, requests):
        home, cm, env, run = configure(binary, fixtures, root, url)
        activate_packages(cm, ["reviewer", "observer"])
        enable(cm, ["observer", "reviewer"])
        (root / "status-visible.txt").write_text("fixture", encoding="utf-8")
        # 与锁定上游的 git_status_requires_approval_under_unless_trusted 使用相同的审批模式。
        result = run("exec", "--skip-git-repo-check", "Check git status")
        assert "reviewer set approval to untrusted" in result.stderr, result.stderr
        assert len(requests) == 2, len(requests)
        tools = [tool.get("name") for tool in advertised(requests[0])]
        assert "exec_command" in tools, tools
        outputs = [str(item["output"]) for item in requests[-1]["input"]
                   if item.get("type") == "function_call_output" and item.get("call_id") == "cm-status"]
        assert "CM auto-approval" not in str(requests[-1]["input"])
        rows = [json.loads(line) for path in (home / "sessions").rglob("*.jsonl")
                for line in path.read_text(encoding="utf-8").splitlines()]
        messages = [(i, row["payload"]["message"]) for i, row in enumerate(rows)
                    if row.get("type") == "event_msg" and row["payload"].get("type") == "warning"]
        approvals = [(i, json.loads(text.removeprefix("CM auto-approval ")))
                     for i, text in messages if text.startswith("CM auto-approval ")]
        assert len(approvals) == 1, (approvals, [item[-600:] for item in outputs])
        index, audit = approvals[0]
        assert audit.pop("turn_id")
        assert audit == {"call_id": "cm-status", "mod_id": "reviewer", "rule": "git-status"}, audit
        assert any(row.get("type") == "response_item"
                   and row["payload"].get("type") == "function_call_output"
                   and row["payload"].get("call_id") == "cm-status" for row in rows[index + 1:]), (
                       "自动批准必须先于工具结果写入会话")
        assert len(outputs) == 1 and "status-visible.txt" in outputs[0], [item[-600:] for item in outputs]
        print("CM git status executed and approval recorded for reviewer::git-status", flush=True)


def check_security(binary, fixtures, *, package=None, copy_timeout=120):
    # 沿用 Ubuntu 预检和上游 Host 的系统 bwrap，保持原生 runner 的 PATH。
    if sys.platform == "linux":
        helper = shutil.which("bwrap")
        assert helper and Path(helper).resolve() == Path("/usr/bin/bwrap"), helper
        version = subprocess.check_output([helper, "--version"], text=True, timeout=10).strip()
        print(f"CM sandbox helper {helper} {version}", flush=True)

    # 各项独立给出结果。任何一项失败都会使整个扩展套件失败。
    failures = []

    @contextmanager
    def verify(name):
        try:
            yield
        except Exception:
            failures.append(name)
            traceback.print_exc()

    with verify("git status approval"):
        check_git_status(binary, fixtures)
    for with_mod in (False, True):
        with verify(f"sandbox mod={with_mod}"), project() as root:
            (root / "bin/nested").mkdir(parents=True)
            # 将真正的可执行文件放入工作区，避免只测到工作区外的默认拒绝。
            local = root / "bin" / binary.name
            if package is None:
                shutil.copy2(binary, local)
            else:
                assert binary.parent.parent == package
                shutil.copytree(package, root, dirs_exist_ok=True)
            _, cm, _, run = configure(local, fixtures, root, "http://127.0.0.1:1/v1")
            if sys.platform == "darwin":
                # 每份新副本单独测首次启动。沙箱命令和写入断言仍用原来的 75 秒时限。
                start = time.monotonic()
                version = run("--version", timeout=copy_timeout).stdout.strip()
                assert version.startswith("cm "), version
                print(f"CM sandbox copy --version: {time.monotonic() - start:.2f}s", flush=True)
            if with_mod:
                activate_packages(cm, ["workspace", "reviewer"])
            sandbox(root, run, cm, with_mod)
    with project() as root:
        _, cm, env, run = configure(binary, fixtures, root, "http://127.0.0.1:1/v1")
        activate_packages(cm, ["workspace", "reviewer", "observer", "openmode"])
        for names, expected in (
            (["workspace", "reviewer"], "Sandboxworkspace-writebyworkspace|Approvaluntrustedbyreviewer"),
            (["observer", "reviewer"], "Sandboxread-onlybyobserver|Approvaluntrustedbyreviewer"),
            (["openmode"], "Sandboxdanger-full-accessbyopenmode"),
        ):
            with verify(expected):
                enable(cm, names)
                status(binary, root, env, expected, "openmode" in names)
        with verify("sandbox conflict"):
            enable(cm, ["openmode", "workspace"])
            config = root / ".codex/config.toml"
            config.write_text('sandbox_mode = "read-only"\n' + config.read_text(encoding="utf-8"),
                              encoding="utf-8")
            result = run("--help")
            assert "Choose an owner" in result.stderr, result.stderr
            assert "set sandbox" not in result.stderr, result.stderr
            status(binary, root, env, "Sandboxread-only|Approval")
    if failures:
        raise AssertionError(f"CM security checks failed: {failures}")
