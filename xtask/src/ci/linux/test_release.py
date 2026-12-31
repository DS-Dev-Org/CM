"""用实际封存的工作进程对照有无 build ID 的路径。此处的小样本不参与交付。"""
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from release import check_linux_program, elf, separate, tool, upstream
from symbols import identity


def reject(expected, func, *args, **kwargs):
    try:
        func(*args, **kwargs)
    except ValueError as exc:
        assert expected in str(exc), str(exc)
        print("rejected:", exc)
    else:
        raise AssertionError(expected)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    target = f"{elf.arch}-unknown-linux-musl"
    platform = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[elf.arch]
    vendor = upstream(Path("incoming"), root, target)
    print(vendor)
    with tarfile.open("incoming/dynamic.tar.gz") as tar:
        tar.extract("musl/bin/cm-mod-host", root, filter="data")
    worker = root / "musl/bin/cm-mod-host"
    original = identity(worker, target)
    other = root / "test"
    tool("objcopy", "--remove-section=.note.gnu.build-id", worker, other)
    reject("ELF build ID", identity, other, target)
    reject("原始程序摘要不符", separate, other, target, root, origin_sha256=elf.digest(worker))
    for path, key in ((worker, original), (other, "sha256:" + elf.digest(other))):
        result = separate(path, target, root, origin_sha256=elf.digest(path))
        assert result["identity"] == key
        print(result)
    # 同名旧 GNU 程序必须在恢复前拒绝。重新打包仍不可改变 ELF 的依赖。
    binary = root / "cm"
    shutil.copyfile("/bin/true", binary)
    assert "libc.so.6" in elf.read(binary)
    reject("同架构静态程序", check_linux_program, binary, platform)
    with tarfile.open(root / "old.tar.gz", "x:gz") as tar:
        tar.add(binary, arcname="bin/cm")
    with tarfile.open(root / "old.tar.gz") as tar:
        tar.extractall(root / "old", filter="data")
    reject("同架构静态程序", check_linux_program, root / "old/bin/cm", platform)
