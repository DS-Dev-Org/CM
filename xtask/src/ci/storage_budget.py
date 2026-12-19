"""物理缓存的代次、峰值和提交判定。不允许从工件账目借用空间。"""

from storage_inventory import BUDGET, check, digest, number, registry


def authority(policy, repo_id, plan, latest=None):
    repo = registry(policy).get(repo_id)
    if not repo or policy["writer"] != "cm" or repo_id not in policy["enabled"]["cache_write"]:
        return False
    if (plan.get("schema") != 1 or not repo["platform"] or repo["platform"] != plan.get("platform")
            or plan.get("pipeline") != {"standard": "sccache"}.get(repo["backend"], repo["backend"])
            or plan.get("cache", {}).get("write") is not True or plan.get("source") or plan.get("purpose")):
        return False
    line = plan.get("line")
    if plan.get("trigger") == "warmup":
        return line == "main"
    return plan.get("trigger") == "push" and (line == "main" or (
        isinstance(line, str) and line.startswith("release/") and line == latest))


def capacity(ledger, reserved, upper):
    check(ledger["ledger"] == "cache", "账目类型错误")
    before = number(ledger["bytes"])
    peak = before + number(reserved) + number(upper)
    return dict(before=before, reserved=reserved, upper=upper, peak=peak,
                available=max(0, BUDGET - peak), deficit=max(0, peak - BUDGET),
                admitted=not ledger["errors"] and peak <= BUDGET)


def admission(policy, ledger, plan, ticket, *, output, changed, cancelled, upper, latest=None):
    """编译与独立测试分别计量。后续测试不能创建或销毁编译资格。"""
    rid = ledger["repo"]["id"]
    result = dict(save=False, id=rid, reason="read-only", generation=ticket.get("generation"))
    if not authority(policy, rid, plan, latest):
        return result
    if (ticket.get("repo") != rid or ticket.get("policy") != digest(policy)
            or ticket.get("plan") != digest(plan) or ticket.get("phase") != "reserved"):
        return dict(result, reason="stale-grant")
    if cancelled:
        return dict(result, reason="cancelled")
    if output.get("steps", {}).get("compile", {}).get("status") != "passed":
        return dict(result, reason="compile-failed")
    if not output.get("verified") or output.get("sha") != plan["sha"]:
        return dict(result, reason="integrity")
    if not changed:
        return dict(result, reason="unchanged")
    if upper is None:
        return dict(result, reason="unbounded")
    peak = capacity(ledger, ticket["other_reserved"], upper)
    if ledger["errors"]:
        return dict(result, **peak, reason="incomplete")
    if upper > ticket["ceiling"] or not peak["admitted"]:
        return dict(result, **peak, reason="budget")
    return dict(result, **peak, save=True, reason="verified")


def reserve(state, policy, ledger, plan, caller, *, latest=None):
    """由 CM 串行协调器调用。授予单库一个有界写入资格，其余并行构建只读。"""
    repo = ledger["repo"]["id"]
    if not authority(policy, repo, plan, latest) or ledger["errors"]:
        return None
    slot = state.setdefault("storage", {}).setdefault(str(repo), dict(generation=0, readers={}, history=[]))
    generation = number(caller["run_id"], 1)
    if slot.get("pending") or slot.get("owner") or generation <= slot["generation"]:
        return None
    if slot.get("history") and slot["history"][-1]["outcome"] == "published":
        # 索引返回旧视图时仍然保留上一次确认的写入。不能把暂不可见的对象当作释放。
        available = {item["id"] for item in ledger["objects"]}
        if any(item["id"] not in available for item in slot["history"][-1]["evidence"]["objects"]
               if item["id"] not in slot.get("released", [])):
            return None
    ceiling = capacity(ledger, 0, 0)["available"]
    if not ceiling:
        return None
    ticket = dict(repo=repo, generation=generation, caller=caller, plan=digest(plan), policy=digest(policy),
                  ceiling=ceiling, other_reserved=0, phase="reserved")
    slot.update(generation=generation, owner=ticket)
    return ticket


def settle(state, ticket, *, outcome, confirmed, evidence):
    """不得按 TTL 释放未核实的预留。未知结果等待原 ID 重新盘点。"""
    slot = state["storage"][str(ticket["repo"])]
    check(slot.get("owner") == ticket and slot["generation"] == ticket["generation"], "过时代次")
    check(outcome in ("cancelled", "failed", "published", "skipped"), "未知写入结果")
    if not confirmed:
        slot["pending"] = dict(outcome=outcome, evidence=evidence)
        return
    slot.pop("pending", None)
    slot.pop("owner")
    slot["history"].append(dict(generation=ticket["generation"], outcome=outcome, evidence=evidence))


def superseded(ledger, slot, restoring=()):
    """以同库已验证的持久记录判定可替代性。仅凭键前缀不能回收。"""
    if ledger["errors"] or slot.get("pending") or slot.get("owner"):
        return []
    approved = {}
    for row in slot.get("history", []):
        if row["outcome"] == "published":
            for obj in row["evidence"]["objects"]:
                approved[obj["id"]] = obj
    groups = {}
    for obj in ledger["objects"]:
        prior = approved.get(obj["id"])
        if not prior or any(obj[k] != prior.get(k) for k in ("key_hash", "version", "ref", "bytes", "created")):
            continue
        kind = obj["kind"]
        if kind not in ("sccache", "dependencies"):
            continue  # mbx 增量与旧组合包在缺少完整依赖闭包时保留。
        group = (kind, obj["ref"], obj["generation"], obj["version"], obj.get("line"))
        if kind == "sccache":
            group += (obj["key"].rsplit("-", 2)[0],)
        groups.setdefault(group, []).append(obj)
    active = set(restoring)
    for ids in slot.get("readers", {}).values():
        active.update(ids)
    result = []
    for values in groups.values():
        newest = max(values, key=lambda v: (v["created"], v["id"]))
        result.extend(o["id"] for o in values if o != newest and o["id"] not in active)
    return sorted(result)


def replacement(ledger, reserved, upper, *, removable, local_verified, allow_before, rebuildable):
    """先计算整套必需内容的上界。上界包含所有待写组件，存量中未明确可删的部分照常计费。"""
    peak = capacity(ledger, reserved, upper)
    decision = dict(**peak, before_delete=[], after_delete=[], cold_risk=False)
    if not local_verified or ledger["errors"]:
        return dict(decision, admitted=False, reason="unverified")
    by_id = {o["id"]: o for o in ledger["objects"]}
    check(len(by_id) == len(ledger["objects"]) and set(removable) <= by_id.keys()
          and len(set(removable)) == len(removable)
          and sum(o["bytes"] for o in by_id.values()) == ledger["bytes"], "替换清单不完整")
    if peak["admitted"]:
        return dict(decision, reason="upload-first", after_delete=sorted(removable))
    possible = [by_id[i] for i in removable if i in rebuildable and not by_id[i].get("protected")]
    remaining = peak["deficit"] - sum(obj["bytes"] for obj in possible)
    if remaining > 0 or not allow_before:
        return dict(decision, reason="no-fit" if remaining > 0 else "pre-delete-disabled",
                    shortfall=max(remaining, 0))
    chosen, freed = [], 0
    for obj in sorted(possible, key=lambda o: (o["created"], o["id"])):
        chosen.append(obj["id"])
        freed += obj["bytes"]
        if freed >= peak["deficit"]:
            break
    # 此处只是有条件的计划。重新读取原 ID 前仍禁止提交。
    return dict(decision, reason="reconcile-before-upload", before_delete=chosen, cold_risk=True)


def replay_replacement(plan, inventory, remove, publish, recover):
    """隔离演练。删除不重试，上传失败保存原失败与冷恢复耗时。"""
    events = []
    for ident in plan["before_delete"]:
        try:
            remove(ident)
        except OSError:
            events.append(dict(id=ident, status="response-lost"))
        check_row = inventory()
        if check_row["errors"] or any(o["id"] == ident for o in check_row["objects"]):
            return dict(result="unknown", paused=True, events=events)
        events.append(dict(id=ident, status="absence-confirmed"))
    if not plan["admitted"] and not plan["before_delete"]:
        return dict(result=plan["reason"], paused=True, events=events)
    ledger = inventory()
    if not capacity(ledger, plan["reserved"], plan["upper"])["admitted"]:
        return dict(result="budget", paused=True, events=events)
    try:
        publish()
    except OSError as exc:
        return dict(result="failed", paused=True, error=type(exc).__name__, cold=plan["cold_risk"],
                    recovery_seconds=recover() if plan["cold_risk"] else None, events=events)
    return dict(result="uploaded-awaiting-verification", paused=False, events=events)
