"""从固定检出获得未经过滤的完整清单。只读取 cargo 和 nextest 的发现结果。"""
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path.cwd()
sys.path.insert(0, str(ROOT / "xtask/src/ci"))
import nextest
from storage_inventory import check


def read(*cmd, cwd=ROOT):
    return subprocess.run(cmd, cwd=cwd, check=True, stdout=subprocess.PIPE).stdout.decode("utf-8")


def inventory(tool, triple, workspace, features):
    directory = ROOT / workspace
    flags = ["--features", features] if features else []
    cargo = json.loads(read("cargo", "metadata", "--format-version=1", "--locked",
                            "--filter-platform", triple, *flags, cwd=directory))
    members = {p["id"]: p for p in cargo["packages"] if p["id"] in cargo["workspace_members"]}
    nodes = {n["id"]: n for n in cargo["resolve"]["nodes"]}
    targets = {}
    for pid, package in members.items():
        for t in package["targets"]:
            kind = t["kind"][0]
            name = package["name"]
            suffix = {"test": "::", "bin": "::bin/"}.get(kind, "::" + kind + "/")
            key = name if kind in ("lib", "proc-macro", "cdylib") else name + suffix + t["name"]
            check(key not in targets, "Cargo 目标重复")
            targets[key] = dict(package=name, kind=kind, target=t["name"], test=t["test"],
                                doc=t["doc"], doctest=t["doctest"], types=t["crate_types"],
                                features=nodes[pid]["features"], required=t.get("required-features", []),
                                source=Path(t["src_path"]).relative_to(ROOT).as_posix(),
                                dependents=sorted(members[q]["name"] for q in members
                                                  if pid in nodes[q]["dependencies"]))
    data = json.loads(read(tool, "nextest", "list", "--profile", "ci", "--message-format", "json",
                           "--workspace", "--locked", *flags, cwd=directory))
    meta = data["rust-build-meta"]
    check(meta["platforms"]["host"]["platform"]["triple"] == triple, "发现平台不符")
    selection = nextest.inventory(data)
    for key, suite in data["rust-suites"].items():
        name = members[suite["package-id"]]["name"]
        matches = [t for t in targets.values() if t["package"] == name
                   and t["target"] == suite["binary-name"]
                   and (suite["kind"] == t["kind"] or
                        (t["kind"] in ("cdylib", "proc-macro") and suite["kind"] == "lib"))]
        check(len(matches) == 1 and "cases" not in matches[0], f"无法配对 {key} {suite['kind']}")
        t = matches[0]
        t["suite"] = key
        t.update(cases={name: state for (k, name), state in sorted(selection.items()) if k == key},
                 build_platform=suite["build-platform"], binary=nextest.checksum(suite["binary-path"]))
    check({k for k, t in targets.items() if "cases" in t} == {k for k, t in targets.items()
          if t["test"] and set(t["required"]) <= set(t["features"])}, "清单缺少适用目标")
    helpers = {members[pid]["name"]: rows for pid, rows in meta["non-test-binaries"].items() if rows}
    author = nextest.listed_author(data)
    check("cargo-cm::author" not in targets or author, "缺少配套作者工具")
    return dict(targets=targets, auxiliary=helpers, author_sha256=author, features=features,
                workspace=workspace, list_exit=0, metadata_exit=0)


def main(platform):
    source = read("git", "rev-parse", "HEAD").strip()
    check(source == os.environ["SUBJECT"] and not read("git", "status", "--porcelain", "-uno"),
          "基线检出发生变化")
    triple = {"windows-x64": "x86_64-pc-windows-msvc", "linux-x64": "x86_64-unknown-linux-gnu"}[platform]
    rustc = read("rustc", "-vV")
    check("host: " + triple in rustc and os.environ["RUNNER_ARCH"] == "X64", "运行器不符")
    tool = ROOT / "target/ci-tools/nextest" / ("cargo-nextest.exe" if os.name == "nt" else "cargo-nextest")
    info = dict(schema=1, source=source, tree=read("git", "rev-parse", "HEAD^{tree}").strip(),
                collector=os.environ["GITHUB_SHA"], repository=os.environ["GITHUB_REPOSITORY"],
                run=int(os.environ["GITHUB_RUN_ID"]), attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]),
                platform=platform, triple=triple, rustc=rustc, cfg=sorted(read("rustc", "--print", "cfg").splitlines()),
                nextest=nextest.checksum(tool), config=nextest.checksum(".config/nextest.toml"),
                version=read(tool, "nextest", "--version").strip(), scopes={})
    scopes = [("default", ".", ""), ("testing", ".", "codex-modloader/testing"),
              ("examples", "examples/mods", "")]
    if platform == "windows-x64":
        scopes.append(("fault", ".", "cm-runtime/fault-injection"))
    for name, directory, features in scopes:
        result = inventory(tool, triple, directory, features)
        info["scopes"][name] = result
        print(name, len(result["targets"]), "targets", sum(len(t.get("cases", {}))
              for t in result["targets"].values()), "cases", flush=True)
    check(not read("git", "status", "--porcelain", "-uno"), "发现修改了受跟踪输入")
    Path("target/precompile-inventory.json").write_text(json.dumps(info, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main(sys.argv[1])
