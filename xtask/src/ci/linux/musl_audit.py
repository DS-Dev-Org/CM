"""在构建库核验实际 ELF、绑定工具和许可材料。仅保留过滤后的报告。"""

import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys

arch = os.uname().machine
machine = {"x86_64": "Advanced Micro Devices X86-64", "aarch64": "AArch64"}[arch]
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
    assert re.search(rf"Machine:\s+{machine}\s*$", raw, re.M)
    assert not re.search(r"\((?:RPATH|RUNPATH)\)", raw)
    needed = re.findall(r"\(NEEDED\)[^\n]*\[(.*?)\]", raw)
    if not set(needed) <= {gcc, libc}:
        raise ValueError(f"unexpected dependency {needed}")
    interpreter = re.findall(r"Requesting program interpreter: (.*?)\]", raw)
    assert interpreter == ([f"/lib/ld-musl-{arch}.so.1"] if binary else [])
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
        if "@GLIBC_" in symbol:
            assert arch == "aarch64" and provider == gcc and symbol in (
                "__register_frame_info@GLIBC_2.0", "__deregister_frame_info@GLIBC_2.0")
        matches[symbol] = provider
    return dict(needed=needed, interpreter=interpreter, versions=versions, imports=matches)


def digest(path):
    with path.open("rb") as fp:
        return hashlib.file_digest(fp, "sha256").hexdigest()


def static(path):
    raw = subprocess.check_output(["readelf", "-Whld", path], text=True)
    assert re.search(rf"Machine:\s+{machine}\s*$", raw, re.M)
    if re.search(r"\bINTERP\b|\((?:NEEDED|RPATH|RUNPATH)\)|ld-linux|libc\.so\.6", raw):
        raise ValueError(f"dynamic dependency in static ELF: {path.name}")
    return dict(sha256=digest(path), size=path.stat().st_size, interpreter=[], needed=[])


def libraries(root, example=None):
    loader = f"ld-musl-{arch}.so.1"
    names = [root / name for name in (loader, gcc, "cm-mod-host")]
    if example is not None:
        names.append(example)
    raw = {p.name: read(p) for p in names}
    exports = {gcc: symbols(raw[gcc], False), libc: symbols(raw[loader], False)}
    result = {}
    for p in names:
        result[p.name] = check(raw[p.name], p.name == "cm-mod-host", exports)
        result[p.name]["sha256"] = digest(p)
    assert libc in result["cm-mod-host"]["needed"]
    if example is not None:
        assert libc in result[example.name]["needed"]
    assert result[loader]["needed"] == []
    return result


def dynamic(root):
    loader = f"ld-musl-{arch}.so.1"
    result = libraries(root / "bin", root / "mods/debug/libexample_tool.so")
    result["parent"] = static(root / "parent")
    assert (root / "system-loader").read_text().strip() == "absent"
    # 用运行器本身的 GNU 程序核对拒绝路径。
    system = read("/bin/true")
    assert "libc.so.6" in system
    try:
        check(system, True, {})
    except ValueError as error:
        assert "libc.so.6" in str(error)
        result["rejected_gnu"] = str(error)
    else:
        raise ValueError("accepted a system GNU executable")
    result["image"] = (root / "image").read_text().strip()
    result["rust"] = (root / "rustc").read_text().splitlines()[0]
    packages = (root / "apk-db").read_text().split("\n\n")
    for name, pkg in ((loader, "musl"), (gcc, "libgcc")):
        [record] = [s for s in packages if f"\nP:{pkg}\n" in "\n" + s + "\n"]
        fields = dict(s.split(":", 1) for s in record.splitlines() if s[:2] in ("V:", "L:", "o:"))
        result[name].update(version=fields["V"], license=fields["L"], origin=fields["o"])
    result["flags"] = (root / "dynamic-flags").read_text().strip()
    result["test_parent_flags"] = (root / "test-parent-flags").read_text().strip()
    assert "22 passed; 0 failed; 0 ignored" in (root / "parent.log").read_text()
    for name, marker in (("musl", "Copyright"), ("COPYING3", "GNU GENERAL PUBLIC LICENSE"),
                         ("COPYING.RUNTIME", "GCC RUNTIME LIBRARY EXCEPTION")):
        assert marker in (root / "licenses" / name).read_text()
    assert (root / "dynamic-flags").read_text().strip() == "-C target-feature=-crt-static"
    assert (root / "test-parent-flags").read_text().strip() == "-C target-feature=+crt-static"
    return result


def host(root):
    cm, bwrap = root / "cm", root / "bwrap"
    bundle = {"cm": static(cm), "bwrap": static(bwrap)}
    with cm.open("rb") as fp, mmap.mmap(fp.fileno(), 0, access=mmap.ACCESS_READ) as image:
        assert image.find(bundle["bwrap"]["sha256"].encode()) >= 0
    bundle["embedded_bwrap"] = bundle["bwrap"]["sha256"]
    bundle["version"] = subprocess.check_output([cm, "--version"], text=True).strip()
    assert bundle["version"].startswith("cm ")
    bundle["sandbox"] = subprocess.check_output([bwrap, "--version"], text=True).strip()
    assert "bubblewrap" in bundle["sandbox"]
    target = os.environ["TARGET"]
    assert target == f"{arch}-unknown-linux-musl"
    prefix = target.upper().replace("-", "_") + "_OPENSSL_"
    ssl = Path(os.environ[prefix + "DIR"])
    assert os.environ[prefix + "STATIC"] == os.environ[prefix + "NO_VENDOR"] == "1"
    assert not list((ssl / "lib").glob("lib*.so*"))
    bundle["openssl"] = {f: digest(ssl / "lib" / f) for f in ("libssl.a", "libcrypto.a")}
    tc = runpy.run_path(str(Path(__file__).resolve().parents[1] / "target_command.py"))
    temp = Path(os.environ["RUNNER_TEMP"])
    with (temp / "build.log").open(errors="replace") as f:
        log = "".join(s for s in f if "back::link" in s or "--crate-name cm " in s)
    log += (temp / "tools.log").read_text(errors="replace")
    flags = tc["settings"](log, target, "cm")
    link = tc["observe"](log, target, cm)
    assert {"lto=thin", "opt-level=3", "codegen-units=4", "debuginfo=line-tables-only",
            "split-debuginfo=off"} <= set(flags), flags
    x64 = {"llvm-args=--addrsig", "link-arg=-fuse-ld=lld", "link-arg=-Wl,--icf=safe,-z,pack-relative-relocs"}
    assert link["driver"] == f"{arch}-linux-musl-gcc", link
    # GNU_RELRO 是程序头，只有动态表中的 DT_RELR 表示打包重定位。
    packed = re.compile(r"^\s*0x0*24\s+\(RELR\)\s+", re.M)
    assert not packed.search("  GNU_RELRO 0x04000") and packed.search(" 0x000024 (RELR) 0x300")
    relr = bool(packed.search((root / "cm.elf").read_text()))
    assert link["icf"] == link["relr"] == relr == (arch == "x86_64"), (link, relr)
    if arch == "x86_64":
        assert x64 <= set(flags) and "lld" in link["backend"], link
    else:
        assert x64.isdisjoint(flags) and link["backend"] in ("ld", "ld.bfd"), link
        for line in log.splitlines():
            if "Running " in line and "--crate-name cm " in line:
                assert not any(f in line for f in ("--addrsig", "-fuse-ld=lld", "--icf", "pack-relative-relocs"))
    return dict(bundle, target=target, flags=flags, link=link, dt_relr=relr,
                inputs=(root / "inputs").read_text().splitlines())


if __name__ == "__main__":
    if not __debug__ or sys.argv[1] not in ("dynamic", "host", "static"):
        raise SystemExit("checks must be enabled")
    path = Path(sys.argv[2]).resolve(strict=True)
    if sys.argv[1] == "static":
        print(json.dumps(static(path)))
        sys.exit(0)
    result = dynamic(path) if sys.argv[1] == "dynamic" else host(path)
    result["source"] = os.environ["CM_SOURCE"]
    result["machine"] = arch
    result["licenses"] = {p.name: digest(p) for p in (path / "licenses").iterdir() if p.stat().st_size}
    required = {"LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE"}
    required.update({"codex", "openssl", "libcap", "bwrap", "COPYING", "musl"}
                    if sys.argv[1] == "host" else {"musl", "COPYING3", "COPYING.RUNTIME"})
    assert required <= result["licenses"].keys()
    key = json.dumps([sys.argv[1], result], sort_keys=True).encode()
    result["evidence_sha256"] = hashlib.sha256(key).hexdigest()
    (path / "verified.json").write_text(json.dumps(result, indent=2))
