"""只投影 M1-10 的可信记录。盘点不生成编译或测试成功记录。"""

from collections import defaultdict
import re

import coordination
from storage_inventory import BUDGET, CM, check, digest, number, utc


def remember_transfer(state, update):
    """仅在控制器核对原生作业和执行证据后，随同一 conclude 提交。"""
    item = update["transfer"]
    sources = [v["origin"] for k, v in update["proofs"].items() if k != "rust"
               and v.get("complete") and v["status"] == "passed"]
    check(sources and item["name"] == "native" and item["platform"].startswith("linux-")
          and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"])
          and all(all(row[k] == item[k] for k in ("run", "attempt", "repository", "worker", "platform",
                                                    "pipeline", "source", "plan", "dispatch"))
                  for row in sources), "交接工件缺少同一验收运行的原始证明")
    consumer = state["consumers"][update["consumer"]]
    check(consumer["active"] and consumer["caller"] == item["dispatch"]
          and consumer["execution"] == update["request"], "交接批次不符")
    record = dict(origin=item, consumer=update["consumer"], request=update["request"], report=sources[0])
    key = digest([item["repository"], item["id"]])
    old = state.setdefault("transfers", {}).setdefault(key, record)
    check(old == record, "重复交接的来源发生变化")


def bind(repo, origin, objects):
    """来源已由控制端核验。再次核对当前物理对象，过期缺失永远不能恢复。"""
    check(repo["name"] == origin["repository"] == origin["worker"]["repository"]
          and repo["platform"] == origin["platform"] and repo["backend"] == origin["pipeline"],
          "跨库、跨架构或跨流水线来源")
    item = objects.get((repo["id"], number(origin["id"], 1)))
    if item is None or item["expired"]:
        return None
    name = f"cm-{origin['name']}-{origin['run']}-{origin['attempt']}"
    check(item["digest"] == origin["digest"] and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"])
          and item["bytes"] == origin["bytes"] and item["run"] == origin["run"]
          and item["name_hash"] == digest(name) and item["sha"] == origin["worker"]["sha"]
          and item["branch"] == origin["worker"]["branch"]
          and utc(item["created"]) == utc(origin["created"]), "原始工件身份或摘要冲突")
    return item


def project(records, state, now, controller_done):
    ledger = coordination.Ledger(state)
    # quarantined 只标识曾隔离过的旧快照，不能从中建立来源。保留后续已核验的记录。
    by_name = {r["repo"]["name"]: r["repo"] for r in records}
    objects = {(r["repo"]["id"], o["id"]): o for r in records
               if r["ledger"] == "artifact" for o in r["objects"]}
    holds = defaultdict(set)
    generations = defaultdict(set)

    def protect(origin, reason, generation=None):
        repo = by_name.get(origin["repository"])
        if repo is None:
            return None  # 已撤销的库不在可操作范围内。
        item = bind(repo, origin, objects)
        if item:
            key = repo["id"], item["id"]
            holds[key].add(reason)
            if generation is not None:
                generations[key].add(generation)
        return item

    for token, producer in ledger.producers.items():
        gen = number(producer["generation"], 1)
        plan = producer["plan"]
        repo = by_name.get(plan["worker"]["repository"])
        if not repo:
            continue
        check(producer["request"] == token and repo["platform"] == plan["platform"]
              and repo["backend"] == plan["pipeline"], "生产者身份不符")
        pending = producer["phase"] in {"reserved", "dispatched", "running"}
        idle = producer.get("idle")
        for record in producer["records"]:
            origin = record["origin"]
            check(origin["repository"] == repo["name"] and origin["run"] == producer["run"]
                  and origin["attempt"] == producer["attempt"]
                  and record["key"] in producer["units"]
                  and record.get("compilation", record["fingerprint"]) == producer["fingerprints"][record["key"]],
                  "生产代次或编译输入不符")
            protect(origin, "original-program", gen)
            for cid in producer["subscribers"]:
                protect(origin, "subscriber:" + cid, gen)
        for key, item in objects.items():
            if key[0] == repo["id"] and item["run"] == producer["run"] and producer["run"]:
                if pending:
                    holds[key].add("producer-pending")
                if idle is not None and now.timestamp() < idle + coordination.GRACE:
                    holds[key].add("withdrawal-grace")

    reading = set()
    for cid, sub in ledger.consumers.items():
        if not sub["active"]:
            continue
        reading.add(sub.get("reader_repository"))
        for record in list(sub.get("available", {}).values()) + list(sub.get("choice", {}).get("hits", {}).values()):
            protect(record["origin"], "subscriber:" + cid)
            if record.get("fixture"):
                protect(record["fixture"], "subscriber:" + cid)

    for history in state.get("executions", {}).values():
        for proof in history:
            if proof.get("origin"):
                protect(proof["origin"], "original-evidence")
            if proof.get("fixture"):
                protect(proof["fixture"], "restoration")

    releasable = {}
    for entry in state.get("packages", {}).values():
        repo = by_name.get(entry["repository"])
        if not repo or not entry.get("verified"):
            continue
        package = entry["package"]
        key = repo["id"], number(package["id"], 1)
        if key in objects:
            item = objects[key]
            check(item["kind"] == "delivery" and item["run"] == entry["id"]
                  and item["digest"] == package["digest"], "正式交付来源冲突")
            holds[key].add("required-delivery")
    for key, row in state.get("transfers", {}).items():
        origin = row["origin"]
        repo = by_name.get(origin["repository"])
        if not repo:
            continue
        check(key == digest([origin["repository"], origin["id"]]), "交接记录身份不符")
        item = bind(repo, origin, objects)
        if not item:
            continue
        record = protect(row["report"], "original-evidence")
        sub = ledger.consumers[row["consumer"]]
        physical = repo["id"], item["id"]
        check(item["kind"] == "native" and sub["caller"] == origin["dispatch"], "交接类型或批次不同")
        if sub["active"]:
            holds[physical].add("consumer-active")
        elif not record or now >= utc(record["expires"]) or not controller_done(sub["caller"]):
            holds[physical].add("controller-pending")
        else:
            releasable[physical] = "verified-final-consumer"

    for key, item in objects.items():
        if generations[key]:
            item["generations"] = sorted(generations[key])
        if key in releasable and not holds[key]:
            item.update(protected=[], reason=releasable[key])
        elif holds[key]:
            item["protected"] = sorted(holds[key])
    for row in records:
        if row["ledger"] != "cache":
            continue
        from storage_budget import superseded
        repo = row["repo"]
        slot = state.get("storage", {}).get(str(repo["id"]), {})
        readers = set(slot.get("readers", {}))
        if None in reading or repo["name"] in reading:
            readers.add("subscribed")
        holds = set()
        if slot.get("owner"):
            holds.add("in-flight")
        if slot.get("pending"):
            holds.add("awaiting-reconciliation")
        if readers:
            holds.add("reader")
        row["generation"] = slot.get("generation", 0)
        row["reserved"] = slot.get("owner", {}).get("ceiling", 0)
        row["peak"] = row["bytes"] + row["reserved"]
        row["available"] = max(0, BUDGET - row["peak"])
        row["pending"] = bool(slot.get("pending"))
        if holds:
            for item in row["objects"]:
                item["protected"].extend(sorted(holds))
        else:
            removable = superseded(row, slot)
            for item in row["objects"]:
                if item["id"] in removable:
                    item.update(protected=[], reason="verified-replacement")
    return digest(state)


def completed(read, caller):
    run = read(f"repos/{CM}/actions/runs/{number(caller['run_id'], 1)}")
    return (run["id"] == caller["run_id"] and run["run_attempt"] == caller["attempt"]
            and run["repository"]["full_name"] == CM and run["status"] == "completed"
            and run["conclusion"] == "success" and run["head_sha"] == caller["sha"])
