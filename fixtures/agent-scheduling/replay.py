"""回放脱敏调度夹具，记录决定和理由。"""

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile
from threading import Barrier, Lock


def check(report, task, case, actual, expected, **evidence):
    report["cases"].append(dict(task=task, case=case, actual=actual, expected=expected, **evidence))
    assert actual == expected, (task, case, actual, expected)


def admit(limits, active, *, useful="", conflicts=(), inputs=True, ci=True, runtime=3, authorized=0):
    if conflicts:
        return "写入冲突"
    if not inputs or not ci:
        return "输入或验收路径未就绪"
    requested = active + 1
    if requested > max(limits["active_temporary"], authorized):
        return "超过三个须用户授权"
    if requested > runtime:
        return "执行环境名额不足"
    if requested >= limits["active_independent"] and not useful:
        return "缺少独立收益或审查需求"
    return "主代理" if requested == limits["active_default"] else useful


def overlap(root, first, second):
    def canonical(name):
        parts = (root / name).resolve().relative_to(root.resolve()).parts
        return tuple(part.casefold() for part in parts) if os.name == "nt" else parts

    first, second = canonical(first), canonical(second)
    shared_length = min(len(first), len(second))
    return first[:shared_length] == second[:shared_length]


def windows_cases(report, limits, directory):
    output = directory / "Output"
    output.mkdir()
    (output / "item.json").touch()
    alias = directory / "Alias"
    subprocess.run(
        ["cmd.exe", "/d", "/c", "mklink", "/J", str(alias), str(output)],
        check=True, capture_output=True,
    )
    assert alias.samefile(output)
    owner_path = "Output/item.json"
    for label, request in [
        ("大小写和分隔符", r"output\ITEM.JSON"),
        ("真实目录联接点", "Alias/item.json"),
        ("父目录范围", "Output"),
    ]:
        conflicts = [owner_path] if overlap(directory, owner_path, request) else []
        check(report, "1.4", label, admit(limits, 2, conflicts=conflicts),
              "写入冲突", request=request, overlaps=conflicts, owner="writer-A")
    shared = {"catalog-v1"} & {"catalog-v1", "report-v1"}
    check(report, "1.4", "公共接口", admit(limits, 2, conflicts=shared),
          "写入冲突", interfaces=sorted(shared), owner="writer-A")
    distinct = ["Output-b/item.json", "Alias/extra.json"]
    check(report, "1.4", "无关生成物可继续", [overlap(directory, owner_path, path) for path in distinct],
          [False, False], paths=distinct)
    check(report, "1.4", "无关第三项", admit(limits, 2, useful="解开报告依赖"), "解开报告依赖")


def reserve(limits, records, name, purpose, *, lightweight=False):
    if lightweight:
        return "轻量可继续"
    heavy = {key: kind for key, kind, stage in records if stage in {"reserved", "auto", "dispatched", "running"}}
    waiting = {key: kind for key, kind, stage in records if stage == "waiting" and key not in heavy}
    if name in heavy:
        return "同批复用"
    maintenance_space = limits["heavy_batches"] - limits["product_reserve"]
    maintenance_room = list(heavy.values()).count("maintenance") < maintenance_space
    if len(heavy) < limits["heavy_batches"] and (purpose == "product" or maintenance_room):
        if name not in waiting and any(kind == "product" or maintenance_room for kind in waiting.values()):
            return "已有积压优先"
        return "重型预留"
    if name in waiting:
        return "原批仍待验"
    return "待验预留" if len(waiting) < limits["awaiting_heavy_batches"] else "待验已满"


def capacity_cases(report, limits):
    couple = [("one", "maintenance", "running"), ("two", "product", "auto")]
    duplicate = [("one", "maintenance", "reserved"), ("one", "maintenance", "dispatched")]
    check(report, "1.3", "自动触发占重型席位", reserve(limits, couple, "three", "product"), "待验预留")
    check(report, "1.3", "同一批的预留、派发和运行去重",
          reserve(limits, [couple[0], *duplicate], "two", "product"), "重型预留")
    check(report, "1.3", "同一批请求未重复入队",
          reserve(limits, couple + duplicate, "one", "maintenance"), "同批复用")
    check(report, "1.3", "保留产品席位", reserve(limits, couple[:1], "three", "maintenance"), "待验预留")
    check(report, "1.3", "产品使用预留", reserve(limits, couple[:1], "two", "product"), "重型预留")

    records = couple.copy()
    together, write_lock = Barrier(2), Lock()

    def claim(name):
        together.wait(timeout=10)
        with write_lock:
            decision = reserve(limits, records, name, "maintenance")
            if decision == "待验预留":
                records.append((name, "maintenance", "waiting"))
        return decision

    with ThreadPoolExecutor(2) as pool:
        decisions = sorted(pool.map(claim, ("potential-A", "potential-B")))
    check(report, "1.3", "并发开发只保留一批待验", decisions, sorted(["待验预留", "待验已满"]),
          reservations=[key for key, _, stage in records if stage == "waiting"])
    backlog = [(f"waiting-{index}", "maintenance", "waiting") for index in range(4)]
    records = couple + backlog
    check(report, "1.3", "四批积压保留", reserve(limits, records, "new", "maintenance"), "待验已满",
          waiting=[key for key, _, stage in records if stage == "waiting"])
    check(report, "1.3", "积压里的原批保留", reserve(limits, records, "waiting-0", "maintenance"), "原批仍待验")
    check(report, "1.3", "已有积压可转入释放的重型位",
          reserve(limits, [couple[1], *backlog], "waiting-0", "maintenance"), "重型预留")
    check(report, "1.3", "名额释放后已有积压优先",
          reserve(limits, [couple[1], *backlog], "new", "maintenance"), "已有积压优先")
    check(report, "1.3", "轻量任务不消耗预留",
          reserve(limits, records, "report", "maintenance", lightweight=True), "轻量可继续")
    active_integrations = ["verified-group"]
    check(report, "1.3", "第二批集成排队",
          len(active_integrations) < limits["integration_batches"], False, active=active_integrations)


def handoff(policy, task, *, owner=None, parent_history=None):
    if owner:
        return dict(task=task, action="续接", owner=owner, extra_summary_calls=0, model=policy["model"])
    context = policy["inherit"] if parent_history else policy["fresh"]
    return dict(task=task, action="派发", fork_turns=context, reason=parent_history,
                extra_summary_calls=0, model=policy["model"])


def review_stage(high_risk, ci, binding, early=None):
    if high_risk and early != binding:
        return "独立早审"
    return {"passed": "集中独审", "failed": "返修", "pending": "待 CI"}[ci]


def review_identity(author, reviewer, *, delegated=True, handed_off=True):
    if not handed_off:
        return "待审：作者尚未交接"
    if not delegated or not reviewer:
        return "待审：无独立身份"
    return "待审：作者不能自审" if author == reviewer else "独立审查"


def approval(current, review, consent, ci):
    if ci != "passed":
        return "CI 未通过"
    if review != current:
        return "独审已失效"
    return "批准匹配" if consent == current else "等待当前候选的人工批准"


def review_cases(report, policy):
    model = "GPT-6.3 Astra Max"
    check(report, "2.1", "无关任务使用 Fresh",
          handoff(policy, "B"), dict(task="B", action="派发", fork_turns="none", reason=None,
                                      extra_summary_calls=0, model=model))
    check(report, "2.1", "返修续接原执行者",
          handoff(policy, "A", owner="writer-A"),
          dict(task="A", action="续接", owner="writer-A", extra_summary_calls=0, model=model))
    check(report, "2.1", "继承父历史附理由",
          handoff(policy, "A", parent_history="需复核父会话的原始交互证据"),
          dict(task="A", action="派发", fork_turns="all", reason="需复核父会话的原始交互证据",
               extra_summary_calls=0, model=model))

    tested = ("base-A", "head-A", "merge-A")
    repaired = ("base-A", "head-B", "merge-B")
    check(report, "2.2", "普通候选首轮失败", review_stage(False, "failed", tested), "返修",
          failed_evidence="first-failure", ci_owner="主代理")
    check(report, "2.2", "普通候选通过后独审",
          review_stage(False, "passed", repaired), "集中独审", prior_failure="first-failure")
    check(report, "2.2", "高风险在 CI 前早审",
          review_stage(True, "pending", repaired), "独立早审")
    check(report, "2.2", "高风险 CI 后复核",
          review_stage(True, "passed", repaired, early=repaired), "集中独审")
    check(report, "2.2", "匹配同一受测结果的独审与人工批准",
          approval(tested, tested, tested, "passed"), "批准匹配")
    for label, current in [
        ("候选返修", repaired),
        ("基线前移", ("base-B", "head-A", "merge-A")),
        ("实际受测结果变化", ("base-A", "head-A", "merge-C")),
    ]:
        check(report, "2.2", label,
              approval(current, tested, tested, "passed"), "独审已失效", prior=tested, current=current)
        check(report, "2.2", label + "原人工批准失效",
              approval(current, current, tested, "passed"), "等待当前候选的人工批准")
        check(report, "2.2", label + "重审早期范围",
              review_stage(True, "passed", current, early=tested), "独立早审")

    check(report, "2.3", "单名额时作者仍持有执行权",
          review_identity("writer-A", "reviewer", handed_off=False), "待审：作者尚未交接")
    check(report, "2.3", "作者交接后拒绝自审",
          review_identity("writer-A", "writer-A"), "待审：作者不能自审")
    check(report, "2.3", "无法委派仍待审",
          review_identity("writer-A", "reviewer", delegated=False), "待审：无独立身份")
    check(report, "2.3", "无 CSA 独立串行早审和复核", [
        review_identity("writer-A", "reviewer"), review_stage(True, "pending", tested),
        review_identity("writer-A", "reviewer"), review_stage(True, "passed", tested, early=tested),
    ], ["独立审查", "独立早审", "独立审查", "集中独审"], active_each_stage=1, csa_enabled=False)


def switch(state, revision, version, *, resume, reconciled, hosted_evidence):
    if state["revision"] != revision:
        return "修订号已变"
    if not resume or not reconciled or not hosted_evidence:
        return "等待恢复授权、对账或证据"
    state.update(policy=version, revision=revision + 1)
    return "切换策略"


def recovery_cases(report, legacy, candidate):
    phases = ["主代理", "开发一", "开发二", "开发三", "CI 协调", "独立审查"]
    assert 1 + legacy["limits"]["agents"] == len(phases)
    state = dict(mode="paused", reconcile_required=True, revision=12, policy=legacy["version"],
                 active=phases, pending={"task": "A", "owner": "开发一", "paths": ["old/result.json"]},
                 batches=["running-1"], evidence=["first-failure"], historical=["pause"])
    check(report, "3.1", "暂停时不切换", switch(
        state, 12, candidate["version"], resume=False, reconciled=False, hosted_evidence=True,
    ), "等待恢复授权、对账或证据", paused=deepcopy(state))
    state.update(mode="reconciling", active=phases[:4], evidence=[*state["evidence"], "run-receipt"], revision=13)
    current = deepcopy({key: state[key] for key in ("pending", "batches", "evidence", "historical")})
    check(report, "3.1", "拒绝覆盖对账的新回执", switch(
        state, 12, candidate["version"], resume=True, reconciled=True, hosted_evidence=True,
    ), "修订号已变")
    check(report, "3.1", "完成对账后更新策略", switch(
        state, 13, candidate["version"], resume=True, reconciled=True, hosted_evidence=True,
    ), "切换策略", active=state["active"], **current)
    assert state["policy"] == candidate["version"]
    limits = candidate["limits"]
    check(report, "3.1", "超出新上限先安全交接", admit(limits, len(state["active"]), useful="独立开发"),
          "超过三个须用户授权", active=state["active"], owner=state["pending"]["owner"])
    state.update(active=phases[:1], mode="running", reconcile_required=False, revision=15)
    priority = {kind: rank for rank, kind in enumerate(("正式故障", "阻塞独审", "普通开发"))}
    candidates = ["普通开发", "正式故障", "阻塞独审"]
    check(report, "3.1", "恢复后故障优先",
          min(candidates, key=priority.__getitem__), "正式故障", active=state["active"])
    current["evidence"].append("after-switch")
    state["evidence"].append("after-switch")
    state["revision"] += 1
    check(report, "3.1", "只回退版本且拒绝旧修订", [
        switch(state, 15, legacy["version"], resume=True, reconciled=True, hosted_evidence=True),
        switch(state, 16, legacy["version"], resume=True, reconciled=True, hosted_evidence=True),
        state["policy"], {key: state[key] for key in current},
    ], ["修订号已变", "切换策略", legacy["version"], current])


def run(report, data, directory, windows):
    legacy, candidate = data["baseline"], data["candidate"]
    limits = candidate["limits"]
    check(report, "1.2", "依赖表改成候选列表", candidate["first_wave"], "ready_candidates")
    check(report, "1.2", "名额与既有验收容量", limits, dict(
        active_default=1, active_independent=2, active_temporary=3, heavy_batches=2,
        product_reserve=1, awaiting_heavy_batches=1, integration_batches=1,
        prs_per_batch=3, unmerged_depth=2, repair_rounds=2,
    ))
    assert candidate["version"] == legacy["version"] + 1
    assert all(legacy["limits"][key] == limits[key] for key in
               ("heavy_batches", "product_reserve", "integration_batches", "prs_per_batch", "unmerged_depth", "repair_rounds"))
    if windows:
        windows_cases(report, limits, directory)
        return
    assert all(f"`{key}`" in data["skill"] for key in (
        "active_default", "active_independent", "active_temporary", "heavy_batches",
        "product_reserve", "awaiting_heavy_batches", "integration_batches",
    ))
    fresh, inherit = re.findall(r'fork_turns="([^"]+)"', data["skill"])
    model, = re.findall(r"GPT-[\d.]+ [A-Za-z ]+", data["skill"])
    assert "禁止为摘要、轮询或状态同步另发模型调用" in data["skill"]
    check(report, "1.2", "单任务由主代理推进", admit(limits, 0), "主代理")
    check(report, "1.2", "没有独立收益时不追加", admit(limits, 1), "缺少独立收益或审查需求")
    check(report, "1.2", "第二项有独立收益", admit(limits, 1, useful="平行整理平台证据"), "平行整理平台证据")
    check(report, "1.2", "第三项冲突", admit(limits, 2, useful="候选", conflicts=["shared"]), "写入冲突")
    check(report, "1.2", "第三项无验收路径", admit(limits, 2, useful="候选", ci=False), "输入或验收路径未就绪")
    check(report, "1.2", "第三项独立且可验", admit(limits, 2, useful="解开报告依赖"), "解开报告依赖")
    check(report, "1.2", "第三项交接后重新判断", admit(limits, 2), "缺少独立收益或审查需求")
    check(report, "1.2", "第四项缺授权", admit(limits, 3, useful="独立", runtime=4), "超过三个须用户授权")
    check(report, "1.2", "第四项授权仍须满足环境", admit(limits, 3, useful="独立", authorized=4), "执行环境名额不足")
    check(report, "1.2", "第四项获得授权且环境允许",
          admit(limits, 3, useful="独立", runtime=4, authorized=4), "独立")
    check(report, "1.2", "环境只有一个名额", admit(limits, 1, useful="独审", runtime=1), "执行环境名额不足")
    capacity_cases(report, limits)
    review_cases(report, dict(fresh=fresh, inherit=inherit, model=model))
    recovery_cases(report, legacy, candidate)


def main():
    windows = os.environ["CM_FIXTURE_PLATFORM"] == "windows-x64"
    expected_os = "Windows" if windows else "Linux"
    assert os.environ["GITHUB_ACTIONS"] == "true" and os.environ["RUNNER_ENVIRONMENT"] == "github-hosted"
    assert os.environ["RUNNER_OS"] == expected_os == platform.system()
    assert os.environ["RUNNER_ARCH"] == "X64" and platform.machine().lower() in {"x86_64", "amd64"}
    data = json.loads(Path(__file__).with_name("policy.json").read_text(encoding="utf-8"))
    source = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    assert source == os.environ["GITHUB_SHA"] == os.environ["GITHUB_WORKFLOW_SHA"]
    report = dict(
        source=source, base=data["git_base"], policy_baseline=data["baseline"]["sha256"],
        policy_candidate=data["candidate"]["sha256"], platform=os.environ["CM_FIXTURE_PLATFORM"],
        machine=platform.machine(), runner=os.environ["RUNNER_ENVIRONMENT"], job=os.environ["GITHUB_JOB"],
        run_id=int(os.environ["GITHUB_RUN_ID"]), attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]),
        cases=[], status="fail",
    )
    directory = Path(os.environ["RUNNER_TEMP"])
    try:
        with tempfile.TemporaryDirectory(dir=directory) as workspace:
            run(report, data, Path(workspace), windows)
        report["status"] = "pass"
    finally:
        evidence = json.dumps(report, ensure_ascii=False, indent=2)
        (directory / "agent-scheduling.json").write_text(evidence + "\n", encoding="utf-8")
    print(f'{report["platform"]}: {len(report["cases"])} cases')


if __name__ == "__main__":
    main()
