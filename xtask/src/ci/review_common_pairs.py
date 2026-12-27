"""复核两名消费者的行为覆盖和实际执行量，主仓结论限定为 Linux x64。"""
from datetime import datetime
import json
from pathlib import Path
import statistics
import sys
import zipfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import nextest
from storage_inventory import check, digest, load

OUT = Path("target")
SHA = "cd866682ea3d4b0526ca10d747d478e35a24e399"


def stats(values):
    return dict(n=len(values), median=statistics.median(values), minimum=min(values),
                maximum=max(values), total=sum(values))


def elapsed(a, b):
    return (datetime.fromisoformat(b) - datetime.fromisoformat(a)).total_seconds()


def verified(item, jobs, run, rules, seen):
    path = OUT / (str(item["id"]) + ".zip")
    check(item["workflow_run"]["head_sha"] == SHA and item["workflow_run"]["id"] == run["id"]
          and not item["expired"] and item["size_in_bytes"] == path.stat().st_size
          and item["digest"] == "sha256:" + nextest.checksum(path), "工件来源")
    with zipfile.ZipFile(path) as bundle:
        pair = json.loads(bundle.read("pair.json"))
        index = pair["sample"]
        job, = [j for j in jobs if j["name"] == f"pairs ({index})"]
        check(job["conclusion"] == "success" and pair["workflow"] == SHA and pair["run"] == str(run["id"])
              and pair["attempt"] == "1" and item["name"] == f"common-pair-{index}-{run['id']}-1"
              and pair["source"] == "1f1f0380daebc8901b8837dc86149bad4a9f9072", "配对身份")
        base, trial = pair["results"]["baseline"], pair["results"]["shared"]
        rows = [pair["prepare"], *base["rows"], *trial["rows"]]
        expected = ["prepare", "baseline/first", "baseline/second", "shared/first", "shared/second"]
        check([r["scope"] for r in rows] == expected and not base["subscriptions"]
              and trial["subscriptions"] == sorted(rules["main"]), "订阅设置")
        for row in rows:
            prefix = row["scope"] + "/"
            result = json.loads(bundle.read(prefix + "result.json"))
            choice = {(b, n): state for b, n, state in result["selection"]}
            actual = nextest.parse(bundle.read(prefix + "junit.xml"), choice, False)
            required = set(rules["retain"])
            if row["scope"] != "shared/second":
                required.update(rules["main"])
            check(len(choice) == len(result["selection"]) and row["ns"] > 0 and result["starts"] == 1
                  and result["retries"] == result["exit"] == result["list_exit"] == 0
                  and nextest.passed(dict(actual, exit=result["exit"])) and actual["uuid"] not in seen
                  and actual["uuid"] == result["uuid"] == row["uuid"]
                  and actual["sha256"] == result["sha256"] == row["junit"]
                  and result["inputs"]["binaries"] == pair["prepare"]["binaries"]
                  and result["config_sha256"] == pair["prepare"]["config"]
                  and nextest.digest(result["selection"]) == row["selection"]
                  and {(b, n) for (b, n), s in choice.items() if s == "selected"} ==
                  {("xtask::bin/xtask", n) for n in required}, "独立测试输入或终态不等价")
            seen.add(actual["uuid"])
            del row["selected"]
        res = {key: pair[key] for key in ("runner", "host", "cpus", "image", "toolchain", "source")}
        res.update(binary=pair["prepare"]["binaries"], config=pair["prepare"]["config"])
        return dict(index=index, job=job["id"], group=res, order=pair["order"],
                    artifact={k: item[k] for k in ("id", "digest", "expires_at")},
                    queue_s=elapsed(job["created_at"], job["started_at"]),
                    runner_s=elapsed(job["started_at"], job["completed_at"]),
                    end_to_end_s=elapsed(run["created_at"], job["completed_at"]),
                    peak_child_kib=pair["peak_child_kib"], prepare=pair["prepare"], results=pair["results"])


if __name__ == "__main__":
    run = load(OUT / "run.json")
    check(run["id"] == 52184600478 and run["head_sha"] == SHA and run["run_attempt"] == 1
          and run["conclusion"] == "success", "样本运行")
    jobs = load(OUT / "jobs.json")["jobs"]
    rules = load(HERE / "common_ci/review.json")
    seen = set()
    samples = [verified(a, jobs, run, rules, seen) for a in load(OUT / "artifacts.json")["artifacts"]]
    samples.sort(key=lambda x: x["index"])
    check([s["index"] for s in samples] == [1, 2, 3, 4, 5] and len(seen) == 25
          and len({digest(s["group"]) for s in samples}) == 1, "配对分组")
    metrics = {key: stats([s[key] for s in samples])
               for key in ("end_to_end_s", "queue_s", "runner_s", "peak_child_kib")}
    for name in ("baseline", "shared"):
        parts = [x["results"][name] for x in samples]
        metrics[name] = dict(wall_s=stats([p["ns"] / 1e9 for p in parts]),
                             cpu_s=stats([p["cpu_s"] for p in parts]),
                             same_first_s=stats([p["rows"][0]["ns"] / 1e9 for p in parts]))
    for key in ("batch", "same_first"):
        changes = []
        for sample in samples:
            a, b = sample["results"]["baseline"], sample["results"]["shared"]
            if key == "same_first":
                a, b = a["rows"][0], b["rows"][0]
            changes.append(100 * (a["ns"] - b["ns"]) / a["ns"])
        metrics[key + "_pct"] = dict(values=changes, median=statistics.median(changes))
    report = dict(schema="cm/common-pair-review/1", measured=SHA, run=run["id"], attempt=1,
                  workflow=run["path"], elapsed_s=elapsed(run["created_at"], run["updated_at"]),
                  metrics=metrics, pairs=samples, excluded=[], shared=sorted(rules["main"]),
                  retained=sorted(rules["retain"]), coverage="linux-x64 controller, warm, two consumers")
    (OUT / "review.json").write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
