"""只读诊断 Windows 快检产物。字段以外的摘要仅用于定位，不参与复用或性能判定。"""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tomllib
import zipfile


def sha(data):
    return hashlib.sha256(data).hexdigest()


def inspect_pe(data):
    # 沿用 M1-16 inspect_pe 的 PE32+ 布局，记录字段原始字节，路径只参与摘要。
    def u32(i):
        return struct.unpack_from("<I", data, i)[0]

    pe = u32(60)
    assert data[:2] == b"MZ" and data[pe:pe+6] == b"PE\0\0\x64\x86"
    count = struct.unpack_from("<H", data, pe+6)[0]
    opt = pe + 24
    assert data[opt:opt+2] == b"\x0b\x02" and 0 < count <= 96
    start = opt + struct.unpack_from("<H", data, pe+20)[0]
    sections = {}
    for i in range(start, start + count*40, 40):
        name, _, va, size, pos = struct.unpack_from("<8sIIII", data, i)
        name = name.rstrip(b"\0").decode("ascii")
        assert name not in sections and pos + size <= len(data)
        sections[name] = (va, pos, size, sha(memoryview(data)[pos:pos+size]))
    assert ".text" in sections
    fields = {}
    repro = False
    rest = bytearray(data)

    def field(name, offset, size=4):
        assert 0 <= offset <= len(data)-size and name not in fields
        fields[name] = [offset, data[offset:offset+size].hex()]
        rest[offset:offset+size] = bytes(size)

    field("coff", pe+8)
    field("checksum", opt+64)
    for index in (0, 6):
        addr, length = struct.unpack_from("<II", data, opt+112+8*index)
        if not addr:
            continue
        offset, = [pos + addr - va for va, pos, size, _ in sections.values()
                   if va <= addr and addr + length <= va + size]
        if index == 0:
            assert length >= 40
            field("export", offset+4)
            continue
        assert length % 28 == 0
        for j in range(length // 28):
            i = offset + 28*j
            kind, n, _, pos = struct.unpack_from("<4I", data, i+12)
            assert pos+n <= len(data)
            field(f"debug-{j}", i+4)
            if kind == 2:
                assert n >= 24 and data[pos:pos+4] == b"RSDS"
                field(f"guid-{j}", pos+4, 16)
            elif kind == 16:
                repro = True
                if n == 36 and u32(pos) == 32:
                    field(f"repro-{j}", pos+4, 32)
    return dict(sha256=sha(data), size=len(data), repro=repro, sections=sections, fields=fields, rest=sha(rest))


def snapshot(arm):
    source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    assert source == os.environ["GITHUB_SHA"]
    root = Path("target/rust-tests/windows-x64")
    commands = json.loads((root / "commands.json").read_bytes())
    selection, coverage, files, packages = {}, {}, {}, {}
    by_hash = {}
    for path in Path("target/debug/deps").glob("*.exe"):
        with path.open("rb") as f:
            by_hash[hashlib.file_digest(f, "sha256").hexdigest()] = path
    for group in ("abi", "sdk", "runtime", "examples"):
        result = json.loads((root / group / "result.json").read_bytes())
        assert result["exit"] == result["retries"] == 0 and result["starts"] == 1
        selection[group] = result["selection"]
        coverage[group] = [result["counts"][k] for k in ("passed", "ignored")]
        for name, digest in result["inputs"]["binaries"].items():
            row = inspect_pe(by_hash[digest].read_bytes())
            assert row["sha256"] == digest
            files[group + "/" + name] = row
    assert len(files) == 21
    helper = inspect_pe(Path("target/debug/cargo-cm.exe").read_bytes())
    assert commands["examples"]["helper"] == dict(source="nextest", sha256=helper["sha256"])
    files["helper/cargo-cm.exe"] = helper
    fixture, = Path("target/cm-test-mods/debug").glob("*.dll")
    files[fixture.name] = inspect_pe(fixture.read_bytes())
    for path in Path("examples/mods").glob("*/*.cmod"):
        with zipfile.ZipFile(path) as z:
            assert sorted(z.namelist()) == ["LICENSE", "NOTICE", "mod.toml", "payload.dll"]
            dll = inspect_pe(z.read("payload.dll"))
            files[path.name + "/payload.dll"] = dll
            manifest = z.read("mod.toml")
            binary = tomllib.loads(manifest.decode())["binary"]
            digest = dll["sha256"].encode()
            assert binary["sha256"] == dll["sha256"] and manifest.count(digest) == 1
            packages[path.name] = dict(sha256=sha(path.read_bytes()), manifest=sha(manifest),
                                       other=sha(manifest.replace(digest, b"0"*64)),
                                       license=sha(z.read("LICENSE")), notice=sha(z.read("NOTICE")))
    assert len(packages) == 3 and len(files) == 26
    identity = sha(json.dumps(selection, sort_keys=True, separators=(",", ":")).encode())
    assert identity == "3120a8158760dce652cef0d709f6d1e67c110cf9c4759e1c50a4b4598c476293"
    return dict(arm=arm, run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"],
                workflow=os.environ["GITHUB_SHA"], source=source, selection=identity,
                coverage=coverage, files=files, packages=packages)


def compare():
    left, right = (json.loads(Path(f"proof/{arm}.json").read_bytes()) for arm in ("base", "candidate"))
    assert (left["arm"], right["arm"]) == ("base", "candidate")
    for k in ("run", "attempt", "workflow", "source", "selection", "coverage"):
        assert left[k] == right[k]
    assert left["run"] == os.environ["GITHUB_RUN_ID"] and left["workflow"] == os.environ["GITHUB_SHA"]
    assert left["attempt"] == os.environ["GITHUB_RUN_ATTEMPT"]
    changes = {}
    assert left["files"].keys() == right["files"].keys()
    for name, a in left["files"].items():
        b = right["files"][name]
        changed = [s for s in a["sections"].keys() | b["sections"].keys()
                   if a["sections"].get(s) != b["sections"].get(s)]
        row = dict(identical=a["sha256"] == b["sha256"], changed_sections=sorted(changed),
                   same_code=a["sections"][".text"] == b["sections"][".text"], different_bytes=None)
        if a["rest"] == b["rest"] and a["fields"].keys() == b["fields"].keys():
            offsets = set()
            for k, (pos, x) in a["fields"].items():
                other, y = b["fields"][k]
                assert other == pos and len(x) == len(y)
                offsets.update(pos+i for i, (u, v) in enumerate(zip(bytes.fromhex(x), bytes.fromhex(y))) if u != v)
            assert (not offsets) == row["identical"]
            row.update(different_bytes=len(offsets), offsets=sorted(offsets))
        changes[name] = row
    assert left["packages"].keys() == right["packages"].keys()
    packages = {n: sorted(k for k, v in p.items() if v != right["packages"][n][k])
                for n, p in left["packages"].items()}
    print("Windows PE", len(changes), "same .text", sum(r["same_code"] for r in changes.values()),
          "full file identical", sum(r["identical"] for r in changes.values()))
    return dict(changes=changes, packages=packages)


if __name__ == "__main__":
    mode, = sys.argv[1:]
    assert __debug__ and mode in ("base", "candidate", "compare")
    report = compare() if mode == "compare" else snapshot(mode)
    Path(mode + ".json").write_text(json.dumps(report, sort_keys=True), encoding="utf-8")
