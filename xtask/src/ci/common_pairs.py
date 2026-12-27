"""只在隔离 Linux x64 工作区测两个消费者，保留所有计时和原始 JUnit。"""
import json
import os
from pathlib import Path
import resource
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import common_ci as ci
from storage_inventory import check, digest

ROOT = Path("target/pairs")


def cpu():
    return sum(r.ru_utime + r.ru_stime for r in
               (resource.getrusage(resource.RUSAGE_SELF), resource.getrusage(resource.RUSAGE_CHILDREN)))


def run(label, review):
    ci.OUT = ROOT / label
    start = time.monotonic_ns()
    used = cpu()
    row = ci.execute(review)
    return dict(scope=label, ns=time.monotonic_ns() - start, cpu_s=cpu() - used,
                junit=row["sha256"], uuid=row["uuid"], list_s=row["list_seconds"], nextest_s=row["wall_seconds"],
                binaries=row["inputs"]["binaries"], config=row["config_sha256"], selection=row["inputs"]["selection"],
                passed=row["counts"]["passed"], selected=[n for _, n, s in row["selection"] if s == "selected"])


def pair(mode, review):
    start = time.monotonic_ns()
    used = cpu()
    first = run(mode + "/first", review)
    second = run(mode + "/second", review if mode == "baseline" else dict(main={}, retain=review["retain"]))
    carried = []
    if mode == "shared":
        check(first["config"] == second["config"] and first["binaries"] == second["binaries"],
              "订阅前程序或配置变动")
        carried = sorted(set(first["selected"]) & review["main"].keys())
    check(set(second["selected"]).isdisjoint(carried)
          and sorted(second["selected"] + carried) == first["selected"], "第二个消费者的行为集合变化")
    return dict(ns=time.monotonic_ns() - start, cpu_s=cpu() - used, subscriptions=carried, rows=[first, second])


if __name__ == "__main__":
    sample = int(os.environ["SAMPLE"])
    check(os.environ["GITHUB_REPOSITORY"] == ci.CM and os.environ["GITHUB_SHA"] == os.environ["GITHUB_WORKFLOW_SHA"]
          and os.uname().machine == "x86_64" and 1 <= sample <= 5, "入口或架构")
    _, review = ci.original()
    # 先单独运行，固定下载、首次编译和工具启动的起点。准备成本计入作业总时长。
    warm = run("prepare", review)
    order = ["baseline", "shared"] if sample % 2 else ["shared", "baseline"]
    parts = {key: pair(key, review) for key in order}
    rows = [warm, *(row for side in parts.values() for row in side["rows"])]
    check(len({r["uuid"] for r in rows}) == 5 and len({digest(r["binaries"]) for r in rows}) == 1
          and len({r["config"] for r in rows}) == 1 and len({r["selection"] for r in rows if r["passed"] == 59}) == 1
          and sorted(r["passed"] for r in rows) == [21, 59, 59, 59, 59], "程序或独立执行身份不符")
    report = dict(schema="cm/common-pair/1", sample=sample, source=ci.BASE, workflow=os.environ["GITHUB_SHA"],
                  run=os.environ["GITHUB_RUN_ID"], attempt=os.environ["GITHUB_RUN_ATTEMPT"], order=order,
                  runner="ubuntu-26.04", host=os.uname().machine, cpus=len(os.sched_getaffinity(0)),
                  image=os.environ["ImageVersion"], toolchain=ci.output("rustc", "-V"),
                  peak_child_kib=resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
                  prepare=warm, results=parts)
    (ROOT / "pair.json").write_text(json.dumps(report, indent=2) + "\n")
