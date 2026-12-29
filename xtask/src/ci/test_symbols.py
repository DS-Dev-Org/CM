"""托管配对测试。负例必须使用另一份实际产出的符号。"""
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).parent))
from symbols import bwrap, pair, record, require, separate, tool
from runtime_package import runtime


def compile_fixture(root, target, label):
    folder = root / label
    folder.mkdir()
    source = folder / "cm.rs"
    source.write_text('fn main() { if std::env::args().nth(1).as_deref() == Some("--version") '
                      '{ println!("cm 0.0.0-fixture"); return; } println!("' + label + '"); '
                      'std::hint::black_box(option_env!("CODEX_BWRAP_SHA256")); }\n')
    binary = folder / ("cm.exe" if "windows" in target else "cm")
    args = ["rustc", "--target", target, "-Cdebuginfo=line-tables-only", "-Cstrip=none", "-O"]
    if "darwin" in target:
        args.append("-Csplit-debuginfo=packed")
    elif "linux" in target:
        args.append("-Csplit-debuginfo=off")
    if "windows" in target:
        args.extend(["-Ctarget-feature=+crt-static", "-Clink-arg=/STACK:8388608"])
    subprocess.run([*args, source, "-o", binary], check=True)
    return binary


def cargo_dsym(root, target):
    folder = root / "current"
    manifest = folder / "Cargo.toml"
    manifest.write_text('[package]\nname="cm"\nversion="0.1.0"\nedition="2024"\n'
                        '[[bin]]\nname="cm"\npath="cm.rs"\n[profile.release]\n'
                        'debug="line-tables-only"\nsplit-debuginfo="packed"\nstrip=false\nlto="thin"\ncodegen-units=4\n')
    tool("cargo", "generate-lockfile", "--offline", "--manifest-path", manifest)
    tool("cargo", "build", "--offline", "--locked", "--release", "--timings", "--target", target,
         "--manifest-path", manifest, "--target-dir", root / "target")
    binary = root / "target" / target / "release/cm"
    link = binary.with_suffix(".dSYM")
    require(link.is_symlink(), "未复现 Cargo dSYM 链接")
    bundle = link.resolve(strict=True)
    result = separate(binary, target, root / "cargo-symbols")
    with tarfile.open(root / "cargo-symbols" / result["symbols"]["name"]) as archive:
        require(all(m.isfile() or m.isdir() for m in archive), "归档包含链接或特殊文件")
        dwarf = f"{bundle.name}/Contents/Resources/DWARF/{bundle.stem}"
        require(archive.getmember(dwarf).isfile(), "缺少实际 DWARF")
    require(tool(binary).strip() == "current", "Cargo 程序无法启动")

    # 每个负例都指向同一份匹配的符号，不能靠 UUID 偶然拒绝。
    rejected = []
    for case in ("absolute", "escape", "deps-link", "second-link", "nested"):
        path = root / case
        path.mkdir()
        shutil.copy2(binary, path / "cm")
        deps = path / "deps"
        if case == "deps-link":
            deps.symlink_to(bundle.parent)
        else:
            deps.mkdir()
        dest = Path("deps") / bundle.name
        if case == "absolute":
            dest = bundle
        elif case == "escape":
            dest = Path(os.path.relpath(bundle, path))
        elif case == "second-link":
            (path / dest).symlink_to(bundle)
        elif case == "nested":
            shutil.copytree(bundle, path / dest)
            (path / dest / "extra").symlink_to("Contents")
        (path / "cm.dSYM").symlink_to(dest)
        try:
            separate(path / "cm", target, path / "out")
        except ValueError as exc:
            require(str(exc) in ("dSYM 链接目标无效", "符号包含链接"), str(exc))
            rejected.append(case)
        else:
            raise ValueError(f"未拒绝 dSYM 链接 {case}")
    return dict(pair=result, dwarf=dwarf, rejected=rejected)


def exercise(root, target):
    if "linux" in target:
        upstream = Path("target/upstream/codex/codex-rs").resolve()
        subprocess.run(["cargo", "build", "--locked", "--target", target, "--release",
                        "--timings", "--bin", "bwrap"], cwd=upstream, check=True)
        helper = upstream / "target" / target / "release/bwrap"
        tool("strip", "--strip-debug", "--strip-unneeded", helper)
        require("bubblewrap" in tool(helper, "--version").lower(), "沙箱程序版本")
        digest = record(helper)["sha256"]
        os.environ["CODEX_BWRAP_SHA256"] = digest
    binary = compile_fixture(root, target, "current")
    result = separate(binary, target, root / "out")
    require(tool(binary).strip() == "current", "运行程序")
    if "darwin" in target:
        opposite = ("x86_64" if target.startswith("aarch64") else "aarch64") + "-apple-darwin"
        wrong = compile_fixture(root, opposite, "opposite").with_suffix(".dSYM")
        expected = "UUID 不匹配"
        result["cargo_dsym"] = cargo_dsym(root, target)
    elif "windows" in target:
        wrong = compile_fixture(root, target, "older").with_suffix(".pdb")
        expected = "CodeView GUID/age 不匹配"
    else:
        path = binary.with_name("bwrap")
        shutil.copy2(helper, path)
        result["bwrap"] = bwrap(binary, digest)
        path.write_bytes(b"wrong")
        try:
            bwrap(binary, digest)
        except ValueError as exc:
            require(str(exc) == "bwrap 摘要不匹配", str(exc))
            result["rejected_helper"] = str(exc)
        else:
            raise ValueError("未拦截 bwrap 篡改")
        shutil.copy2(helper, path)
        other = "x86_64" if target.startswith("aarch64") else "aarch64"
        wrong = root / "cm.debug"
        source = root / "other.c"
        source.write_text("int main(void) { return 1; }\n")
        subprocess.run(["clang", "--target=" + other + "-linux-gnu", "-g", "-nostdlib",
                        "-fuse-ld=lld", "-Wl,--build-id,-e,main", source, "-o", root / "other"], check=True)
        subprocess.run(["llvm-objcopy", "--only-keep-debug", root / "other", wrong], check=True)
        expected = "ELF 架构"
    try:
        pair(binary, wrong, target)
    except ValueError as exc:
        require(expected in str(exc), str(exc))
        result["rejected"] = str(exc)
    else:
        raise ValueError("接受了错配符号")
    name = result["symbols"]["name"].removeprefix("cm-").removesuffix("-symbols.tar.gz")
    result["delivery"] = runtime(binary, name, result, root / "runtime",
                                 tool("git", "rev-parse", "HEAD").strip(), "cm 0.0.0-fixture")
    return result


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        data = exercise(Path(folder), sys.argv[1])
    data.update(machine=platform.machine(), source=tool("git", "rev-parse", "HEAD").strip(),
                workflow=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                attempt=os.environ["GITHUB_RUN_ATTEMPT"])
    print(json.dumps(data))
    Path("pair.json").write_text(json.dumps(data, indent=2))
