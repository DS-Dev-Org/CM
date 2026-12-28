"""用固定的手动实跑原件回放三种事件。没有定时器、调度或发版权限。"""
from copy import deepcopy
import json
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import execution
import smoke
from storage_inventory import CM, PLATFORMS, check, load

OLD = "271b476b9fd194f3cf88adf6024bb7ce9abd0c80"
CANDIDATE = "c2814a93527add2a45bce8b3f07f26730bffe93e"


def check_campaign(name, packet, seen, uuids):
    release = name == "release"
    source = CANDIDATE if release else OLD
    mode = "retest" if name == "weekly" else "cold"
    check(packet["source"] == source, "事件来源")
    check(len(packet["rows"]) == 6 and {w["platform"] for w in packet["rows"]} == PLATFORMS, "事件平台")
    output = {}
    for row in packet["rows"]:
        p = row["platform"]
        check(row["source"] == source and row["repository"] == CM + "-build-" + p
              and row["lane"] == "standard" and row["mode"] == mode
              and row["workflow"] == ".github/workflows/build.yml", "来源或模式")
        identity = row["repository"], row["run"], row["attempt"]
        check(identity not in seen and row["uuid"] not in uuids, "执行身份复用")
        seen.add(identity)
        uuids.add(row["uuid"])
        check(row["jobs"] and all(j[2] == "success" for j in row["jobs"]) and row["starts"] == 1
              and row["retries"] == 0 and row["counts"]["passed"] > 0 and sum(row["counts"].values()) ==
              row["counts"]["passed"] + row["counts"]["ignored"] and not row["cache"]["write"], "测试终态")
        expected = smoke.expand(smoke.FULL, not p.startswith("windows-"), row["target"])
        check(sorted(row["suites"]) == sorted([[case, "passed", 1, "executed"] for case in expected]), "全量冒烟")
        controls = execution.author_validation(dict(platform=p, reuse=mode,
                    line="release/fixture" if release else "main"), {})
        check("rust" in controls["force"] and controls["release"] == release
              and (p != "linux-x64" or "cli" in controls["force"]), "作者义务")
        if mode == "cold":
            check(row["cache"]["compiler"] == row["cache"]["dependencies"] == "skipped"
                  and row["cache"]["reason"] == "cold start" and row["author"] == "cold"
                  and row["restore"] == {"deps": "miss", "sccache": "miss"}
                  and row["compiled"] > 0 and row["recovered"] == 0, "冷测含恢复")
        output[p] = dict(execution=identity, uuid=row["uuid"], junit=row["junit"], artifact=row["artifact"],
                         suites=expected, author=controls, counts=row["counts"], selection=row["selection"],
                         config=row["config"])
    return output


def recovery(known, reduced, failed, fixed, rechecked):
    missed = sorted(known - reduced)
    pause = bool(missed) and (not fixed or not rechecked or known != rechecked)
    return dict(omitted=missed, regression=sorted(failed), pause=pause,
                fallback=sorted(known) if pause else [], block=bool(failed) or pause)


def inject(packets):
    results = {}
    cold = "release" if "release" in packets else "monthly"
    for fault in ("monthly-for-release", "same-source-reuse", "warm", "missing", "skip", "inherited", "omitted"):
        changed = deepcopy(packets)
        if fault == "monthly-for-release":
            changed["release"] = changed["monthly"]
        if fault == "same-source-reuse":
            changed["monthly"]["rows"][0]["uuid"] = changed["weekly"]["rows"][0]["uuid"]
        if fault == "warm":
            changed["monthly"]["rows"][0]["restore"]["deps"] = "exact"
        if fault == "missing":
            changed[cold]["rows"].pop()
        if fault == "skip":
            changed["weekly"]["rows"][0]["counts"]["unrun"] = 1
        if fault == "inherited":
            changed[cold]["rows"][0]["suites"][0][3] = "reused"
        if fault == "omitted":
            changed[cold]["rows"][0]["counts"]["passed"] -= 1
        try:
            check_all(changed)
        except ValueError as exc:
            results[fault] = str(exc)
        else:
            raise AssertionError(fault)
    check(results == {"monthly-for-release": "事件来源", "same-source-reuse": "执行身份复用",
                      "warm": "冷测含恢复", "missing": "事件平台", "skip": "测试终态",
                      "inherited": "全量冒烟", "omitted": "工作区范围漂移"}, "误命中拒绝")
    if "release" in packets:
        # 同源月度记录已占用一个标识。分别验证运行身份和 UUID，避免由提交差异提前拦截。
        row = packets["release"]["rows"][0]
        identity = row["repository"], row["run"], row["attempt"]
        for key, seen, uuids in (("claimed-run", {identity}, set()), ("claimed-uuid", set(), {row["uuid"]})):
            try:
                check_campaign("release", packets["release"], seen, uuids)
            except ValueError as exc:
                check(str(exc) == "执行身份复用", key)
                results[key] = str(exc)
            else:
                raise AssertionError(key)
    known = {"cm.sdk.instances/" + platform for platform in PLATFORMS}
    missing = {"cm.sdk.instances/macos-x64"}
    reduced = known - missing
    timeline = [recovery(known, reduced, missing, False, set()),
                recovery(known, reduced, set(), True, reduced),
                recovery(known, reduced, missing, True, known),
                recovery(known, reduced, set(), True, known)]
    check([row["block"] for row in timeline] == [True, True, True, False]
          and timeline[0]["pause"] and set(timeline[0]["fallback"]) == known
          and timeline[1]["pause"] and timeline[0]["omitted"] == sorted(missing), "未冻结缩减或过早恢复")
    return dict(rejections=results, sdk_replay=timeline)


def check_all(packets):
    seen, uuids = set(), set()
    rows = {k: check_campaign(k, packets[k], seen, uuids) for k in ("weekly", "monthly")}
    if "release" in packets:
        rows["release"] = check_campaign("release", packets["release"], seen, uuids)
    check(len(uuids) == len(seen) == 6 * len(rows), "执行编号")
    # 发行修订只改了容器内的列表断言。首轮工作区确定范围，不能抵扣本次运行。
    for event in rows.keys() - {"weekly"}:
        reference = rows["weekly"] if event == "monthly" else packets["rust_reference"]
        for platform, actual in rows[event].items():
            check(all(actual[k] == reference[platform][k] for k in ("config", "selection", "counts")),
                  "工作区范围漂移")
    return rows


if __name__ == "__main__":
    name = os.environ["CAMPAIGN"]
    packets = load(HERE / "fixtures/test-campaigns.json")
    check(name in ("weekly", "monthly", "release") and name in packets, "缺少本次事件实跑")
    check(packets["schema"] == "cm/campaigns/1", "未知事件")
    fuzz = Path(".github/workflows/cm-fuzz.yml").read_text()
    check("cron: '27 2 * * *'" in fuzz and "cargo xtask ci fuzz" in fuzz, "每晚 fuzz 被删")
    targets = sorted(p.stem for p in Path("fuzz/fuzz_targets").glob("*.rs"))
    check(set(targets) >= {"cm_set", "elf", "manifest", "toml", "zip"}, "遗漏 fuzz 目标")
    data = dict(schema="cm/campaign-result/1", event=name, source=packets[name]["source"],
                run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"],
                workflow=os.environ["GITHUB_WORKFLOW_SHA"], evidence=check_all(packets)[name],
                faults=inject(packets), nightly=targets, scheduled=False, published=False)
    Path("target").mkdir(exist_ok=True)
    Path("target/campaign.json").write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
