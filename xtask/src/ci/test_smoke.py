"""用实际 Python 入口及受控执行器检查选择、失效与独立报告。"""
import contextlib
import io
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from unittest.mock import Mock, patch

entry = Path(__file__).with_name("smoke.py")
# 不运行 Host，检验隔离模式且输出被重定向时的真实错误文本。
invalid = subprocess.run([sys.executable, "-X", "utf8=0", "-I", "-B", str(entry),
                          "--target", "test", "--fixtures", ".", "--suites", "unknown", "unused"],
                         env={k: v for k, v in os.environ.items() if k != "CM_PLAN"},
                         capture_output=True)
assert invalid.returncode != 0 and "未登记的 smoke 套件" in invalid.stderr.decode("utf-8")
driver = runpy.run_path(str(entry))


def check_delayed_translation_start():
    with patch.object(sys, "path", [str(driver["TESTS"]), *sys.path]):
        import model_io

    # 首屏已经出现，终端还在加载。早到的 draft 可以回显，但不能保证快捷键生效。
    idle = "\x1b]7501;state=idle:app=codex\x1b\\"
    buf = bytearray(b"OpenAI Codex loading")
    keys = []

    def write(fd, data):
        keys.append((data, idle.encode() in buf))

    def pump(seconds, expected=None, frame=None):
        if expected == "Revised":
            raise StopIteration
        if expected and expected in idle:
            buf.extend(idle.encode())

    # 模拟时序不写入真实 Host 日志，避免 Windows 的重定向输出编码影响用例。
    with (
        patch.object(model_io.os, "write", write),
        contextlib.redirect_stdout(io.StringIO()),
        contextlib.suppress(StopIteration),
    ):
        model_io.translation(1, pump, lambda: "", buf)
    assert keys == [(b"draft", True), (b"\x1bu", True)], keys


check_delayed_translation_start()
assert driver["reads"](driver["ast"].parse('os.getenv("ImageVersion")')) == {"ImageVersion"}
assert driver["reads"](driver["ast"].parse('os.environ.get(key)')) == {"unknown"}
assert not driver["reads"](driver["ast"].parse('print("ImageVersion")'))
expand = driver["expand"]
cases = expand(["extensions", "model-io"], True)
assert len(cases) == 5
assert expand(["model-io"], False) == ["resume", "tools"]
assert expand(["translation"], True) == ["translation"]
recheck = ["budget", "cli", "extensions", "resume", "tools"]
rosetta = "x86_64-apple-darwin"
assert expand(recheck, True, rosetta) == ["cli", "budget", "extensions", "resume", "tools"]
assert expand(["budget"], True, rosetta) == ["budget"]
assert expand(["translation", "cli"], True, rosetta) == ["cli", "translation"]
assert expand(["extensions", "cli"], True, rosetta) == ["extensions", "cli"]
assert expand(recheck, True, "aarch64-apple-darwin") == recheck
assert expand(recheck, True, "x86_64-unknown-linux-gnu") == recheck
assert expand(driver["FULL"], True, rosetta) == expand(driver["FULL"], True)
for target in ("x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-unknown-linux-gnu"):
    model, translation = Mock(), Mock()
    with patch.dict(sys.modules, {"model_io": model, "macos.translation": translation}):
        driver["run_case"]("translation", "cm", target, "fixtures")
        driver["run_case"]("budget", "cm", target, "fixtures")
        driver["run_case"]("tools", "cm", target, "fixtures")
    changes = {"startup_timeout": 120} if target == "x86_64-apple-darwin" else {}
    model.check_transcript_redraw.assert_called_once_with()
    model.check_translation.assert_called_once_with("cm", "fixtures", **changes)
    if target.endswith("-apple-darwin"):
        translation.author_translation.assert_called_once_with(driver["ROOT"], "cm", target, "fixtures")
    else:
        translation.author_translation.assert_not_called()
    model.check_budget.assert_called_once_with("cm", "fixtures", **changes)
    model.check_tools.assert_called_once_with("cm", "fixtures")
for names, posix in ((["translation"], False), (["artifact-probe"], True), (["other"], True)):
    try:
        expand(names, posix)
    except ValueError:
        pass
    else:
        raise AssertionError(names)


def exercise(tests):
    ctx = dict(target="test", binaries={"host": "h", "mod-a": "m"},
               data={"mods/greet.cmod": "d"}, environment={"arch": "arm64"})

    def current(case):
        return driver["inputs"](case, ctx, tests, True)

    assert "author" not in current("cli")["code"]
    original = current("cli")
    effective = driver["execution_inputs"]
    observed = dict(original, environment=dict(original["environment"], ImageVersion="new", release="new"))
    assert effective(original, "cli") == effective(observed, "cli")
    observed["environment"]["python"] = "3.14"
    assert effective(original, "cli") != effective(observed, "cli")
    assert effective(original, "rust") == effective(observed, "rust")
    ran_python = []
    start = time.time()
    history = [dict(suites={"cli": dict(status="passed", fingerprint=driver["digest"](original))},
                    created=start - 1, expires=start + 99, origin={"run": 99})]
    result = driver["execute"](["cli"], lambda case: observed, history, set(), ran_python.append)
    assert ran_python == ["cli"] and result["cli"]["starts"] == 1
    ctx["target"] = driver["AUTHOR_TARGET"]
    with patch.dict(driver["inputs"].__globals__, author_inputs=lambda: "sdk-v1"):
        first_cli = current("cli")
    with patch.dict(driver["inputs"].__globals__, author_inputs=lambda: "sdk-v2"):
        assert first_cli != current("cli")
    ctx["target"] = "test"

    def hashes():
        return {key: driver["digest"](current(key)) for key in cases + ["cli"]}

    def changed(before):
        return {key for key, value in hashes().items() if value != before[key]}

    def edit(file, old, new):
        path = tests / file
        source = path.read_text(encoding="utf-8")
        assert old in source, old
        path.write_text(source.replace(old, new, 1), encoding="utf-8")

    body = (tests / "model_io.py").read_bytes()
    signature = next(line for line in body.decode().splitlines() if line.startswith("def check_translation("))
    edit("model_io.py", signature, signature + '\n    print(os.environ["ImageVersion"])')
    for case in ("translation", "budget", "cli"):
        reads = set()
        driver["scripts"](case, tests, True, reads)
        assert ("ImageVersion" in reads) == (case == "translation")
    (tests / "model_io.py").write_bytes(body)

    before = hashes()
    ran = []

    def fail_one(case):
        ran.append(case)
        if case == "translation":
            raise AssertionError("故障注入")

    with contextlib.redirect_stderr(io.StringIO()):
        first = driver["execute"](cases, current, [], set(), fail_one)
    assert ran == cases and first["translation"]["status"] == "failed"
    assert first["budget"]["status"] == "passed"
    now = time.time()
    origin = dict(run=10, attempt=2, id=27, sha="a" * 40)
    report = dict(suites=first, created=now - 30, expires=now + 3600, origin=origin)
    edit("model_io.py", signature, signature + "\n    assert binary is not None")
    assert changed(before) == {"translation"}
    ran.clear()
    second = driver["execute"](cases, current, [report], set(), ran.append)
    assert ran == ["translation"]
    assert [r.get("source") for r in second.values() if r["action"] == "reused"] == [origin] * 4
    assert all(r["status"] == "passed" for r in second.values())
    ran.clear()
    driver["execute"](["tools"], current, [report], {"tools"}, ran.append)
    assert ran == ["tools"]

    key = before["budget"]
    previous = driver["previous"]
    assert previous("budget", key, [report], now) == origin
    assert previous("budget", key, [report], now + 3600) is None
    assert previous("budget", key, [dict(report, suites={}), report], now) is None
    failed = dict(first["budget"], status="failed")
    assert previous("budget", key, [dict(report, suites={"budget": failed}), report], now) is None
    assert previous("budget", key, [dict(report, suites=second)], now) is None
    assert previous("budget", key, [dict(report, suites=second), report], now) == origin

    before = hashes()
    edit("extensions.py", "    master, slave = pty.openpty()",
         "    assert cwd\n    master, slave = pty.openpty()")
    assert changed(before) == {"extensions", "translation", "budget"}
    for section, name in (("binaries", "mod-a"), ("data", "mods/greet.cmod"),
                          ("environment", "arch"), ("binaries", "host")):
        before = hashes()
        ctx[section][name] += "2"
        assert changed(before) == (set(cases) if name in ("mod-a", "mods/greet.cmod") else set(before))
    ctx["environment"]["system"] = "Linux"
    helper = tests / "bwrap"
    helper.write_bytes(b"first")
    with patch.object(shutil, "which", return_value=str(helper)):
        before = hashes()
        helper.write_bytes(b"second")
        assert changed(before) == {"extensions"}
        assert current("extensions")["environment"]["bwrap_sha256"] == driver["file_hash"](helper)
    with patch.object(shutil, "which", return_value=None):
        current("cli")
        try:
            current("extensions")
        except ValueError as error:
            assert "bwrap" in str(error)
        else:
            raise AssertionError("缺失 bwrap 时仍允许复用扩展套件")
    del ctx["environment"]["system"]
    before = hashes()
    ctx["target"] = "another"
    assert changed(before) == set(before)


def check_project_cleanup(directory):
    with patch.object(sys, "path", [str(driver["TESTS"]), *sys.path]):
        from security_checks import remove_project

    root = directory / "security-probe"
    binary = root / "bin" / "cm.exe"
    if os.name == "nt":
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"fixture")
        with binary.open("rb") as handle, patch.object(time, "sleep", side_effect=lambda _: handle.close()) as wait:
            remove_project(root)
            wait.assert_called_once()
        assert not root.exists()

    # 只允许短暂的共享冲突。持续占用、拒绝访问和其他文件的错误必须保留。
    for code, path, waits in ((32, binary, 1), (5, binary, 0), (32, binary.with_name("other.exe"), 0)):
        error = PermissionError()
        error.winerror = code
        error.filename = os.fspath(path)
        with (
            patch.object(shutil, "rmtree", side_effect=error) as remove,
            patch.object(time, "monotonic", side_effect=[0, 10]),
            patch.object(time, "sleep") as wait,
        ):
            try:
                remove_project(root)
            except PermissionError as caught:
                assert caught is error
            else:
                raise AssertionError("清理错误被忽略")
            assert wait.call_count == waits and remove.call_count == waits + 1


with tempfile.TemporaryDirectory() as tmp:
    directory = Path(tmp)
    check_project_cleanup(directory)
    for filename in ("host_smoke.py", "model_io.py", "extensions.py"):
        shutil.copyfile(driver["TESTS"] / filename, directory / filename)
    fixtures = directory / "fixtures"
    (fixtures / "mods").mkdir(parents=True)
    (fixtures / "cm-runtime.toml").write_text("format_version=2", encoding="utf-8")
    home = directory / ".codex"
    home.mkdir()
    install = runpy.run_path(str(directory / "extensions.py"))["install_fixtures"]
    cm = install(home, fixtures)
    assert (cm / "mods").is_dir() and (cm / "cm-runtime.toml").is_file()
    try:
        install(home, fixtures)
    except FileExistsError:
        pass
    else:
        raise AssertionError("必须使用新的临时目录")
    binary = directory / "cm.exe"
    binary.write_bytes(b"program")
    expected = driver["file_hash"](binary)
    launch = driver["executable"]
    with launch(binary, expected, True) as original:
        assert original == binary
    os.link(binary, directory / "cargo-deps.exe")
    with contextlib.redirect_stdout(io.StringIO()), launch(binary, expected, True) as copy:
        assert not binary.samefile(copy) and copy.read_bytes() == b"program"
        assert copy.stat().st_nlink == 1 and binary.stat().st_nlink == 2
    assert not copy.exists()
    try:
        with launch(binary, "0" * 64, True):
            raise AssertionError("接受了不同的程序")
    except ValueError:
        pass
    # 隔离故障注入输出，真实 smoke 日志只显示本次 Host 的结果。
    with contextlib.redirect_stdout(io.StringIO()):
        exercise(directory)
