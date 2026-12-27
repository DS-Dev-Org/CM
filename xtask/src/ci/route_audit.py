"""M1-15 3.1 只读对照。工作目录始终是固定基线，合并候选只存在于 Git 对象库。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path.cwd() / "xtask/src/ci"))
import execution
import monitor
import nextest
import smoke
from review import decision, digest, require

BASE = "1f1f0380daebc8901b8837dc86149bad4a9f9072"
OUT = Path("target/route-audit")
ALL = {"linux-x64", "linux-arm64", "windows-x64", "windows-arm64", "macos-x64", "macos-arm64"}
WINDOWS = {"windows-x64", "windows-arm64"}
WIN = "crates/cm-runtime/src/fs/sys/windows.rs"
ABI = "crates/codex-modloader-abi/src/lib.rs"
GEN = "crates/cm-runtime/src/bin/cm-manifest-schema.rs"
HIDDEN = "docs/.table-prefix.md"
DOC = "docs/user-guide.md"
EMBEDDED = "docs/manifest.md"
TIMEOUT = ".config/nextest.toml"
TERMINAL = "integration/codex/tests/windows/terminal.py"
POLICY = "xtask/src/ci/route.rs"
CASES = {"prose", "embedded", "generator", "hidden-only", "windows-lock", "abi",
         "delete-policy", "external", "unknown", "timeout", "move"}
TESTS = {
    "ci::route::tests::routes_only_affected_platforms_and_never_loses_old_paths",
    "ci::fingerprint::git::tests::pinned_objects_are_read_without_running_the_candidate",
    "ci::approval::tests::fork_review_is_scoped_to_a_specific_head_and_base_branch",
    "ci::approval::tests::coherent_but_obsolete_merge_cannot_hide_a_moved_base",
    "ci::batch::tests::no_worker_for_docs_or_unapproved_changes_and_never_accept_stale_quick",
    "ci::authority::tests::ordinary_test_events_cannot_reach_writer_operations",
    "ci::authority::tests::test_code_gets_no_app_maintenance_or_release_credentials",
}


def git(*args, data=None):
    return subprocess.check_output(["git", *args], input=data, text=True)


def xtask(*args):
    return json.loads(subprocess.check_output(["target/debug/xtask", "ci", *args]))


def originals():
    expr = " | ".join(f"test(={name})" for name in sorted(TESTS))
    args = ["--locked", "-p", "xtask", "--bin", "xtask", "-E", expr]
    status = nextest.run("target/ci-tools/nextest/cargo-nextest", "route-audit", "linux-x64", OUT, args)
    result = json.loads((OUT / "result.json").read_text())
    require(status == 0 and nextest.passed(result), "基线定向测试或 JUnit 对照失败")
    selected = [(target, name) for target, name, state in result["selection"] if state == "selected"]
    require(set(selected) == {("xtask::bin/xtask", name) for name in TESTS}
            and result["counts"]["passed"] == len(TESTS) and result["retries"] == 0, "基线断言缺项")
    return dict(selected=selected, **{k: result[k] for k in
                ("uuid", "counts", "list_exit", "exit", "sha256", "retries", "fingerprint")})


def fixtures():
    def replace(path, old, new):
        body = git("cat-file", "blob", BASE + ":" + path)
        require(body.count(old) == 1, "夹具锚点已变化 " + path)
        return body.replace(old, new)

    abi = replace(ABI, "ABI_MAJOR: u32 = 1;", "ABI_MAJOR: u32 = 2;")
    prefix = 'include_str!(concat!("../../../../docs/", ".table-prefix.md"))'
    yield "prose", {DOC: replace(DOC, "# 用户指南\n", "# CM 用户指南\n")}, set()
    yield "embedded", {EMBEDDED: replace(EMBEDDED, 'id = "test.theme"', 'id = "test.other"')}, set()
    yield "generator", {GEN: replace(GEN, "let mut doc = String::from(",
                                     f"let mut doc = String::from({prefix});\n    doc.push_str("),
                        HIDDEN: "CM\n"}, set()
    yield "windows-lock", {WIN: replace(WIN, "file.try_lock_shared()", "file.try_lock()")}, WINDOWS
    yield "abi", {ABI: abi}, ALL
    yield "delete-policy", {ABI: abi, POLICY: None, "docs/route.json": '{"targets":[]}'}, ALL
    yield "external", {ABI: abi}, ALL
    yield "unknown", {"unknown-generator/linux/generated.rs": "const INPUT: u8 = 1;\n"}, ALL
    yield "timeout", {TIMEOUT: replace(TIMEOUT, 'period = "30s"', 'period = "31s"')}, ALL
    yield "move", {TERMINAL: None, TERMINAL.replace("/windows/", "/linux/"):
                   git("cat-file", "blob", BASE + ":" + TERMINAL)}, ALL - {"macos-arm64", "macos-x64"}


def merge_objects(base, name, edits):
    git("read-tree", base)
    for path, body in edits.items():
        if body is None:
            git("update-index", "--force-remove", "--", path)
        else:
            blob = git("hash-object", "-w", "--stdin", data=body).strip()
            git("update-index", "--add", "--cacheinfo", f"100644,{blob},{path}")
    tree = git("write-tree").strip()
    head = git("commit-tree", tree, "-p", base, "-m", name).strip()
    merge = git("commit-tree", tree, "-p", base, "-p", head, "-m", "merge " + name).strip()
    require(git("show", "-s", "--format=%P", merge).split() == [base, head], "合并父项")
    diff = git("diff", "--name-status", "--no-renames", "-z", base, merge, "--").split("\0")[:-1]
    paths = dict(zip(diff[1::2], diff[::2], strict=True))
    require(paths.keys() == edits.keys(), "漏掉改动路径")
    return head, merge, paths


def runtime(manifest):
    return {platform: execution.sources(dict(platform=platform, stages=["test", "smoke"],
                                             suites=smoke.FULL), manifest)
            for platform in sorted(ALL)}


def compare(before, after, scripts, paths, route):
    old, new = before["units"], after["units"]
    units = sorted(key for key in old.keys() | new.keys() if old.get(key) != new.get(key))
    # 生成器未改时，动态读取的文件可能根本没进入静态清单。
    unresolved = sorted(k for k in old.keys() & new.keys()
                        if GEN in old[k]["unknown"] and GEN in new[k]["unknown"])
    opaque = set()
    for key in units:
        left, right = (set(items.get(key, {}).get("unknown", [])) for items in (old, new))
        opaque.update((left ^ right) | ((left | right) & paths.keys()))
    runs = {}
    for platform, current in runtime(after).items():
        prior = scripts[platform]
        changed = sorted(k for k in prior.keys() | current.keys() if current.get(k) != prior.get(k))
        if changed:
            runs[platform] = changed
    floor = {target["platform"] for target in route["targets"]}
    # 只对固定的纯文字编辑和 cfg(windows) 锁函数有排除依据。其余不明输入扩大到六端。
    if opaque or unresolved or "unknown" in route["reasons"]:
        scope, reason = ALL, "unknown-input"
    elif paths == {DOC: "M"} and not units and not runs:
        scope, reason = set(), "prose-only"
    elif paths == {WIN: "M"} and "#[cfg(windows)]\nmod windows;" in Path(WIN).with_name("mod.rs").read_text():
        scope, reason = WINDOWS, "cfg-windows-lock"
    elif "host" in units or ABI in paths or POLICY in paths:
        scope, reason = ALL, "shared-input"
    elif runs:
        scope, reason = set(runs), "execution-input"
    else:
        scope, reason = ALL, "unclassified"
    required = floor | scope
    return dict(changed_units=units, touched_unknown=sorted(opaque), changed_scripts=runs,
                unresolved_generator_units=unresolved,
                changed_execution_files=sorted(k for k in before["execution"].keys() | after["execution"].keys()
                                               if before["execution"].get(k) != after["execution"].get(k)),
                author_changed=before["author"] != after["author"], reason=reason,
                required=sorted(required), added=sorted(required - floor), excluded=sorted(ALL - required))


def quick_checks():
    run = dict(id=7, run_attempt=2)
    names = ["quick / quick", "quick / abi-layout-windows"]
    results = {}
    for name in names:
        for state in ("success", "failure", "cancelled", "skipped", "missing"):
            jobs = [dict(name=n, conclusion=state if n == name else "success")
                    for n in names if n != name or state != "missing"]
            ok = monitor.verify_quick_jobs(lambda path: {"jobs": jobs}, run)
            require(ok == (state == "success"), "快检缺项未阻断")
            results.setdefault(name, {})[state] = ok
    return results


def external(head, merge, route):
    source = dict(repository=monitor.CM, base_ref="main", base_sha=BASE, head_sha=head, sha=merge, pr=13)
    candidate = dict(source=source, head_repo="fork/CM", authorized=False)
    batch = dict(candidate=candidate, plans=[], route=route, quick=dict(id=7, attempt=2, merge_sha=merge))
    ref = dict(sha=merge, ref="refs/pull/13/merge", path=f"{monitor.CM}/.github/workflows/cm-quick.yml@{merge}")
    run = dict(id=7, run_attempt=2, status="completed", conclusion="success", referenced_workflows=[ref])
    outcome = decision(batch, candidate, run, [])
    stale = decision(batch, candidate, dict(run, referenced_workflows=[]), [])
    require(outcome == "pending" and stale == "stale", "未授权来源或过期快检")
    return dict(authorized_input=candidate["authorized"], after_quick=outcome, missing_merge_ref=stale,
                expected_blocked=sorted(t["platform"] for t in route["targets"]))


def replay(name, edits, expected, before, scripts):
    base = before["sha"]
    head, merge, paths = merge_objects(base, name, edits)
    route = xtask("host-plan", base, merge)
    require({t["platform"] for t in route["targets"]} == expected
            and set(route["excluded"]) == ALL - expected
            and all(t["suites"] == list(smoke.FULL) and not t["blocked_by"]
                    for t in route["targets"]), "原分流变化 " + name)
    after = xtask("source-inputs", merge)
    require(after["sha"] == merge and after["version"] == before["version"], "清单身份")
    audit = compare(before, after, scripts, paths, route)
    row = dict(case=name, base=base, head=head, merge=merge, paths=paths, original=route, audit=audit,
               manifest_sha256=digest(after))
    required = set() if name == "prose" else WINDOWS if name == "windows-lock" else ALL
    require(set(audit["required"]) == required, "遗漏必需平台 " + name)
    if name == "embedded":
        require("test-cm-runtime-lib-cm_runtime" in audit["changed_units"], "打包测试未关联文档")
    if name == "generator":
        require(GEN in audit["touched_unknown"] and not route["targets"], "未识别隐藏的生成输入")
    if name == "hidden-only":
        require(paths == {HIDDEN: "M"} and not audit["changed_units"] and not audit["changed_scripts"]
                and not audit["changed_execution_files"] and not audit["author_changed"]
                and audit["unresolved_generator_units"] and audit["reason"] == "unknown-input",
                "仅改隐藏输入时未保留生成器的未解析依赖")
    if name == "windows-lock":
        audit["author_only"] = runtime(dict(after, author=before["author"])) == scripts
        require(audit["reason"] == "cfg-windows-lock" and audit["author_only"]
                and audit["changed_scripts"] == {"linux-x64": ["cli"], "macos-arm64": ["translation"],
                                                 "macos-x64": ["translation"]}, "Windows 锁与作者摘要混淆")
    if WIN in paths or ABI in paths:
        require("host" in audit["changed_units"], "Host 传递依赖缺失")
    if ABI in paths:
        require("sdk" in route["author_inputs"] and "test-codex-modloader-abi-test-c_layout"
                in audit["changed_units"], "公共 ABI 缺少 SDK 或布局测试")
    if name == "delete-policy":
        row["untrusted_claim"] = json.loads(git("cat-file", "blob", merge + ":docs/route.json"))
        require(paths[POLICY] == "D" and row["untrusted_claim"]["targets"] == [], "候选未自删选择规则")
    if name == "external":
        row["authorization"] = external(head, merge, route)
    if name == "timeout":
        require(not audit["changed_units"] and audit["changed_scripts"] == {p: ["rust"] for p in ALL},
                "超时修改应只改变 Rust 运行输入")
    if name == "move":
        require(paths[TERMINAL] == "D" and set(paths.values()) == {"A", "D"}
                and set(audit["changed_execution_files"]) == paths.keys()
                and set(audit["changed_scripts"]) == ALL, "移动未覆盖两侧运行输入")
    return row, after


def main():
    machine = os.uname().machine
    require(git("rev-parse", "HEAD").strip() == BASE and machine == "x86_64", "基线或执行架构")
    version = subprocess.check_output(["rustc", "-vV"], text=True)
    host, = (line.removeprefix("host: ") for line in version.splitlines() if line.startswith("host: "))
    require(host == "x86_64-unknown-linux-gnu", "工具链架构")
    require(not any(k.endswith(("_TOKEN", "_PRIVATE_KEY")) for k in os.environ), "回放环境含凭据")
    for checkout in (".", "../audit"):
        keys = git("-C", checkout, "config", "--local", "--includes", "--name-only", "--list").lower()
        require("extraheader" not in keys and "credential." not in keys, "检出遗留凭据")
    layout = git("rev-parse", BASE + ":crates/codex-modloader-abi/tests/c_layout.rs").strip()
    require(layout == "f858a071b795ac873be71d0e66a648e98be679e5", "1.3 布局断言已变化")
    job = {k: os.environ["GITHUB_" + k.upper()] for k in
           ("repository", "sha", "workflow_sha", "run_id", "run_attempt", "job")}
    require(job["repository"] == monitor.CM and job["sha"] == job["workflow_sha"], "回放工作流身份")
    report = dict(schema="cm/route-audit/1", base=BASE, job=job, runner="ubuntu-26.04",
                  host=host, target=host, execution=machine, emulation=None,
                  links=dict(artifact=17462376458, layout_blob=layout),
                  originals=originals(), quick_replay=quick_checks(), replays=[], exit=1)
    before = xtask("source-inputs", BASE)
    require(before["sha"] == BASE and before["version"] == 2, "基线清单")
    report["manifest_sha256"] = digest(before)
    report["opaque_units"] = sorted(k for k, v in before["units"].items() if v["unknown"])
    scripts = runtime(before)
    try:
        with tempfile.TemporaryDirectory() as tmp:
            os.environ["GIT_INDEX_FILE"] = str(Path(tmp) / "index")
            for role in ("AUTHOR", "COMMITTER"):
                os.environ[f"GIT_{role}_NAME"] = "CM"
                os.environ[f"GIT_{role}_EMAIL"] = "ci@example.invalid"
                os.environ[f"GIT_{role}_DATE"] = "2000-01-01T00:00:00Z"
            for name, edits, expected in fixtures():
                print("replay", name, flush=True)
                row, after = replay(name, edits, expected, before, scripts)
                report["replays"].append(row)
                if name == "generator":
                    print("replay hidden-only", flush=True)
                    hidden, _ = replay("hidden-only", {HIDDEN: "CM v2\n"}, set(), after, runtime(after))
                    report["replays"].append(hidden)
        names = [row["case"] for row in report["replays"]]
        require(set(names) == CASES and len(names) == len(CASES), "回放缺项或重名")
        require(git("rev-parse", "HEAD").strip() == BASE, "基线检出被替换")
        report["exit"] = 0
    finally:
        (OUT / "report.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
