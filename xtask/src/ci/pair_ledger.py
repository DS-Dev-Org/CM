"""在 CM 已有的串行协调作业内保存周期和派发意图。重读相同请求不能再次领取。"""
import re

from review import digest, require
from storage_inventory import CM, PLATFORMS, number, utc

BUILD = ".github/workflows/cm-build.yml"
PAIR = ".github/workflows/cm-paired.yml"
MAIN = "refs/heads/main"
LANES = ("standard", "mbx")
TARGETS = sorted(f"{platform}/{lane}" for platform in PLATFORMS for lane in LANES)


def event(kind, origin):
    return digest([CM, MAIN, kind, origin])


def authorize(controller, message):
    command, path = message["action"], controller["path"]
    require(controller["id"] == message["caller"]["run_id"]
            and controller["run_attempt"] == message["caller"]["attempt"], "对照运行或尝试号不符")
    if command == "pair-count":
        require(path == BUILD and controller["event"] == "push", "仅 main push 计数")
    else:
        require(path == PAIR and controller["event"] in ("workflow_run", "schedule", "workflow_dispatch"),
                "只有独立对照工作流可领取")
        if command == "pair-open":
            kind = {"workflow_run":"push", "schedule":"monthly", "workflow_dispatch":"manual"}[controller["event"]]
            require(message["kind"] == kind, "对照触发不符")
            if kind == "monthly":
                require(message["origin"] == utc(controller["created_at"]).strftime("%Y-%m"), "月份不符")
            if kind == "manual":
                require(message["origin"] == controller["id"], "手动来源不符")


def commit(data, msg, now):
    book = data.setdefault("pairs", dict(pushes=0, events={}))
    events, caller = book["events"], msg["caller"]
    action = msg["action"]
    if action in ("pair-count", "pair-open"):
        kind, origin = msg["kind"], msg["origin"]
        require(kind in ("push", "monthly", "manual"), "未登记的对照类型")
        key = event(kind, origin)
        if kind == "push" and action == "pair-open":
            require(key in events and events[key]["sha"] == msg["sha"], "原始推送未确认，禁止推算序号")
            return
        require((action == "pair-count") == (kind == "push")
                and msg["sha"] == caller["sha"]
                and all(re.fullmatch("[a-f0-9]{40}", msg[k]) for k in ("sha", "parent", "before")),
                "对照提交不符")
        if kind == "monthly":
            require(re.fullmatch(r"\d{4}-(0[1-9]|1[0-2])", origin) and msg["mode"] == "cold", "月份或冷测不符")
        else:
            require(number(origin, 1) == caller["run_id"], "对照事件身份不符")
        if kind == "manual":
            require(msg["mode"] in ("rebuild", "cold"), "手动对照禁止降级")
        if key in events:
            old = events[key]
            if kind != "monthly":
                require(all(old[k] == msg[k] for k in ("sha", "parent", "before"))
                        and (kind != "manual" or old["mode"] == msg["mode"]), "原始身份冲突")
            return
        if kind == "push":
            require(book["pushes"] or msg.get("initial") is True, "缺少推送序号历史，停止计数")
            book["pushes"] += 1
        seq = book["pushes"] if kind == "push" else None
        mode = ("rebuild" if seq % 10 == 0 else None) if seq else msg["mode"]
        events[key] = dict(kind=kind, origin=origin, sequence=seq, sha=msg["sha"], parent=msg["parent"],
                           before=msg["before"], mode=mode, created=now, phase="pending" if mode else "counted",
                           targets=TARGETS if mode else [], owner=None, runs={})
    else:
        require(msg["key"] in events, "没有已登记的对照")
        item = events[msg["key"]]
        require(item["mode"] in ("cold","rebuild") and item["sha"] == msg["sha"], "对照来源已变化")
        if action == "pair-claim":
            if item["owner"] is not None:
                return
            require(item["phase"] == "pending" and set(msg["plans"]) == set(TARGETS)
                    and all(re.fullmatch("[0-9a-f]{64}", v) for v in msg["plans"].values()), "对照计划不完整")
            item.update(phase="claimed", owner=caller, plans=msg["plans"], claim=msg["nonce"])
        elif action == "pair-bind":
            require(item["owner"] is not None and item["claim"] == msg["nonce"]
                    and item["plans"] == msg["plans"] and msg["runs"].keys() <= item["plans"].keys(),
                    "对照派发身份变化")
            for target, rid in msg["runs"].items():
                require(item["runs"].setdefault(target, number(rid, 1)) == rid, "对照运行被替换")
            if item["phase"] == "completed":
                return
            item["phase"] = "dispatched" if len(item["runs"]) == len(TARGETS) else "unconfirmed"
        elif action == "pair-finish":
            require(item["phase"] in ("dispatched","completed") and item["runs"] == msg["runs"]
                    and set(msg["results"]) == set(TARGETS), "对照结果不完整")
            require(item.setdefault("results", msg["results"]) == msg["results"], "对照终态冲突")
            item["phase"] = "completed"
        else:
            raise ValueError("未知对照操作")
    data["revision"] += 1
