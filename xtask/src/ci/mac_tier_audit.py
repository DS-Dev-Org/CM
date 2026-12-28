"""仅用 macOS 两端实跑的摘要和 nextest 起止记录，回放选择与时间交集。"""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import extension_tiers as tiers
import smoke
from storage_inventory import check, load


def selection(arm):
    def hashes(tests):
        shared = {name: smoke.file_hash(tests / name) for name in arm["shared"]}
        common = dict(target=arm["target"], binaries=arm["binaries"], shared=shared,
                      origin=arm["extensions"])
        return {case: smoke.digest(tiers.inputs(case, common, tests)) for case in tiers.CASES}

    check(arm["target"] == "aarch64-apple-darwin" and arm["execution"] == "native"
          and arm["binaries"]["host"] == arm["host_sha256"], "ARM 原件")
    check(all(smoke.file_hash(smoke.TESTS / p) == h for p, h in arm["shared"].items()), "共享输入漂移")
    before = hashes(smoke.TESTS)
    with tempfile.TemporaryDirectory() as tmp:
        tests = shutil.copytree(smoke.TESTS, Path(tmp) / "tests")
        path = tests / "statusbar.py"
        old = 'slot["owner"] == "meter"'
        code = path.read_text()
        check(code.count(old) == 1, "缺状态栏断言")
        path.write_text(code.replace(old, 'slot["owner"] == "other"'))
        after = hashes(tests)
    changed = [case for case in before if before[case] != after[case]]
    check(changed == ["statusbar"], "误排或漏排")
    return dict(before=before, after=after, changed=changed)


def overlap(x64):
    check(x64["target"] == "x86_64-apple-darwin" and x64["execution"] == "rosetta2", "x64 原件")
    spans = {}
    for target, case, start, ms in x64["author_times"]:
        if case in ("template_without_nextest", "new_test_pack_update_and_rejections"):
            check(target == "cargo-cm::author" and case not in spans and start > 0 and ms > 0, "执行区间")
            spans[case] = [start, start + ms]
    check(len(spans) == 2, "缺作者流程")
    starts, ends = zip(*spans.values())
    return dict(spans=spans, overlap_ms=max(0, min(ends) - max(starts)))


if __name__ == "__main__":
    rows = load(HERE / "fixtures/mac-tier-runs.json")
    for name in ("arm64", "x64"):
        row = rows[name]
        check(row["platform"] == "macos-" + name and row["source"] == "7867c3cbeebe5842245a2896cf8720fb633d3885"
              and row["required"] and row["starts"] == 1 and row["retries"] == 0
              and ["extensions", "passed", 1, "executed"] in row["suites"], "来源或执行失败")
    data = dict(schema="cm/mac-audit/1", workflow=os.environ["GITHUB_SHA"],
                run=os.environ["GITHUB_RUN_ID"], selection=selection(rows["arm64"]),
                timing=overlap(rows["x64"]))
    Path("target").mkdir(exist_ok=True)
    Path("target/mac-audit.json").write_text(json.dumps(data, indent=2) + "\n")
