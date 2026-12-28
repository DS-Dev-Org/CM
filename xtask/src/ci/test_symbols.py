"""托管配对测试。负例必须使用另一份实际产出的符号。"""
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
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
