"""独立发布标准结论。测量报告只能引用同一触发事件与尝试号的完整快照。"""

import hashlib
import json
import os
from pathlib import Path
import sys

SUMMARY = Path("target/ci-lane-results.json")


def identity(env):
    return {k:env["GITHUB_" + k.upper()] for k in
            ("repository", "ref", "sha", "workflow_sha", "run_id", "run_attempt", "event_name")}


def file_digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def record(env, path):
    lane = env["KIND"]
    if lane not in ("standard", "mbx"):
        raise ValueError("未批准的流水线")
    digest = None
    if path.is_file():
        batch = json.loads(path.read_bytes())
        expected = "sccache" if lane == "standard" else "mbx"
        if batch["sha"] != env["GITHUB_SHA"] or batch["pipeline"] != expected:
            raise ValueError("其他提交或流水线的报告")
        digest = file_digest(path)
    success = digest is not None and env["REPORT"] == env["RESULT"] == "success"
    return dict(origin=identity(env), lane=lane, status="success" if success else "failure", digest=digest)


def results(env, final):
    origin = identity(env)
    lanes = ["standard"]
    if final and origin["ref"] == "refs/heads/main":
        lanes.append("mbx")
    verdict = {}
    for lane in lanes:
        raw = env.get(lane.upper())
        row = json.loads(raw) if raw else {}
        if not row:
            row = dict(status="missing")
        elif row.get("origin") != origin or row.get("lane") != lane:
            row = dict(status="stale", rejected=row)
        verdict[lane] = row
    return dict(origin=origin, lanes=verdict)


def main(command, env):
    if command == "record":
        row = record(env, Path("target/ci-cache-results.json"))
        with open(env["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
            print("value=" + json.dumps(row, separators=(",", ":")), file=out)
        return
    if command == "verify":
        report = json.loads(SUMMARY.read_bytes())
        if report["origin"] != identity(env):
            raise ValueError("已更换汇总批次")
        for lane, row in report["lanes"].items():
            path = Path(env["RUNNER_TEMP"]) / "cm-cache" / lane / "ci-cache-results.json"
            if row["digest"] != file_digest(path):
                raise ValueError("下载报告与原始回执不符")
        return
    if command not in ("standard", "summary"):
        raise ValueError("未知报告用途")
    report = results(env, command == "summary")
    with open(env["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
        print("## CM · " + env["GITHUB_SHA"], file=out)
        for lane, row in report["lanes"].items():
            print(f"* {lane} · {row['status']}", file=out)
    if command == "standard":
        if report["lanes"]["standard"]["status"] != "success":
            raise ValueError("标准构建未通过或缺少原始回执")
        return
    SUMMARY.parent.mkdir(exist_ok=True)
    SUMMARY.write_text(json.dumps(report, indent=2), encoding="utf-8")
    if all(row.get("digest") for row in report["lanes"].values()):
        with open(env["GITHUB_ENV"], "a", encoding="utf-8") as out:
            print("CM_REPORTS_READY=true", file=out)


if __name__ == "__main__":
    main(sys.argv[1], os.environ)
