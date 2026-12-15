"""只从受信任调度的核验结果生成索引。引用不改变生产地点或过期时间。"""

from datetime import datetime, timedelta
import re

from review import digest, require, sha256

CM = "DS-Dev-Org/CM"
DAYS = {"host": 30, "rust": 14, "mod": 14, "transfer": 1, "report": 30, "package": 14}


def timepoint(value):
    date = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(date.tzinfo is not None, "时间缺少时区")
    return date


def expiry(item, kind):
    return min(timepoint(item["created_at"]) + timedelta(days=DAYS[kind]), timepoint(item["expires_at"]))


def access(plan, candidate, registered):
    """candidate 来自默认分支的实时授权核验，registered 来自逐库模板比较。"""
    source, worker, dispatch = plan["source"], plan["worker"], plan["dispatch"]
    require(
        source["repository"] == CM and candidate["source"] == source and candidate["authorized"] is True,
        "提交或批准已过时",
    )
    require(
        worker["path"] == ".github/workflows/build.yml" and worker in registered and sha256(worker["sha256"]),
        "模板未登记",
    )
    pipeline, platform = plan["pipeline"], plan["platform"]
    require(
        pipeline in ("standard", "mbx") and re.fullmatch("(linux|windows|macos)-(x64|arm64)", platform),
        "平台或流水线",
    )
    expected = CM + "-build-" + platform + ("-mbx" if pipeline == "mbx" else "")
    require(
        worker["repository"] == expected and re.fullmatch("[0-9a-f]{40}", worker["sha"]), "构建库与平台不符"
    )
    kind = plan["purpose"]
    main = kind == "push" and candidate.get("ref") == "refs/heads/main" and plan["line"] == "main"
    require(not plan["cache"]["write"] or main, "禁止写入正式缓存")
    manual = (
        kind == "manual"
        and candidate.get("ref") == "refs/heads/main"
        and source["sha"] == dispatch["sha"]
        and worker["branch"] == "ci-test"
        and source["pr"] is None
    )
    if kind == "pr":
        require(worker["branch"] == "ci-test" and source["pr"] > 0, "PR 入口")
        maintainer = candidate["head_repo"] == CM and candidate["approval"] is None
    else:
        maintainer = manual or (main and worker["branch"] == "main" and source["pr"] is None)
    mode = plan["reuse"]
    require(mode in ("auto", "retest", "rebuild", "clean", "cold"), "未知模式")
    # 单次批准的外部来源、维护线和发布样本都不获得跨运行读写资格。
    shared = maintainer and plan["line"] == "main" and mode in ("auto", "retest")
    scope = [CM, pipeline, platform, "maintainer" if shared else "isolated"]
    if not shared:
        scope += [dispatch["run_id"], dispatch["attempt"], source["sha"]]
    return dict(
        scope=digest(scope),
        read=shared,
        publish=shared and not manual,
        inherit=shared and not manual and mode == "auto",
        cache_write=main and plan["cache"]["write"],
    )


def storage(unit):
    if unit == "host":
        return "host"
    if unit.startswith("mod-"):
        return "mod"
    require(unit == "aux-cargo-cm" or unit.startswith("test-"), "未知编译单元")
    return "rust"


def location(plan, run, item, kind, name):
    worker = plan["worker"]
    require(
        run["repository"]["full_name"] == run["head_repository"]["full_name"] == worker["repository"]
        and run["head_sha"] == worker["sha"]
        and run["head_branch"] == worker["branch"]
        and run["path"] == worker["path"]
        and run["event"] == "workflow_dispatch",
        "原始工作流身份",
    )
    binding = item["workflow_run"]
    require(
        (binding["id"], binding["head_branch"], binding["head_sha"])
        == (run["id"], run["head_branch"], run["head_sha"])
        and item["name"] == f"cm-{name}-{run['id']}-{run['run_attempt']}"
        and type(item["id"]) is int
        and item["id"] > 0
        and item["size_in_bytes"] > 0
        and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"]),
        "原始工件身份",
    )
    return dict(
        repository=worker["repository"],
        worker=worker,
        run=run["id"],
        attempt=run["run_attempt"],
        id=item["id"],
        digest=item["digest"],
        bytes=item["size_in_bytes"],
        name=name,
        source=plan["source"],
        dispatch=plan["dispatch"],
        platform=plan["platform"],
        pipeline=plan["pipeline"],
        plan=digest(plan),
        created=item["created_at"],
        expires=expiry(item, kind).isoformat(),
    )


def published(plan, run, report, artifacts, policy):
    """仅在独立核对后调用。测试继承和恢复均不成为新的原始生产记录。"""
    if not policy["publish"]:
        return []
    require(
        report["sha"] == plan["source"]["sha"]
        and report["run_id"] == run["id"]
        and report["attempt"] == run["run_attempt"],
        "发布记录身份",
    )
    records = []
    for key, row in report["programs"].items():
        if row["action"] != "compiled" or row.get("unknown") or key not in artifacts:
            continue
        name, item = artifacts[key]
        require(
            report["compile_counts"][key] == 1
            and sha256(row["sha256"])
            and sha256(row["fingerprint"])
            and not row.get("source"),
            "缺少编译证据",
        )
        where = location(plan, run, item, storage(key), name)
        if not item["expired"]:
            records.append(
                dict(
                    scope=policy["scope"],
                    key=key,
                    fingerprint=row["fingerprint"],
                    sha256=row["sha256"],
                    size=row["size"],
                    origin=where,
                )
            )
    return records


def index(productions, now):
    """输入为重新核验过的原始记录，按最新生产时间排序。无需保留消费者。"""
    result = {}
    for record in productions:
        source = record["origin"]
        if not timepoint(source["created"]) <= now < timepoint(source["expires"]):
            continue
        key = record["scope"], record["key"], record["fingerprint"]
        stamp = timepoint(source["created"]), source["run"], source["attempt"]
        if key in result:
            previous, old = result[key]
            if previous == stamp:
                require(record == old, "同一原始运行存在矛盾的工件记录")
            if stamp <= previous:
                continue
        result[key] = stamp, record
    return {key: record for key, (_, record) in result.items()}


def resolve(records, policy, unit, fingerprint, recheck, now):
    if not policy["read"]:
        return None
    key = policy["scope"], unit, fingerprint
    row = records.get(key)
    if row is None or now >= timepoint(row["origin"]["expires"]):
        return None
    # 只查询 A 的受信任核验记录，绝不跟随 B 的来源链。
    origin = row["origin"]
    original = recheck(origin["repository"], origin["run"], origin["attempt"], origin["id"])
    if original is None:
        return None
    require(row == original and key == (row["scope"], row["key"], row["fingerprint"]), "原始记录与索引不符")
    return original


def cleanup(items, active, now, budget, *, maintenance):
    """只产生可审计的维护计划。正式交付包和缓存报告由各自策略维护。"""
    require(maintenance is True and budget >= 0, "无清理权限或配额无效")
    priority = {"transfer": 0, "rust": 1, "mod": 1, "report": 2, "host": 3}
    candidates, audit = [], []
    usage = 0
    for row in items:
        key = (row["repository"], row["id"])
        kind = row["kind"]
        if kind not in priority:
            continue
        usage += row["size_in_bytes"]
        if key in active:
            continue
        stale = row["expired"] or now >= expiry(row, kind)
        candidates.append(((not stale, priority[kind], row.get("hits", 0), row["created_at"], key), row))
    for (live, _, _, _, key), row in sorted(candidates):
        if live and usage <= budget:
            break
        usage -= row["size_in_bytes"]
        audit.append(
            dict(
                repository=key[0],
                id=key[1],
                digest=row["digest"],
                kind=row["kind"],
                reason="quota" if live else "expired",
                remaining=usage,
            )
        )
    return dict(actions=audit, remaining=usage, over=max(0, usage - budget))
