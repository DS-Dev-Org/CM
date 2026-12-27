"""同一次周期内逐平台配对。只把可核验的完整实跑送入最近五组统计。"""
from statistics import median
from math import isfinite
import json
import re

import performance
from review import digest, required_suites, worker_identity
from timeline import intervals, timestamp
from storage_inventory import PLATFORMS


def phases(steps):
    spans = []
    for step in steps:
        if step.get("conclusion") != "success":
            continue
        name = step["name"]
        phase = performance.phase(name)
        if name in ("准备并编译", "准备工具链和上游", "编译"):
            phase = "build"
        if phase not in ("prepare", "build", "restore", "save"):
            continue
        start, end = timestamp(step.get("started_at")), timestamp(step.get("completed_at"))
        if start is None or end is None or end < start:
            return None
        spans.append([phase,start,end])
    return spans if any(s[0] == "build" for s in spans) else None


def outcomes(job, prefix):
    return [s["conclusion"] for s in job["steps"] if s["name"].startswith(prefix)]


def cache_origin(api, plan, report, job, actor):
    """只按同一个库、原始运行和尝试核对恢复键。无法证明同父代时排除。"""
    repo = plan["worker"]["repository"]
    if (plan["reuse"] != "rebuild" or job["name"] != "verify"
            or report.get("cache_policy", {}).get("compiler") != "success"):
        return None
    path = f"repos/{repo}/actions/jobs/{job['id']}/logs"
    if plan["pipeline"] == "standard":
        restored = report.get("restore", {}).get("sccache", {})
        if restored.get("status") not in ("exact", "prefix") or outcomes(job, "恢复 sccache 快照") != ["success"]:
            return None
        key = restored.get("key") or ""
        prefix = plan["cache"]["sccache"]["key_prefix"]
        match = re.fullmatch(re.escape(prefix) + r"(\d+)-(\d+)", key)
        if not match:
            return None
        log = api(path, binary=True)
        hits = re.split(rb"(?m)^\S+ Cache hit for(?: (?:restore-)?key)?: ("
                        + re.escape(prefix.encode()) + rb"[^\r\n]*)\r?$", log)
        if (len(hits) != 3 or hits[1] != key.encode()
                or not re.search(rb"(?m)^\S+ Cache restored successfully\r?$", hits[2])):
            return None
        rid, attempt = match.groups()
        workflow = None
    else:
        if outcomes(job, "Run jdx/mr-boxington-action@") != ["success"]:
            return None
        log = api(path, binary=True)
        if re.findall(rb"(?m)^\S+   backend: (\w+)\r?$", log) != [b"github"]:
            return None
        rows = re.findall(rb"(?m)^\S+ Cache hit for (?:restore-)?key: ([\w.-]+)-incremental-([0-9a-f]{40})-run-(\d+)-(\d+)\r?$", log)
        if len(rows) != 1:
            return None
        prefix, workflow, rid, attempt = [s.decode() for s in rows[0]]
        restored = re.findall(rb"(?m)^\S+ Restored mbx cache from ([\w.-]+)\r?$", log)
        if prefix != report.get("mbx",{}).get("cache_key") or restored != [prefix.encode()]:
            return None
        key = f"{prefix}-incremental-{workflow}-run-{rid}-{attempt}"
    if int(rid) == job["run_id"]:
        return None
    run = api(f"repos/{repo}/actions/runs/{rid}/attempts/{attempt}")
    title = re.fullmatch(r"CM " + re.escape(plan["platform"]) + r" ([0-9a-f]{40})",run["display_title"])
    if (not title or not worker_identity(run, repo, actor, "main") or run["id"] != int(rid)
            or run["run_attempt"] != int(attempt) or run["conclusion"] != "success"
            or workflow and workflow != run["head_sha"]):
        return None
    # mbx 的键记录构建库提交，CM 父代由同一次受信派发的标题绑定。
    return dict(sha=title[1], workflow=run["head_sha"], run=int(rid), attempt=int(attempt), key=digest(key),
                runner=job["id"], repository=repo)


def cold_start(api, plan, job):
    """同一作业内可能再次请求已编译的单元，冷起点由恢复步骤和编译前的目录核验确定。"""
    if plan["reuse"] != "cold" or job["name"] != "verify":
        return None
    mbx = plan["pipeline"] == "mbx"
    if (outcomes(job, "Run actions/cache/restore@") != ["skipped"]
            or outcomes(job, "恢复 sccache 快照") != ([] if mbx else ["skipped"])
            or outcomes(job, "Run jdx/mr-boxington-action@") != (["success"] if mbx else [])):
        return None
    repo = plan["worker"]["repository"]
    log = api(f"repos/{repo}/actions/jobs/{job['id']}/logs", binary=True)
    empty = rb"(?m)^\S+ CM cold input verified empty: cargo, sccache, workspace, upstream\r?$"
    if (len(re.findall(empty, log)) != 1
            or re.search(rb"(?m)^\S+ (?:Cache restored successfully|Restored mbx cache from )", log)):
        return None
    def values(field):
        return re.findall(rb"(?m)^\S+   " + field + rb": ([^\r\n]+)\r?$", log)
    if mbx and (values(b"backend") != [b"local"] or values(b"save-on-workflow-dispatch") != [b"false"]):
        return None
    return dict(backend="local", repository=repo, job=job["id"], run=job["run_id"], attempt=job["run_attempt"])


def build_job(attempt):
    # Linux 冒烟另起作业，编译和缓存回执只来自第一项 verify。
    jobs = attempt["seconds"].get("jobs", [])
    return jobs[0]["id"] if jobs else None


def cold_compiler(plan, report, entry, attempt):
    outcome = report["cache_policy"].get("compiler")
    standard = plan["pipeline"] == "standard"
    local = entry.get("local_sccache" if standard else "local_mbx")
    if (not local or local["backend"] != "local" or local["repository"] != plan["worker"]["repository"]
            or local["run"] != attempt["id"] or local["attempt"] != attempt["attempt"]
            or not local.get("job") or local["job"] != build_job(attempt)):
        return False
    if standard:
        checkout = report["build_inputs"]["host"]["inputs"].get("checkout")
        if not checkout or outcome != "skipped":
            return False
        separator = "\\" if plan["platform"].startswith("windows-") else "/"
        path = checkout + separator + "target/ci-sccache"
        return report["sccache"].get("cache_location") == "Local disk: " + json.dumps(path)
    tool = report["mbx"]
    return (outcome == "success"
            and tool.get("cache_key") == "" and tool.get("cache_hit",True) is None
            and tool.get("cache_save_eligible",True) is None and tool.get("cache_save_reason") == "")


def row(item, entry):
    plan = entry["plan"]
    attempt, = entry["attempts"]
    lane = plan["pipeline"]
    report = entry.get("report", {})
    origin = [plan["worker"]["repository"],attempt["id"],attempt["attempt"]]
    data = dict(lane=lane, platform=plan["platform"], mode=item["mode"], origin=origin,
                url=attempt["url"], sha=plan["source"]["sha"], parent=item["parent"],
                conclusion=attempt.get("conclusion"), errors=[], artifact=entry.get("artifact_id"),
                digest=entry.get("digest"))
    errors = data["errors"]
    if not entry.get("verified"):
        reason = attempt.get("resource_failure") or attempt.get("conclusion")
        if attempt.get("log_unavailable"):
            reason = "missing-log"
        errors.append(reason if reason and reason != "success" else "unconfirmed")
        return data
    if (plan["purpose"] != "compare" or plan["reuse"] != item["mode"] or item["sha"] != data["sha"]
            or entry.get("inherited") or origin[2] != 1 or not data["digest"]):
        errors.append("wrong-sample")
    actual = report["compile_counts"]
    invocations = report["compiler_runs"]
    if (actual.get("host") != 1 or any(n != 1 for n in actual.values())
            or any(v["action"] != "compiled" for v in report["programs"].values())):
        errors.append("program-reuse")
    driver = "cargo" if lane == "standard" else "mbx"
    if not invocations or any(j["driver"] != driver or j["exit"] != 0 for j in invocations):
        errors.append("executor")
    stats = report.get("sccache",{}).get("stats",{})
    if lane == "standard":
        hits = sum(stats.get("cache_hits",{}).get("counts",{}).values())
        misses = sum(stats.get("cache_misses",{}).get("counts",{}).values())
        if not stats.get("compile_requests"):
            errors.append("no-compiler-requests")
        bypasses = stats.get("requests_not_cacheable")
        version = plan["sccache_version"]
    else:
        mbx = report["mbx"]
        version = mbx["version"]
        stats = mbx["compilations"]
        hits, misses, bypasses = (stats[k] for k in ("hits","misses","bypasses"))
        if version != plan["mbx"]["version"] or hits + misses + bypasses == 0:
            errors.append("mbx-fallback")
    cache = entry.get("pair_cache")
    if item["mode"] == "rebuild" and (not cache or cache["sha"] != item["parent"]
            or cache.get("repository") != origin[0] or cache.get("run") in (None, origin[1])
            or not cache.get("runner") or cache["runner"] != build_job(attempt)):
        errors.append("unproven-parent")
    if item["mode"] == "cold" and (cache or report["cache_policy"]["reason"] != "cold start"
            or report["cache_policy"]["dependencies"] != "skipped" or not cold_compiler(plan,report,entry,attempt)
            or any(v.get("status") in ("exact","prefix") for v in report["restore"].values())
            or report.get("mbx",{}).get("cache_hit")):
        errors.append("warm-input")
    suites = report["suites"]
    if (set(suites) != required_suites(plan) or any(v["action"] != "executed" or v["status"] != "passed"
                                                 or v["starts"] != 1 for v in suites.values())):
        errors.append("smoke-coverage")
    cases = []
    for group in report["rust_tests"]:
        names = sorted((b,c) for b,c,flag in group["selection"] if flag=="selected")
        if (not names or names != sorted(tuple(r[:2]) for r in group["cases_ms"])
                or group["exit"] or group["starts"] != 1 or group["retries"] or group["failures"]):
            errors.append("test-coverage")
        cases.extend(group["selection"])
    if not cases:
        errors.append("no-rust")
    spans = entry.get("pair_spans")
    cost = intervals([s[1:] for s in spans]) if spans else {}
    if not cost or not isfinite(cost["seconds"]):
        errors.append("missing-time")
    facts = report["build_inputs"]["host"]["inputs"]
    architecture, layers = {}, {}
    for key, env in report["environments"].items():
        architecture[key] = {k:v for k,v in env["identity"].items() if k != "pipeline"}
        if architecture[key].get("container") and not env["audit"].get("container_digest"):
            errors.append("container-unknown")
        layers[key] = digest([architecture[key],env["tools"],env["audit"]])
    if "worker" not in layers or (plan["platform"].startswith("linux-") and "native-smoke" not in layers):
        errors.append("missing-environment")
    timings = attempt["seconds"]
    profile = {k:facts[k] for k in ("profile","triple","features","recipe","rustc","upstream/Cargo.lock")}
    data.update(version=version, scope=digest([profile,sorted(cases),sorted(suites),plan["toolchain"]]),
                environment=digest(layers), architecture=architecture, profile=facts["profile"],
                cost=cost.get("seconds"), overlap=cost.get("overlap"), cache=cache,
                hits=hits, misses=misses, bypasses=bypasses, requests=len(invocations),
                tests=len(cases), suites=sorted(suites), queue=timings["queue"], runner=timings["job"],
                total=timings["total"], transfers=entry.get("performance",{}).get("transfers",{}),
                staging=report.get("transfers",{}), local_mbx=entry.get("local_mbx"),
                local_sccache=entry.get("local_sccache"),
                test_seconds=sum(report["steps"][k]["seconds"] for k in ("test","smoke")),
                package_seconds=report["steps"].get("package",{}).get("seconds"),
                peak_bytes=report["measurements"]["compile"]["resources"].get("peak",{}).get("tree_rss_bytes"))
    return data


def pairs(key, item, results):
    for platform in sorted(PLATFORMS):
        left, right = (results[platform+"/"+lane] for lane in ("standard","mbx"))
        errors = left["errors"] + right["errors"]
        for name in ("sha","parent","platform","mode","environment","scope","profile"):
            if not left.get(name) or left.get(name) != right.get(name):
                errors.append("mismatch-" + name)
        if left["lane"] != "standard" or right["lane"] != "mbx" or left["origin"][0] == right["origin"][0]:
            errors.append("wrong-lane")
        group = digest([platform,item["kind"],item["mode"],left.get("scope"),left.get("environment"),
                        left.get("version"),right.get("version"),item.get("scenario","push")])
        yield dict(event=key, platform=platform, kind=item["kind"], mode=item["mode"], group=group,
                   created=item["created"], standard=left, mbx=right, excluded=sorted(set(errors)))


def summarize(history):
    rows, seen, groups = [], set(), {}
    for sample in sorted(history, key=lambda v:(v["created"],v["event"],v["platform"])):
        row = dict(sample, excluded=list(sample["excluded"]))
        identities = [(row["event"],row["platform"]), *(tuple(row[l]["origin"]) for l in ("standard","mbx"))]
        if any(identity in seen for identity in identities):
            row["excluded"].append("duplicate")
        rows.append(row)
        selected = groups.setdefault(row["group"],[])
        if not row["excluded"]:
            seen.update(identities)
            selected.append(row)
    totals = {}
    for group, selected in groups.items():
        window = selected[-5:]
        values = {k:median([v[k]["cost"] for v in window]) if len(window)==5 else None
                  for k in ("standard","mbx")}
        baseline = values["standard"]
        saved = baseline-values["mbx"] if baseline is not None else None
        totals[group] = dict(valid=len(selected), missing=5-len(window), events=[v["event"] for v in window],
                             medians=values, median_delta_seconds=saved, reduction=saved/baseline if baseline else None)
    return dict(history=rows, groups=totals)


def render(summary, out):
    print("## 独立编译对照", file=out)
    print("| 平台 | 组别 | 有效对数 | 尚缺 | 标准秒 | mbx 秒 | 差值秒 | 降幅 |", file=out)
    print("|---|---|---:|---:|---:|---:|---:|---:|", file=out)
    shown = set()
    for sample in reversed(summary["history"]):
        key = sample["group"]
        if key in shown:
            continue
        shown.add(key)
        group = summary["groups"][key]
        left, right = group["medians"]["standard"], group["medians"]["mbx"]
        rate = group["reduction"]
        cell = lambda v: "—" if v is None else f"{v:.2f}"
        print(f"| {sample['platform']} | {sample['kind']} / {sample['mode']} · {key[:8]} | {group['valid']} | "
              f"{group['missing']} | {cell(left)} | {cell(right)} | {cell(group['median_delta_seconds'])} | "
              f"{'—' if rate is None else f'{rate:.1%}'} |",file=out)
    for sample in summary["history"]:
        if sample["excluded"]:
            print(f"* {sample['platform']} · [标准]({sample['standard']['url']}) · [mbx]({sample['mbx']['url']})"
                  f" · {', '.join(sample['excluded'])}",file=out)
    print("缺少同类五对时不计算降幅。观测不会切换构建方式。",file=out)
