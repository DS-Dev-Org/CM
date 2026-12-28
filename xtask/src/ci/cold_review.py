"""对照两个候选的原始范围，不合并跨版本的结果。"""
import json
import os
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import nextest
import runtime_helpers
import smoke
from storage_inventory import PLATFORMS, check, load

FIRST = "7867c3cbeebe5842245a2896cf8720fb633d3885"
FIX = "c2814a93527add2a45bce8b3f07f26730bffe93e"


def review(row, names):
    platform = row["platform"]
    check(row["mode"] == row["author"] == "cold" and row["lane"] == "standard"
          and row["compiled"] == 26 and row["recovered"] == 0 and not row["cache"]["write"]
          and row["restore"] == {"deps": "miss", "sccache": "miss"}
          and row["save"] == {"deps": "not_allowed", "sccache": "not_allowed"}, "缓存与权限")
    cases = [[*names[i], status] for i, status in row["plan"]]
    check(nextest.digest(cases) == row["selection"], "选择摘要不符")
    choices = {(target, case): status for target, case, status in cases}
    runtime_helpers.verify(choices, platform)
    check(choices["cargo-cm::author", "invoke_native"] == "ignored", "独立助手")
    expected = sorted(i for i, status in row["plan"] if status == "selected")
    counts = row["counts"]
    check(row["exit"] == row["retries"] == 0 and row["starts"] == 1 and sorted(row["actual"]) == expected
          and len(choices) == len(cases) == counts["passed"] + counts["ignored"] == sum(counts.values())
          and counts["passed"] == len(expected), "缺测或重复")
    suites = smoke.expand(smoke.FULL, not platform.startswith("windows-"), row["target"])
    failed = row["source"] == FIRST and platform == "linux-x64"
    check(sorted(row["suites"]) == sorted([[s, "failed" if failed and s == "cli" else "passed", 1, "executed"]
                                           for s in suites]) and row["required"] == (not failed)
          and row["conclusion"] == ("failure" if failed else "success"), "原始结果不符")
    return dict(run=row["run"], uuid=row["uuid"], config=row["config"], selection=row["selection"],
                counts=counts, suites=row["suites"], passed=row["required"], save=row["save"])


if __name__ == "__main__":
    source = load(HERE / "fixtures/cold-review.json")
    by_sha = {FIRST: {}, FIX: {}}
    rows = source["rows"]
    for row in rows:
        group = by_sha[row["source"]]
        check(row["platform"] not in group, "同端重复")
        group[row["platform"]] = review(row, source["names"])
    check(len(rows) == len({r["uuid"] for r in rows}) == len({r["run"] for r in rows}), "复用执行号")
    check(set(by_sha[FIRST]) == PLATFORMS and set(by_sha[FIX]) == PLATFORMS - {"macos-arm64", "macos-x64"},
          "样本边界改变")
    for p, record in by_sha[FIX].items():
        check(all(record[key] == by_sha[FIRST][p][key] for key in ("config", "selection", "counts")),
              "工作区范围改变")
    data = dict(schema="cm/cold-review/1", workflow=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                results=by_sha, missing={k: sorted(PLATFORMS - set(v)) for k, v in by_sha.items()})
    Path("target").mkdir(exist_ok=True)
    Path("target/cold-review.json").write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
