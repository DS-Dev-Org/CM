"""构建库的候选运行包、普通文件清单与解包复核。符号和测试输入独立传递。"""
import json
import os
import tarfile
from delivery import archive
from symbols import record, require


def checked(path):
    require(path.is_file() and path.resolve(strict=True) == path.absolute(), f"missing or linked: {path}")
    return path


def inventory(root):
    rows = []
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink(), "runtime symlink")
        if path.is_dir() or path == root / "cm-runtime-files.json":
            continue
        name = path.relative_to(root).as_posix()
        require(not name.endswith((".debug", ".pdb", ".cmod", ".tar.gz")), "unexpected runtime member")
        executable = path.suffix == ".exe" if os.name == "nt" else bool(path.stat().st_mode & 0o111)
        rows.append(dict(path=name, sha256=record(checked(path))["sha256"],
                         mode="100755" if executable else "100644"))
    return dict(schema_version=1, files=rows, system_files=[])


def seal(root, path, index):
    with archive(path, True) as tar:
        for row in [*index["files"], dict(path="cm-runtime-files.json", mode="100644")]:
            source = checked(root / row["path"])
            member = tarfile.TarInfo(row["path"])
            member.size = source.stat().st_size
            member.mode = int(row["mode"][-3:], 8)
            with source.open("rb") as data:
                tar.addfile(member, data)


def verify_unpack(path, dest, report):
    require(record(path) == report["runtime"], "runtime archive mismatch")
    index = report.get("inventory")
    require(isinstance(index, dict) and index.get("schema_version") == 1
            and isinstance(index.get("files"), list) and index["files"], "invalid inventory")
    require(all(isinstance(row, dict) and isinstance(row.get("path"), str)
                for row in index["files"]), "invalid inventory file")
    with tarfile.open(path) as tar:
        names = [row["path"] for row in index["files"]] + ["cm-runtime-files.json"]
        require(len(set(names)) == len(names) and tar.getnames() == names and all(m.isfile() for m in tar),
                "runtime archive layout")
        tar.extractall(dest, filter="data")
    require(inventory(dest) == json.loads((dest / "cm-runtime-files.json").read_bytes())
            == report["inventory"], "unpacked runtime mismatch")
    for name, proof in report["pairs"].items():
        require(record(dest / "bin" / name) == proof["program"], "symbol program mismatch")
