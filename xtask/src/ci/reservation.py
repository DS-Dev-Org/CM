"""默认分支短作业持有 Actions 互斥。快照使用原始作业身份，丢失响应不重复派发。"""

from datetime import datetime, timezone
import base64
import zlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from catalog import CM, timepoint
from coordination import Ledger, empty, consumer, RETRY
import execution
import delivery
from contract import contract
import compatibility
import queries
from proof import decode, exact
from review import RUN_QUEUE_TIMEOUT_SECONDS, digest, require

ACTOR = 367684286
PATH = ".github/workflows/cm-coordinate.yml"
BASE = f"repos/{CM}/actions"
SNAPSHOT_LIMIT = 32 << 20


def read(path, *, binary=False):
    data = queries.read(
        path, lambda: subprocess.check_output(["gh", "api", path], stderr=subprocess.PIPE, timeout=60)
    )
    return data if binary else json.loads(data, object_pairs_hook=exact)


def trusted(run):
    return (
        run["repository"]["full_name"] == run["head_repository"]["full_name"] == CM
        and run["head_branch"] == "main"
        and run["event"] == "workflow_dispatch"
        and run["actor"]["id"] == ACTOR
        and run["run_attempt"] == 1
        and run["path"] == PATH
    )


def snapshot_bytes(snapshot):
    data = json.dumps(snapshot, separators=(",", ":")).encode()
    require(len(data) <= SNAPSHOT_LIMIT, "协调快照超过读取上限，停止发布")
    return data


def receipt(api, run, item):
    require(
        trusted(run)
        and item["name"] == "cm-coordination"
        and not item["expired"]
        and item["workflow_run"]["id"] == run["id"]
        and item["workflow_run"]["head_sha"] == run["head_sha"],
        "非协调作业的记录",
    )
    row = decode(api(f"{BASE}/artifacts/{item['id']}/zip", binary=True), item, "reservation.json",
                 limit=SNAPSHOT_LIMIT)
    require(
        row["run"] == run["id"]
        and run["display_title"] == "CM reserve " + row["ticket"]
        and row["sha"] == run["head_sha"]
        and row["digest"] == digest(row["state"]),
        "协调快照不符",
    )
    return row


def snapshots(api):
    # 工件 ID 和分页顺序都不代表写入顺序。同一时刻只允许一个默认分支作业写入。
    page, total = 1, None
    items = {}
    while True:
        data = api(f"{BASE}/artifacts?name=cm-coordination&per_page=100&page={page}")
        if total is None:
            total = data["total_count"]
        rows = data["artifacts"]
        require(data["total_count"] == total and len(rows) == min(100, total - len(items)), "协调记录缺页")
        for item in rows:
            require(item["id"] not in items and item["name"] == "cm-coordination", "协调记录重复或名称错误")
            items[item["id"]] = item
        if len(items) == total:
            break
        page += 1
    return sorted(
        (i for i in items.values() if i["workflow_run"]["head_branch"] == "main"),
        key=lambda i: timepoint(i["created_at"]),
        reverse=True,
    )


def newest(api):
    selected = None
    for item in snapshots(api):
        if selected is not None and timepoint(item["created_at"]) < timepoint(selected[0]["created_at"]):
            break
        run = api(f"{BASE}/runs/{item['workflow_run']['id']}")
        if not trusted(run):
            continue
        require(selected is None, "无法确定最近一次协调写入")
        selected = item, run
    if selected is None:
        return None
    item, run = selected
    if item["expired"]:
        return None
    return receipt(api, run, item)


def latest(api):
    row = newest(api)
    if row is None:
        return empty()
    if "format" not in row:
        # 旧写入者曾从未排序的第一页分叉。保留原始审计位置，禁止用作订阅、发布或通过依据。
        state = empty()
        state["quarantined"] = {k: row[k] for k in ("run", "sha", "digest")}
        return state
    require(row["format"] == 2, "未知协调快照版本")
    return row["state"]


def operation(db, msg, now):
    command = msg["action"]
    if command.startswith("pair-"):
        import pair_ledger
        pair_ledger.commit(db.data, msg, now)
        return
    if command in ("storage-reserve", "storage-settle"):
        import storage_control
        storage_control.apply(db.data, storage_control.load(storage_control.POLICY), msg)
        return
    if command == "reserve":
        for task in msg["tasks"]:
            plan, policy, desired = task["plan"], task["policy"], task["units"]
            require(msg["caller"] == plan["dispatch"], "登记批次不符")
            available = {}
            if policy["read"]:
                for p in db.producers.values():
                    if p["phase"] not in ("partial", "published"):
                        continue
                    for rec in p["records"]:
                        key = rec["key"]
                        if (
                            rec["shareable"]
                            and rec["scope"] == policy["scope"]
                            and desired.get(key) == rec["compilation"]
                            and timepoint(rec["origin"]["expires"]).timestamp() > now
                            and compatibility.eligible(task, rec)
                        ):
                            available[key] = rec
            # 配套程序的来源必须相同，缺一个就重新生产一对。
            pair = ("test-cargo-cm-test-author", "aux-cargo-cm")
            if any(k in available for k in pair) and (
                not all(k in available for k in pair)
                or available[pair[0]]["origin"] != available[pair[1]]["origin"]
            ):
                for key in pair:
                    available.pop(key, None)
            requests = db.reserve(plan, policy, {k: v for k, v in desired.items() if k not in available}, now)
            current = db.consumers[consumer(plan)]
            current.setdefault("available", available)
            current.setdefault("caller", msg["caller"])
            current.setdefault("pipeline", plan["pipeline"])
            current.setdefault("reader_repository", plan["worker"]["repository"])
            for token in requests:
                p = db.producers[token]
                if p["phase"] == "reserved":
                    db.requesting(token, p["generation"], now)
                    p.update(owner=msg["ticket"], scope=policy["scope"], candidate=task["candidate"])
        return
    if command == "leave":
        for cid, sub in db.consumers.items():
            if sub["caller"] == msg["control"] and (
                    msg.get("pipeline") is None or msg["pipeline"] == sub.get("pipeline", "standard")):
                db.unsubscribe(cid, now)
        return
    for update in msg["updates"]:
        if command == "retry-accept":
            cid = update["consumer"]
            sub = db.consumers[cid]
            failed = update["failure"]
            before = update["request"]
            require(
                sub["active"]
                and sub["caller"] == msg["caller"]
                and sub.get("pipeline", "standard") == "standard"
                and failed["conclusion"] == "failure"
                and failed["infrastructure"] in RETRY
                and failed["attempt"] == 1
                and type(failed["id"]) is int
                and failed["id"] > 0,
                "不允许重试验收",
            )
            after = digest([before, "retry", failed["id"]])
            if sub["execution"] == after:
                continue
            require(sub["execution"] == before, "过时的重试请求")
            if db.budget([cid], before):
                choice = sub["choice"]
                execution.begin(db.data, after, {k: choice["keys"][k] for k in choice["missing"]}, now)
                sub.update(execution=after, retry_of=failed["id"])
                db.data["audit"].append(
                    dict(
                        operation="retry-accept",
                        at=now,
                        consumer=cid,
                        request=after,
                        run=failed["id"],
                        cause=failed["infrastructure"],
                    )
                )
                db.data["revision"] += 1
            continue
        if command in ("deliver", "experiment"):
            sub = db.consumers[update["consumer"]]
            entry = update["entry"]
            plan = entry["plan"]
            lane = "standard" if command == "deliver" else "mbx"
            require(
                sub["active"]
                and sub["caller"] == msg["caller"] == plan["dispatch"]
                and plan["source"]["sha"] == msg["caller"]["sha"]
                and plan["purpose"] == "push"
                and plan["worker"]["branch"] == "main"
                and plan["scope"] == sub["scope"]
                and plan["line"] == "main"
                and plan["pipeline"] == sub.get("pipeline", "standard") == lane
                and plan["worker"]["repository"] == sub["reader_repository"] == entry["repository"]
                and plan["stages"] == ["package", "report"]
                and entry["verified"]
                and entry["package"]["id"] > 0,
                "禁止跨批次登记正式包",
            )
            delivery.check(plan, delivery.policy(plan), contract)
            if lane == "mbx":
                verified = entry["package"]["verification"]
                require(verified["experiment"] == plan["experiment"] and verified["pipeline"] == lane
                        and verified["request"] == plan["request"], "禁止跨路登记实验报告")
            table, key = delivery.index(plan)
            db.data.setdefault(table, {})[key] = entry
            continue
        if command == "expire":
            task = update["task"]
            plan = task["plan"]
            sub = db.consumers[consumer(plan)]
            require(sub["active"] and sub["caller"] == msg["caller"] == plan["dispatch"], "过期处理批次不符")
            missing = {}
            gaps = set(update.get("units", []))
            pair = {"test-cargo-cm-test-author", "aux-cargo-cm"}
            if gaps & pair:
                gaps |= pair
            for key, row in list(sub["available"].items()):
                if key in gaps or row["origin"]["id"] in update["ids"]:
                    del sub["available"][key]
                    missing[key] = task["units"][key]
            requests = db.reserve(plan, task["policy"], missing, now, extend=True)
            for token in requests:
                p = db.producers[token]
                if p["phase"] == "reserved":
                    db.requesting(token, p["generation"], now)
                    p.update(owner=msg["ticket"], scope=task["policy"]["scope"], candidate=task["candidate"])
            continue
        if command == "environment":
            task = update["task"]
            plan = task["plan"]
            require(msg["caller"] == plan["dispatch"], "冲突批次不符")
            conflict = compatibility.conflict(plan, update["records"], update.get("actual"))
            require(conflict and conflict == update["conflict"], "未经证实的环境冲突")
            for token in db.regroup(task, update["records"], conflict, now):
                p = db.producers[token]
                if p["phase"] == "reserved":
                    db.requesting(token, p["generation"], now)
                    p.update(owner=msg["ticket"], scope=task["policy"]["scope"], candidate=task["candidate"])
            continue
        if command == "invalidate":
            sub = db.consumers[update["consumer"]]
            require(
                sub["caller"] == msg["caller"] and sub["active"] and sub["execution"] == update["request"],
                "执行记录不能跨批次失效",
            )
            choice = sub["choice"]
            for name, row in update.get("migrated", {}).items():
                if row:
                    hit = choice["hits"][name]
                    require(all(row[k] == v for k, v in hit.items()), "迁移篡改了原始数据")
                    choice["hits"][name] = row
            extra = {
                k: choice["keys"][k]
                for k, hit in choice["hits"].items()
                if k in update.get("units", []) or hit["origin"]["id"] in update["ids"]
                or (hit.get("fixture") and hit["fixture"]["id"] in update["ids"])
            }
            for k in extra:
                del choice["hits"][k]
            choice["missing"] = sorted(set(choice["missing"]).union(extra))
            execution.begin(db.data, sub["execution"], extra, now)
            continue
        if command in ("select", "conclude", "recheck"):
            sub = db.consumers[update["consumer"]]
            require(sub["active"] and sub["caller"] == msg["caller"], "已撤销的验收请求")
            request = update["request"]
            if command == "select":
                if "choice" not in sub:
                    task = update["task"]
                    if update.get("workspace_only"):
                        programs = update["programs"]
                        require(consumer(task["plan"]) == update["consumer"]
                                and task["policy"]["inherit"] and not sub.get("workspace")
                                and "host" in task["units"]
                                and programs.keys() == task["units"].keys() - {"host"}
                                and all(row["compilation"] == task["units"][k] and row["scope"] == sub["scope"]
                                        for k, row in programs.items()), "工作区生产输入不完整")
                        task = dict(task, scripts={"rust": task["scripts"]["rust"]})
                        sub["workspace"] = request
                    choice = execution.decision(
                        task,
                        update["programs"],
                        db.data.get("executions", {}),
                        datetime.fromtimestamp(now, timezone.utc),
                    )
                    if update.get("workspace_only") and choice["hits"]:
                        continue
                    execution.begin(db.data, request, {k: choice["keys"][k] for k in choice["missing"]}, now)
                    sub.update(choice=choice, execution=request)
                require(sub["execution"] == request, "验收请求已更新")
            else:
                require(
                    sub["execution"] == request and set(sub["choice"]["missing"]) == update["proofs"].keys(),
                    "回传与选中范围不符",
                )
                execution.finish(db.data, request, update["proofs"])
                if update.get("workspace_only"):
                    require(command == "conclude" and sub.get("workspace")
                            and update["proofs"].keys() == {"rust"} and not update.get("transfer"),
                            "不能以工作区结论替代整体验收")
                    sub.pop("choice")
                    sub.pop("execution")
                    continue
                if command == "conclude" and update.get("transfer"):
                    from storage_refs import remember_transfer
                    remember_transfer(db.data, update)
                if command == "recheck":
                    choice = sub["choice"]
                    extra = set(update["gaps"])
                    require(extra and extra <= choice["hits"].keys() and not sub.get("recheck"),
                            "验收环境反复变化，停止追加测试")
                    choice["hits"].update(update["proofs"])
                    for name in extra:
                        del choice["hits"][name]
                    choice["missing"] = sorted(extra)
                    token = digest([request, "recheck", choice["missing"]])
                    execution.begin(db.data, token, {k: choice["keys"][k] for k in extra}, now)
                    sub.update(execution=token, recheck=token, execution_changes=update["changes"])
            continue
        token, generation = update["request"], update["generation"]
        p = db.producers[token]
        if p["phase"] in ("published", "partial", "failed") and command in ("attach", "publish", "failure"):
            # 另一名订阅者可能已先完成核验。只接受同一运行的重复通知，不能重开旧代次。
            run = update["run"]
            require(
                generation == p["generation"] == run["generation"]
                and run["request"] == token
                and run["repository"] == p["plan"]["worker"]["repository"]
                and (run["id"], run["attempt"]) == (p["run"], p["attempt"]),
                "重复通知的运行或代次不同",
            )
            if command == "publish":
                require(
                    p["phase"] in ("published", "partial") and p["records"] == update["records"],
                    "已发布记录矛盾",
                )
            elif command == "failure":
                require(p["phase"] == "failed", "已发布运行不能改为失败")
            continue
        if command == "cancel" and p["phase"] not in ("reserved", "dispatched", "running"):
            continue
        db.live(token, generation)
        if command == "cancel":
            if p["run"] is None:
                db.attach(token, generation, [update["run"]], now)
            db.cancel(token, generation, now, update["observation"])
            continue
        require(any(db.consumers[c]["caller"] == msg["caller"] for c in p["subscribers"]), "批次未订阅")
        db.attach(token, generation, [update["run"]], now)
        if command == "publish":
            db.publish(token, generation, update["records"], now)
        elif command == "failure":
            require(update["observation"]["status"] == "completed", "失败回执缺少终态")
            result = db.poll(token, generation, update["observation"], now, rejected=True)
            if result in db.producers:
                db.requesting(result, generation + 1, now)
                db.producers[result].update(owner=msg["ticket"], scope=p["scope"], candidate=p["candidate"])
        else:
            require(command == "attach", "未知协调操作")


def commit(state, msg, run, sha, now):
    expected = digest({k: v for k, v in msg.items() if k != "ticket"})
    require(expected == msg["ticket"] and msg["caller"]["sha"] == sha, "协调版本或请求摘要不同")
    ledger = Ledger(state)
    operation(ledger, msg, now)
    # 已退订的批次仍保留请求、代次与审计信息。来源和选择已存在于原快照及对应的批次报告。
    for sub in ledger.consumers.values():
        if not sub["active"]:
            sub.pop("available", None)
            sub.pop("choice", None)
    ledger.validate()
    return dict(format=2, run=run, sha=sha, ticket=expected, state=ledger.data, digest=digest(ledger.data))


def encode(msg):
    payload = json.dumps(msg, sort_keys=True, separators=(",", ":")).encode()
    require(len(payload) <= (4 << 20), "协调请求过大")
    data = base64.b64encode(zlib.compress(payload)).decode()
    result = json.dumps(dict(ticket=msg["ticket"], data=data), separators=(",", ":"))
    require(len(result) <= 65000, "派发输入超过单次限额")
    return result


def unpack(raw):
    wire = json.loads(raw, object_pairs_hook=exact)
    require(set(wire) == {"ticket", "data"} and len(raw) <= 65000, "协调输入格式")
    stream = zlib.decompressobj()
    data = stream.decompress(base64.b64decode(wire["data"], validate=True), (4 << 20) + 1)
    require(len(data) <= 4 << 20 and stream.eof and not stream.unused_data, "协调输入长度")
    msg = json.loads(data, object_pairs_hook=exact)
    require(wire["ticket"] == msg["ticket"], "错误请求编号")
    return msg


def completed_receipt(api, run):
    # 列表可见后，下载仍可能短暂返回 404。固定首个工件，两个阶段共用等待上限。
    item = None
    for delay in (0, 2, 5, 10, 20):
        if delay:
            time.sleep(delay)
        if item is None:
            page = api(f"{BASE}/runs/{run['id']}/artifacts")
            items = page["artifacts"]
            require(len(items) <= 1 and page.get("total_count", len(items)) == len(items), "协调回执冲突或缺页")
            if not items:
                continue
            item = items[0]
        try:
            return receipt(api, run, item)
        except subprocess.CalledProcessError as error:
            if queries.status(error) != 404:
                raise
    raise TimeoutError(f"协调运行 {run['id']} 成功但回执仍不可见，禁止重复登记")


def exchange(api, caller, action, **fields):
    msg = dict(action=action, caller=caller, **fields)
    ticket = msg["ticket"] = digest(msg)
    body = {"ref": "main", "return_run_details": True, "inputs": {"plan": encode(msg)}}
    try:
        rid = api(f"{BASE}/workflows/cm-coordinate.yml/dispatches", body)["workflow_run_id"]
    except (subprocess.SubprocessError, KeyError, TimeoutError):
        data = api(
            f"{BASE}/workflows/cm-coordinate.yml/runs?event=workflow_dispatch&branch=main&per_page=100"
        )
        ids = [
            r["id"]
            for r in data["workflow_runs"]
            if r["display_title"] == "CM reserve " + ticket and trusted(r)
        ]
        require(len(ids) == 1, "协调派发未确认，禁止重复登记")
        rid = ids[0]
    # 生产和正式构建并发时，排队可能长于协调作业本身。始终等待同一编号。
    # 50674873740 排队 1941 秒才启动。排队和实际执行分开计时。
    deadline = time.monotonic() + RUN_QUEUE_TIMEOUT_SECONDS
    started = False
    while time.monotonic() < deadline:
        run = api(f"{BASE}/runs/{rid}")
        if run["status"] == "in_progress" and not started:
            started = True
            deadline = time.monotonic() + 6 * 60
        if run["status"] == "completed":
            require(
                run["conclusion"] == "success" and run["head_sha"] == caller["sha"], "登记未完成或主线前移"
            )
            require(run["id"] == rid, "协调运行编号不符")
            output = completed_receipt(api, run)
            require(output.get("format") == 2 and output["ticket"] == ticket, "登记版本或请求不符")
            return output
        time.sleep(15 if run["status"] in ("pending", "queued", "waiting") else 5)
    raise TimeoutError("等待登记超时，必须先核对原始运行")


if __name__ == "__main__":
    msg = unpack(os.environ["CM_COORDINATE"])
    source = msg["caller"]
    controller = read(f"{BASE}/runs/{source['run_id']}/attempts/{source['attempt']}")
    require(
        controller["head_branch"] == "main"
        and controller["head_sha"] == source["sha"]
        and controller["repository"]["full_name"] == CM
        and controller["path"]
        in (
            ".github/workflows/cm-acceptance.yml",
            ".github/workflows/cm-cleanup.yml",
            ".github/workflows/cm-build.yml",
            ".github/workflows/cm-paired.yml",
            ".github/workflows/cm-test.yml",
        ),
        "不接受候选作业的协调请求",
    )
    if msg["action"].startswith("pair-"):
        import pair_ledger
        pair_ledger.authorize(controller, msg)
    else:
        require(controller["path"] != ".github/workflows/cm-paired.yml", "对照作业不能写日常记录")
    if msg["action"].startswith("storage-"):
        require(controller["path"] == ".github/workflows/cm-build.yml"
                and controller["event"] in ("push", "workflow_dispatch", "schedule")
                and controller["run_attempt"] == source["attempt"] == 1, "存储预留仅接受正式调度")
    snapshot = commit(
        latest(read),
        msg,
        int(os.environ["GITHUB_RUN_ID"]),
        os.environ["GITHUB_WORKFLOW_SHA"],
        int(datetime.now(timezone.utc).timestamp()),
    )
    path = Path("target/reservation.json")
    path.parent.mkdir(exist_ok=True)
    path.write_bytes(snapshot_bytes(snapshot))
