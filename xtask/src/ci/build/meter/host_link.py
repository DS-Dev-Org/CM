"""Linux x64 手动重编。只跟踪同次 Cargo 的链接进程，不回放参数。"""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
import time


TARGET = "x86_64-unknown-linux-gnu"
PROC = Path("/proc")


def identity(path):
    s = path.stat()
    return s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns


def digest(path):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as f:
        if not stat.S_ISREG(os.fstat(f.fileno()).st_mode):
            raise ValueError
        return hashlib.file_digest(f, "sha256").hexdigest()


def inventory(expected):
    """采样结束后仅探测与所见映像身份相符的固定工具，不继承凭据。"""
    tools = {}

    def probe(directory, name, flags, pattern):
        path = directory / name
        try:
            real = path.resolve(strict=True)
            if real.parent != directory or not real.is_file():
                return
            key = identity(real)
            if key not in expected:
                return
            out = subprocess.run([path, *flags], cwd="/", env={"LC_ALL": "C", "PATH": "/usr/bin:/bin"},
                                 stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                 check=True, timeout=3).stdout
            version = re.match(pattern, out)
            if not version or (name == "rustc" and b"host: " + TARGET.encode() not in out.splitlines()):
                return
            sha = digest(real)
            if key == identity(path):
                tools[key] = dict(name=name, version=version[1].decode("ascii"), sha256=sha)
        except (OSError, ValueError, subprocess.SubprocessError):
            pass

    root = Path.home() / ".rustup" / "toolchains" / ("1.99.1-" + TARGET)
    probe(root / "bin", "rustc", ["-vV"], rb"rustc (1\.99\.1) ")
    probe(root / "lib/rustlib" / TARGET / "bin", "rust-lld", ["-flavor", "gnu", "--version"], rb"LLD ([\d.]+)")
    for directory in [Path("/usr/bin"), *Path("/opt/rh").glob("gcc-toolset-*/root/usr/bin")]:
        if not re.fullmatch(r"/(usr|opt/rh/gcc-toolset-\d+/root/usr)/bin", str(directory)):
            continue
        probe(directory, "gcc", ["-dumpfullversion"], rb"([\d.]+)")
        probe(directory, "clang", ["--version"], rb"clang version ([\d.]+)")
        for name in ["ld", "ld.bfd"]:
            probe(directory, name, ["--version"], rb"GNU ld\b.*?\b(\d+\.[\d.]+)")
        probe(directory, "ld.lld", ["--version"], rb"LLD ([\d.]+)")
    return tools


def stamp(pid):
    fields = (PROC / str(pid) / "stat").read_bytes().rsplit(b") ", 1)[1].split()
    return int(fields[1]), int(fields[19])


def argv(pid):
    with (PROC / str(pid) / "cmdline").open("rb") as f:
        data = f.read(4 << 20)
    if not data.endswith(b"\0") or len(data) == 4 << 20:
        raise ValueError
    return data[:-1].decode().split("\0")[1:]


def option(args, key):
    values = [a[len(key)+1:] for a in args if a.startswith(key + "=")]
    values.extend(args[i+1] for i, arg in enumerate(args) if arg == key)
    if len(values) > 1:
        raise ValueError
    return values[0] if values else None


def packs_relocations(args):
    for i, arg in enumerate(args):
        if arg == "--":
            break
        if arg == "-zpack-relative-relocs" or (arg == "-z" and args[i+1:i+2] == ["pack-relative-relocs"]):
            return True
    return False


def command(rust, driver, backend, release):
    if any(arg.startswith("@") or ",@" in arg for args in (rust, driver, backend) for arg in args):
        raise ValueError
    target = option(rust, "--target")
    if (target not in (None, TARGET) or option(rust, "--crate-type") != "bin"
            or "link" not in (option(rust, "--emit") or "").split(",")
            or option(rust, "--out-dir") != str(release / "deps")):
        raise ValueError
    codegen = [rust[i+1] if arg == "-C" else arg[2:]
               for i, arg in enumerate(rust) if arg.startswith("-C")]
    suffix = option(codegen, "extra-filename")
    if not re.fullmatch("-[0-9a-f]{16}", suffix or ""):
        raise ValueError
    output = release / "deps" / ("cm" + suffix)
    if any(option(args, "-o") != str(output) for args in (driver, backend)):
        raise ValueError
    return output, dict(target_explicit=target is not None, opt_level_3=option(codegen, "opt-level") == "3",
                        codegen_units_4=option(codegen, "codegen-units") == "4",
                        strip_symbols=option(codegen, "strip") == "symbols", lto_off=option(codegen, "lto") == "off",
                        fuse_ld_lld=option(driver, "-fuse-ld") == "lld", icf_safe=option(backend, "--icf") == "safe",
                        pack_relative_relocs=packs_relocations(backend))


def inspect(root, birth, leaf, rows, release):
    # 先核对祖先关系与启动时间，再读参数。读取后验证 PID 未复用，映像未替换。
    chain = {}
    pid = leaf
    while pid != root:
        if pid in chain or pid not in rows:
            return None
        parent, started = stamp(pid)
        if rows[pid][0] != parent or started < birth[1]:
            return None
        chain[pid] = (parent, started)
        pid = parent
    driver = rows[leaf][0]
    if rows[driver][1] == "collect2":
        driver = rows[driver][0]
    compiler = rows[driver][0]
    if rows[compiler][1] != "rustc" or compiler not in chain or stamp(root) != birth:
        return None
    pids = (compiler, driver, leaf)
    files = [PROC / str(p) / "exe" for p in pids]
    keys = list(map(identity, files))
    try:
        rust = argv(compiler)
        if option(rust, "--crate-name") != "cm":
            return None
    except ValueError:
        # 还不能证明是 cm，其他依赖的短时进程缺测不能否决本轮 Host。
        return None
    output, evidence = command(rust, argv(driver), argv(leaf), release)
    chain[root] = birth
    if any(stamp(p) != old for p, old in chain.items()) or list(map(identity, files)) != keys:
        return None
    return (leaf, chain[leaf][1]), output, keys, evidence


def finish(output, release, evidence, seen):
    host = release / "cm"
    key = identity(output)
    if seen and seen != {key[:2]}:
        raise ValueError
    if output.resolve() != output or host.resolve() != host or identity(host) != key:
        raise ValueError
    sha = digest(output)
    if identity(output) != key or identity(host) != key:
        raise ValueError
    return dict(evidence, output_sha256=sha, output_seen=bool(seen))


def watch(root, period):
    metrics = runpy.run_path(str(Path(__file__).resolve().parents[2] / "resources.py"))
    done = metrics["stop_signal"]()
    birth = stamp(root)
    if birth[0] != os.getppid():
        return dict(reason="missing")
    release = Path.cwd() / "target/upstream/codex/codex-rs/target/release"
    fresh = not (release / "cm").exists() and not any((release / "deps").glob("cm-*"))
    found = {}
    seen = set()
    reason = "missing" if fresh else "output"

    def samples():
        nonlocal reason
        while True:
            rows = list(metrics["process_table"]())
            selected = metrics["tree"](rows, root, os.getpid())
            links = {p for p, _, name, _, _ in rows
                     if p in selected and selected[p][0] == "linker" and name != "collect2"}
            now = time.monotonic()
            yield now, links
            parents = {p: (parent, name) for p, parent, name, _, _ in rows if p in selected}
            for leaf in (links if fresh else ()):
                try:
                    hit = inspect(root, birth, leaf, parents, release)
                    if hit:
                        key, output, keys, evidence = hit
                        if key in found and found[key] != (output, keys, evidence):
                            reason = "ambiguous"
                        found[key] = (output, keys, evidence)
                        # 链接器可能在退出前才发布输出。写入期间只比较设备号和 inode。
                        try:
                            seen.add(identity(output)[:2])
                        except FileNotFoundError:
                            pass
                        except OSError:
                            reason = "output"
                except (OSError, IndexError, KeyError):
                    continue
                except ValueError:
                    reason = "arguments"
            if done.wait(max(0, period / 1000 - (time.monotonic() - now))):
                return

    result = metrics["link_intervals"](samples(), period)
    if len(found) != 1 or reason != "missing":
        return dict(result, reason="ambiguous" if len(found) > 1 else reason)
    output, keys, evidence = next(iter(found.values()))
    tools = inventory(keys)
    for role, key in zip(("rustc", "driver", "backend"), keys):
        if key not in tools:
            return dict(result, reason="tool")
        evidence[role] = tools[key]
    try:
        return dict(result, cm=finish(output, release, evidence, seen))
    except (OSError, ValueError):
        return dict(result, reason="output")


if __name__ == "__main__":
    print(json.dumps(watch(int(sys.argv[1]), int(sys.argv[3])), allow_nan=False))
