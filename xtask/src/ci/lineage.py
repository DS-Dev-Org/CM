"""跟随实际消费关系追踪例外。撤销只改变可用资格，原始运行和工件不变。"""
import base64
from collections import defaultdict
import json
import re
import urllib.request

from catalog import CM
import compatibility
from review import digest, require


def link(rule, origin, name, stage):
    return dict(id=rule["id"], digest=rule["digest"], platform=origin["platform"],
                repository=origin["repository"], run=origin["run"], attempt=origin["attempt"],
                artifact=origin["id"], path=[stage + "/" + name])


def extend(references, edge):
    return [dict(ref, path=[*ref["path"], edge]) for ref in references]


def annotate(plan, records, checks, proofs, hits):
    """Host 不依赖 Rust 测试程序。只有用到 Rust 生成夹具的套件才传递其依赖。"""
    from execution import relevant
    programs = {}
    for key, record in records.items():
        direct = [link(rule, record["origin"], key, "compile")
                  for rule in checks.get(key, {}).get("rules", {}).values()]
        programs[key] = [*record.get("references", []), *direct]
    for name in sorted(proofs, key=lambda k: k != "rust"):
        row = proofs[name]
        parents = [ref for key in relevant(plan, name, records) for ref in programs[key]]
        if name not in ("cli", "rust"):
            rust = proofs.get("rust") or hits.get("rust", {})
            parents.extend((rust.get("fixture") or {}).get("references", []))
        row["references"] = extend(parents, "execution/" + name)
        if row.get("fixture"):
            row["fixture"] = dict(row["fixture"], references=extend(row["references"], "fixture"))
    return programs


def summary(job):
    plan = job["plan"]
    evidence = {**job.get("choice", {}).get("hits", {}), **job.get("proofs", {})}
    refs = [r for row in evidence.values() for r in row.get("references", [])]
    for name, check in job.get("execution_checks", {}).items():
        refs.extend(link(rule, evidence[name]["origin"], name, "execution")
                    for rule in check.get("rules", {}).values())
    refs.extend(r for rows in job.get("program_references", {}).values() for r in rows)
    return extend(refs, "summary/" + plan["source"]["sha"])


def latest(api):
    """只查询默认分支的新版本，不能从 PR 或旧计划取得当前撤销状态。"""
    sha = api(f"repos/{CM}/git/ref/heads/main")["object"]["sha"]
    return pinned(api, sha)


def pinned(api, sha):
    """从控制端的不可变提交取回规则；调用方仍须与计划绑定的摘要一致。"""
    blob = api(f"repos/{CM}/contents/{compatibility.PATH}?ref={sha}")
    require(blob["encoding"] == "base64" and blob["type"] == "file" and blob["size"] <= compatibility.MAX_RULE_BYTES,
            "无法确认现行规则")
    data = compatibility.parse(base64.b64decode(blob["content"]))
    return data, compatibility.metadata(data, sha)


def public(path):
    # 构建库没有调度令牌。撤销状态仍从默认分支实时查询。
    with urllib.request.urlopen("https://api.github.com/" + path, timeout=15) as reply:
        return json.loads(reply.read(256 * 1024))


def restore_rules(api, sha):
    """只为匿名恢复读取调度提交的公开原文件，仍由调用方逐单元核对计划摘要。"""
    if api is not public:
        return pinned(api, sha)
    require(isinstance(sha, str) and re.fullmatch("[a-f0-9]{40}", sha), "规则来源提交无效")
    url = f"https://raw.githubusercontent.com/{CM}/{sha}/{compatibility.PATH}"
    with urllib.request.urlopen(url, timeout=15) as reply:
        require(reply.status == 200 and reply.geturl() == url, "无法确认调度规则来源")
        data = compatibility.parse(reply.read(compatibility.MAX_RULE_BYTES + 1))
    return data, compatibility.metadata(data, sha)


def rejected(data, refs):
    active = {r["id"]: r for r in data["exceptions"] if r["status"] == "active"} if data["enabled"] else {}
    return [ref for ref in refs if ref["id"] not in active
            or ref["platform"] != active[ref["id"]]["platform"]
            or ref["digest"] != digest(active[ref["id"]])]


def evaluate(api, work, grouped, stage):
    affected = defaultdict(list)
    if not any(grouped.values()):
        return {}
    data, basis = latest(api)
    for name, refs in grouped.items():
        invalid = rejected(data, refs)
        if invalid:
            affected[name] = invalid
    if affected:
        record = dict(stage=stage, policy=basis, gaps=dict(affected))
        if record not in work.setdefault("revoked", []):
            work["revoked"].append(record)
    return dict(affected)


def finalize(api, work):
    for job in work["results"]:
        if job.get("verified"):
            job["references"] = summary(job)
    invalid = evaluate(api, work, {j["plan"]["platform"]: j.get("references", [])
                                  for j in work["results"] if j.get("verified")}, "summary")
    for job in work["results"]:
        if job["plan"]["platform"] in invalid:
            job.update(verified=False, error="规则已撤销，须按依赖重新核验")
    return not invalid
