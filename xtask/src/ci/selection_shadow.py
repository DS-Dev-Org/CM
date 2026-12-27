"""从同一批实跑记录核对全量下限。旁路没有缩减和批准权限。"""
from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import author_tiers as author
import extension_tiers
import lanes
import nextest
import smoke
from storage_inventory import CM, PLATFORMS, check, load

FULL = "271b476b9fd194f3cf88adf6024bb7ce9abd0c80"
CONFIG = Path(".config/nextest.toml")
LANES = ("standard", "mbx")


def scope(selection, suites, config, platform):
    # 逐条保留目标和用例名，不能只按测试总数判断。
    tests = {(b, n): (state, nextest.group(b, n, platform.startswith("windows-"))) for b, n, state in selection}
    check(len(tests) == len(selection), "重复用例")
    return dict(tests=tests, suites=sorted(suites), config=config)


def full(data):
    reference = {}
    check(data["schema"] == "cm/selection-reference/1", "未知样本")
    for row in data["workers"]:
        platform, lane = row["platform"], row["lane"]
        key = lane + "/" + platform
        repo = CM + "-build-" + platform + ("-mbx" if lane == "mbx" else "")
        check(row["source"] == FULL and row["repository"] == repo and key not in reference
              and all(job[2] == "success" for job in row["jobs"]) and row["starts"] == 1 and row["retries"] == 0,
              "执行来源或次数不符")
        selection = data["selections"][row["selection"]]
        counts = row["counts"]
        check(nextest.digest(selection) == row["selection"] and row["config"] == nextest.checksum(CONFIG)
              and sum(x[2] == "selected" for x in selection) == counts["passed"]
              and sum(x[2] == "ignored" for x in selection) == counts["ignored"]
              and counts["passed"] + counts["ignored"] == sum(counts.values()) == len(selection),
              "清单、JUnit 终态或执行参数漂移")
        names = [name for name, status, starts, action in row["suites"]
                 if (status, starts, action) == ("passed", 1, "executed")]
        expected = smoke.expand(smoke.FULL, not platform.startswith("windows-"), row["target"])
        check(sorted(names) == sorted(expected) and len(names) == len(row["suites"]), "冒烟范围不符")
        reference[key] = scope(selection, names, row["config"], platform)
    check(set(reference) == {lane + "/" + p for p in PLATFORMS for lane in LANES}
          and len({w["uuid"] for w in data["workers"]}) == 12, "十二库不完整或重复执行")
    return reference


def proposed(reference, workers):
    review = load(HERE / "common_ci/review.json")
    proposal = deepcopy(reference)
    for worker in workers:
        key = worker["lane"] + "/" + worker["platform"]
        tests = proposal[key]["tests"]
        # 主仓集中和代表端只是建议，仍须另证同一输入和等效覆盖。
        for name in review["main"]:
            tests.pop(("xtask::bin/xtask", name), None)
        info = dict(backend=worker["lane"], platform=worker["platform"],
                    environment=dict(host=worker["host"], target=worker["target"],
                                     runner=worker["runner"], container=worker.get("container")))
        tier = author.tier(info, {"author_inputs": ["sdk"]})
        for name in tier["excluded"]:
            tests.pop((author.AUTHOR, name), None)
        tests[author.AUTHOR, "invoke_native"] = ("ignored", "heavy")
        tests[author.AUTHOR, author.RECEIPT] = ("selected", "heavy")
        proposal[key]["suites"].remove("extensions")
        proposal[key]["suites"].extend(extension_tiers.expand(["extensions"], not worker["platform"].startswith("windows-")))
        proposal[key]["suites"].sort()
    return proposal


def compare(reference, proposed):
    changes = {}
    for key in sorted(reference.keys() | proposed.keys()):
        if key not in reference or key not in proposed:
            changes[key] = {"target": "unregistered" if key not in reference else "missing"}
            continue
        old, new = reference[key], proposed[key]
        a, b = old["tests"], new["tests"]
        cases = [[*k, a.get(k), b.get(k)] for k in sorted(a.keys() | b.keys()) if a.get(k) != b.get(k)]
        changed = {k: [old[k], new[k]] for k in ("config", "suites") if old[k] != new[k]}
        if cases or changed:
            changes[key] = dict(changed, tests=cases)
    return dict(differences=changes, use="full" if changes else "same", block_cutover=bool(changes))


def faults(reference):
    evidence = {}
    key = "standard/linux-x64"
    for name in ("assertion", "macos", "timeout", "new-target"):
        copy = deepcopy(reference)
        if name == "assertion":
            del copy[key]["tests"]["codex-modloader-abi::c_layout", "c_header_matches_each_rust_field"]
        elif name == "macos":
            copy = {k: v for k, v in copy.items() if "/macos-" not in k}
        elif name == "timeout":
            old = CONFIG.read_bytes()
            changed = old.replace(b'terminate-after = 10', b'terminate-after = 11')
            check(old != changed, "未改到作者分组时限")
            copy[key]["config"] = hashlib.sha256(changed).hexdigest()
        else:
            copy["standard/new-target"] = copy[key]
        result = compare(reference, copy)
        affected = set(result["differences"])
        expected = ({"standard/new-target"} if name == "new-target" else
                    {k for k in reference if "/macos-" in k} if name == "macos" else {key})
        check(affected == expected and result["block_cutover"] and result["use"] == "full", "漏选未被阻断")
        evidence[name] = result
    check(not compare(reference, deepcopy(reference))["block_cutover"], "等范围误报")
    return evidence


if __name__ == "__main__":
    samples = load(HERE / "fixtures/selection-shadow.json")
    before = full(samples)
    result = compare(before, proposed(before, samples["workers"]))
    check(result["block_cutover"] and len(result["differences"]) == 12, "未识别尚待实证的变化")
    # 历史两组选择由已有的独立 JUnit 终态和 nextest 清单对照重新核准。
    history = lanes.execution_baseline()
    report = dict(schema="cm/selection-shadow/1", base=FULL, workflow=os.environ["GITHUB_WORKFLOW_SHA"],
                  run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"],
                  history=history["totals"], origins=samples["workers"], replay=faults(before),
                  decision=result, dispatches=0)
    Path("target").mkdir(exist_ok=True)
    Path("target/shadow.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
