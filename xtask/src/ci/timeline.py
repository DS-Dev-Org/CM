"""按 GitHub 作业身份记录实际时间区间。时间为 UTC 秒，区间为左闭右开。"""
from datetime import datetime
from math import isfinite


def timestamp(value):
    if type(value) in (int, float) and isfinite(value):
        return value
    if isinstance(value, str):
        try:
            stamp = datetime.fromisoformat(value.replace("Z", "+00:00"))
            if stamp.tzinfo is not None:
                return stamp.timestamp()
        except (ValueError, OverflowError, OSError):
            pass
    return None


def span(start, end, notes, field):
    if start is None or end is None:
        notes.append(field + ":missing-time")
    elif end < start:
        notes.append(field + ":clock-skew")
    else:
        return end - start
    return None


def intervals(values):
    """同一观察范围内重叠的时间只计一次。空样本不等于零秒。"""
    union = []
    duration = 0
    for begin, end in sorted(values):
        if end < begin:
            raise ValueError("逆序时间区间")
        duration += end - begin
        if union and union[-1][1] >= begin:
            union[-1][1] = max(end, union[-1][1])
        else:
            union.append([begin, end])
    covered = sum(b - a for a, b in union)
    return dict(seconds=covered if union else None, overlap=duration - covered if union else None,
                intervals=union)


def total(values):
    rows = list(values)
    return sum(rows) if rows and None not in rows else None


def job_times(run, jobs):
    """只保留步骤序号与时间，避免把工作流动态生成的命令带入成本记录。"""
    rows, steps = [], []
    created = timestamp(run.get("created_at")) if run["run_attempt"] == 1 else timestamp(run.get("queued_at"))
    ready = created
    for job in jobs:
        if (job["run_id"], job["run_attempt"]) != (run["id"], run["run_attempt"]):
            raise ValueError("作业与尝试号不匹配")
        notes = []
        begin = timestamp(job.get("started_at"))
        end = timestamp(job.get("completed_at"))
        status = job.get("conclusion") or job.get("status")
        unassigned = job.get("runner_id") == 0 and not job.get("steps")
        if unassigned or status == "skipped":
            notes.append("unassigned" if unassigned else "skipped")
            queue = span(ready, end, notes, "queue") if unassigned else None
            runner = None
        else:
            queue = span(ready, begin, notes, "queue")
            runner = span(begin, end, notes, "runner")
        for step in job.get("steps", []):
            if step.get("conclusion") == "skipped":
                continue
            a, b = timestamp(step.get("started_at")), timestamp(step.get("completed_at"))
            gaps = []
            steps.append(dict(job=job["id"], number=step.get("number"), start=a, end=b,
                              status=step.get("conclusion"), seconds=span(a, b, gaps, "step"), gaps=gaps))
        rows.append(dict(id=job["id"], ready=ready, start=begin, end=end, status=status, queue=queue,
                         runner=runner, gaps=notes))
        ready = end
    return dict(jobs=rows, steps=steps, queue=total(j["queue"] for j in rows),
                job=total(j["runner"] for j in rows), total=span(created, ready, [], "total"))


def path(nodes, trigger, finish, controller=None):
    """沿每次最晚就绪的实际前置项反向追溯。总等待与物理作业用时分开。"""
    issues = []
    elapsed = span(trigger, finish, issues, "wall")
    for node in nodes.values():
        for parent in node["needs"]:
            upstream = nodes.get(parent)
            if upstream is None or upstream["end"] is None:
                issues.append("missing-parent:" + parent)
            elif node["start"] is not None and upstream["end"] > node["start"]:
                issues.append("dependency-skew:" + node["key"])
        if node["end"] is not None and finish is not None and node["end"] > finish:
            issues.append("after-summary:" + node["key"])
        issues.extend(node["key"] + ":" + note for note in node["gaps"])
    chain = []
    if nodes and not issues:
        last = max(nodes.values(), key=lambda v: (v["end"], v["key"]))
        while last:
            if last["key"] in chain:
                raise ValueError("循环作业依赖")
            chain.append(last["key"])
            last = max((nodes[k] for k in last["needs"]), key=lambda v: (v["end"], v["key"]), default=None)
    chain.reverse()
    segments = []
    if chain:
        cursor = trigger

        def mark(kind, at, key):
            nonlocal cursor
            if at is not None and at > cursor:
                segments.append(dict(kind=kind, job=key, start=cursor, end=at, seconds=at-cursor))
                cursor = at

        first = nodes[chain[0]]
        if (controller and first["role"] != "quick" and controller["start"] is not None
                and first["ready"] is not None and controller["start"] <= first["ready"]):
            mark("before-controller", controller["ready"], controller["id"])
            mark("queue", controller["start"], controller["id"])
        for key in chain:
            node = nodes[key]
            mark("dispatch-or-verification", node["ready"], key)
            mark("queue", node["start"], key)
            mark("runner", node["end"], key)
        mark("summary", finish, None)
    return dict(trigger=trigger, conclusion=finish, elapsed=elapsed, issues=issues,
                critical_path=chain, segments=segments,
                queue=sum(s["seconds"] for s in segments if s["kind"] == "queue") if chain else None,
                summary_seconds=(finish - nodes[chain[-1]]["end"]) if chain else None,
                jobs=list(nodes.values()))
