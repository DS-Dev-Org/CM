"""按用途拆分只含统计值的材料。原始计划、JUnit 和复用证据不在这里复制或处理。"""
import json
import math
from pathlib import Path
import re

STAGES = ("setup", "compile", "test", "smoke", "package", "report", "test-mods", "rust-tests")
METRICS = Path("target/ci-performance")


def numbers(row, keys):
    def checked(n):
        return n if type(n) in (int, float) and 0 <= n <= 2**63 and math.isfinite(n) else None
    return {k:checked(row.get(k)) for k in keys}


def identity(origin):
    def valid(key, pattern):
        value = str(origin.get(key, ""))
        return value if re.fullmatch(pattern, value) else None
    return {k:valid(k, pattern) for k,pattern in (("run_id","[1-9][0-9]{0,19}"), ("attempt","[1-9][0-9]{0,8}"),
                                                 ("sha","[a-f0-9]{40}"), ("request","[a-f0-9]{64}"))}


def summary(row):
    """主仓也只保留固定字段。不可把来自候选的任意键值、步骤输出或跟踪明细延长到 90 天。"""
    compilation = row["compilation"]
    workspace = compilation["workspace"]
    fields = {"entry":("quick","worker"), "mode":("auto","retest","rebuild","clean","cold"),
              "pipeline":("standard","quick","sccache","mbx"),
              "platform":tuple(a+"-"+b for a in ("linux","macos","windows") for b in ("x64","arm64"))}
    labels = {k:row.get(k) if row.get(k) in allowed else None for k,allowed in fields.items()}
    return dict(labels, origin=identity(row["origin"]), **numbers(row, ("rust_seconds","goal","job","artifact")),
                executed=row.get("executed") is True, gaps=len(row["gaps"]),
                workspace=numbers(workspace, ("programs","seconds","starts")),
                requests=numbers(workspace["requests"], ("probe","compile","dependency","link")),
                host=numbers(compilation["host"], ("starts","seconds")),
                generated=numbers(compilation["generated"], ("cargo","compiles","probes","dependencies","link_requests")),
                author_preparation=numbers(compilation.get("author_preparation",{}),
                    ("generated_seconds","compile_seconds","copy_verify_seconds","verify_seconds","copied_bytes")),
                **numbers(compilation, ("restored",)),
                caches={k:numbers(row["caches"][k], ("hits","requests","rate")) for k in ("archive","sccache")},
                service=numbers(row.get("service", {}), ("restore","save","upload","download","prepare","rust")),
                transfers=numbers(row.get("transfers", {}), ("upload_bytes","download_bytes","cache_download_bytes")),
                tests=[dict(numbers(test, ("starts","enumerate","run","overlap_ms")),
                            counts=numbers(test.get("counts") or {}, ("passed","failed","ignored","abort",
                                                                     "timeout","filtered","unrun")))
                       for test in row["tests"][:8]],
                resources={k:dict(numbers(r, ("samples","logical_cpu","cpu_seconds","cargo_build_jobs")),
                                  peak=numbers(r.get("peak",{}), ("cpu_cores","tree_rss_bytes","disk_used_bytes",
                                                                  "disk_free_min_bytes")))
                           for k,r in row.get("resources", {}).items() if k in STAGES})


def write(directory, name, data):
    directory.mkdir(parents=True, exist_ok=True)
    content = json.dumps(data, allow_nan=False, separators=(",",":")).encode()
    (directory / name).write_bytes(content)
    return len(content)


def keep(report, row, directory=METRICS):
    size = write(directory, "summary.json", summary(row))
    # 成功运行不生成过程诊断。即使失败，也不要保留命令、异常原文或环境。
    failed = [k for k in STAGES if report.get("steps",{}).get(k,{}).get("status") == "failed"
              or report.get("measurements",{}).get(k,{}).get("success") is False]
    if failed:
        detail = {}
        for k in failed:
            usage = report.get("measurements",{}).get(k,{}).get("resources",{})
            processes = usage.get("processes",{})
            detail[k] = dict(cgroup=numbers(usage.get("cgroup_events") or {}, ("oom","oom_kill")),
                             processes={p:numbers(processes[p], ("cpu_seconds","processes_peak","rss_bytes_peak"))
                                        for p in ("cargo","rustc","linker","sccache","mbx","cargo-nextest","cm")
                                        if p in processes})
        size += write(directory, "diagnostic.json", dict(origin=identity(row["origin"]), failed=detail))
    return size


def controller(state, directory=METRICS):
    records = [*state.get("controller_jobs", []), *state.get("results", [])]
    rows = [dict(summary(item["performance"]), role="quick" if "plan" not in item else "accept")
            for item in records if item.get("performance")]
    for producer in state.get("flow",{}).get("productions",{}).values():
        if producer.get("verified") and producer.get("performance"):
            rows.append(dict(summary(producer["performance"]), role="produce"))
    if rows:
        dispatch = state["batch"]["dispatch"]
        source = state["batch"].get("candidate",{}).get("source",{})
        return write(directory, "summary.json", dict(origin=identity(dispatch), source=identity(source)["sha"], rows=rows))
    return 0
