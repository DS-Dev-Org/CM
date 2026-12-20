"""调度记录和作业摘要共用逐项判定，按原始运行与尝试去重计量。"""
from collections import Counter
import html
import json

import compatibility
from review import digest, require


def comparison(row, legacy, current):
    """额外命中需要可复核原因。未知、完整性拒绝和失配永远不能升级为命中。"""
    reasons = []
    if current and not legacy and row.get("status") in ("exact", "compatible") and not row.get("missing"):
        if row.get("audit") and set(row["audit"]) <= {
                "ImageVersion", "ImageOS", "ImageRelease", "release", "container_digest", "CM_CONTAINER_DIGEST"}:
            reasons.append("audit-only")
        if row.get("rules") and row["changes"].keys() == row["rules"].keys():
            reasons.append("verified-direction")
        if row.get("migrated") and row.get("effective"):
            reasons.append("verified-original")
        if (row.get("normalized") and row.get("effective")
                and set(row["normalized"]) <= compatibility.AUDIT_INPUTS | compatibility.TOOL_INPUTS):
            reasons.append("same-effective-input")
    return dict(old=legacy, new=current, reasons=reasons,
                unexplained=bool(current and not legacy and not reasons))


def gate(observations):
    for row in observations:
        pair = row["comparison"]
        computed = comparison(row, pair["old"], pair["new"])
        require(computed == pair and not computed["unexplained"], "无法解释的额外复用 " + row["name"])


def measurements(work):
    stats, runs = Counter(runs=0, compiled=0, starts=0, inherited=0, whole=0), {}
    actual = set()
    for job in [*work["productions"].values(), *work.get("previous_accepts", []), *work["results"]]:
        repo = job["plan"]["worker"]["repository"]
        for attempt in job["attempts"]:
            identity = (repo, attempt["id"], attempt["attempt"])
            actual.add(identity)
            last = attempt == job["attempts"][-1]
            report = job.get("report", {}) if last else {}
            row = dict(repository=repo, run=identity[1], attempt=identity[2],
                       seconds=attempt.get("seconds", {}).get("job"),
                       compiled=sum(report.get("compile_counts", {}).values()),
                       starts=sum(v.get("starts", 0) for v in report.get("rust_tests", []))
                              + sum(v.get("starts", 0) for v in report.get("suites", {}).values()),
                       probes={k: v["metrics"] for k, v in report.get("environments", {}).items()})
            require(runs.setdefault(identity, row) == row, "同一尝试的环境计量冲突")
    for row in runs.values():
        stats.update(compiled=row["compiled"], starts=row["starts"], runs=1)
    return actual, list(runs.values()), stats


def reuse_counts(work, actual):
    """只统计本批最终验明、且原始生产不在本批的单元。时间没有同条件基线时留空。"""
    rows = []
    for job in work["results"]:
        if not job.get("verified"):
            continue
        plan = job["plan"]
        def outside(records):
            origins = {}
            for name, record in records.items():
                src = record["origin"]
                if (src["repository"], src["run"], src["attempt"]) not in actual:
                    origins[name] = {k:src.get(k) for k in ("repository","run","attempt","id","digest")}
            return origins
        programs = job.get("programs", {})
        reused = outside(programs)
        hits = outside(job.get("choice", {}).get("hits", {}))
        rows.append(dict(platform=plan["platform"], pipeline=plan["pipeline"], programs=reused, tests=hits,
                         host_avoided=int("host" in reused), executions_avoided=len(hits),
                         reuse_rate=len(reused)/len(programs) if programs else None,
                         compiler_cache="not-applicable" if programs and len(reused)==len(programs) else "see-production",
                         estimated_seconds=None, estimate_reason="no-matched-baseline"))
    return rows


def document(work):
    actual, runs, stats = measurements(work)
    rows = []
    basis = work["environment_policy"]
    for job in [*work.get("previous_accepts", []), *work["results"]]:
        plan = job["plan"]
        attempts = [{k: a[k] for k in ("id", "attempt")} for a in job["attempts"]]
        def append(name, kind, record, check):
            where = record["origin"]
            identity = where["repository"], where["run"], where["attempt"]
            inherited = kind == "execution" and identity not in actual
            stats["inherited"] += int(inherited)
            row = dict(candidate=plan["source"]["sha"], platform=plan["platform"], pipeline=plan["pipeline"],
                       name=name, kind=kind, inherited=inherited, current=attempts,
                       origin={k: where.get(k) for k in ("repository", "run", "attempt", "id", "digest")},
                       source=where.get("source", {}).get("sha"), fingerprint=record["fingerprint"],
                       sha256=record.get("sha256"), effective=record.get("effective"),
                       references=(job.get("program_references", {}).get(name, []) if kind == "compile"
                                   else record.get("references", [])),
                       status=check.get("status", "historical" if record.get("snapshot") else "legacy"),
                       changes=check.get("changes", {}), audit=check.get("audit", {}),
                       rules=check.get("rules", {}), missing=check.get("missing", []))
            if check.get("shadow"):
                row["shadow"] = check["shadow"]
            if check and check.get("status"):
                row["migrated"] = record.get("migrated")
                raw = job.get("report", {}).get("environment_checks", {}).get(name, {})
                if raw and raw.get("effective") == row["effective"] and not row["missing"]:
                    row["normalized"] = raw.get("changed_inputs", [])
                legacy = (raw["original"] == raw["requested"] if raw else not row["audit"] and not row["changes"])
                current = not row["missing"] and check["status"] in ("compatible", "exact")
                if raw and set(raw.get("changed_inputs", [])) - (
                        compatibility.TOOL_INPUTS | compatibility.AUDIT_INPUTS):
                    current = False
                row["comparison"] = comparison(row, legacy, current)
            rows.append(row)

        for name, record in job.get("programs", {}).items():
            check = job.get("environment_checks", {}).get(name, {})
            target = job.get("report", {}).get("environments", {}).get("worker")
            if target and record.get("snapshot"):
                check = compatibility.assess(basis["sha"], record["snapshot"], target, "compile",
                                               candidate=work.get("proposed_rules"))
            append(name, "compile", record, check)
        for name, record in {**job.get("choice", {}).get("hits", {}), **job.get("proofs", {})}.items():
            append(name, "execution", record, job.get("execution_checks", {}).get(name, {}))
        if job.get("verified") is False:
            rows.append(dict(kind="reject", status="rejected", candidate=plan["source"]["sha"],
                             platform=plan["platform"], current=attempts, reason=job.get("error", "job failure")))
    stats["whole"] = sum(int(r.get("whole", False)) for r in work["fallback"])
    observations = [r for r in rows if "comparison" in r]
    if basis["enabled"]:
        gate(observations)
    data = dict(version=1, policy=basis, totals=dict(stats), runs=runs, decisions=rows, reuse=reuse_counts(work,actual),
                unexplained=[r["name"] for r in observations if r["comparison"]["unexplained"]],
                fallback=work["fallback"], revoked=work.get("revoked", []))
    return dict(data, digest=digest(data))


def emit(work, out):
    data = work.get("environment_report")
    if not data:
        return
    require(data["digest"] == digest({k: v for k, v in data.items() if k != "digest"}), "环境摘要不一致")
    print("### CI 环境核验", file=out)
    for row in data.get("reuse", []):
        print(f"* {row['platform']} · {row['pipeline']} · 避免 Host 构建 {row['host_avoided']} 次，"
              f"执行 {row['executions_avoided']} 次。编译缓存 {row['compiler_cache']}，缺同条件基线，节省秒数未知。",file=out)
    print("编译 compiled · 实跑 starts · 继承 inherited · 整批回退 whole", file=out)
    print("<pre>", file=out)
    for key in ("policy", "totals", "runs", "decisions", "fallback", "revoked", "unexplained", "digest"):
        items = data[key] if isinstance(data[key], list) else [data[key]]
        for value in items:
            print(html.escape(json.dumps({key: value}, ensure_ascii=False, sort_keys=True, separators=(",", ":")),
                              quote=False), file=out)
    print("</pre>", file=out)
