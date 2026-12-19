"""按 GitHub 的物理 ID 盘点。清单只产生观测值，不授予写入权限。"""

from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone, timedelta
import hashlib
import json
from pathlib import Path
import re
import subprocess

import queries

BUDGET = 9_000_000_000
WARN = 40_000_000_000
LIMIT = 50_000_000_000
CM = "DS-Dev-Org/CM"
POLICY = Path(__file__).with_name("storage-policy.json")
PLATFORMS = {f"{system}-{cpu}" for system in ("linux", "windows", "macos") for cpu in ("x64", "arm64")}
LEDGERS = {"cache": ("caches", "actions_caches"), "artifact": ("artifacts", "artifacts")}
RETENTION = {"host": 30, "tests": 14, "fixtures": 14, "native": 1, "units": 7,
             "evidence": 30, "delivery": 14, "cache-report": 90,
             "diagnostic": 7, "timings": 14, "performance": 90}


def check(ok, message):
    if not ok:
        raise ValueError(message)


def exact(pairs):
    result = dict(pairs)
    check(len(result) == len(pairs), "重复的 JSON 字段")
    return result


def load(path):
    return json.loads(Path(path).read_bytes(), object_pairs_hook=exact)


def digest(value):
    data = json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode()).hexdigest()


def number(value, minimum=0):
    check(type(value) is int and minimum <= value < 2**64, "ID、计数或容量无效")
    return value


def utc(value):
    stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
    check(stamp.tzinfo is not None, "时间缺少时区")
    return stamp.astimezone(timezone.utc)


def registry(policy):
    check(policy["revision"] == "cm-storage-v1" and policy["owner_id"] == 367657478
          and policy["controller_id"] == 1430833890 and set(policy["workers"]) == PLATFORMS,
          "策略版本、组织或基线不匹配")
    result = {}

    def add(name, repo_id, platform, backend):
        number(repo_id, 1)
        check(repo_id not in result and not any(v["name"] == name for v in result.values()),
              "授权清单有重复的物理库")
        result[repo_id] = dict(id=repo_id, name=name, platform=platform, backend=backend)

    add(CM, policy["controller_id"], None, "controller")
    for platform, workers in policy["workers"].items():
        check(set(workers) == {"standard", "mbx"}, "缺少标准库或 mbx 库")
        for kind, repo_id in workers.items():
            name = f"{CM}-build-{platform}" + ("-mbx" if kind == "mbx" else "")
            add(name, repo_id, platform, kind)
    for row in policy["bazel"]:
        check(row["platform"] in PLATFORMS and row["approval"].strip()
              and re.fullmatch(CM + r"-build-[a-z0-9-]+", row["name"]), "Bazel 授权不完整")
        check(not any(v["platform"] == row["platform"] and v["backend"] == "bazel"
                      for v in result.values()), "同一目标重复授权")
        add(row["name"], row["id"], row["platform"], "bazel")
    check(set(policy["enabled"]) == {"cache_write", "cache_delete", "artifact_delete"}
          and policy["writer"] in {"cm", "paused", "dtask"}, "未知维护开关")
    for key, ids in policy["enabled"].items():
        check(isinstance(ids, list) and set(ids) <= result.keys() and len(ids) == len(set(ids))
              and (key == "artifact_delete" or policy["controller_id"] not in ids), "授权范围不符")
    return result


def api(path):
    def fetch():
        p = subprocess.run(["gh", "api", "--hostname", "github.com", path], check=True,
                           capture_output=True, timeout=60)
        return json.loads(p.stdout, object_pairs_hook=exact)
    return queries.read(path, fetch)


def pages(read, path, ledger):
    endpoint, field = LEDGERS[ledger]
    result = []
    # 只按第一页确定最大页数。每页仍须核对 total_count，禁用移动中的清单。
    page = 1
    while True:
        data = read(f"{path}/actions/{endpoint}?per_page=100&page={page}")
        count = number(data["total_count"])
        rows = data[field]
        check(isinstance(rows, list) and len(rows) <= 100, "清单页格式错误")
        result.append(dict(count=count, rows=rows))
        if page * 100 >= result[0]["count"] or len(rows) < 100:
            return result
        page += 1


def collect(policy, read=api, selected=None):
    def worker(repo):
        path = "repos/" + repo["name"]
        identity = read(path)
        check(identity["id"] == repo["id"] and identity["full_name"] == repo["name"]
              and identity["owner"]["id"] == policy["owner_id"], "物理仓库身份变化")
        box = dict(repo=repo, owner=identity["owner"]["id"])
        for ledger in LEDGERS:
            if ledger == "cache" and not repo["platform"]:
                continue
            box[ledger] = pages(read, path, ledger)
        return box

    scope = registry(policy)
    if selected is not None:
        check(set(selected) <= scope.keys(), "仓库未获授权")
        scope = {rid: scope[rid] for rid in selected}
    with ThreadPoolExecutor(max_workers=3) as pool:
        return dict(policy=digest(policy), time=datetime.now(timezone.utc).isoformat(),
                    repos=list(pool.map(worker, scope.values())))


def cache_kind(repo, key):
    p = repo["platform"]
    if repo["backend"] == "bazel":
        return "unknown", None  # 扩展库键格式未经审批时只计量。
    match = re.fullmatch(rf"cm-(g\d+)-deps-{p}-[0-9a-f]{{64}}", key)
    if match:
        return "dependencies", match[1]
    if repo["backend"] == "standard":
        match = re.fullmatch(rf"cm-(g\d+)-sccache-{p}-\d+\.\d+\.\d+-(main|release-[0-9.]+)-\d+-\d+", key)
        return ("sccache", match[1]) if match else ("unknown", None)
    # 锁定入口的两个 Mac 目标均在 ARM64 主机编译。按物理库分账，目标仍各自独立。
    machine = "darwin-arm64" if p.startswith("macos-") else p.replace("windows-", "win32-")
    match = re.fullmatch(rf"{machine}-mbx-(g\d+)-target-rust-[a-f0-9]+-deps-[a-f0-9]+"
                         r"(-incremental-[0-9a-f]{40}-run-\d+-\d+|-source-times)?", key)
    if not match:
        return "unknown", None
    suffix = match[2] or ""
    return ("incremental" if suffix.startswith("-incremental") else "source-times" if suffix else "mbx"), match[1]


def artifact_kind(repo, name):
    match = re.fullmatch(r"cm-(performance|timings|diagnostic)-(worker|controller|linux-x64|windows-x64)-\d+-\d+", name)
    if match and (match[2] == "worker") == (repo["backend"] != "controller"):
        return match[1]
    if name in ("cache-report", "cm-cache-standard", "cm-cache-mbx"):
        return "cache-report"
    if repo["backend"] == "controller" and name in ("cm-storage-evidence", "cm-coordination"):
        return "evidence"
    if repo["platform"] and name == "cm-" + repo["platform"]:
        return "delivery"
    if re.fullmatch(r"cm-rust-(author|core|ext|runtime|sdk|state|tools)-\d+-\d+", name):
        return "tests"
    if re.fullmatch(r"cm-mod-[a-z0-9-]+-\d+-\d+", name):
        return "fixtures"
    match = re.fullmatch(r"cm-(host|tests|fixtures|native|units|test-report|acceptance)-\d+-\d+", name)
    if match:
        return {"test-report": "evidence", "acceptance": "evidence"}.get(match[1], match[1])
    return "unknown"


def describe(repo, ledger, row):
    created = utc(row["created_at"])
    item = dict(id=number(row["id"], 1), bytes=number(row["size_in_bytes"]), created=created.isoformat())
    if ledger == "cache":
        kind, gen = cache_kind(repo, row["key"])
        item.update(kind=kind, generation=gen, key_hash=digest(row["key"]), ref=row["ref"],
                    version=row["version"], accessed=row.get("last_accessed_at"))
        if kind != "unknown":
            item["key"] = row["key"]
        if kind == "sccache":
            item["line"] = row["key"].split(repo["platform"] + "-", 1)[1].split("-", 1)[1].rsplit("-", 2)[0]
    else:
        run = row.get("workflow_run") or {}
        check(run.get("repository_id", repo["id"]) == repo["id"], "工件来源库不符")
        kind = artifact_kind(repo, row["name"])
        expires = utc(row["expires_at"])
        if kind in RETENTION:
            expires = min(expires, created + timedelta(days=RETENTION[kind]))
        item.update(kind=kind, name_hash=digest(row["name"]), run=run.get("id"), branch=run.get("head_branch"),
                    sha=run.get("head_sha"), digest=row.get("digest"), expired=row["expired"],
                    expires=expires.isoformat())
    return item


def inventory(policy, snapshot, selected=None):
    allowed = registry(policy)
    if selected is not None:
        allowed = {rid: allowed[rid] for rid in selected}
    seen, result, problems = set(), [], []
    if snapshot["policy"] != digest(policy):
        problems.append("policy-changed")
    for box in snapshot["repos"]:
        repo = box["repo"]
        rid = number(repo["id"], 1)
        if rid not in allowed:
            problems.append(f"outside-scope:{rid}")
            continue
        check(repo == allowed[rid] and box["owner"] == policy["owner_id"], "盘点仓库身份不符")
        check(rid not in seen, "重复的仓库记录")
        seen.add(rid)
        for ledger in LEDGERS:
            if ledger == "cache" and repo["platform"] is None:
                continue
            rows, counts, errors = {}, [], []
            for page in box.get(ledger, []):
                counts.append(number(page["count"]))
                for raw in page["rows"]:
                    item = describe(repo, ledger, raw)
                    old = rows.setdefault(item["id"], item)
                    if old != item:
                        errors.append("conflicting-id")
                        rows[item["id"]] = min(old, item, key=lambda v: v["bytes"])
            if not counts or len(set(counts)) != 1 or counts[0] != len(rows):
                errors.append("pagination-gap")
            total = sum(item["bytes"] for item in rows.values())
            result.append(dict(repo=repo, ledger=ledger, reported=counts[0] if counts else None,
                               count=len(rows), bytes=total, errors=sorted(set(errors)),
                               objects=[rows[k] for k in sorted(rows)]))
    problems.extend(f"missing-repository:{i}" for i in sorted(allowed.keys() - seen))
    return sorted(result, key=lambda x: (x["repo"]["id"], x["ledger"])), problems


def totals(ledgers, problems):
    result = {}
    for kind in LEDGERS:
        rows = [r for r in ledgers if r["ledger"] == kind]
        total = sum(r["bytes"] for r in rows)
        complete = not problems and not any(r["errors"] for r in rows)
        result[kind] = dict(repositories=len(rows), count=sum(r["count"] for r in rows),
                            reported=sum(r["reported"] or 0 for r in rows), bytes=total,
                            complete=complete, lower_bound=not complete)
        if kind == "artifact":
            result[kind].update(warn=total >= WARN, restrict_optional=not complete or total >= LIMIT)
    return result
