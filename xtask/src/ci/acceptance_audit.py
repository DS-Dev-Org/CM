"""只读核对原交付及新旧选择。未能映射的断言一律保留。"""
import json
import os
from pathlib import Path
import subprocess
import sys
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import delivery
import nextest
from storage_inventory import CM, PLATFORMS, check

BASE = "271b476b9fd194f3cf88adf6024bb7ce9abd0c80"
CURRENT = "7867c3cbeebe5842245a2896cf8720fb633d3885"
MERGE = "33ad1855e2046f55f3fb3b4d66ae2afa59e276d8"
PINS = {
    17973283868: "4b622c36dcf64ba6a48d1bbfc62743a9c985c0825ff112f21162be870bb35632",
    17976790042: "3ea643753c432c88fd9cd0656f91df35771e800c870571ce9be75e10f2dfab81",
    17976011266: "ad274b9fb7c3b703bcc9e5fa5770e77e1b32ffc8b2c5bfd6a80036be85a85e61",
    17975414539: "7c9a8699768927ad8ff49d76209bfdf738a1b777d6878d71da1f0482f0185512",
    18004698220: "82c1385e2861b6924a5d2b199b0e855350ee599951bf015789e1b479083e3d41",
    18005000217: "443fffa4b029d3998fbdbb108a2cc2b39e8d67bddf53f8c06d6bfa66248acbff",
    18004068110: "275bce3cbfb7ed5a2d729098f85b46525f86bb40e669fbbb4f3f1ab38c20e635",
    17833262003: "d36914150d46f6261fe61ad6e2413c5f80d55cd836c0b867df38fa569b72cefd",
}


def load(oid, filename):
    path = Path("target") / f"{oid}.zip"
    check(nextest.checksum(path) == PINS[oid], "输入被替换")
    with zipfile.ZipFile(path) as bundle:
        return json.loads(bundle.read(filename))


def accepted():
    result = load(17973283868, "ci-test-runs.json")
    source = result["batch"]["candidate"]["source"]
    check(source["pr"] == 97 and source["sha"] == MERGE and result["batch"]["candidate"]["authorized"]
          and result["quick_result"] == result["decision"] == "success", "PR 身份")
    receipt = {}
    for row in result["results"]:
        plan, raw = row["plan"], row["report"]
        check(row["verified"] and raw["required_stages_passed"] and plan["purpose"] == "pr"
              and plan["source"] == source and plan["pipeline"] == "standard" and plan["worker"]["branch"] == "ci-test"
              and raw["cache_write"] is False and plan["cache"]["write"] is False
              and "package" not in plan["stages"], "PR 越权或漏验")
        receipt[plan["platform"]] = dict(run=raw["run_id"], attempt=raw["attempt"], worker=raw["worker"]["sha"],
                                        verified=True, scope=plan["suites"], write=False)
    check(receipt.keys() == PLATFORMS and len(result["results"]) == 6, "PR 平台")
    return dict(dispatch=result["batch"]["dispatch"], source=source, workers=receipt)


def delivery_review():
    lanes = load(17976790042, "ci-lane-results.json")
    head = lanes["origin"]
    check(head["repository"] == CM and head["sha"] == head["workflow_sha"] == BASE
          and head["event_name"] == "push" and head["ref"] == "refs/heads/main", "主线来源")
    matrix = {}
    for lane, oid in (("standard", 17976011266), ("mbx", 17975414539)):
        data = load(oid, "ci-main-results.json")
        check(lanes["lanes"][lane]["origin"] == head and lanes["lanes"][lane]["status"] == "success"
              and data["dispatch"]["run_id"] == int(head["run_id"]) and data["dispatch"]["sha"] == BASE,
              "流水线来源")
        tests = data["flow"]["results"]
        check(len(tests) == 6 and {r["plan"]["platform"] for r in tests} == PLATFORMS
              and data["deliveries"].keys() == PLATFORMS, "交付目标不完整")
        for row in tests:
            p = row["plan"]
            platform = p["platform"]
            receipt = data["deliveries"][platform]
            plan = receipt["plan"]
            check(row["verified"] and p["source"]["sha"] == BASE and p["pipeline"] == lane
                  and not p["cache"]["write"] and receipt["verified"] and not plan["cache"]["write"]
                  and plan["stages"] == ["package", "report"] and plan["pipeline"] == lane
                  and plan["platform"] == platform and set(plan["evidence"]) == delivery.required(platform),
                  "来源、验收或交付入口不符")
            if lane == "standard":
                check(plan["source"]["sha"] == BASE and not receipt.get("reused"), "标准包未绑定提交")
            else:
                check(plan["experiment"]["purpose"] == "verification-only", "实验包不得作为正式包")
            matrix[lane + "/" + platform] = dict(run=receipt["id"], attempt=receipt["attempt"],
                source=plan["source"]["sha"], write=False, inherited=bool(receipt.get("reused")),
                evidence=sorted(plan["evidence"]), artifact=receipt["package"]["id"])
    return dict(origin=head, targets=matrix)


def inventory():
    old = load(18005000217, "test-links.json")
    current = load(18004698220, "test-links.json")
    shadow = load(18004068110, "shadow.json")
    check(current["source"]["sha"] == CURRENT and shadow["base"] == BASE and shadow["decision"]["block_cutover"]
          and len(shadow["decision"]["differences"]) == 12, "丢失全量下限")

    def pending(report):
        return {tuple(report["implementations"][k]["entry"]): k for k in report["diagnostics"]["unregistered"]}

    before, after = pending(old), pending(current)
    new = {}
    for binary, name, behavior, path, blob in (
            ("cm-runtime::state", "rejects_skipped_or_incomplete_helper", "cm.runtime.receipt-rejection",
             "crates/cm-runtime/tests/state.rs", "fe27339a3f5238b2267d30bca46c3a45825339fd"),
            ("xtask::bin/xtask", "ci::build::recipe::host::tests::host_epoch_follows_the_pin_instead_of_patch_replay",
             "cm.host.pinned-epoch", "xtask/src/ci/build/recipe/host.rs", "18e411c2f1a26cd8c09561cbaaee24e3fae14782")):
        entry = ("workspace", binary, name)
        key = after[entry]
        check(subprocess.check_output(["git", "rev-parse", CURRENT + ":" + path], text=True).strip() == blob,
              "新增断言来源")
        execution, = [uid for uid, run in current["executions"].items()
                      if run["new_starts"] and run["results"].get(key) == "passed"]
        new[behavior] = dict(implementation=key, entry=entry, file=path, blob=blob, uuid=execution,
                             status="review", keep=True)
    check(set(before) <= set(after) and len(after) - len(before) == len(new), "未解释实现差异")
    history = {key: row for key, row in current["behaviors"].items() if row["frozen"] is not None}
    check(len(history) == 411 and not current["diagnostics"]["cargo_unmatched"], "历史清单或 Cargo 入口")
    fault = load(17833262003, "fault-coverage.json")
    check(fault["verified"] and len(fault["cases"]) == 16, "缺故障原件")
    return dict(new=new, retained=sorted(after), original=history,
                pending=current["diagnostics"]["unmapped_frozen"], additions=sorted(set(after) - set(before)),
                gaps=current["diagnostics"]["long_stress"],
                faults=[[c["family"], c["input"], c["fault"], [e["result"] for e in c["executions"]]]
                        for c in fault["cases"]], cutover=False)


if __name__ == "__main__":
    data = dict(schema="cm/acceptance-audit/1", current=CURRENT, source=PINS,
                workflow=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                pr=accepted(), main=delivery_review(), audit=inventory())
    Path("target/acceptance-audit.json").write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n")
