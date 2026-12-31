"""从各自构建库的封存记录组装 Linux 验收包与独立符号。只供候选验收。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib

ci = Path(__file__).resolve().parent
sys.path[:0] = [str(ci), str(ci.parent)]
from musl_delivery import checked, elf, manifest, require
from delivery import check_linux_program
from runtime_files import inventory, seal, verify_unpack as verify_members
from symbols import bwrap, check_debuglink, record, separate, tool


def save(path, data):
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def receive(incoming, dest, binding):
    """原件和预期摘要分路传递。先比对封存记录，再读取各自声明的普通文件。"""
    if "origins" in binding:
        require(set(binding["origins"]) == {"host", "dynamic"}
                and not {"run", "attempt", "workflow"}.intersection(binding), "ambiguous origins")
    plan = None
    roles = {}
    for role, folder, job in (("host", "musl-host", "static"), ("dynamic", "musl", "dynamic")):
        receipt = checked(incoming / ("proof-" + role) / "origin.json")
        require(elf.digest(receipt) == binding[role], "changed origin: " + role)
        row = json.loads(receipt.read_bytes())
        expected = binding["origins"][role] if "origins" in binding else binding
        require(row["run"] == expected["run"] and row["attempt"] == expected["attempt"]
                and row["workflow"] == expected["workflow"] and row["role"] == role
                and row["job"] == job, "wrong build: " + role)
        fields = row["plan"].copy()
        roles[role] = fields.pop(role)
        require(plan is None or plan == fields, "mixed build inputs")
        plan = fields
        path = checked(incoming / (role + ".tar.gz"))
        require(path.stat().st_size == row["bytes"] and elf.digest(path) == row["sha256"],
                "changed archive: " + role)
        with tarfile.open(path) as tar:
            names = [folder + "/" + n for n in row["members"]]
            require(tar.getnames() == names and len(names) == len(set(names))
                    and all(m.isfile() and ".." not in Path(m.name).parts for m in tar), "archive members")
            tar.extractall(dest, filter="data")
    result = manifest(plan | roles, binding["lane"], binding["source"], dest)
    require(result["plan"]["worker"] == os.environ["GITHUB_REPOSITORY"], "wrong repository")
    return result


def upstream(incoming, root, target):
    pin = tomllib.loads(Path("upstream.toml").read_text())
    version = pin["tag"].removeprefix("rust-v")
    path = checked(incoming / "codex.tar.gz")
    digests = {
        "x86_64-unknown-linux-musl": "b9ee41b79c26c8317001828fc6dd4ea30b38c8b191ec53ae8d56bf3148672281",
        "aarch64-unknown-linux-musl": "6eae104bf6fe9db0ab2549bd24153433e3cd85072a8f9a608de4071d49992c98",
    }
    require(elf.digest(path) == digests[target], "wrong upstream package")
    with tarfile.open(path) as tar:
        layout = json.load(tar.extractfile("codex-package.json"))
        require(layout["target"] == target and layout["version"] == version
                and layout["entrypoint"] == "bin/codex" and layout["execServer"] == "bin/codex-exec-server",
                "wrong upstream layout")
        names = {"bin/codex-code-mode-host", layout["execServer"], "codex-path/rg"}
        # 0.175.0 的 ARM64 包内 rg 使用 glibc。只选同修订、已锁定的官方静态 musl 程序。
        included = names - {"codex-path/rg"} if elf.arch == "aarch64" else names
        helpers = [m for m in tar if m.name in included or m.name.startswith("codex-resources/voice/")]
        require(all(m.isfile() or m.isdir() for m in helpers), "linked upstream helper")
        tar.extractall(root, members=helpers, filter="data")
    layout["entrypoint"] = "bin/cm"
    save(root / "codex-package.json", layout)
    rg_path = root / "codex-path/rg"
    if elf.arch == "aarch64":
        with tarfile.open(ripgrep_source(incoming)) as tar:
            entry = tar.getmember("ripgrep-16.0.0-aarch64-unknown-linux-musl/rg")
            require(entry.isfile(), "invalid rg member")
            rg_path.parent.mkdir()
            with tar.extractfile(entry) as src, rg_path.open("xb") as dest:
                shutil.copyfileobj(src, dest)
        require(elf.digest(rg_path) == "f2d163ba909715818890c754b4faef6cff0d67025b503577a4700f8177b8dc12",
                "wrong ARM64 ripgrep binary")
        rg_path.chmod(0o755)
    for name in names:
        elf.static(checked(root / name))
    checked(root / "codex-resources/voice/runtime.json")
    rg = tool(rg_path, "--version")
    require(rg.splitlines()[0] == "ripgrep 16.0.0 (rev 669cb4c755)", "invalid rg")
    require(tool(rg_path, "--no-config", "-P", "-o", '(?<=bin/)cm(?=")', root / "codex-package.json").strip() == "cm",
            "rg PCRE2 search")
    return dict(upstream=pin, package=record(path), rg=rg.splitlines()[0], version=version,
                rg_program=record(rg_path), rg_features=rg.splitlines()[1:], pcre2_search=True)


def ripgrep_source(incoming):
    path = checked(incoming / "ripgrep.tar.gz")
    digests = {
        "x86_64": "54268ab4643c00a290a29b0086066d64b3f56236dd805ec64629a86f9bd29fd0",
        "aarch64": "374f1886be881e8e8683d7107278f7af1b6017fda75eb97de71f5783f42b0110",
    }
    require(elf.digest(path) == digests[elf.arch], "wrong ripgrep release")
    return path


def ripgrep_licenses(incoming, root, version):
    require(version.startswith("ripgrep 16.0.0 "), "wrong ripgrep version")
    path = ripgrep_source(incoming)
    dest = root / "licenses/ripgrep"
    dest.mkdir(parents=True)
    with tarfile.open(path) as tar:
        for name in ("LICENSE-MIT", "UNLICENSE"):
            data = tar.extractfile(f"ripgrep-16.0.0-{elf.arch}-unknown-linux-musl/{name}").read()
            require(len(data) > 500, "missing ripgrep license")
            (dest / name).write_bytes(data)
    return record(path)


def verify_unpack(path, dest, report):
    verify_members(path, dest, report)
    require(elf.static(dest / "bin/cm") == report["elf"]["cm"]
            and elf.static(dest / "codex-resources/bwrap") == report["elf"]["bwrap"]
            and elf.libraries(dest / "bin") == report["elf"]["workers"], "unpacked ELF mismatch")


def assemble(incoming, base, out, binding):
    start = time.monotonic_ns()
    evidence = receive(incoming, base, binding)
    plan = evidence["plan"]
    target = plan["target"]
    root = base / "install"
    root.mkdir()
    vendor = upstream(incoming, root, target)
    vendor["ripgrep_distribution"] = ripgrep_licenses(incoming, root, vendor["rg"])
    for item in evidence["files"]:
        name = item["path"]
        if name.startswith("licenses/"):
            _, role, leaf = name.split("/")
            src = base / {"host": "musl-host", "dynamic": "musl"}[role] / "licenses" / leaf
        elif name in ("bin/cm", "codex-resources/bwrap"):
            src = base / "musl-host" / Path(name).name
        else:
            src = base / "musl" / name
        dest = root / name
        dest.parent.mkdir(exist_ok=True, parents=True)
        shutil.copyfile(checked(src), dest)
        dest.chmod(int(item["mode"][-3:], 8))
        require(elf.digest(dest) == item["sha256"], "staging mismatch: " + name)

    pairs = {}
    names = ("cm", "cm-mod-host")
    for name in names:
        binary = root / "bin" / name
        sha = next(i["sha256"] for i in evidence["files"] if i["path"] == "bin/" + name)
        pairs[name] = separate(binary, target, out, origin_sha256=sha)
        require(pairs[name]["program"]["size"] < pairs[name]["before"]["size"], "not stripped")
    with tempfile.TemporaryDirectory(dir=base) as tmp:
        # 真正拿另一个程序的符号核对，不能凭文件名接受。
        with tarfile.open(out / pairs["cm-mod-host"]["symbols"]["name"]) as tar:
            tar.extractall(tmp, filter="data")
        wrong = Path(tmp) / "cm.debug"
        (Path(tmp) / "cm-mod-host.debug").rename(wrong)
        try:
            check_debuglink(root / "bin/cm", wrong)
        except ValueError as exc:
            require(str(exc) == "GNU debuglink 不匹配", str(exc))
        else:
            raise ValueError("accepted swapped symbols")
    helper = root / "codex-resources/bwrap"
    require(bwrap(base / "musl-host/cm", elf.digest(helper)) == record(helper), "sandbox origin")
    bwrap(root / "bin/cm", elf.digest(helper), helper)
    check_linux_program(root / "bin/cm", plan["platform"])

    libraries = elf.libraries(root / "bin")
    metadata = dict(cm=elf.static(root / "bin/cm"), bwrap=elf.static(helper), workers=libraries)
    capabilities = checked(incoming / "cases/capabilities.json")
    require(elf.digest(capabilities) == binding["capabilities"], "wrong capabilities")
    fields = json.loads(capabilities.read_bytes())
    require(fields and fields == sorted(set(fields)), "invalid capability list")
    save(root / "cm-host.json", dict(host_build_id=plan["source"], host_api_version="0.1.0",
         host_release_id="cm-" + plan["source"], codex_version=vendor["version"], capabilities=fields, abis=[]))
    save(root / "dependency-inventory.json", dict(plan=plan, tools=vendor, dependencies=evidence["dependencies"],
         image=evidence["image"], elf=metadata))
    files = inventory(root)
    save(root / "cm-runtime-files.json", files)
    path = out / ("cm-" + plan["platform"] + ".tar.gz")
    seal(root, path, files)
    report = dict(binding=binding, plan=plan, version=evidence["version"], runtime=record(path),
                  inventory=files, pairs=pairs, rejected_swapped_symbols=True, elf=metadata, tools=vendor)
    restored = base / "restored"
    verify_unpack(path, restored, report)
    home = base / "home"
    home.mkdir(mode=0o700)
    line = subprocess.check_output([restored / "bin/cm", "--version"], cwd=home, text=True, timeout=120,
                                   env=dict(PATH="/usr/bin:/bin", HOME=str(home), CODEX_HOME=str(home)))
    require(line.strip() == report["version"], "unpacked version")
    report["elapsed_us"] = (time.monotonic_ns() - start) // 1000
    return report


if __name__ == "__main__":
    out = Path("target/release-check")
    out.mkdir(parents=True)
    with tempfile.TemporaryDirectory() as temp:
        report = assemble(Path("incoming"), Path(temp), out, json.loads(os.environ["CM_ORIGIN"]))
    save(out / "release.json", report)
    print(json.dumps(report["pairs"]), report["runtime"], report["version"])
