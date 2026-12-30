"""只读分析原始 ELF64。去调试处理只作用于单独副本，摘要不授予复用资格。"""

import hashlib
import json
import mmap
import os
from pathlib import Path
from struct import unpack_from
import subprocess
import sys
import tempfile


def inspect(path, out):
    with path.open("rb") as src, mmap.mmap(src.fileno(), 0, access=mmap.ACCESS_READ) as image:
        assert image[:6] == b"\x7fELF\x02\x01" and unpack_from("<H", image, 18)[0] == 183
        ph, sh = unpack_from("<QQ", image, 32)
        ps, pn, ss, sn, names = unpack_from("<5H", image, 54)
        assert ps == 56 and ss == 64 and 0 < names < sn and pn > 0

        def region(offset, length):
            assert 0 <= offset <= offset + length <= len(image)
            return dict(offset=offset, size=length,
                        sha256=hashlib.sha256(memoryview(image)[offset:offset + length]).hexdigest())

        entries = [unpack_from("<IIQQQQ", image, sh + i * ss) for i in range(sn)]
        start, size = entries[names][4:]
        strings = image[start:start + size]
        sections = []
        for index, (key, kind, flags, address, offset, length) in enumerate(entries):
            name = strings[key:strings.index(b"\0", key)].decode("ascii")
            # SHT_NOBITS 不占文件字节。
            body = region(offset, length) if kind != 8 else dict(offset=offset, size=length, sha256=None)
            sections.append(dict(index=index, name=name, allocated=bool(flags & 2), address=address, **body))
        loads = []
        for i in range(pn):
            kind, flags, offset, address, _, length, memsz = unpack_from("<IIQQQQQ", image, ph + i * ps)
            if kind == 1:
                loads.append(dict(index=i, flags=flags, address=address, memsz=memsz, **region(offset, length)))
        assert loads and any(s["name"] == ".text" for s in sections)
        block = 65536
        with (out / "blocks.sha256").open("x") as fp:
            for offset in range(0, len(image), block):
                fp.write(hashlib.sha256(image[offset:offset + block]).hexdigest() + "\n")
        return dict(source=os.environ["CM_SOURCE"], original=region(0, len(image)),
                    block_bytes=block, sections=sections, load_segments=loads)


out = Path(sys.argv[1]).resolve(strict=True)
cm = out / "cm"
summary = inspect(cm, out)
assert (out / "binaries.sha256").read_text().split()[0] == summary["original"]["sha256"]
with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as scratch:
    stripped = Path(scratch) / "cm"
    subprocess.run(["objcopy", "--strip-debug", cm, stripped], check=True)
    with stripped.open("rb") as src:
        summary["strip_debug"] = dict(size=stripped.stat().st_size, sha256=hashlib.file_digest(src, "sha256").hexdigest())
assert summary["strip_debug"]["size"] < summary["original"]["size"]
(out / "sections.json").write_text(json.dumps(summary, indent=2) + "\n")
