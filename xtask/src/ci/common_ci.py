"""在固定的主仓基线上核对 M1-15 共同 CI 用例。构建库响应只来自临时夹具。"""
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path.cwd() / "xtask/src/ci"))
import nextest
from storage_inventory import CM, PLATFORMS, POLICY, check, digest, load, registry

BASE = "1f1f0380daebc8901b8837dc86149bad4a9f9072"
ORIGINAL = "40322a9df7848533446b4e813b5122560c4f63bc"
LINKS = "6d9a562e806733c677ac63613cbf14857d626e67"
HISTORY = "xtask/src/ci/fixtures/execution-baseline.json"
BLOB = "3d5c171a84a98b5a4ce2c21722f1d9c10236c770"
BINARY = "xtask::bin/xtask"
XTASK = "target/debug/xtask"
OUT = Path("target/common-ci")


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def original():
    check(output("git", "-C", "../history", "hash-object", "--no-filters", HISTORY) == BLOB, "冻结记录对象不符")
    data = load(Path("../history") / HISTORY)
    campaign = data["campaigns"]["original"]
    runs, sets = {}, []
    for index, run in enumerate(data["runs"]):
        if (run["sample"], run["lane"], run["scope"]) != ("original", "mbx", "worker"):
            continue
        platform = run["platform"]
        check(platform not in runs and run["source"] == campaign["source"] == ORIGINAL
              and run["repository"] == f"{CM}-build-{platform}-mbx" and not run["inherited"]
              and run["starts"] == 1 and run["list_exit"] == run["exit"] == 0, "原始执行来源不符")
        runs[platform] = run
        # 由终态还原全量选择，先与独立 list 摘要比对，再取交集。
        selected = sorted((b, name, {"p": "selected", "i": "ignored"}[flags[index]])
                          for b, name, flags in data["cases"] if flags[index] != "-")
        passed = {(b, name) for b, name, state in selected if state == "selected"}
        check(digest(selected) == run["selection"] and len(passed) == run["passed"]
              and len(selected) == run["passed"] + run["ignored"], "原始选择不符 " + platform)
        sets.append(passed)
    check(runs.keys() == PLATFORMS and len({r["uuid"] for r in runs.values()}) == 6, "六端记录缺项")
    common = {name for b, name in set.intersection(*sets) if b == BINARY and name.startswith("ci::")}
    review = load(Path(__file__).with_name("common_ci") / "review.json")
    main, retain = review["main"], review["retain"]
    check(review.keys() == {"main", "retain"} and len(common) == 59
          and main.keys() | retain.keys() == common and main.keys().isdisjoint(retain)
          and all(reason.strip() for reason in (main | retain).values()), "逐项审阅缺失或范围不符")
    links = dict(schema="cm/test-links/1", head=LINKS, run=50855858305, attempt=1,
                 job=156964486962, artifact=17462376458, expires="2027-01-04T17:19:26Z",
                 sha256="9a3a2765951ad4e04ab6e46577ca09738b7e26e5cc544601dd58b3d593b4dcb6")
    return dict(campaign=campaign, runs=runs, links=links, blob=BLOB), review


def execute(review):
    names = sorted(review["main"] | review["retain"])
    expr = " | ".join(f"test(={name})" for name in names)
    args = ["--locked", "-p", "xtask", "--bin", "xtask", "-E", expr]
    status = nextest.run("target/ci-tools/nextest/cargo-nextest", "common-ci", "linux-x64", OUT, args)
    result = load(OUT / "result.json")
    check(status == 0 and nextest.passed(result) and result["list_exit"] == 0
          and result["starts"] == 1 and result["retries"] == 0, "定向执行或 JUnit 对照失败")
    selected = [(b, name) for b, name, state in result["selection"] if state == "selected"]
    check(selected == [(BINARY, name) for name in names] and result["counts"]["passed"] == len(names)
          and result["sha256"] == nextest.checksum(OUT / "junit.xml"), "实跑范围或次数不符")
    return result


def associate(review, history, result):
    cases = {}
    for scope, rows in review.items():
        for name, reason in rows.items():
            module, function = name.split("::tests::")
            path = "xtask/src/" + module.replace("::", "/") + ".rs"
            check(Path(path).read_text().count(f"fn {function}()") == 1, "断言位置不符 " + name)
            # 沿用 cm/test-links/1 的 archive 和 observe 实现键。历史记录不补造特性或程序摘要。
            historical = {
                p: dict(uuid=r["uuid"], implementation=digest(dict(
                    entry=["worker", BINARY, name], source=r["source"], historical=True, platform=p, features=None)))
                for p, r in history["runs"].items()
            }
            implementation = dict(entry=[result["scope"], BINARY, name], source=BASE, historical=False,
                                  platform=result["platform"], features=[], cargo="xtask/src/main.rs",
                                  binary_sha256=result["inputs"]["binaries"][BINARY],
                                  group=nextest.group(BINARY, name, False))
            cases[name] = dict(scope=scope, reason=reason, assertion=path, blob=output("git", "rev-parse", "HEAD:" + path),
                               historical=historical, implementation=digest(implementation), uuid=result["uuid"],
                               required_workers=[] if scope == "main" else sorted(PLATFORMS))
    return cases


def templates():
    workers = [w for w in registry(load(POLICY)).values() if w["backend"] in ("standard", "mbx")]
    check(len(workers) == 12, "十二库登记不完整")
    data, entries = {}, {}
    for kind in ("standard", "mbx"):
        for w in workers:
            if w["backend"] != kind:
                continue
            repo = w["name"]
            row = data[f"r{len(data)}"] = dict(nameWithOwner=repo, databaseId=w["id"])
            entries[repo] = dict(id=w["id"], platform=w["platform"], pipeline=kind)
            for branch, key, flags in (("main", "v1", []), ("ci-test", "v3", ["--test"])):
                body = subprocess.check_output([XTASK, "ci", "render-shell", CM, w["platform"], kind, *flags])
                entries[repo][branch] = sha256(body).hexdigest()
                row[key] = dict(target=dict(oid="a" * 40, yaml=dict(object=dict(text=body.decode(), isTruncated=False)),
                                            workflows=dict(object=dict(entries=[dict(name="build.yml", type="blob")]))))

    # 只替换 gh 的只读响应。保留基线的仓库身份、分支、文件与内容检查。
    with tempfile.TemporaryDirectory() as directory:
        gh = Path(directory) / "gh"
        gh.write_text('#!/bin/sh\n[ "$*" = "api graphql --input -" ] || exit 2\n'
                      '/bin/cat > "$0.request" && /bin/cat "$0.response"\n')
        gh.chmod(0o700)

        def compare(changed=None):
            gh.with_suffix(".response").write_text(json.dumps(dict(data=data)))
            run = subprocess.run([XTASK, "ci", "workers", "check"], env=dict(os.environ, PATH=directory),
                                 capture_output=True, text=True)
            check(run.returncode == int(changed is not None)
                  and run.stderr.strip() == ("1 个构建库入口与模板不符" if changed else ""),
                  "检查器未在指定阶段返回预期结果 " + run.stderr)
            query = load(gh.with_suffix(".request"))["query"]
            for alias, row in data.items():
                owner, name = row["nameWithOwner"].split("/")
                check(query.count(f'{alias}:repository(owner:"{owner}",name:"{name}")') == 1, "查询目标不符")
            for branch in ("main", "ci-test"):
                check(query.count(f'ref(qualifiedName:"refs/heads/{branch}")') == len(entries), "查询分支不符")
            lines = run.stdout.splitlines()
            expected = {(repo, branch) for repo in entries for branch in ("main", "ci-test")}
            for line in lines:
                repo, branch, _, path, _, _, checksum, state = line.split()
                expected.remove((repo, branch))
                check(path == ".github/workflows/build.yml" and checksum == "sha256=" + entries[repo][branch]
                      and state == ("drift" if (repo, branch) == changed else "ok"), "入口对照不符 " + line)
            check(not expected, "入口对照遗漏分支")
            return dict(exit=run.returncode, rows=lines, error=run.stderr.strip())

        before = compare()
        broken = CM + "-build-windows-arm64-mbx"
        target, = (row["v3"]["target"]["yaml"]["object"] for row in data.values() if row["nameWithOwner"] == broken)
        anchor = "\n  contents: read\n  actions: read\n"
        check(target["text"].count(anchor) == 1, "权限锚点已变化")
        target["text"] = target["text"].replace(anchor, "\n  contents: write\n  actions: read\n")
        after = compare((broken, "ci-test"))
        return dict(entries=entries, before=before, after=after, changed=[broken, "ci-test"],
                    mutated_sha256=sha256(target["text"].encode()).hexdigest())


def main():
    job = {k: os.environ["GITHUB_" + k.upper()] for k in
           ("repository", "sha", "workflow_sha", "run_id", "run_attempt", "job")}
    check(job["repository"] == CM and job["sha"] == job["workflow_sha"], "工作流身份不符")
    for path, sha in ((".", BASE), ("../audit", job["sha"]), ("../history", LINKS)):
        check(output("git", "-C", path, "rev-parse", "HEAD") == sha, "检出来源不符")
        keys = output("git", "-C", path, "config", "--local", "--includes", "--name-only", "--list").lower()
        check("extraheader" not in keys and "credential." not in keys, "检出遗留凭据")
    host, = (line[6:] for line in output("rustc", "-vV").splitlines() if line.startswith("host: "))
    machine = os.uname().machine
    check(host == "x86_64-unknown-linux-gnu" and machine == "x86_64", "执行架构不符")
    history, review = original()
    result = execute(review)
    report = dict(schema="cm/common-ci/1", base=BASE, job=job, runner="ubuntu-26.04",
                  host=host, target=host, execution=machine, emulation=None, history=history,
                  cases=associate(review, history, result), junit=result["sha256"],
                  fingerprint=result["fingerprint"], counts={k: len(v) for k, v in review.items()}, exit=1)
    try:
        report["templates"] = templates()
        report["exit"] = 0
    finally:
        (OUT / "report.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    main()
