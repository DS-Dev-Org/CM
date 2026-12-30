"""核对实际交付的单目标包，并让命令行检查声明与真实载荷不一致的情况。"""
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tomllib
import zipfile

root = Path(sys.argv[1])
target = os.environ["CM_TARGET"]
arch = "x64" if target.startswith("x86_64-") else "arm64"
platform, suffix = ("windows", "dll") if "windows" in target else (
    ("macos", "dylib") if "apple" in target else ("linux", "so")
)
records = []


def reject(files, name, message):
    path = root / (name + ".cmod")
    with zipfile.ZipFile(path, "w") as archive:
        for key, data in files.items():
            archive.writestr(key, data)
    check = subprocess.run(["cargo", "cm", "check", str(path.resolve())], capture_output=True, text=True)
    output = check.stdout + check.stderr
    print(name, check.returncode, output)
    assert check.returncode and all(word in output for word in message)
    path.unlink()


for project in ["hello", "translate"]:
    path = root / f"{project}-0.1.0-{platform}-{arch}.cmod"
    with zipfile.ZipFile(path) as archive:
        files = {key: archive.read(key) for key in archive.namelist()}
        assert len(files) == len(archive.infolist())
    raw = files["mod.toml"].decode()
    mod = tomllib.loads(raw)
    binary = mod["binary"]
    assert mod["id"] == project and mod["contributions"]
    assert b"MIT License" in files["LICENSE"] and b"codex-modloader" in files["NOTICE"]
    assert binary["target"] == target and "glibc_min" not in binary
    assert binary["cpu"] == ("x86-64" if arch == "x64" else "armv8-a")
    assert binary["entry"] == "cm_mod_entry"
    payload = binary["path"]
    assert payload == "payload." + suffix
    data = files[payload]
    assert len(data) == binary["size"] and hashlib.sha256(data).hexdigest() == binary["sha256"]
    assert set(files) == {"mod.toml", "LICENSE", "NOTICE", payload}
    if suffix == "dll":
        offset = struct.unpack_from("<I", data, 60)[0]
        assert data[offset:offset+4] == b"PE\0\0"
        assert struct.unpack_from("<H", data, offset+4)[0] == (0x8664 if arch == "x64" else 0xaa64)
        assert binary["windows_min"] == "10.0.19041"
    elif suffix == "dylib":
        assert data[:4] == b"\xcf\xfa\xed\xfe"
        assert struct.unpack_from("<I", data, 4)[0] == (0x1000007 if arch == "x64" else 0x100000c)
    else:
        assert data[:4] == b"\x7fELF"
        assert struct.unpack_from("<H", data, 18)[0] == (62 if arch == "x64" else 183)
        assert f"libc.musl-{target.split('-')[0]}.so.1".encode() in data
    records.append(dict(package=path.name, sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
                        binary=binary, contributions=len(mod["contributions"])))
    if suffix == "so" and project == "translate":
        gnu = Path(sys.argv[2]).read_bytes()
        assert b"libc.so.6" in gnu and b"GLIBC_2.34" in gnu
        for minimum in ["", "2.28"]:
            old = raw.replace("[binary]", f'[binary]\nglibc_min = "{minimum}"', 1)
            reject({**files, "mod.toml": old.encode()}, "obsolete", ["glibc_min", target])
        old = raw.replace(target, target.replace("-musl", "-gnu"))
        reject({**files, "mod.toml": old.encode()}, "gnu", ["binary.target", target])
        fake = raw.replace(binary["sha256"], hashlib.sha256(gnu).hexdigest())
        fake = re.sub(rf"(?m)^size = {len(data)}$", f"size = {len(gnu)}", fake, count=1)
        assert tomllib.loads(fake)["binary"]["size"] == len(gnu)
        reject({**files, payload: gnu, "mod.toml": fake.encode()}, "disguised",
               [payload, "libc.so.6", "Rebuild", target])
        print("verified GNU control", hashlib.sha256(gnu).hexdigest())
print(json.dumps(records, indent=2))
(root / "verified.json").write_text(json.dumps(records, indent=2) + "\n")
