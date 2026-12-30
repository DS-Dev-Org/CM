"""只核验对照样本的 ELF，所有版本依赖都须在随样本提取的提供库中找到。"""
import json
import os
from pathlib import Path
import re
import subprocess

base = Path("target/m118")
out = base / "results"
arch = os.environ["CM_ARCH"]
libc = f"libc.musl-{arch}.so.1"
gcc = "libgcc_s.so.1"


def read(path):
    return subprocess.check_output(["readelf", "-WhldV", "--dyn-syms", path], text=True)


def symbols(raw, imported):
    result = set()
    for line in raw.splitlines():
        cols = line.split()
        if len(cols) >= 8 and cols[0].endswith(":") and cols[0][:-1].isdigit():
            if (cols[6] == "UND") == imported and "@" in cols[7]:
                result.add(cols[7].replace("@@", "@"))
    return result


def check(raw, binary, exports):
    machine = {"x86_64": "Advanced Micro Devices X86-64", "aarch64": "AArch64"}[arch]
    assert re.search(r"Machine:\s+" + machine + r"\s*$", raw, re.M)
    assert not re.search(r"\((?:RPATH|RUNPATH)\)", raw)
    needed = re.findall(r"\(NEEDED\)[^\n]*\[(.*?)\]", raw)
    if not set(needed) <= {gcc, libc}:
        raise ValueError(f"unexpected dependency {needed}")
    interpreter = re.findall(r"Requesting program interpreter: (.*?)\]", raw)
    assert interpreter == ([f"/lib/ld-musl-{arch}.so.1"] if binary else [])
    # ARM64 libgcc_s 自身导出带 GLIBC_2.0 版本的符号，按定义库和实际导出核对。
    versions = {}
    for line in raw.partition("Version needs section")[2].splitlines():
        if "File:" in line:
            provider = line.split("File:")[1].split()[0]
            assert provider in needed
        if "Name:" in line:
            key = line.split("Name:")[1].split()[0]
            assert key not in versions or versions[key] == provider
            versions[key] = provider
    matches = {}
    for symbol in sorted(symbols(raw, True)):
        provider = versions[symbol.split("@")[-1]]
        assert symbol in exports[provider], (symbol, provider)
        matches[symbol] = provider
    return dict(needed=needed, interpreter=interpreter, versions=versions, imports=matches)


def main():
    assert __debug__
    files = {file.name: read(file) for file in (base / "musl").iterdir()}
    exports = {gcc: symbols(files[gcc], False), libc: symbols(files["ld-musl.so"], False)}
    result = {}
    for name, raw in files.items():
        result[name] = check(raw, name.startswith("m118_"), exports)
    for name in ("libexample_tool.so", "m118_abi", "m118_program"):
        assert libc in result[name]["needed"]
        try:
            check(read(base / "glibc" / name), name.startswith("m118_"), exports)
        except ValueError as error:
            assert "libc.so.6" in str(error)
        else:
            raise AssertionError("GNU sample accepted")
    (out / "providers.json").write_text(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
