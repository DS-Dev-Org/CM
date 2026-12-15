"""按固定的独立上传范围存放程序。同一归档只下载一次。"""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
import zipfile


def group(key):
    if not re.fullmatch("[a-zA-Z0-9_-]+", key):
        raise ValueError("程序名非法")
    if key == "host" or key.startswith("mod-"):
        return key
    if key in ("test-cargo-cm-test-author", "aux-cargo-cm"):
        return "rust-author"
    if not key.startswith("test-"):
        raise ValueError("未登记的程序")
    if key.startswith("test-cm-runtime-test-"):
        target = key[len("test-cm-runtime-test-") :]
        if target.startswith("ext_"):
            return "rust-ext"
        if target in ("state", "store", "upgrade", "settings"):
            return "rust-state"
        return "rust-runtime"
    if key.startswith(("test-codex-modloader", "test-cm-test-support-")):
        return "rust-sdk"
    if key.startswith(("test-cargo-cm-", "test-xtask-")):
        return "rust-tools"
    return "rust-core"


def partition(index):
    groups = {}
    for key, row in index["programs"].items():
        if row["restored"] is not None or row["fingerprint"]["unknown"]:
            raise ValueError("恢复或未核实的单元不得发布")
        groups.setdefault(group(key), {})[key] = row
    pair = groups.get("rust-author", {})
    if pair and set(pair) != {"test-cargo-cm-test-author", "aux-cargo-cm"}:
        raise ValueError("作者测试与辅助程序缺少同源文件")
    if (
        pair
        and pair["test-cargo-cm-test-author"]["nextest"]["unit"]["helper"]["sha256"]
        != pair["aux-cargo-cm"]["sha256"]
    ):
        raise ValueError("作者辅助程序摘要不同")
    return groups


def validate_file(path, row):
    if not stat.S_ISREG(path.lstat().st_mode) or path.stat().st_size != row["size"] or not row["size"]:
        raise ValueError("暂存文件类型或长度")
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != row["sha256"]:
            raise ValueError("暂存文件摘要")


def split(source, destination, index):
    """把本次编译的快照拆分到独立目录，文件不重复存储。"""
    groups = partition(index)
    for key, row in index["programs"].items():
        validate_file(source / (key + ".bin"), row)
    for name, records in groups.items():
        folder = destination / name
        folder.mkdir(parents=True, exist_ok=False)
        for key in records:
            filename = key + ".bin"
            (source / filename).rename(folder / filename)
        packet = dict(index, version=2, programs=records)
        (folder / "programs.json").write_text(json.dumps(packet, separators=(",", ":")), encoding="utf-8")
    return sorted(groups)


def measurement(source, index):
    def sizes(groups):
        result = {}
        for name, members in groups.items():
            with tempfile.TemporaryFile() as buf:
                with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as z:
                    z.writestr(
                        "programs.json",
                        json.dumps(dict(index, version=2, programs=members), separators=(",", ":")),
                    )
                    for key in members:
                        z.write(source / (key + ".bin"), key + ".bin")
                result[name] = buf.tell()
        return result

    records = index["programs"]
    author = ("test-cargo-cm-test-author", "aux-cargo-cm")
    by_target = sizes({key: {key: value} for key, value in records.items()})
    grouped = sizes(partition(index))
    print(
        "CM archive measurement",
        json.dumps(
            dict(
                target=[len(by_target), sum(by_target.values())],
                grouped=[len(grouped), sum(grouped.values())],
                author=[sum(by_target[k] for k in author), grouped["rust-author"]],
                layout=[by_target["test-codex-modloader-abi-test-c_layout"], grouped["rust-sdk"]],
                groups=grouped,
            )
        ),
    )


if __name__ == "__main__":
    source = Path(sys.argv[1])
    index = json.loads((source / "programs.json").read_bytes())
    if sys.argv[2:] == ["--measure"]:
        measurement(source, index)
    else:
        rid, attempt = int(os.environ["GITHUB_RUN_ID"]), int(os.environ["GITHUB_RUN_ATTEMPT"])
        if (index["run_id"], index["attempt"]) != (rid, attempt) or index["plan"] != json.loads(
            os.environ["CM_PLAN"]
        ):
            raise ValueError("上传与生产计划不符")
        groups = split(source, source.parent / f"groups-{rid}-{attempt}", index)
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
            print("groups=" + json.dumps(groups, separators=(",", ":")), file=out)
