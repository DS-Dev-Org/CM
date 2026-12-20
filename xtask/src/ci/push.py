"""默认分支按原始证据补验。只有每个必需范围已通过后，才允许请求正式包。"""

from copy import deepcopy
from datetime import datetime, timezone, timedelta
from pathlib import Path
import json
import os
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import delivery
import execution
import flow
import monitor
from contract import contract, split_plan
from proof import date, decode
from reservation import ACTOR
from review import awaiting_title, matches, require, digest, worker_identity

STATE = Path("target/ci-main-results.json")


def packet(result, now, api):
    # 派发记录必须独立保留原始源码、模板和尝试号，避免跟随以后解析的引用变化。
    base = deepcopy(result["plan"])
    worker = base["worker"]
    fixed = delivery.policy(base)
    pipeline = base["pipeline"]
    require(
        result["verified"]
        and worker["branch"] == "main"
        and worker["repository"] == fixed["repository"]
        and base["purpose"] == "push"
        and base["source"]["sha"] == base["dispatch"]["sha"],
        "当前 main 尚未验收",
    )
    choice = result["choice"]
    hits, fresh = choice["hits"], result.get("proofs", {})
    evidence = {**hits, **fresh}
    require(
        set(fresh) == set(choice["missing"])
        and not set(hits).intersection(fresh)
        and set(evidence) == delivery.required(base["platform"]) == set(choice["keys"]),
        "缺少正式验收范围",
    )
    host = result["programs"]["host"]
    require(
        host["shareable"]
        and host["origin"]["repository"] == worker["repository"]
        and host["origin"]["platform"] == base["platform"]
        and host["origin"]["pipeline"] == pipeline,
        "不能交付其他范围的 Host",
    )
    receipts = {}
    for name, row in evidence.items():
        origin = row["origin"]
        require(
            row["name"] == name
            and row["complete"]
            and row["status"] == "passed"
            and row["key"] == choice["keys"][name]
            and origin["repository"] == worker["repository"]
            and origin["platform"] == base["platform"]
            and origin["pipeline"] == pipeline
            and date(row["created"]) <= now < date(row["expires"]),
            "验收记录与当前选择不符",
        )
        receipts[name] = {k: origin[k] for k in ("run", "attempt", "id", "digest")}
        receipts[name].update(key=row["key"], fingerprint=row["fingerprint"], expires=row["expires"])
    require(not execution.verify_locations(api, [host, *evidence.values()], now, plan=base), "打包依赖已失效")
    envelope = split_plan(
        dict(base, stages=["setup", "compile", "test", "report"], suites=[]),
        "accept",
        "0" * 64,
        1,
        host["scope"],
        {"host": host["compilation"]},
        [host],
    )
    envelope.update(stages=["package", "report"], evidence=receipts)
    if pipeline == "mbx":
        envelope["experiment"] = delivery.experiment(Path(__file__).resolve().parents[3],
            base["platform"], host["sha256"], fixed["recipe"])
    del envelope["request"]
    envelope["request"] = delivery.identity(envelope)
    return delivery.check(envelope, fixed, contract)


def verify_package(api, plan, run, now):
    require(
        matches(plan, run, ACTOR) and run["run_attempt"] == 1 and run["conclusion"] == "success",
        "交付任务身份不符",
    )
    repo = plan["worker"]["repository"]
    path = f"repos/{repo}/actions/runs/{run['id']}"
    jobs = api(path + "/attempts/1/jobs")["jobs"]
    actual = [j for j in jobs if j["conclusion"] != "skipped"]
    require(
        len(actual) == 1
        and actual[0]["name"] == "delivery"
        and actual[0]["conclusion"] == "success"
        and actual[0]["run_id"] == run["id"]
        and actual[0]["run_attempt"] == 1,
        "交付运行包含其他任务",
    )
    listing = api(path + "/artifacts?per_page=100")
    trial = plan["pipeline"] == "mbx"
    require(listing["total_count"] == len(listing["artifacts"]) == (1 if trial else 2), "正式包或缓存报告缺失")
    files = {a["name"]: a for a in listing["artifacts"]}
    require("cache-report" in files and (trial or "cm-" + plan["platform"] in files), "打包工件名称不符")
    report = files["cache-report"]
    item = report if trial else files["cm-" + plan["platform"]]
    for entry in files.values():
        binding = entry["workflow_run"]
        require(
            binding["id"] == run["id"]
            and binding["head_sha"] == run["head_sha"]
            and binding["head_branch"] == "main"
            and not entry["expired"]
            and now < date(entry["expires_at"])
            and entry["size_in_bytes"] > 0,
            "交付工件身份不符",
        )
    require(date(item["created_at"]) <= now < date(item["created_at"]) + timedelta(days=14), "正式包过期")
    data = decode(
        api(f"repos/{repo}/actions/artifacts/{report['id']}/zip", binary=True), report, "cache-report.json"
    )
    require(
        data["request"] == plan["request"]
        and data["pipeline"] == ("mbx" if trial else "sccache")
        and data["dispatch"] == plan["dispatch"] and data["platform"] == plan["platform"]
        and data["trigger"] == "push" and data["cache_write"] is False
        and data.get("experiment") == plan.get("experiment")
        and (not trial or data["mbx"]["version"] == plan["mbx"]["version"])
        and data["run_id"] == run["id"]
        and data["attempt"] == 1
        and data["sha"] == plan["source"]["sha"]
        and data["worker"] == plan["worker"]
        and data["evidence"] == plan["evidence"]
        and data["steps"]["package"]["status"] == "passed"
        and data["host_sha256"] == plan["origins"][0]["programs"]["host"]["sha256"]
        and data["compile_counts"] == {"host": 0}
        and data["test_starts"] == 0,
        "交付内容不匹配",
    )
    expiry = min(date(item["expires_at"]), date(item["created_at"]) + timedelta(days=14))
    receipt = dict(
        id=item["id"], digest=item["digest"], sha256=data["package_sha256"], expires=expiry.isoformat()
    )
    if trial:
        receipt["verification"] = data
    return receipt


def save(state):
    tmp = STATE.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, separators=(",", ":")), encoding="utf-8")
    tmp.replace(STATE)


def existing(api, work, plan, now):
    table, key = delivery.index(plan)
    prior = work["pending"].get(table, {}).get(key)
    if not prior or now >= date(prior["package"]["expires"]):
        return None
    old = prior["plan"]
    require(
        (table, key) == delivery.index(old)
        and old["worker"] == plan["worker"]
        and old["pipeline"] == plan["pipeline"]
        and old["source"]["sha"] == old["dispatch"]["sha"]
        and prior["verified"]
        and prior["repository"] == plan["worker"]["repository"],
        "正式包索引冲突",
    )
    path = f"repos/{prior['repository']}/actions/runs/{prior['id']}"
    run = api(path)
    require(run["id"] == prior["id"] and matches(old, run, ACTOR), "正式包原始运行不符")
    listing = api(path + "/artifacts?per_page=100")
    require(listing["total_count"] == len(listing["artifacts"]), "正式包缺页")
    if not any(a["id"] == prior["package"]["id"] and not a["expired"] for a in listing["artifacts"]):
        return None
    require(verify_package(api, old, run, now) == prior["package"], "正式包被替换")
    return dict(prior, reused=True)


def observed(current, run):
    """仅对刚派发、身份固定且标题尚未就绪的运行延后核验。"""
    plan = current["plan"]
    worker = plan["worker"]
    require(
        run["id"] == current["id"]
        and run["run_attempt"] == current["attempt"] == 1
        and run["head_sha"] == worker["sha"]
        and current["repository"] == worker["repository"]
        and worker_identity(run, current["repository"], ACTOR, "main"),
        "交付运行、尝试或入口已变化",
    )
    if matches(plan, run, ACTOR):
        current["title_confirmed"] = True
        return True
    checks = current.setdefault("identity_checks", [])
    checks.append(dict(field="display_title", status=run["status"]))
    require(awaiting_title(plan,current,run,time.time()), "交付运行标题与计划不符")
    print(f"delivery run={current['id']} pending=display_title check={len(checks)}")
    return False


def advance(api, batch, state, clock):
    work = state["flow"]
    ready = flow.advance(api, batch, work, ACTOR, monitor.enqueue, monitor.collect)
    deliveries = state["deliveries"]
    # 先提交所有已经通过验收的独立平台。派发后不能立即按首次 GET 判定身份。
    submitted = set()
    for row in work["results"]:
        platform = row["plan"]["platform"]
        if "verified" not in row or platform in deliveries:
            continue
        if not row["verified"] or flow.lineage.evaluate(
                api, work, {platform: flow.lineage.summary(row)}, "delivery"):
            deliveries[platform] = dict(verified=False)
            continue
        # 收集六端结果期间可能刚生成报告。每个平台在核验交付时独立取时。
        now = clock()
        plan = packet(row, now, api)
        previous = existing(api, work, plan, now)
        if previous is not None:
            deliveries[platform] = previous
            continue
        current = deliveries[platform] = dict(
            plan=plan, repository=plan["worker"]["repository"], created=time.time()
        )
        save(state)
        details = flow.start(api, plan, ACTOR, monitor.enqueue, True)
        if details:
            current.update(details)
        submitted.add(platform)
        save(state)

    for row in work["results"]:
        platform = row["plan"]["platform"]
        current = deliveries.get(platform)
        if not current or platform in submitted or "verified" in current:
            continue
        if "id" not in current:
            details = flow.lookup(api, current["plan"], ACTOR)
            if not details:
                require(time.time() - current["created"] < 300, "正式包派发未确认，禁止重复提交")
                continue
            current.update(details)
            save(state)
        run = api(f"repos/{current['repository']}/actions/runs/{current['id']}")
        if not observed(current, run):
            continue
        if run["status"] == "completed":
            if run["conclusion"] == "success":
                current["package"] = verify_package(api, current["plan"], run, clock())
                current["verified"] = True
                action = "experiment" if current["plan"]["pipeline"] == "mbx" else "deliver"
                flow.update(api, batch, work, action, [dict(consumer=flow.consumer(row["plan"]), entry=current)])
            else:
                current.update(verified=False, conclusion=run["conclusion"])
    return (
        ready
        and len(state["deliveries"]) == len(batch["plans"])
        and all("verified" in d for d in state["deliveries"].values())
    )


def trial_report(work, row, shipment):
    """核验沿用的打包记录，单列当前推送真正发起的编译与实跑。"""
    current, old = row["plan"], shipment["plan"]
    receipt = shipment["package"]["verification"]
    require(shipment["verified"] and current["pipeline"] == old["pipeline"] == receipt["pipeline"] == "mbx"
            and shipment["repository"] == old["worker"]["repository"] == current["worker"]["repository"]
            and receipt["request"] == old["request"] and receipt["experiment"] == old["experiment"]
            and receipt["sha"] == old["source"]["sha"] and receipt["run_id"] == shipment["id"],
            "实验回执与原始打包运行不符")
    runs, totals = [], dict(hits=0, misses=0, bypasses=0)
    platform = current["platform"]
    version = current["mbx"]["version"]
    for entry in work["productions"].values():
        plan = entry["plan"]
        if plan["platform"] != platform or not entry.get("verified"):
            continue
        report = entry["report"]
        require(plan["pipeline"] == report["pipeline"] == "mbx" and report["mbx"]["version"] == version,
                "实验生产工具与计划不符")
        for key in totals:
            n = report["mbx"]["compilations"][key]
            require(type(n) is int and n >= 0, "缺少实际编译统计")
            totals[key] += n
        runs.append(dict(run=report["run_id"], attempt=report["attempt"], sha=report["sha"],
                         compilations=report["mbx"]["compilations"], shared=plan["dispatch"] != current["dispatch"]))
    return dict(sha=current["source"]["sha"], platform=platform, pipeline="mbx", trigger="push",
                dispatch=current["dispatch"], tests="passed" if row.get("proofs") else "inherited",
                executed=sorted(row.get("proofs", {})), inherited=sorted(row["choice"]["hits"]),
                mbx=dict(version=version, compilations=totals if runs else None, productions=runs),
                package_run=shipment["id"], package_sha=receipt["sha"], package_sha256=receipt["package_sha256"],
                experiment=receipt["experiment"], reused=bool(shipment.get("reused")), cache_write=False,
                steps=dict(compile=dict(status="passed" if runs else "inherited"),
                           package=dict(status="inherited" if shipment.get("reused") else "passed")))


def cache_balance(work, read):
    """仅观察当前库存，未结预留按上界扣除。不可见时不推测可用空间。"""
    from storage_budget import capacity
    from storage_control import cache_inventory
    from storage_inventory import POLICY, load, registry
    from subprocess import SubprocessError
    policy = load(POLICY)
    workers = registry(policy)
    table = {}
    for row in work["results"]:
        plan = row["plan"]
        platform = plan["platform"]
        repo = workers[policy["workers"][platform][plan["pipeline"]]]
        require(plan["worker"]["repository"] == repo["name"], "容量观测库不符")
        slot = work["pending"].get("storage",{}).get(str(repo["id"]),{})
        reserved = slot.get("owner",{}).get("ceiling",0)
        try:
            ledger = cache_inventory(policy,repo,read)
            require(not ledger["errors"], "库存不完整")
            table[platform] = dict(repository=repo["name"], **capacity(ledger,reserved,0))
        except (KeyError, TypeError, ValueError, OSError, SubprocessError):
            table[platform] = dict(repository=repo["name"], before=None, available=None, reserved=reserved)
    return table


def main(batch):
    require(
        batch["candidate"]["ref"] == "refs/heads/main"
        and batch["plans"]
        and all(
            p["purpose"] == "push"
            and p["source"] == batch["candidate"]["source"]
            and p["dispatch"] == batch["dispatch"]
            for p in batch["plans"]
        ),
        "推送计划无效",
    )
    control = batch["dispatch"]
    pipeline = batch["plans"][0]["pipeline"]
    require(pipeline in ("standard", "mbx") and all(p["pipeline"] == pipeline for p in batch["plans"]),
            "同一推送批次不能混用两路")
    deadline = time.monotonic() + 42 * 60
    if STATE.is_file():
        state = json.loads(STATE.read_bytes())
        require(state["identity"] == digest(batch) and state["pending"], "拒绝恢复无关或已完成的推送")
    else:
        state = dict(
            identity=digest(batch),
            dispatch=control,
            flow=flow.reserve(monitor.api, batch),
            pending=True,
            deliveries={},
        )
        save(state)
    try:
        while True:
            state["pending"] = not advance(monitor.api, batch, state, lambda: datetime.now(timezone.utc))
            save(state)
            if not state["pending"] or time.monotonic() >= deadline:
                break
            time.sleep(25)
    except Exception:
        flow.withdraw(monitor.api, ACTOR, control, control, pipeline=pipeline)
        raise
    if state["pending"]:
        return
    flow.withdraw(monitor.api, ACTOR, control, control, pipeline=pipeline)
    if not flow.lineage.finalize(monitor.api, state["flow"]):
        for entry in state["flow"]["results"]:
            if not entry["verified"]:
                state["deliveries"][entry["plan"]["platform"]]["verified"] = False
        state["flow"]["environment_report"] = flow.environment_audit.document(state["flow"])
        save(state)
    if pipeline == "mbx":
        state["experiments"] = {
            item["plan"]["platform"]: trial_report(state["flow"], item, shipment)
            for item in state["flow"]["results"]
            if (shipment := state["deliveries"][item["plan"]["platform"]])["verified"]
        }
        save(state)
    state["cache_balance"] = cache_balance(state["flow"], monitor.api)
    save(state)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print(f"### CM main · {pipeline} · {control['sha']}", file=out)
        flow.environment_audit.emit(state["flow"], out)
        for item in state["flow"]["results"]:
            name = item["plan"]["platform"]
            shipment = state["deliveries"][name]
            label = "实验包核验" if pipeline == "mbx" else "标准交付"
            action = "复用" if shipment.get("reused") else "本次"
            print(f"* {name} · {action}{label} {shipment.get('url','无')} · 通过 {shipment['verified']}", file=out)
            balance = state["cache_balance"][name]
            if balance["available"] is None:
                print("  * 缓存库存未确认，余额未知。",file=out)
            else:
                print(f"  * 缓存 {balance['before']} B，预留 {balance['reserved']} B，"
                      f"保守余额 {balance['available']} B。",file=out)
            for label, records in [
                ("实跑", item.get("proofs", {})),
                ("继承", item.get("choice", {}).get("hits", {})),
            ]:
                for scope, record in records.items():
                    src = record["origin"]
                    print(
                        f"  * {label} {scope} · {src['repository']} {src['run']}/{src['attempt']} {src['digest']}",
                        file=out,
                    )


if __name__ == "__main__":
    main(json.load(sys.stdin))
