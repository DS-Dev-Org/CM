"""只由默认分支串行更新的生产代次和订阅记录。外部动作在保存意图后执行。"""

from collections import defaultdict
from copy import deepcopy

from review import digest, require, sha256

GRACE = 300
# 每项为查询间隔、需要进一步核对的静默时间。超过阈值也不能单凭耗时接管。
PROBES = {
    "linux-x64": (25, 2100),
    "linux-arm64": (25, 2100),
    "windows-x64": (45, 5100),
    "windows-arm64": (35, 3600),
    "macos-x64": (45, 6000),
    "macos-arm64": (45, 6000),
}
RETRY = {"runner", "network", "github"}


def empty():
    return dict(version=1, revision=0, active={}, producers={}, consumers={}, retries={}, audit=[])


def consumer(plan):
    return digest([plan["source"], plan["dispatch"], plan["platform"], plan["pipeline"], plan["reuse"]])


def identity(plan, policy, key, fingerprint):
    require(sha256(fingerprint), "编译指纹无效")
    return digest(
        [
            policy["scope"],
            plan["platform"],
            plan["pipeline"],
            plan["reuse"],
            key,
            fingerprint,
            consumer(plan) if plan["reuse"] in ("cold", "clean", "rebuild") else None,
        ]
    )


class Ledger:
    def __init__(self, state):
        require(state["version"] == 1, "不支持的协调记录")
        self.data = deepcopy(state)
        self.producers = self.data["producers"]
        self.active = self.data["active"]
        self.consumers = self.data["consumers"]
        self.validate()

    def validate(self):
        for unit, token in self.active.items():
            p = self.producers[token]
            require(
                p["phase"] in ("reserved", "dispatched", "running")
                and unit in p["units"].values()
                and p["request"] == token,
                "已撤销的生产者",
            )
        for key, p in self.producers.items():
            if p["phase"] in ("reserved", "dispatched", "running"):
                require(all(self.active[u] == key for u in p["units"].values()), "生产资格不唯一")
            require(all(key in self.consumers[c]["requests"] for c in p["subscribers"]), "缺少订阅记录")

    def event(self, op, p, now, **details):
        self.data["revision"] += 1
        self.data["audit"].append(
            dict(
                operation=op,
                at=now,
                request=p["request"],
                generation=p["generation"],
                run=p["run"],
                url=p["url"],
                **details,
            )
        )

    def reserve(self, plan, policy, missing, now, *, extend=False, together=False):
        """所有者持有短期互斥。传入再次核对索引后仍缺失的单元。"""
        cid = consumer(plan)
        if cid in self.consumers:
            c = self.consumers[cid]
            require(c["scope"] == policy["scope"] and c["active"], "订阅已撤销或信任范围改变")
            if not extend:
                return c["requests"]
        else:
            c = self.consumers[cid] = dict(scope=policy["scope"], active=True, since=now, requests={})
        needed = defaultdict(dict)
        for key, fp in sorted(missing.items()):
            slot = identity(plan, policy, key, fp)
            # 进行中的旧生产没有承诺提供新证据。只区分活动请求，已发布的旧索引逐项迁移。
            if "environment_format" in policy:
                slot = digest([slot, "environment", policy["environment_format"]])
            if together:
                slot = digest(["whole-platform", missing, slot])
            token = self.active.get(slot)
            if token is None:
                # Host 与工作区使用不同的目标目录，按运行分别获得生产资格。
                lane = "whole" if together else ("host" if key == "host" else "tests")
                needed[lane][key] = slot
            else:
                p = self.producers[token]
                require(p["fingerprints"][key] == fp, "共享输入冲突")
                if token not in c["requests"]:
                    self.event("join", p, now, subscriber=cid)
                p["subscribers"][cid] = now
                p["idle"] = None
                if p["generation"] > 1:
                    self.data["retries"][cid] = token
                c["requests"].setdefault(token, []).append(key)
        for group in needed.values():
            p = self.create(plan, group, {k: missing[k] for k in group}, {cid: now}, now, 1)
            c["requests"][p["request"]] = list(group)
        return c["requests"]

    def regroup(self, task, records, conflict, now):
        plan, policy = task["plan"], task["policy"]
        cid = consumer(plan)
        sub = self.consumers[cid]
        history = sub.setdefault("environment_conflicts", [])
        marker = digest([conflict, {k: r["origin"] for k, r in records.items()}])
        if any(row["marker"] == marker for row in history):
            return []  # 同一冲突通知在恢复或续等时只读原请求。
        require(sub["active"] and sub["scope"] == policy["scope"] and policy["read"]
                and records.keys() == task["units"].keys() and conflict["gaps"]
                and conflict["gaps"].keys() <= records.keys(), "无效的环境补编范围")
        require(len(history) < 2, "该平台整批生产后仍冲突 " + str(conflict["gaps"]))
        owned = dict(sub["available"])
        for token, keys in sub["requests"].items():
            producer = self.producers[token]
            if keys:
                require(producer["phase"] == "published", "分散生产尚未全部成功")
                owned.update({r["key"]: r for r in producer["records"] if r["key"] in keys})
        require(owned.keys() == records.keys() and all(
            all(records[k][f] == owned[k][f] for f in ("fingerprint", "origin", "sha256", "compilation"))
            and records[k]["compilation"] == task["units"][k] for k in records), "冲突来源与登记不符")
        whole = bool(history)
        keys = set(records if whole else conflict["gaps"])
        pair = {"test-cargo-cm-test-author", "aux-cargo-cm"}
        if keys & pair:
            keys |= pair
        sub["available"] = {k: v for k, v in records.items() if k not in keys}
        for token in sub["requests"]:
            sub["requests"][token] = []
        for field in ("choice", "execution", "recheck"):
            sub.pop(field, None)
        self.reserve(plan, policy, {k: task["units"][k] for k in keys}, now, extend=True, together=whole)
        requests = [k for k, names in sub["requests"].items() if names]
        require(requests and (not whole or len(requests) == 1), "整批生产者不唯一")
        entry = dict(marker=marker, conflict=conflict, requests=requests, whole=whole, at=now)
        history.append(entry)
        self.data["audit"].append(dict(operation="environment", consumer=cid, **entry))
        self.data["revision"] += 1
        return requests

    def create(self, plan, units, fingerprints, subscribers, now, generation):
        require(not set(units.values()).intersection(self.active), "已有有效生产者")
        key = digest([consumer(plan), units, generation, self.data["revision"]])
        require(key not in self.producers, "请求编号冲突")
        p = self.producers[key] = dict(
            request=key,
            generation=generation,
            plan=plan,
            units=units,
            fingerprints=fingerprints,
            subscribers=subscribers,
            idle=None,
            phase="reserved",
            run=None,
            attempt=None,
            url=None,
            progress=now,
            last_query=None,
            records=[],
        )
        self.active.update({slot: key for slot in units.values()})
        self.event("reserve", p, now)
        return p

    def live(self, token, generation):
        p = self.producers[token]
        require(
            generation == p["generation"] and all(self.active.get(u) == token for u in p["units"].values()),
            "旧代次或生产资格已撤销",
        )
        return p

    def requesting(self, token, generation, now):
        p = self.live(token, generation)
        require(p["phase"] == "reserved", "派发已登记，必须按请求号查找")
        p["phase"] = "dispatched"
        self.event("dispatch", p, now)

    def attach(self, token, generation, runs, now):
        p = self.live(token, generation)
        require(p["phase"] in ("dispatched", "running"), "还未登记派发")
        matches = [r for r in runs if r["request"] == token and r["generation"] == generation]
        require(len(matches) == 1, "派发结果不唯一，停止重复派发")
        (row,) = matches
        require(
            row["repository"] == p["plan"]["worker"]["repository"]
            and row["attempt"] == 1
            and type(row["id"]) is int
            and row["id"] > 0
            and p["run"] in (None, row["id"]),
            "生产运行身份变化",
        )
        if p["run"] is None:
            p.update(
                run=row["id"],
                attempt=row["attempt"],
                phase="running",
                progress=now,
                url=f"https://github.com/{row['repository']}/actions/runs/{row['id']}/attempts/{row['attempt']}",
            )
            self.event("running", p, now)
        return p

    def unsubscribe(self, cid, now):
        c = self.consumers[cid]
        if not c["active"]:
            return
        c.update(active=False, until=now)
        for key in c["requests"]:
            p = self.producers[key]
            if p["subscribers"].pop(cid, None) is not None:
                self.event("leave", p, now, subscriber=cid)
                if not p["subscribers"]:
                    p["idle"] = now

    def revoke(self, p, phase, now, **details):
        self.live(p["request"], p["generation"])
        for slot in p["units"].values():
            del self.active[slot]
        p["phase"] = phase
        self.event(phase, p, now, **details)

    def cancel(self, token, generation, now, confirmed, *, maintainer=False):
        p = self.live(token, generation)
        if not maintainer and (p["subscribers"] or p["idle"] is None or now - p["idle"] < GRACE):
            return None
        if p["phase"] == "reserved":
            self.revoke(p, "cancelled", now, maintainer=maintainer)
            return None
        if not confirmed:
            return None
        require(
            p["run"] and confirmed["id"] == p["run"] and confirmed["attempt"] == p["attempt"], "取消对象不符"
        )
        if confirmed["status"] == "completed":
            return None
        self.revoke(p, "cancelled", now, maintainer=maintainer)
        return p["run"]

    def publish(self, token, generation, records, now):
        p = self.live(token, generation)
        require(p["phase"] == "running", "未关联实际生产运行")
        seen = set()
        for record in records:
            source = record["origin"]
            k = record["key"]
            require(
                (source["run"], source["attempt"], source["repository"])
                == (p["run"], p["attempt"], p["plan"]["worker"]["repository"])
                and k not in seen
                and k in p["units"]
                and source["id"] > 0
                and record.get("compilation", record["fingerprint"]) == p["fingerprints"][k],
                "发布对象不符",
            )
            seen.add(k)
        require(("aux-cargo-cm" in seen) == ("test-cargo-cm-test-author" in seen), "作者测试缺少同源输入")
        p["records"] = records
        self.revoke(p, "published" if seen == p["units"].keys() else "partial", now, keys=sorted(seen))

    def poll(self, token, generation, observation, now, *, rejected=False):
        p = self.live(token, generation)
        period, threshold = PROBES[p["plan"]["platform"]]
        if observation is None:
            return "unknown"
        require(p["run"] == observation["id"] and p["attempt"] == observation["attempt"], "探测对象不符")
        p["last_query"] = now
        if p.get("step") != observation["step"]:
            p.update(step=observation["step"], progress=now)
        if observation["status"] != "completed":
            return "inspect" if now - p["progress"] >= threshold else period
        if observation["conclusion"] == "success":
            if not rejected:
                return "verify"
            # 已收到受信调度器的核验失败回执。保留 GitHub 原结论，禁止进入基础设施重试。
            cause = "verification"
        else:
            cause = observation.get("cause") if observation["conclusion"] == "failure" else None
        self.revoke(p, "failed", now, cause=cause, conclusion=observation["conclusion"])
        if (
            not p["subscribers"]
            or p["plan"]["pipeline"] == "mbx"
            or generation != 1
            or cause not in RETRY
            or not self.budget(p["subscribers"], token)
        ):
            return "failed"
        new = self.create(
            p["plan"], p["units"], p["fingerprints"], dict(p["subscribers"]), now, generation + 1
        )
        for cid in new["subscribers"]:
            c = self.consumers[cid]
            c["requests"][new["request"]] = list(c["requests"][token])
        return new["request"]

    def budget(self, subscribers, origin):
        used = self.data["retries"]
        if any(cid in used for cid in subscribers):
            return False
        used.update({cid: origin for cid in subscribers})
        return True
