"""生成只读审计记录。测试发现、运行及权限判定仍由原入口负责。"""
import ast
from collections import defaultdict
import json
import os
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import nextest
import smoke
from storage_inventory import check, digest, load

FIXTURES = HERE / "fixtures"
RUST = Path("target/rust-tests/linux-x64")
PLAN = Path("target/ci-lanes.json")


def source_files():
    # 仅记录提交中的相对路径和 Git 对象名。忽略 target、临时包和本机路径。
    files = {}
    for record in subprocess.check_output(["git", "ls-tree", "-r", "-z", "HEAD"]).decode().split("\0"):
        if record:
            meta, path = record.split("\t", 1)
            mode, kind, oid = meta.split()
            if kind == "blob" and mode in ("100644", "100755"):
                files[path] = oid
    return files


def cargo_targets():
    targets = []
    for root in (".", "examples/mods", "tests/mods/example-tool", "fuzz"):
        raw = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps",
                                       "--format-version=1"], cwd=root)
        for package in json.loads(raw)["packages"]:
            name = package["name"]
            for t in package["targets"]:
                kind = t["kind"][0]
                path = Path(t["src_path"]).relative_to(Path.cwd()).as_posix()
                row = dict(package=name, name=t["name"], kind=kind, path=path, root=root,
                           required=t.get("required-features", []), doctest=t["doctest"],
                           dependencies=sorted({d["name"] for d in package["dependencies"]}))
                if t["test"]:
                    suffix = {"test": "::", "bin": "::bin/"}.get(kind)
                    row["binary"] = name + (suffix + t["name"] if suffix else "")
                targets.append(row)
    return targets


def other_entries(files, targets, plans):
    # 这里只登记入口。Python 文件用 AST 读取，不导入候选测试，不运行工作流或 Host。
    for path, blob in sorted(files.items()):
        if path.endswith((".yml", ".yaml")) and path.startswith((".github/", "xtask/src/ci/")):
            yield ["workflow", path], blob
        if path.endswith((".snap", "-snapshot.json")):
            yield ["snapshot", path], blob
        if path.endswith(".py") and (Path(path).name.startswith("test_") or "/tests/" in path):
            yield ["python", path], blob
            tree = ast.parse(Path(path).read_bytes())
            for node in tree.body:
                methods = node.body if isinstance(node, ast.ClassDef) else [node]
                for func in methods:
                    if isinstance(func, (ast.FunctionDef, ast.AsyncFunctionDef)) and func.name.startswith("test_"):
                        owner = node.name if isinstance(node, ast.ClassDef) else ""
                        yield ["python", path, owner, func.name], blob
    for t in targets:
        path = t["path"]
        if t["doctest"]:
            yield ["doctest", path], files[path]
        if t["kind"] == "bench":
            yield ["benchmark", path], files[path]
        if t["root"] in ("examples/mods", "tests/mods/example-tool", "fuzz"):
            kind = {"examples/mods": "example", "tests/mods/example-tool": "mod", "fuzz": "fuzz"}[t["root"]]
            yield [kind, t["package"], t["name"], path], files[path]
    for suite in (HERE / "suites.txt").read_text(encoding="utf-8").splitlines():
        yield ["host", suite], files["xtask/src/ci/smoke.py"]
    for worker in plans["workers"]:
        platform = worker["platform"]
        yield ["host-plan", worker["backend"], platform], dict(
            cases=smoke.expand(plans["suites"], not platform.startswith("windows-"), worker["environment"]["target"]),
            template=worker["current"]["ci-test"], modes=worker["modes"])


def artifact(prefix, days):
    oid = int(os.environ["CM_" + prefix + "_ID"])
    sha = os.environ["CM_" + prefix + "_DIGEST"].removeprefix("sha256:")
    check(oid > 0 and re.fullmatch("[0-9a-f]{64}", sha), "上传回执不完整")
    return dict(id=oid, digest="sha256:" + sha, retention_days=days, expires=None)


def current_results(scope, command):
    folder = RUST / scope
    result = load(folder / "result.json")
    raw = (folder / "junit.xml").read_bytes()
    inputs = result["inputs"]
    selected = result["selection"]
    expected = {(b, n): status for b, n, status in selected}
    check(len(expected) == len(selected) and digest(selected) == inputs["selection"]
          and result["scope"] == inputs["scope"] == scope
          and result["platform"] == inputs["platform"] == "linux-x64"
          and command["args"] == inputs["arguments"] and command["exit"] == result["exit"]
          and command["list_exit"] == result["list_exit"] == 0
          and command["metadata_exit"] == result["metadata_exit"] == 0
          and digest(inputs) == result["fingerprint"]
          and nextest.evidence(result) == result["evidence"]
          and digest(result["evidence"]) == result["evidence_sha256"], f"{scope} 发现或来源记录不符")
    parsed = nextest.parse(raw, expected, False)
    check(all(parsed[k] == result[k] for k in ("uuid", "counts", "sha256", "failures"))
          and result["starts"] == 1 and result["retries"] == 0 and nextest.passed(result),
          f"{scope} JUnit 与执行结果不符")
    return result


def implementation(table, entry, **inputs):
    identity = dict(entry=entry, **inputs)
    key = digest(identity)
    table.setdefault(key, identity)
    return key


def archive(table, executions, plans):
    baseline = plans["execution_baseline"]
    history = load(FIXTURES / "execution-baseline.json")
    check(history["runs"] == baseline["runs"] and history["campaigns"] == baseline["campaigns"],
          "找不到计划对应的历史结果")
    previous = set()
    for i, run in enumerate(baseline["runs"]):
        campaign = baseline["campaigns"][run["sample"]]
        base = campaign["lanes"]["standard"]["producer"]["base"] if run["inherited"] else campaign["base"]
        results = {}
        for binary, name, flags in history["cases"]:
            if flags[i] == "-":
                continue
            entry = [run["scope"], binary, name]
            # 历史清单未保存每个程序的摘要或完整特性，不能绑定当前实现或复用结果。
            key = implementation(table, entry, source=run["source"], historical=True,
                                 platform=run["platform"], features=None)
            results[key] = {"p": "passed", "i": "ignored"}[flags[i]]
            if run["sample"] == "baseline" and run["lane"] == "quick" and run["platform"] == "linux-x64":
                previous.add(tuple(entry))
        workflow = "cm-quick.yml" if run["lane"] == "quick" else "build.yml"
        evidence = dict(run, base=base, path=".github/workflows/" + workflow)
        executions[run["uuid"]] = dict(evidence=evidence, results=results,
                                        consumer=campaign["source"], new_starts=0 if run["inherited"] else 1)
    return previous


def feature_flags(args):
    flags = []
    words = iter(args)
    for word in words:
        if word in ("--features", "-F"):
            flags.extend(next(words).replace(",", " ").split())
        elif word.startswith(("--features=", "-F")):
            flags.extend(word.removeprefix("--features=").removeprefix("-F").replace(",", " ").split())
        elif word in ("--no-default-features", "--all-features"):
            flags.append(word)
    return flags


def observe(table, executions, source, commands, targets):
    observed = {}
    for scope in ("workspace", "examples"):
        result = current_results(scope, commands[scope])
        inputs = result["inputs"]
        args = inputs["arguments"]
        features = feature_flags(args)
        root = "." if scope == "workspace" else "examples/mods"
        sources = {t["binary"]: t["path"] for t in targets if t["root"] == root and "binary" in t}
        results = {}
        for binary, name, state in result["selection"]:
            entry = (scope, binary, name)
            key = implementation(table, list(entry), source=source["sha"], historical=False,
                                 platform=result["platform"], features=features, binary_sha256=inputs["binaries"][binary],
                                 cargo=sources.get(binary), group=nextest.group(binary, name, False))
            observed[entry] = key
            # 已核对 JUnit 无漏测、重试或失败。通过仅表示测试器终态。
            results[key] = {"selected": "passed", "ignored": "ignored", "filtered": "filtered"}[state]
        uuid = result["uuid"]
        check(uuid not in executions, "执行 UUID 已使用")
        evidence = dict(result["evidence"], source=source["sha"], base=source["base"],
                        path=".github/workflows/cm-quick.yml", lane="quick", inherited=False,
                        job=source["job"], artifact=source["tests"], scope=scope, platform="linux-x64",
                        host=inputs["environment"]["RUNNER_ARCH"], arch=inputs["environment"]["machine"],
                        execution_mode="native", selection=inputs["selection"], arguments=args,
                        nextest=inputs["nextest"], sha256=result["evidence_sha256"])
        executions[uuid] = dict(evidence=evidence, results=results, new_starts=1)
    return observed


def associate(bindings, files, previous, observed, table):
    linked = defaultdict(list)
    changed = defaultdict(list)
    issues = defaultdict(list)
    helpers = {}
    registered = set()
    for rule in bindings:
        entry = tuple(rule["entry"])
        check(entry not in registered and rule["faults"], f"重复登记或空行为 {entry}")
        registered.add(entry)
        key = observed.get(entry)
        if not key:
            issues["missing"].append(entry)
            continue
        if table[key]["features"] != rule["features"]:
            issues["features_changed"].append(entry)
            continue
        if files.get(rule["assertion"]) != rule["blob"]:
            issues["assertion_changed"].append(entry)
            continue
        origins = {tuple(old) for old in rule.get("previous", [])}
        stale = (origins - previous) | (origins & observed.keys())
        if stale:
            issues["invalid_previous"].append(dict(entry=entry, previous=sorted(stale)))
            continue
        for old in sorted(origins):
            changed[old].append(key)
        for behavior in rule["faults"]:
            linked[behavior].append(key)
        if "helper" in rule:
            helper = observed.get(tuple(rule["helper"]))
            if helper:
                helpers[helper] = key
            else:
                issues["missing_helper"].append(rule["helper"])
    assigned = {key for ids in linked.values() for key in ids}
    for key in observed.values():
        if key not in assigned and key not in helpers:
            issues["unregistered"].append(key)
    for entry in sorted(previous - observed.keys() - changed.keys()):
        issues["unmapped_removal"].append(entry)
    moves = [dict(previous=old, kind="split" if len(ids) > 1 else "renamed", implementations=ids)
             for old, ids in changed.items()]
    return dict(linked), moves, dict(issues), helpers


def examples_of_changes():
    """隔离的关联反例。只在内存中运行，不向真实记录写入测试结果。"""
    old = ("workspace", "first::integration", "original")
    renamed = ("workspace", "second::integration", "renamed")
    split = ("workspace", "second::integration", "second_half")
    unknown = ("workspace", "other", "renamed")
    files = {"src": "new"}
    table = {}
    observed = {e: implementation(table, e, source="current", features=["testing"])
                for e in (renamed, split, unknown)}
    # 名称和断言改动后，不传递旧实现的执行身份。
    base = dict(entry=renamed, previous=[old], features=["testing"], assertion="src",
                blob="new", faults={"behavior": "failure"})

    def test(*rules):
        return associate(rules, files, {old}, observed, table)[:3]

    ids, moves, issues = test(base)
    check(ids == {"behavior": [observed[renamed]]} and moves[0]["kind"] == "renamed"
          and observed[unknown] in issues["unregistered"], "换包改名或同名未登记用例误关联")
    check(implementation(table, renamed, source="current", features=[]) != observed[renamed],
          "变更特性后沿用实现 ID")
    check(feature_flags(["--features", "testing", "-Fextra", "--no-default-features"])
          == ["testing", "extra", "--no-default-features"], "遗漏额外特性")
    ids, moves, issues = test(base, dict(base, entry=split))
    check(ids["behavior"] == [observed[renamed], observed[split]] and moves[0]["kind"] == "split",
          "拆分丢失实现")
    for key, rule in (("invalid_previous", dict(base, previous=[unknown])),
                      ("features_changed", dict(base, features=[])),
                      ("assertion_changed", dict(base, blob="old")),
                      ("missing", dict(base, entry=old))):
        ids, moves, issues = test(rule)
        check(not ids and not moves and key in issues and old in issues["unmapped_removal"],
              f"失效映射未报告 {key}")
    return ["renamed", "split", "features_changed", "assertion_changed", "unregistered",
            "invalid_previous", "unmapped_removal"]


def report():
    registry = load(FIXTURES / "test-links.json")
    check(registry["schema"] == "cm/test-links/1", "不支持的关联表版本")
    frozen = load(FIXTURES / "case-inventory.json")
    behaviors = {key: dict(frozen=state) for state, ids in frozen.items() for key in ids}
    check(len(behaviors) == sum(map(len, frozen.values())) == 411, "冻结 ID 缺失或重名")
    # 取已审计的冻结区间。顺序和内容另由 ci::inventory 校验。
    pending = frozen["pending"]
    for first, last, count, reason in registry["missing_entries"]:
        ids = pending[pending.index(first):pending.index(last) + 1]
        check(len(ids) == count, "待核对入口的历史区间不符 " + first)
        for key in ids:
            behaviors[key]["missing_entry"] = reason
    for rule in registry["bindings"]:
        check(all(rule.get(k) for k in ("stage", "expect", "layer", "dependencies", "trigger", "release")),
              f"行为登记不完整 {rule['entry']}")
        for key in rule["faults"]:
            check(key in behaviors or key.startswith("cm."), "未知冻结 ID " + key)
            behaviors.setdefault(key, dict(frozen=None))

    plans = load(PLAN)
    commands = load(RUST / "commands.json")
    env = os.environ
    check((plans["sha"], plans["run"], plans["attempt"]) ==
          (env["GITHUB_SHA"], env["GITHUB_RUN_ID"], env["GITHUB_RUN_ATTEMPT"]), "计划来源不符")
    source = dict(repository=env["GITHUB_REPOSITORY"], sha=plans["sha"], base=env["CM_LINK_BASE"],
                  workflow=env["GITHUB_WORKFLOW_SHA"], job=env["GITHUB_JOB"],
                  run=plans["run"], attempt=plans["attempt"],
                  plans=artifact("PLANS", 90), tests=artifact("TESTS", 14))
    check(subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == source["sha"],
          "当前检出与执行候选不符")
    files = source_files()
    targets = cargo_targets()
    table, executions = {}, {}
    previous = archive(table, executions, plans)
    observed = observe(table, executions, source, commands, targets)
    linked, moves, issues, helpers = associate(registry["bindings"], files, previous, observed, table)
    for key, behavior in behaviors.items():
        behavior["implementations"] = linked.get(key, [])

    # 非 nextest 入口只有命令级结果或待核查的来源。不伪造 JUnit、作业或实跑。
    unresolved = defaultdict(list)
    for entry, origin in other_entries(files, targets, plans):
        key = implementation(table, entry, source=source["sha"], registration=origin, status="discovered")
        unresolved[entry[0]].append(key)
    issues["discovered_only"] = dict(unresolved)
    issues["pending_review"] = ["behavior", "applicable_platforms", "resources", "trigger", "release"]
    issues["cargo_unmatched"] = [key for key in observed.values() if table[key]["cargo"] is None]
    issues["long_stress"] = "暂无独立长时入口与执行证据。千请求并发用例只覆盖限时压力。"
    issues["unmapped_frozen"] = [k for k, v in behaviors.items() if v["frozen"] and k not in linked]
    return dict(schema=registry["schema"], source=source, history=registry["history"],
                behaviors=behaviors, bindings=registry["bindings"], helpers=helpers, implementations=table,
                executions=executions, campaigns=plans["execution_baseline"]["campaigns"],
                cargo=targets, commands=commands, changes=moves, diagnostics=issues,
                checks=examples_of_changes())


if __name__ == "__main__":
    data = report()
    Path("target/test-links.json").write_text(
        json.dumps(data, ensure_ascii=False, separators=(",", ":")), encoding="utf-8")
    print("关联表检查通过", *data["checks"])
    print("原始执行范围", len(data["executions"]), "当前待登记用例", len(data["diagnostics"].get("unregistered", [])))
