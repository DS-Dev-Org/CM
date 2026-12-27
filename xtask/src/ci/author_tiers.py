"""旁路比较作者行为，保留原执行和原始快检。"""
import json
import os
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import author_deps
import environment
import execution
import nextest
from review import require
from route_audit import ALL, git, merge_objects, xtask

AUTHOR = "cargo-cm::author"
NATIVE = "new_test_pack_update_and_rejections"
CARGO = "template_without_nextest"
PORTABLE = "commands_and_portable_package"
TOOLS = "tool_errors_do_not_fall_back"
RECEIPT = "native_helper_rejects_missing_home_and_zero_matches"
SYSTEM = {"linux-x64", "windows-x64", "macos-arm64"}
INPUTS = {
    "sdk": ("crates/codex-modloader/src/lib.rs", "pub mod testing;", "mod testing;"),
    "template": ("templates/mod/src/lib.rs", "hello, {}", "changed, {}"),
    "cache": ("xtask/src/ci/author_deps.py", '("linux-x64", "macos-x64")', '("linux-x64",)'),
}


def quick(platform, bindings):
    windows = platform == "windows-x64"
    root = Path("target/rust-tests-" + platform)
    commands = json.loads((root / "commands.json").read_bytes())
    sdk = "sdk" if windows else "workspace"
    required = {sdk: {(AUTHOR, case) for case in (CARGO, NATIVE, PORTABLE, TOOLS, RECEIPT)}, "examples": set()}
    for key in ("cm.author.update", "cm.author.missing-receipt", "cm.sdk.instances", "cm.abi.layout"):
        row = bindings[key]
        require(git("rev-parse", "HEAD:" + row["assertion"]).strip() == row["blob"], "行为断言已变 " + key)
        scope = "abi" if windows and key == "cm.abi.layout" else sdk
        required.setdefault(scope, set()).add(tuple(row["entry"][1:]))
    if windows:
        required["runtime"] = {("cm-runtime::state", "failed_write_before_rename")}
        require("fault-injection" in commands["runtime"]["args"], "Windows 故障注入")
    require(commands.keys() == required.keys() and "codex-modloader/testing" in commands[sdk]["args"], "快检范围")
    examples = {p.parent.name for p in Path("examples/mods").glob("*/Cargo.toml")}
    require(examples and commands["examples"]["pack"] == dict.fromkeys(examples, 0), "示例包缺失")
    verified = {}
    for scope, must in required.items():
        cmd = commands[scope]
        require(cmd["exit"] == 0 and (scope in ("abi", "examples") or cmd["doc_exit"] == 0), scope)
        row = json.loads((root / scope / "result.json").read_bytes())
        selected = {(b, n): status for b, n, status in row["selection"]}
        require(len(selected) == len(row["selection"]) and row["platform"] == platform and row["scope"] == scope
                and row["starts"] == 1 and row["retries"] == 0 and nextest.passed(row), "原始快检记录")
        require(all(selected.get(case) == "selected" for case in must), "遗漏必需行为 " + scope)
        if scope == sdk:
            require(selected.get((AUTHOR, "invoke_native")) == "ignored", "助手必须由父测启动")
        raw = nextest.parse((root / scope / "junit.xml").read_bytes(), selected, windows)
        require(raw["sha256"] == row["sha256"] and nextest.passed(dict(raw, exit=row["exit"])), "JUnit")
        verified[scope] = dict(command=cmd, required=sorted(must), sha256=raw["sha256"],
                               uuid=raw["uuid"], counts=raw["counts"])
    return verified


def tier(worker, route, mode="auto", line="main"):
    platform, lane = worker["platform"], worker["backend"]
    identity = environment.identity(platform, lane, worker["environment"], False)
    validation = execution.author_validation(dict(platform=platform, reuse=mode, line=line), route)
    full = validation["release"] or mode != "auto" or "cache" in validation["inputs"]
    # 生成项目有独立编译、动态加载和私有回执，不能用另一端或 MockHost 代替。
    tests = {NATIVE, RECEIPT, CARGO}
    if full or platform in SYSTEM:
        tests.update((PORTABLE, TOOLS))
    obligations = ["native-load", "install-update", "template-pack"]
    if platform == "linux-x64":
        obligations.append("cli-fresh-container")
    if platform.startswith("windows-"):
        tests.update((PORTABLE, TOOLS))
        obligations.extend(("path", "dll-lock", "job-cleanup"))
    if platform.startswith("macos-"):
        obligations.extend(("signature", "macho-slice", "translation"))
        if identity["execution"] == "rosetta2":
            obligations.append("rosetta")
    cases = {(AUTHOR, case): "selected" for case in tests}
    deps = author_deps.selection(platform, cases, {"CM_TEST_METER": "set",
                                "CM_PLAN": json.dumps(dict(reuse=mode, line=line))})
    return dict(identity=identity, tests=sorted(tests), obligations=obligations, dependencies=deps,
                validation=validation, excluded={case: "同系统代表端已列入计划，待全量对照"
                                                 for case in (PORTABLE, TOOLS) if case not in tests})


def replay(base, kind, edit, workers):
    path, before, after = edit
    source = git("show", base + ":" + path)
    require(source.count(before) == 1, "回放输入漂移 " + kind)
    head, merge, paths = merge_objects(base, kind, {path: source.replace(before, after)})
    original = xtask("host-plan", base, merge)
    require(original["author_inputs"] == [kind], "原调度遗漏作者输入")
    old = {target["platform"]: target["suites"] for target in original["targets"]}
    require("cli" in old["linux-x64"] and set(old) == ({"linux-x64"} if kind == "template" else ALL),
            "原分流改变")
    rows = {}
    for label, mode, line in (("pr", "auto", "main"), ("cold", "cold", "main"),
                              ("release", "auto", "release/fixture")):
        plans = [tier(w, original, mode, line) for w in workers]
        for plan in plans:
            ident = plan["identity"]
            platform = ident["platform"]
            check = plan["validation"]
            require({NATIVE, RECEIPT, CARGO} <= set(plan["tests"]), "原生依赖缺失")
            require(("rosetta" in plan["obligations"]) == (platform == "macos-x64"), "执行架构")
            require(("cli" in check["force"]) == (platform == "linux-x64"), "容器选择")
            require(check["comparison"] == (["auto", "cold"] if kind == "cache" else []), "缓存配对")
            if label != "pr" or kind == "cache":
                require(not plan["excluded"] and "rust" in check["force"] and check["cold_required"], "完整实跑")
            if label != "pr":
                require(plan["dependencies"] == "cold" and check["release"] == (label == "release"), "冷验收")
        rows[label] = plans
    return dict(input=kind, head=head, merge=merge, paths=paths, original=original,
                added_native_targets=sorted(ALL - set(old)), plans=rows)


def main():
    env = os.environ
    lanes = json.loads(Path("target/ci-lanes.json").read_bytes())
    require((lanes["sha"], lanes["run"], lanes["attempt"]) ==
            (env["GITHUB_SHA"], env["GITHUB_RUN_ID"], env["GITHUB_RUN_ATTEMPT"]), "计划来源")
    workers = lanes["workers"]
    require(len(workers) == 12 and {(w["platform"], w["backend"]) for w in workers}
            == {(p, b) for p in ALL for b in ("standard", "mbx")}, "十二库")
    links = json.loads((HERE / "fixtures/test-links.json").read_bytes())
    bindings = {key: row for row in links["bindings"] for key in row["faults"]}
    results = {p: quick(p, bindings) for p in ("linux-x64", "windows-x64")}
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["GIT_INDEX_FILE"] = str(Path(tmp) / "index")
        rows = [replay(env["BASE"], kind, edit, workers) for kind, edit in INPUTS.items()]
    report = dict(schema="cm/author-tiers/1", source=lanes["sha"], base=env["BASE"], run=lanes["run"],
                  attempt=lanes["attempt"], workflow=env["GITHUB_WORKFLOW_SHA"], quick=results,
                  replays=rows, dispatched=0, shadow=True)
    Path("target/author-tiers.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
