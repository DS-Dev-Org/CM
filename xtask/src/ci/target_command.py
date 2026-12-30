"""锁定 Cargo 配置的最小实链。仅输出白名单，原始工具输出不落入工件。"""
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib


def require(ok, field):
    if not ok:
        raise ValueError(field)


def run(argv, **kwargs):
    p = subprocess.run(argv, capture_output=True, encoding="utf-8", errors="replace", **kwargs)
    if p.returncode:
        codes = sorted(set(re.findall(r"\b(?:E\d{4}|LNK\d{4})\b", p.stderr + p.stdout)))
        raise ValueError(f"{Path(argv[0]).name} exit {p.returncode} {codes}")
    return p.stdout + "\n" + p.stderr


def sha(path):
    with Path(path).open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def tool(path, pattern, *args):
    version = re.search(pattern, run([str(path), *args]))
    require(version, "工具版本")
    return dict(version=version.group(1), sha256=sha(path))


def settings(output, target, name):
    lines = [s for s in output.splitlines() if "Running " in s and f"--crate-name {name} " in s]
    require(len(lines) == 1, "rustc 调用")
    line = lines[0]
    require(f"--target {target}" in line, "实际目标")
    flags = re.findall(r"-C\s*([a-z-]+=[^ \x60'\"]+)", line)
    known = {"lto=thin", "opt-level=3", "codegen-units=4", "debuginfo=line-tables-only",
             "split-debuginfo=packed", "split-debuginfo=off", "target-feature=+crt-static",
             "link-arg=/STACK:8388608", "link-arg=/arm64hazardfree", "llvm-args=--addrsig",
             "link-arg=-fuse-ld=lld", "link-arg=-Wl,--icf=safe,-z,pack-relative-relocs"}
    return [v for v in flags if v in known]


def observe(output, target, binary, dependency=None, channel=None):
    link = [s for s in output.splitlines() if "Running " not in s and "execve(" not in s
            and ("cm_probe" in s if dependency is not None else
                 "back::link" in s and re.search(r'[/\\]cm(?:-[0-9a-f]+)?(?:\.exe)?"', s, re.I))
            and ("-o " in s or '"-o"' in s or "/OUT:" in s.upper())]
    require(len(link) == 1, f"链接命令数量 {len(link)}")
    command = link[0]
    if "windows" in target:
        # 路径必须落在安装的 VC 工具目录。只查版本，不能重放命令。
        found = re.search(r'([A-Z]:[\\/]+Program Files[^"]*?[\\/]link\.exe)"', command, re.I)
        require(found, "MSVC 链接驱动")
        path = Path(found[1]).resolve(strict=True)
        require(path.is_relative_to(Path(os.environ["ProgramFiles"]) / "Microsoft Visual Studio")
                and path.name.lower() == "link.exe", "MSVC 工具位置")
        # link /? 在两种 MSVC 运行器上会退出 1100。按实际映像取文件版本。
        version = run(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                       "(Get-Item -LiteralPath $env:CM_LINK_IMAGE).VersionInfo.FileVersion"],
                      env=dict(os.environ, CM_LINK_IMAGE=str(path)))
        match = re.fullmatch(r"\s*(\d+(?:\.\d+){2,3})(?: .*)?\s*", version)
        require(match, "MSVC 文件版本")
        driver = dict(version=match[1], sha256=sha(path))
        return dict(driver="link.exe", backend="link.exe", msvc=driver,
                    stack=command.upper().count("/STACK:8388608"), hazard="/arm64hazardfree" in command.lower(),
                    pdb=binary.with_suffix(".pdb").is_file())
    if "darwin" in target:
        require(re.search(r'(?:^|["/ ])(?:cc|clang)(?: |")', command), "Apple 驱动")
        cc = run(["xcrun", "--find", "clang"]).strip()
        ld = run(["xcrun", "--find", "ld"]).strip()
        driver = tool(cc, r"Apple clang version ([\d.]+)", "--version")
        if target.startswith("x86_64"):
            # x64 的旧部署目标可能只有 LC_VERSION_MIN_MACOSX。仅读取本次 ld 记录的首个版本字段。
            header = ""
            if dependency is not None:
                data = dependency.read_bytes()
                require(data[:1] == b"\0", "ld 版本记录类型")
                header = data[1:].split(b"\0", 1)[0].decode("ascii")
            # 新 ld 的首条记录可能只有名称。核对编译器实际选择的 ld，再查询该文件。
            require("-fuse-ld" not in command and "--ld-path" not in command, "非默认 ld")
            trace = run([cc, "-arch", "x86_64", "-###", "-x", "c", "/dev/null"])
            paths = re.findall(r'"(/[^"]+/ld)"', trace)
            require(len(paths) == 1 and Path(ld).samefile(paths[0]), "Apple ld 路径")
            info = subprocess.run([ld, "-v"], capture_output=True, text=True)
            version = re.search(r"(?:ld64-|ld-|ld version )(\d+(?:\.\d+)*)", info.stdout + info.stderr)
            source = "clang -###+ld -v"
            if not version:
                details = json.loads(run([ld, "-version_details"]))
                version = re.fullmatch(r"(\d+(?:\.\d+)*)", details["version"])
                source = "clang -###+ld -version_details"
            if dependency is not None:
                source = "dependency_info+" + source
            observed = re.search(r"(?:ld(?:64)?[- ]|^)(\d+(?:\.\d+)*)", header)
            if observed:
                require(version and version[1].split(".")[0] == observed[1].split(".")[0], "ld 版本冲突")
        else:
            version = re.search(r"tool (?:LD|3)\s+version ([\d.]+)", run(["otool", "-l", binary]))
            source = "LC_BUILD_VERSION"
        require(version, "Apple 链接器版本")
        return dict(driver="Apple clang", clang=driver, backend="Apple ld",
                    ld=dict(version=version[1], sha256=sha(ld), source=source),
                    dsym=Path(str(binary) + ".dSYM").is_dir())
    require(target in ("x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"), "非发行目标")
    if channel and "execve(" not in output:
        driver = Path("/usr/bin") / (target.split("-")[0] + "-linux-musl-gcc")
        require(f'"{driver}"' in command and "--ld-path" not in command, "musl 驱动")
        name = "ld.lld" if target.startswith("x86_64") else "ld"
        backend = Path("/usr/bin") / name
        selected = run([driver, "-print-prog-name=" + name]).strip()
        require(backend.samefile(shutil.which(selected)), "musl 链接器路径")
        gcc = tool(driver, r"([\d.]+)", "-dumpfullversion")
        if name == "ld.lld":
            require("-fuse-ld=lld" in command, "缺少 LLD")
            ld = tool(backend, r"LLD ([\d.]+)", "--version")
            require("LLD " + ld["version"] in run(["readelf", "-p", ".comment", binary]), "ELF LLD 标记")
        else:
            require("-fuse-ld" not in command, "非默认 GNU ld")
            ld = tool(backend, r"^GNU ld(?: \([^\n)]*\))?(?: version)? (\d+(?:\.\d+)+)(?=[\s-]|$)", "--version")
        return dict(driver=driver.name, gcc=gcc, backend=backend.name, ld=ld,
                    icf="--icf=safe" in command, relr="pack-relative-relocs" in command)
    paths = re.findall(r'execve\("([^"]+)",.+\)\s+= 0', output)
    drivers = [Path(p) for p in paths if p.endswith("musl-gcc")]
    backends = [Path(p) for p in paths if Path(p).name in ("ld", "ld.bfd", "ld.lld", "rust-lld")]
    require(drivers and backends, f"驱动 {len(drivers)} 与后端 {len(backends)}")
    driver, backend = drivers[-1], backends[-1]
    require(driver.parent == Path("/usr/bin") and
            (backend.resolve().is_relative_to("/usr") or
             backend.resolve().is_relative_to(Path.home() / ".rustup")), "非系统链接工具")
    args = ["-flavor", "gnu"] if backend.name == "rust-lld" else []
    return dict(driver=driver.name, gcc=tool(driver, r"([\d]+\.[\d.]+)", "-dumpfullversion"),
                backend=backend.name, ld=tool(backend, r"(?:LLD|GNU ld[^\n]*?\))\s+([\d.]+)", *args, "--version"),
                icf="--icf=safe" in command, relr="pack-relative-relocs" in command)


def host(output, target, binary, channel):
    flags = settings(output, target, "cm")
    link = observe(output, target, binary, channel=channel)
    require({"lto=thin", "opt-level=3", "debuginfo=line-tables-only", "codegen-units=4"} <= set(flags), "Host profile")
    if "msvc" in target:
        arm = target.startswith("aarch64")
        require("target-feature=+crt-static" in flags and link["pdb"] and
                link["stack"] == (2 if arm else 1) and link["hazard"] == arm, "Host MSVC")
    elif "darwin" in target:
        require("split-debuginfo=packed" in flags and link["dsym"], "Host dSYM")
    else:
        enabled = target.startswith("x86_64")
        require(link["icf"] == link["relr"] == ("llvm-args=--addrsig" in flags) == enabled
                and ("link-arg=-fuse-ld=lld" in flags) == enabled
                and ("link-arg=-Wl,--icf=safe,-z,pack-relative-relocs" in flags) == enabled
                and "split-debuginfo=off" in flags, "Host musl 参数")
    return dict(flags=flags, link=link)


def probe(repo, target, root):
    pin = tomllib.loads(Path("upstream.toml").read_text())
    require(run(["git", "-C", repo, "rev-parse", "HEAD"]).strip() == pin["commit"], "锁定提交")
    rs = repo / "codex-rs"
    manifest = (rs / "Cargo.toml").read_text(encoding="utf-8")
    config = rs / ".cargo/config.toml"
    channel = tomllib.loads((rs / "rust-toolchain.toml").read_text())["toolchain"]["channel"]
    env = dict(os.environ, RUSTUP_TOOLCHAIN=channel, CARGO_TERM_COLOR="never")
    require(not ({"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"} & env.keys()), "环境覆盖")
    (root / ".cargo").mkdir()
    shutil.copyfile(config, root / ".cargo/config.toml")
    (root / "src").mkdir()
    (root / "src/main.rs").write_text('fn main() {println!("{}", std::env::consts::ARCH);}\n')
    release = manifest.split("[profile.release]", 1)[1].split("[", 1)[0]
    (root / "Cargo.toml").write_text('[package]\nname="cm_probe"\nversion="0.0.0"\nedition="2024"\n'
                                     '[profile.release]' + release, encoding="utf-8")
    opts = []
    if "windows" not in target:
        workflow = (repo / ".github/workflows/rust-release.yml").read_text(encoding="utf-8")
        require("contains(matrix.target, 'apple-darwin') && 'packed' || 'off'" in workflow, "调试设置")
        env["CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO"] = "packed" if "darwin" in target else "off"
    if "musl" in target:
        env["CARGO_TARGET_" + target.upper().replace("-", "_") + "_LINKER"] = (
            shutil.which(target.split("-")[0] + "-linux-musl-gcc") or shutil.which("musl-gcc"))
        script = (repo / ".github/scripts/install-musl-build-tools.sh").read_text(encoding="utf-8")
        require('CODEX_MUSL_RELEASE_LINK_FLAGS: "1"' in workflow and
                '"x86_64-unknown-linux-musl" && ' in script, "musl 发行开关")
        if target.startswith("x86_64"):
            env["RUSTFLAGS"] = re.search(r"link_flags=\(([^)]+)\)", script)[1]
        opts = ["strace", "-f", "-qq", "-e", "execve", "-s", "128", "-o", "tools.log"]
    run(["cargo", "generate-lockfile", "--offline"], cwd=root, env=env)
    args = ["cargo", "rustc", "--locked", "--target", target, "--release", "--timings", "-vv",
            "--bin", "cm_probe", "--", "--print=link-args"]
    dependency = root / "cm-ld.dat"
    if target == "x86_64-apple-darwin":
        args.append("-Clink-arg=-Wl,-dependency_info,cm-ld.dat")
    log = run([*opts, *args], cwd=root, env=env)
    if opts:
        log += "\n" + (root / "tools.log").read_text(errors="replace")
    binary = root / "target" / target / "release" / ("cm_probe.exe" if os.name == "nt" else "cm_probe")
    flags = settings(log, target, "cm_probe")
    actual = observe(log, target, binary, dependency)
    require(run([binary]).strip() == target.split("-")[0], "执行架构")
    result = dict(schema="cm/target-command/1", upstream=pin["commit"], config=sha(config), target=target,
                  rust=channel, command=args, flags=flags, link=actual, binary=sha(binary),
                  machine=platform.machine(), workflow=os.environ["GITHUB_SHA"],
                  run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"])
    print(json.dumps(result))
    require({"lto=thin", "opt-level=3", "debuginfo=line-tables-only", "codegen-units=4"} <= set(flags), "profile")
    if "msvc" in target:
        arm = target.startswith("aarch64")
        require("target-feature=+crt-static" in flags and actual["stack"] >= 1 and
                actual["hazard"] == arm and actual["pdb"], "MSVC 条件")
    elif "darwin" in target:
        require("split-debuginfo=packed" in flags and actual["dsym"], "packed")
    else:
        enabled = target.startswith("x86_64")
        require(actual["icf"] == actual["relr"] == ("llvm-args=--addrsig" in flags) == enabled
                and ("link-arg=-fuse-ld=lld" in flags) == enabled, "架构参数")
        require(not enabled or "lld" in actual["backend"], "LLD")
    return result


if __name__ == "__main__":
    sample = "Running rustc --crate-name probe --target x -C lto=thin -C link-arg=token_secret\n"
    require(settings(sample, "x", "probe") == ["lto=thin"], "未过滤未知参数")
    with tempfile.TemporaryDirectory() as folder:
        report = probe(Path(sys.argv[1]).resolve(), sys.argv[2], Path(folder))
    Path("target-command.json").write_text(json.dumps(report, indent=2) + "\n")
