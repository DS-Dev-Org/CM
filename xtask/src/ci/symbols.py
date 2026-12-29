"""按链接标识分离和验证同次产生的运行文件与符号。仅输出相对文件名和受限字段。"""
import ctypes as c
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import uuid


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def tool(*argv):
    result = subprocess.run(argv, text=True, encoding="utf-8", errors="replace",
                            env={**os.environ, "LC_ALL": "C"}, capture_output=True)
    require(result.returncode == 0, f"{Path(argv[0]).name} 退出 {result.returncode}")
    return result.stdout


def record(path):
    require(path.is_file() and not path.is_symlink(), f"文件无效 {path.name}")
    with path.open("rb") as stream:
        return dict(name=path.name, size=path.stat().st_size,
                    sha256=hashlib.file_digest(stream, "sha256").hexdigest())


def windows_id(path):
    # 让 DbgHelp 分别读取 PE 和 PDB，不按文件名推断匹配关系。
    word, name = c.c_uint32, c.c_wchar * 261

    class Index(c.Structure):
        _fields_ = [("length", word), ("file", name), ("stripped", word), ("timestamp", word),
                    ("size", word), ("dbg", name), ("pdb", name), ("guid", word * 4),
                    ("sig", word), ("age", word)]

    info = Index()
    info.length = c.sizeof(Index)
    require(c.windll.dbghelp.SymSrvGetFileIndexInfoW(str(path), c.byref(info), 0),
            f"无法读取 CodeView {path.name}")
    guid = uuid.UUID(bytes_le=bytes(info.guid))
    require(guid.int and info.age, "无效 CodeView GUID 或 age")
    return f"{guid}:{info.age}"


def identity(path, target):
    arch = target.split("-")[0]
    if "windows" in target:
        if path.suffix == ".exe":
            with path.open("rb") as stream:
                stream.seek(60)
                stream.seek(struct.unpack("<I", stream.read(4))[0])
                pe = stream.read(128)
            machine = 0x8664 if arch == "x86_64" else 0xaa64
            require(pe[:4] == b"PE\0\0" and struct.unpack_from("<H", pe, 4)[0] == machine,
                    f"{target} PE 架构")
        return windows_id(path)
    if "darwin" in target:
        rows = re.findall(r"UUID: ([\da-fA-F-]{36}) \((\w+)\)", tool("dwarfdump", "--uuid", path))
        require(len(rows) == 1, f"{target} Mach-O UUID 数量")
        return f"{rows[0][0]}:{rows[0][1]}"
    with path.open("rb") as stream:
        elf = stream.read(20)
    require(elf[:6] == b"\x7fELF\x02\x01" and
            struct.unpack_from("<H", elf, 18)[0] == (62 if arch == "x86_64" else 183),
            f"{target} ELF 架构")
    ids = re.findall(r"Build ID: ([\da-f]{16,})", tool("readelf", "-n", path))
    require(len(ids) == 1, f"{target} ELF build ID 数量")
    return ids[0]


def pair(program, debug, target):
    actual = identity(program, target)
    field = "CodeView GUID/age" if "windows" in target else "UUID" if "darwin" in target else "build ID"
    require(identity(debug, target) == actual, f"{target} {field} 不匹配")
    if "darwin" in target:
        arch = "arm64" if target.startswith("aarch64") else "x86_64"
        require(actual.endswith(":" + arch), f"{target} Mach-O 架构")
    return actual


def windows_address(program, debug):
    # 只用本地搜索路径。按函数找地址后反向解析，不启动待查的程序。
    dbg = c.WinDLL("dbghelp", use_last_error=True)
    handle = c.c_void_p(1)
    u64 = c.c_uint64
    dbg.SymSetOptions(0x400 | 0x80000 | 0x200 | 0x1000)
    require(dbg.SymInitializeW(handle, str(debug.parent), False), "DbgHelp 初始化")
    try:
        dbg.SymLoadModuleExW.restype = u64
        # 直接装入解出的 PDB，避免沿 PE 的绝对路径打开工作区原件。
        with program.open("rb") as stream:
            stream.seek(60)
            stream.seek(struct.unpack("<I", stream.read(4))[0] + 24 + 56)
            image_size = struct.unpack("<I", stream.read(4))[0]
        base = dbg.SymLoadModuleExW(handle, None, str(debug), "cm", u64(0x140000000), image_size, None, 0)
        require(base, f"载入本地符号 {c.get_last_error()}")
        # 64 位 SYMBOL_INFO 的 Name 位于 84，结构含尾部对齐。
        def info():
            buf = c.create_string_buffer(88 + 1024)
            struct.pack_into("<I", buf, 0, 88)
            struct.pack_into("<I", buf, 80, 1024)
            return buf
        symbol = info()
        require(dbg.SymFromName(handle, b"main", symbol), f"PDB main 地址 {c.get_last_error()}")
        address = struct.unpack_from("<Q", symbol, 56)[0]
        found = info()
        require(dbg.SymFromAddr(handle, u64(address), None, found) and
                found.raw[84:].split(b"\0", 1)[0] == b"main", f"PDB main 符号化 {c.get_last_error()}")
        return hex(address - base)
    finally:
        dbg.SymCleanup(handle)


def symbolize(program, debug, target, original):
    if "windows" in target:
        return windows_address(program, debug)
    apple = "darwin" in target
    dwarf = debug / "Contents/Resources/DWARF" / debug.stem if apple else debug
    symbols = tool("nm", "-g", original)
    match = re.search(r"(?m)^([a-fA-F0-9]+)\s+[Tt] _?main$", symbols)
    require(match, f"{target} main 地址")
    address = "0x" + match[1]
    if apple:
        result = tool("atos", "-o", dwarf, "-arch", "arm64" if target.startswith("aarch64") else "x86_64", address)
    else:
        result = tool("addr2line", "-f", "-e", debug, address)
    require(re.search(r"\b_?main\b", result), f"{target} main 符号化")
    return address


def bwrap(binary, expected):
    helper = record(binary.with_name("bwrap"))
    require(helper["sha256"] == expected, "bwrap 摘要不匹配")
    with binary.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as image:
        require(image.find(expected.encode("ascii")) >= 0, "Host 缺少 bwrap 摘要")
    return helper


def separate(binary, target, output):
    start = time.monotonic_ns()
    output.mkdir(exist_ok=True, parents=True)
    before = record(binary)
    apple = "darwin" in target
    windows = "windows" in target
    system = "windows" if windows else "macos" if apple else "linux"
    arch = "arm64" if target.startswith("aarch64") else "x64"
    archive = output / f"cm-{system}-{arch}-symbols.tar.gz"
    with tempfile.TemporaryDirectory(dir=binary.parent) as scratch:
        root = Path(scratch)
        program = root / binary.name
        shutil.copy2(binary, program)
        if windows:
            debug = binary.with_suffix(".pdb")
        elif apple:
            debug = binary.with_suffix(".dSYM")
            if debug.is_symlink():
                # Cargo 只在外层放相对链接。保留实际包名及同名 DWARF，不跟随其他链接。
                dest = debug.readlink()
                require(dest.parent == Path("deps")
                        and re.fullmatch(re.escape(binary.name) + r"-[0-9a-f]{16}\.dSYM", dest.name)
                        and not (binary.parent / "deps").is_symlink(), "dSYM 链接目标无效")
                debug = binary.parent / dest
            require(not debug.is_symlink() and debug.is_dir(), "dSYM 链接目标无效")
        else:
            debug = root / (binary.name + ".debug")
            tool("objcopy", "--only-keep-debug", binary, debug)
        require(not debug.is_symlink() and not any(p.is_symlink() for p in debug.rglob("*")),
                "符号包含链接")
        key = pair(binary, debug, target)
        with tarfile.open(archive, "w:gz", compresslevel=1) as bundle:
            bundle.add(debug, arcname=debug.name)
        if apple:
            tool("strip", "-S", "-x", program)
        elif not windows:
            tool("strip", "--strip-debug", "--strip-unneeded", program)
            tool("objcopy", "--add-gnu-debuglink=" + str(debug), program)
        unpacked = root / "unpacked"
        with tarfile.open(archive) as bundle:
            bundle.extractall(unpacked, filter="data")
        restored = unpacked / debug.name
        require(pair(program, restored, target) == key, f"{target} 精简后标识改变")
        address = symbolize(program, restored, target, binary)
        if not windows:
            os.replace(program, binary)
    return dict(target=target, identity=key, before=before, program=record(binary),
                symbols=record(archive), address=address, function="main",
                elapsed_us=(time.monotonic_ns() - start) // 1000)


if __name__ == "__main__":
    observation = None
    if sys.argv[1] == "--host":
        channel = sys.argv[2]
        del sys.argv[1:3]
        helpers = runpy.run_path(str(Path(__file__).with_name("target_command.py")))
        observation = helpers["host"](sys.stdin.buffer.read().decode("utf-8", "replace"),
                                      sys.argv[2], Path(sys.argv[1]), channel)
    program = Path(sys.argv[1])
    data = separate(program, sys.argv[2], Path(sys.argv[3]))
    if observation is not None:
        data["host_link"] = observation
    if len(sys.argv) == 5:
        data["bwrap"] = bwrap(program, sys.argv[4])
    print(json.dumps(data))
