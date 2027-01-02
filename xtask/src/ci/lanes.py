"""快检只生成计划，比较冻结入口和当前模板。调度仍须重新读取并核验线上入口。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_inventory import CM, PLATFORMS, POLICY, check, digest, load, registry
import warmup

BASE = Path(__file__).with_name("fixtures") / "lane-baseline.json"
MODES = ("auto", "retest", "rebuild", "clean", "cold")


def selection(data, platform):
    index = data["platforms"].index(platform)
    result = [(binary, case, {"s":"selected", "i":"ignored"}[flags[index]])
              for binary, case, flags in data["cases"] if flags[index] != "-"]
    counts = data["tests"][platform]
    check(len({(b, c) for b, c, _ in result}) == len(result)
          and all(sum(state == key for _, _, state in result) == counts[key]
                  for key in ("selected", "ignored")), "原始测试范围不符")
    return result


def execution_baseline():
    data = load(BASE.with_name("execution-baseline.json"))
    runs, cases = data["runs"], data["cases"]
    check(len({(b, n) for b, n, _ in cases}) == len(cases)
          and all(len(flags) == len(runs) and set(flags) <= set("pi-") and flags.strip("-")
                  for _, _, flags in cases),
          "历史 JUnit 用例重复或终态无效")
    scopes = {("quick", "linux-x64", s) for s in ("workspace", "examples")}
    scopes.update(("quick", "windows-x64", s) for s in ("abi", "sdk", "runtime", "examples"))
    scopes.update((lane, p, "worker") for lane in ("standard", "mbx") for p in PLATFORMS)
    expected = {(sample, *scope) for sample in ("original", "baseline") for scope in scopes}
    check({(r["sample"], r["lane"], r["platform"], r["scope"]) for r in runs} == expected
          and len({r["uuid"] for r in runs}) == len(runs) == len(expected), "历史执行范围缺失或重用")

    results = {}
    for index, run in enumerate(runs):
        sample, lane, platform = run["sample"], run["lane"], run["platform"]
        campaign = data["campaigns"][sample]
        producer = campaign["lanes"]["standard"]["producer"]
        repo = CM if lane == "quick" else f"{CM}-build-{platform}" + ("-mbx" if lane == "mbx" else "")
        check(run["repository"] == repo and run["inherited"] == (lane == "standard")
              and run["source"] == (producer["merge"] if run["inherited"] else campaign["source"])
              and producer["head"] == campaign["source"]
              and all(run[k] for k in ("job", "attempt", "artifact", "digest", "workflow", "junit", "uuid"))
              and (lane != "quick" or run["run"] == campaign["quick"])
              and run["list_exit"] == run["exit"] == 0 and run["starts"] == 1,
              f"历史来源或启动记录不符 {run['run']}")
        # 从 JUnit 终态反推选择，与 nextest list 留存的独立摘要对照。
        passed = {(b, n) for b, n, flags in cases if flags[index] == "p"}
        ignored = {(b, n) for b, n, flags in cases if flags[index] == "i"}
        plan = sorted((b, n, "selected" if (b, n) in passed else "ignored") for b, n in passed | ignored)
        check(digest(plan) == run["selection"] and len(passed) == run["passed"]
              and len(ignored) == run["ignored"], f"发现清单与实际执行不符 {run['run']}")
        group = results.setdefault(f"{sample}-{lane}", dict(starts=0, inherited=0, passed=0, ignored=0, sets=[]))
        if run["inherited"]:
            group["inherited"] += 1
            continue
        group["starts"] += 1
        group["passed"] += len(passed)
        group["ignored"] += len(ignored)
        group["sets"].append(passed)

    for group in results.values():
        sets = group.pop("sets")
        if sets:
            common = set.intersection(*sets)
            group["unique"] = len(set.union(*sets))
            group["common"] = len(common)
            group["common_ci"] = sum(b == "xtask::bin/xtask" and n.startswith("ci::") for b, n in common)
    old = results["original-mbx"]
    check([old[k] for k in ("passed", "ignored", "unique", "common", "common_ci")]
          == [1394, 56, 243, 225, 59], "原始六端执行计数变化")
    return dict(campaigns=data["campaigns"], runs=runs, totals=results)


def inventory(xtask):
    data = load(BASE)
    bindings = {row["repository_id"]:row for row in json.loads(os.environ["CM_LANE_BINDINGS"])}
    registered = {k:v for k,v in registry(load(POLICY)).items() if v["backend"] in ("standard", "mbx")}
    check(len(bindings) == len(registered) == len(data["workers"]) == 12, "构建库清单不完整")
    directory = Path("target/ci-lane-templates")
    directory.mkdir(parents=True,exist_ok=False)
    report = dict(baseline=data["controller"], scope=data["scope"], suites=data["suites"],
                  sha=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                  attempt=os.environ["GITHUB_RUN_ATTEMPT"], workers=[], budgets=warmup.inventory_replay())
    rows = ["## 双路计划核对", "", f"冻结入口 {data['controller']}，测试范围 {data['scope']}。仅列计划，不派发。",
            "", "|平台|流水线|原 main|原 ci-test|候选入口差异|原测试选中 / 忽略|手动模式|包用途|",
            "|---|---|---|---|---|---:|---|---|"]
    for platform, kind, rid, main, production, test, readonly in data["workers"]:
        repo = registered.pop(rid)
        binding = bindings.pop(rid)
        check((platform, kind) == (repo["platform"], repo["backend"]), "构建库身份不符")
        entry = dict(repo, original={}, current={}, changes=[], tests=data["tests"][platform],
                     modes={}, binding=binding)
        selection(data, platform)
        for branch, sha, template in (("main",main,production), ("ci-test",test,readonly)):
            args = [xtask, "ci", "render-shell", CM, platform, kind]
            if branch == "ci-test":
                args.append("--test")
            rendered = subprocess.check_output(args)
            digest = hashlib.sha256(rendered).hexdigest()
            (directory / f"{rid}-{branch}.yml").write_bytes(rendered)
            entry["original"][branch] = dict(sha=sha, sha256=template)
            entry["current"][branch] = digest
            if digest != template:
                entry["changes"].append(branch)
        tool = json.dumps(binding["tool"], separators=(",", ":")).encode()
        check(binding["tool_identity_sha256"] == hashlib.sha256(tool).hexdigest()
              and binding["project"] == CM and binding["task"] == "manual"
              and binding["builder"] == "cargo" and binding["cache"] == ("mbx" if kind == "mbx" else "sccache")
              and binding["pipeline"] == kind and binding["platform"] == platform
              and binding["path"] == data["entry"] and binding["branch"] == "ci-test"
              and binding["repository"] == repo["name"] and binding["cache_write"] is False
              and binding["template_sha256"] == entry["current"]["ci-test"], "手动目标绑定不符")
        entry["original"].update(push="shared" if kind == "standard" else "full",
                                 manual=list(MODES if kind == "standard" else MODES[2:]),
                                 package="正式" if kind == "standard" else "实验", summary="both")
        request = dict(purpose="manual", source=dict(repository=CM, sha=report["sha"], pr=None,
                       base_ref=None, base_sha=None, head_sha=None),
                       dispatch=dict(sha=report["sha"],run_id=int(report["run"]),attempt=int(report["attempt"])),
                       stages=["setup","compile","test","smoke","report"], suites=data["suites"], worker_sha=test)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"request.json"
            for mode in MODES:
                path.write_text(json.dumps(dict(request, reuse=mode)))
                cmd = [xtask, "ci", "dispatch-plan", platform, kind, "--test", path]
                result = subprocess.run(cmd, capture_output=True, check=False)
                result.check_returncode()
                plan = json.loads(result.stdout)
                check(plan["worker"] == dict(repository=repo["name"], branch="ci-test", sha=test,
                      sha256=entry["current"]["ci-test"], path=data["entry"]) and plan["reuse"] == mode
                      and plan["cache"]["write"] is False and plan["suites"] == data["suites"]
                      and plan["pipeline"] == kind and plan["platform"] == platform, "手动计划不匹配")
                entry["modes"][mode] = hashlib.sha256(result.stdout).hexdigest()
                entry["environment"] = plan["environment"]
                entry["toolchain"] = plan["toolchain"]
                entry["version"] = plan["mbx"]["version"] if plan["mbx"] else plan["sccache_version"]
                check(binding["environment"] == entry["environment"]
                      and binding["tool"]["version"] == entry["version"], "工具或架构漂移")
        report["workers"].append(entry)
        rows.append(f"|{platform}|{kind}|{main[:8]}|{test[:8]}|{', '.join(entry['changes']) or '无'}|"
                    f"{entry['tests']['selected']} / {entry['tests']['ignored']}|"
                    f"{', '.join(entry['modes'])}|{entry['original']['package']}|")
    check(not registered, "遗漏已登记目标")
    report["execution_baseline"] = execution_baseline()
    rows.extend(["", "## 历史 Rust 测试对照", "", "每次 nextest 进程计一次启动。继承按范围计，不重复统计用例。",
                 "", "| 样本与入口 | 启动 | 继承 | 通过 | 忽略 |", "|---|---:|---:|---:|---:|"])
    for group, totals in report["execution_baseline"]["totals"].items():
        rows.append(f"| {group} | {totals['starts']} | {totals['inherited']} | {totals['passed']} | {totals['ignored']} |")
    summary = "\n".join(rows)
    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
        print(summary, file=stream)
    Path("target/ci-lanes.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    inventory(sys.argv[1])
