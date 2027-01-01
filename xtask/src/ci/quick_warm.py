"""仅供独立 Windows 分支。以同提交的成功作业为来源，复用工作区程序，所有用例重跑。"""
import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
import re
import shutil
import subprocess
import sys
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from nextest import checksum, digest
from proof import exact
from review import require

ROOT = Path("target/debug")
STATE = Path("target/quick-warm.json")
BUNDLE = Path("target/quick-warm.zip")
SEED = "validation/m1-13-quick-warm-seed"
REPO = "DS-Dev-Org/CM"
SHA = os.environ["GITHUB_SHA"]


def identity():
    def output(*args):
        return subprocess.check_output(args, text=True).strip()
    require(output("git", "rev-parse", "HEAD") == SHA and not output("git", "diff", "--name-only", "HEAD"),
            "检出与提交不一致")
    env = {k: os.environ.get(k) for k in ("ImageOS", "ImageVersion", "RUNNER_ARCH", "RUNNER_OS",
           "CARGO_ALIAS_XTASK", "CARGO_BUILD_JOBS", "_LINK_", "RUSTFLAGS", "RUSTUP_TOOLCHAIN")}
    require(env["RUNNER_ARCH"] == "X64" and env["RUNNER_OS"] == "Windows", "平台")
    return digest([SHA, os.getcwd(), env, output("rustc", "-Vv"), output("cargo", "-V")])


def files():
    for folder, dirs, names in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d != "incremental"]
        for name in names:
            if name != ".cargo-lock" and not name.endswith(".pdb"):
                yield Path(folder, name).relative_to(ROOT).as_posix()


def safe(name):
    return bool(re.fullmatch(r"[A-Za-z0-9._/-]+", name)) and all(
        part and not part.endswith(".") and not (os.path.isreserved(part) if hasattr(os.path, "isreserved") else PureWindowsPath(part).is_reserved())
        for part in name.split("/")) and not name.startswith("/")


def snapshot():
    return {n: (ROOT/n).stat().st_size for n in files()}


def programs():
    result = {}
    for group in ("abi", "sdk", "runtime", "examples"):
        row = json.loads(Path("target/rust-tests/windows-x64", group, "result.json").read_bytes())
        require(row["starts"] == 1 and row["exit"] == row["retries"] == 0, group)
        result.update({group + "/" + k: v for k, v in row["inputs"]["binaries"].items()})
    require(len(result) == 21, "测试程序数")
    return result


def pack():
    before = json.loads(STATE.read_bytes())
    require(before["source"] == identity(), "生产环境改变")
    # 仅传递快检在 debug 下新增的输出。已恢复的第三方依赖、增量目录和测试结果均不传递。
    names = sorted(set(files()) - before["existing"].keys(), key=lambda n: (ROOT/n).stat().st_mtime_ns)
    rows = {}
    with zipfile.ZipFile(BUNDLE, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as z:
        for n in names:
            path = ROOT/n
            require(safe(n) and path.resolve() == path.absolute() and path.is_file(), "生产路径不符")
            data = path.read_bytes()
            rows[n] = hashlib.sha256(data).hexdigest()
            z.writestr(n, data)
        expected = programs()
        require(set(expected.values()) <= {h for n,h in rows.items() if n.endswith(".exe")}
                and {"xtask.exe","cargo-cm.exe"} <= rows.keys(), "程序未完整封存")
        meta = dict(source=before["source"], start=digest(before["existing"]), run=os.environ["GITHUB_RUN_ID"],
                    attempt=os.environ["GITHUB_RUN_ATTEMPT"], files=rows, binaries=expected)
        z.writestr("identity.json", json.dumps(meta))
    print("CM WARM SEED", len(rows), BUNDLE.stat().st_size, checksum(BUNDLE), digest(expected))


def fetch(token):
    found = re.fullmatch(r"validation/m1-13-quick-warm-(?:one|five)-([0-9]+)-([a-f0-9]{64})", os.environ["GITHUB_REF_NAME"])
    require(found is not None, "缺少固定工件编号和摘要")
    aid, sha = found.groups()
    def api(path, stream=None):
        cmd = ["gh", "api", f"repos/{REPO}/actions/{path}"]
        run = subprocess.run(cmd, env=dict(os.environ, GH_TOKEN=token), check=True,
                             stdout=stream or subprocess.PIPE, stderr=subprocess.DEVNULL)
        if stream is None:
            return json.loads(run.stdout, object_pairs_hook=exact)
    item = api("artifacts/" + aid)
    producer = item["workflow_run"]
    require(item["name"] == "windows-quick-seed" and not item["expired"] and item["id"] == int(aid)
            and item["digest"] == "sha256:" + sha and 0 < item["size_in_bytes"] < 1024**3
            and producer["head_branch"] == SEED and producer["head_sha"] == SHA, "工件来源不符")
    r = api("runs/" + str(producer["id"]))
    require(r["repository"]["full_name"] == r["head_repository"]["full_name"] == REPO
            and r["id"] == producer["id"] and r["path"] == ".github/workflows/m1-13-quick-warm.yml"
            and r["event"] == "push" and r["head_sha"] == SHA and r["head_branch"] == SEED
            and r["run_attempt"] == 1 and r["conclusion"] == "success", "生产运行不符")
    outer = Path("target/seed-download.zip")
    with outer.open("xb") as f:
        api(f"artifacts/{aid}/zip", f)
    require(outer.stat().st_size == item["size_in_bytes"] and checksum(outer) == sha, "传输摘要不符")
    with zipfile.ZipFile(outer) as z:
        require(z.namelist() == [BUNDLE.name] and z.getinfo(BUNDLE.name).file_size < 1024**3, "外层清单")
        with z.open(BUNDLE.name) as f, BUNDLE.open("xb") as b:
            shutil.copyfileobj(f, b, 1 << 20)
    print("CM WARM RESTORE", r["id"], aid, sha, item["size_in_bytes"], checksum(BUNDLE))
    return str(r["id"])


def restore(run):
    with zipfile.ZipFile(BUNDLE) as z:
        names = z.namelist()
        require(names[-1] == "identity.json" and len(set(n.lower() for n in names)) == len(names)
                and sum(e.file_size for e in z.infolist()) <= 3 * 1024**3
                and z.getinfo(names[-1]).file_size < 4 << 20, "清单重复或过大")
        meta = json.loads(z.read(names[-1]), object_pairs_hook=exact)
        require(meta["run"] == run and meta["attempt"] == "1" and meta["source"] == identity()
                and meta["start"] == digest(snapshot()) and names[:-1] == list(meta["files"])
                and all(safe(n) for n in names), "源码、依赖起点或路径不符")
        tracked = {}
        # 按原始生成顺序还原新增文件，不改源码时间，不覆盖缓存。是否重新编译仍由 Cargo 决定。
        for n, expected in meta["files"].items():
            path = ROOT/n
            require(path.resolve() == path.absolute(), "拒绝重定向")
            path.parent.mkdir(parents=True, exist_ok=True)
            with z.open(n) as src, path.open("xb") as dest:
                shutil.copyfileobj(src, dest, 1 << 20)
            require(checksum(path) == expected, "还原文件摘要不符")
            if n.endswith(".exe") and expected in meta["binaries"].values():
                tracked[n] = [expected, path.stat().st_mtime_ns]
    require(len(meta["binaries"]) == 21 and {h for h,_ in tracked.values()} == set(meta["binaries"].values())
            and {"xtask.exe","cargo-cm.exe"} <= meta["files"].keys(), "缺少测试程序或打包工具")
    STATE.write_text(json.dumps(dict(tracked=tracked, binaries=meta["binaries"])), encoding="utf-8")


if __name__ == "__main__":
    mode, = sys.argv[1:]
    require(__debug__ and os.environ["GITHUB_REPOSITORY"] == REPO, "仓库")
    assert safe("deps/ok.exe") and not any(safe(p) for p in ("../a", "/a", "b//a", "c:d", "NUL.exe", "a\\b"))
    if mode == "prepare":
        require(ROOT.is_dir(), "缺少热缓存")
        STATE.write_text(json.dumps(dict(source=identity(), existing=snapshot())), encoding="utf-8")
    elif mode == "pack":
        pack()
    elif mode == "restore":
        restore(fetch(os.environ.pop("GH_TOKEN")))
    elif mode == "verify":
        state = json.loads(STATE.read_bytes())
        require(programs() == state["binaries"], "测试程序发生变化")
        kept = sum((ROOT/n).stat().st_mtime_ns == stamp and checksum(ROOT/n) == h
                   for n, (h, stamp) in state["tracked"].items())
        print("CM WARM KEPT", kept, len(state["tracked"]), digest(state["binaries"]))
        require(kept == len(state["tracked"]) == 21, "测试程序重新生成")
    else:
        raise ValueError(mode)
