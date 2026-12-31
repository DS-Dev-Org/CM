"""在同一个真实 TUI 进程中安装并更新由作者工具生成的翻译包。"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from extensions import check_tui
from model_io import history, messages, session, submit


def packages(repo, work, target):
    author = Path(os.environ["CM_AUTHOR_BIN"]).resolve(strict=True)
    sdk = repo / "crates/codex-modloader"
    env = {**os.environ, "PATH": str(author.parent) + os.pathsep + os.environ["PATH"],
           "CM_SDK_PATH": str(sdk), "CARGO_TARGET_DIR": str(work / "target"),
           "CARGO_PROFILE_DEV_DEBUG": "0", "CARGO_INCREMENTAL": "0"}
    for key in ("GH_TOKEN", "GITHUB_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY"):
        env.pop(key, None)
    assert Path(shutil.which("cargo-cm", path=env["PATH"])).resolve() == author
    suffix = {"x86_64-apple-darwin": "macos-x64", "aarch64-apple-darwin": "macos-arm64",
              "x86_64-pc-windows-msvc": "windows-x64", "aarch64-pc-windows-msvc": "windows-arm64",
              "x86_64-unknown-linux-musl": "linux-x64", "aarch64-unknown-linux-musl": "linux-arm64"}[target]

    def cargo(cwd, *args):
        print("cargo cm", *args, flush=True)
        subprocess.run(["cargo", "cm", *args], cwd=cwd, env=env, check=True, timeout=480)

    cargo(work, "new", "translate")
    project = work / "translate"
    example = repo / "examples/mods/translate"
    manifest = (example / "mod.toml").read_text(encoding="utf-8")
    source = (example / "src/lib.rs").read_text(encoding="utf-8")
    original = (project / "Cargo.toml").read_text(encoding="utf-8")
    built = []
    for version in ("0.1.0", "0.1.1"):
        if version == "0.1.1":
            source = source.replace('"Good morning"', '"Morning version two"').replace(
                '("English answer", "zh") => "中文回复".to_owned(),',
                '("English answer", "zh") => "中文回复".to_owned(),\n'
                '            ("Next reply", "zh") => "新版回复".to_owned(),')
            assert "Morning version two" in source and "新版回复" in source
        (project / "Cargo.toml").write_text(original.replace('version = "0.1.0"', f'version = "{version}"'),
                                            encoding="utf-8")
        (project / "mod.toml").write_text(manifest.replace('version = "0.1.0"', f'version = "{version}"'),
                                          encoding="utf-8")
        (project / "src/lib.rs").write_text(source, encoding="utf-8")
        cargo(project, "test")
        cargo(project, "pack")
        package = project / f"translate-{version}-{suffix}.cmod"
        cargo(project, "check", package.name)
        package.chmod(0o600)
        print("CM translation package", package.name, hashlib.sha256(package.read_bytes()).hexdigest(), flush=True)
        built.append(package)
    return built


def author_translation(repo, binary, target, fixtures, *, prepared=None, observe=None):
    with tempfile.TemporaryDirectory(prefix="cm-author-") as tmp:
        first, second = prepared if prepared is not None else packages(repo, Path(tmp).resolve(), target)
        with session(binary, fixtures, []) as (root, home, env, requests, run, _):
            # 保留本地 Responses 服务和官方配置，让真实 install 从空的 CM home 开始。
            (home / "cm").rename(root / "unused-fixtures")

            def install(path, version):
                run("mod", "install", str(path), "--json")
                report = json.loads(run("mod", "list", "--json").stdout)
                item = report["mods"]["translate"]
                assert item["enabled"] and item["version"] == version, item
                return report["generation"]

            generation = install(first, "0.1.0")

            def scenario(master, pump, display, buf):
                submit(master, pump, "你好世界")
                pump(25, "中文回复")
                if observe:
                    observe()
                assert "Hello world" in messages(requests[0]["input"], "user")
                pump(0.8)
                # install 拒绝覆盖同 ID 的不同内容。在两轮之间用公开命令更换本地包，
                # 保持原 TUI 和会话存活，直到新版就绪才发出第二条消息。
                run("mod", "remove", "translate", "--json")
                removed = json.loads(run("mod", "list", "--json").stdout)
                assert "translate" not in removed["mods"] and removed["generation"] != generation
                updated = install(second, "0.1.1")
                assert updated not in (generation, removed["generation"])
                buf.clear()
                submit(master, pump, "早上好")
                pump(25, "新版回复")
                if observe:
                    observe()
                assert len(requests) == 2
                assert "Morning version two" in messages(requests[1]["input"], "user")
                assert "English answer" in messages(requests[1]["input"], "assistant")
                pump(0.8)

            check_tui(binary, root, env, scenario=scenario)
            rows = [row["payload"] for row in history(home)]
            assert {"English answer", "Next reply"} <= set(messages(rows, "assistant"))
            assert {"Hello world", "Morning version two"} <= set(messages(rows, "user"))
            assert not any(text in str(requests) for text in ("你好世界", "早上好", "中文回复", "新版回复"))
            assert "中文回复" not in str(rows) and "新版回复" not in str(rows)
            print(f"CM {target} SDK translation and live upgrade 0.1.0 -> 0.1.1 passed", flush=True)
