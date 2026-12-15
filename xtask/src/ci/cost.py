"""按构建库、运行和尝试号计算实际消耗。候选各自记录等待。"""

from collections import Counter


def summarize(candidates):
    attempts, waits = {}, {}
    for candidate in candidates:
        touched = set()
        for entry in candidate["results"]:
            repo = entry["plan"]["worker"]["repository"]
            for item in entry["attempts"]:
                key = (repo, item["id"], item["attempt"])
                touched.add(key)
                if "seconds" not in item:
                    continue
                sample = dict(seconds=item["seconds"], **item.get("usage", {}))
                if attempts.setdefault(key, sample) != sample:
                    raise ValueError(f"相同运行出现矛盾计量 {key}")
        name = candidate["batch"]["candidate"]["source"]["sha"]
        waits[name] = dict(
            worker_runs=len(touched),
            shared=candidate.get("shared_wait", 0),
            elapsed=candidate.get("elapsed"),
            unmeasured=len(touched - attempts.keys()),
        )
    totals = Counter()
    for row in attempts.values():
        totals.update(queue=row["seconds"]["queue"], runner=row["seconds"]["job"])
        for key in ("upload_bytes", "download_bytes", "host_starts", "tests"):
            if key in row:
                totals[key] += row[key]
    return dict(runs=len(attempts), totals=dict(totals), candidates=waits)


def consumption(report, artifacts, downloads):
    """ZIP 传输量与解包后的文件长度分别报告。"""
    return dict(
        upload_bytes=sum(a["size_in_bytes"] for a in artifacts),
        download_bytes=sum(downloads.values()),
        host_starts=report["compile_counts"].get("host", 0),
        tests=sum(r.get("starts", 0) for r in report.get("rust_tests", []))
        + sum(r.get("starts", 0) for r in report.get("suites", {}).values()),
    )
