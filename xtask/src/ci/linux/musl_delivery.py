"""仅核验 Linux 候选的交付组件。计划来自交接前的构建端，禁止从恢复目录重新生成。"""

import hashlib
import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import musl_audit as elf


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def checked(path):
    require(path.is_file() and path.resolve(strict=True) == path.absolute(), f"missing or linked: {path}")
    return path


def fingerprint(plan, role, sha):
    # 与 fingerprint::digest 的长度前缀和字段顺序相同，按组件隔离。
    key = hashlib.sha256()
    for item in (plan["schema"], "source", plan["source"], "target", plan["target"],
                 "worker", plan["worker"], "role", role, "report", sha):
        data = item.encode()
        key.update(len(data).to_bytes(8, "big"))
        key.update(data)
    return key.hexdigest()


def report(plan, role, root):
    raw = checked(root / "verified.json").read_bytes()
    sha = hashlib.sha256(raw).hexdigest()
    require(sha == plan[role]["report"], f"changed report: {role}")
    require(fingerprint(plan, role, sha) == plan[role]["fingerprint"], f"wrong fingerprint: {role}")
    value = json.loads(raw)
    require(value["source"] == plan["source"] and value["machine"] == elf.arch, f"wrong build: {role}")
    return value


def manifest(plan, pipeline, source, base):
    if not __debug__:
        raise RuntimeError("ELF checks must be enabled")
    platform = {"x86_64": "linux-x64", "aarch64": "linux-arm64"}[elf.arch]
    target = f"{elf.arch}-unknown-linux-musl"
    suffix = {"standard": "", "mbx": "-mbx"}[pipeline]
    require(plan["schema"] == "cm.linux.musl.v1" and plan["purpose"] == "verification-only"
            and plan["source"] == source and plan["platform"] == platform and plan["target"] == target
            and plan["pipeline"] == pipeline and plan["worker"] == f"DS-Dev-Org/CM-build-{platform}{suffix}",
            "wrong delivery plan")
    host, dynamic = base / "musl-host", base / "musl"
    h = report(plan, "host", host)
    d = report(plan, "dynamic", dynamic)
    require(h["target"] == target and h["embedded_bwrap"] == h["bwrap"]["sha256"], "wrong host")
    require(d["flags"] == "-C target-feature=-crt-static", "wrong worker flags")
    loader = f"ld-musl-{elf.arch}.so.1"
    files = []

    def member(path, name, expected, mode="100755"):
        require(elf.digest(checked(path)) == expected, f"changed file: {name}")
        files.append(dict(path=name, mode=mode, sha256=expected))

    for n, dest in (("cm", "bin/cm"), ("bwrap", "codex-resources/bwrap")):
        member(host / n, dest, h[n]["sha256"])
        require(elf.static(host / n) == h[n], f"invalid static ELF: {n}")
    for n in ("cm-mod-host", loader, elf.gcc):
        member(dynamic / "bin" / n, "bin/" + n, d[n]["sha256"])
    for n, info in elf.libraries(dynamic / "bin").items():
        require(all(d[n][k] == v for k, v in info.items()), f"wrong dependency: {n}")

    common = {"LICENSE-APACHE", "LICENSE-MIT", "LICENSE-MPL", "NOTICE", "musl"}
    for role, directory, data, extra in (
        ("host", host, h, {"openssl", "libcap", "codex", "bwrap", "COPYING"}),
        ("dynamic", dynamic, d, {"COPYING.RUNTIME", "COPYING3"}),
    ):
        require(common | extra <= data["licenses"].keys(), f"missing licenses: {role}")
        for n, sha in sorted(data["licenses"].items()):
            require(n and Path(n).name == n and n not in (".", ".."), "invalid license path")
            member(directory / "licenses" / n, f"licenses/{role}/{n}", sha, "100644")
    dependencies = {n: {k: d[n][k] for k in ("origin", "version", "license", "sha256")}
                    for n in (loader, elf.gcc)}
    require(all(all(row.values()) for row in dependencies.values()), "incomplete dependency records")
    return dict(plan=plan, version=h["version"], image=d["image"], dependencies=dependencies, files=files)


if __name__ == "__main__":
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    print(json.dumps(manifest(json.loads(Path(sys.argv[2]).read_bytes()), sys.argv[1], head, Path("target")),
                     indent=2, sort_keys=True))
