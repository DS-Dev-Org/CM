"""平台摘要和主仓读取同一组数值。未取得的服务端字段保留缺测，不能作为零耗时。"""
import hashlib
import io
import json
import zipfile
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from comparison import target, compare
from measurements import compile_cost, cache_cost
import retention
from timeline import intervals, timestamp


def phase(name):
    if name.startswith(("Run actions/cache/restore@", "Run Swatinem/rust-cache@", "恢复 sccache", "Run jdx/mr-boxington-action@")):
        return "restore"
    if name.startswith(("Run actions/cache/save@", "Post Run Swatinem/rust-cache@", "保存 sccache")):
        return "save"
    if name.startswith(("Run actions/upload-artifact@", "保存本次编译成功", "保留已核对")):
        return "upload"
    if name.startswith("Run actions/download-artifact@"):
        return "download"
    if name in ("准备工具链","准备容器中的缓存压缩工具","在用例计时前准备原生测试 mod"):
        return "prepare"
    if name == "按范围验收 Rust 测试、文档和示例包":
        return "rust"
    return None


def service_times(steps):
    out = {}
    for step in steps:
        if step.get("conclusion") == "skipped":
            continue
        name = phase(step.get("name",""))
        a, b = timestamp(step.get("started_at")), timestamp(step.get("completed_at"))
        if name and a is not None and b is not None and b >= a:
            out.setdefault(name,[]).append((a,b))
    return out


def rust_intervals(measures, compiler, service):
    work, excluded = [], []
    def micros(row):
        return row["duration_us"] if "duration_us" in row else round(row["seconds"]*1_000_000)

    def merge(events):
        result = intervals(events)
        return dict(duration_us=result["seconds"],
                    seconds=result["seconds"]/1e6 if events else None,
                    overlap=result["overlap"]/1e6 if events else None,
                    intervals_us=result["intervals"])

    for key in ("prepare","restore","rust"):
        work.extend((round(a*1e6), round(b*1e6)) for a,b in service.get(key,[]))
    for key, row in measures.items():
        if key not in ("test-mods","rust-tests","setup","compile","test"):
            continue
        start = row["started_ms"]*1000
        end = start + micros(row)
        if key == "compile":
            for call in compiler:
                if "host" not in call["units"] or "seconds" not in call:
                    continue
                a = call["started_ms"]*1000
                b = a + micros(call)
                if not start <= a <= b <= end + 2000:
                    raise ValueError("Host 编译时钟不在阶段内")
                work.append((start,a))
                excluded.append((a,b))
                start = min(end,b)
        work.append((start,end))
    return dict(rust=merge(work), host=merge(excluded))


def document(report, entry, steps=None):
    measures = report.get("measurements", {})
    service = service_times(steps if steps is not None else report.get("job_steps", []))
    errors = []
    try:
        windows = rust_intervals(measures, report.get("compiler_runs",[]), service)
    except ValueError:
        windows = dict(rust=intervals([]),host=intervals([]))
        errors.append("clock-skew")
    if steps is None and not report.get("job_steps"):
        errors.append("pending-service-steps")
    if not measures:
        errors.append("missing-measurements")
    rust = report.get("rust_tests",[])
    ran = any(r.get("starts") for r in rust)
    if not ran:
        errors.append("no-test-execution")
    tests = [dict(scope=r.get("scope"), starts=r.get("starts"), counts=r.get("counts"),
                  enumerate=r.get("list_seconds"), run=r.get("wall_seconds"), overlap_ms=r.get("overlap_ms"),
                  parallel=r.get("peaks"), junit=r.get("sha256"), trace=r.get("trace")) for r in rust]
    resources = {}
    for key,m in measures.items():
        data = m.get("resources",{})
        resources[key] = dict(samples=data.get("samples"), cpu_seconds=data.get("cpu_seconds"),
                              peak=data.get("peak",{}), gaps=data.get("gaps",[]))
        if "cargo_build_jobs" in m:
            resources[key].update({k:m.get(k) for k in ("cpu_source","logical_cpu","cargo_build_jobs","cpu_error")})
            if "bootstrap_jobs" in m:
                resources[key]["bootstrap_jobs"] = m["bootstrap_jobs"]
            n = m.get("logical_cpu")
            if (type(n) is not int or n <= 0 or type(m["cargo_build_jobs"]) is not int
                    or n != m["cargo_build_jobs"] or m.get("cpu_error")):
                errors.append(key+"-jobs")
        if data.get("gaps"):
            errors.append(key+"-resources")
    platform = report["platform"]
    measured = windows["rust"]["seconds"] if ran else None
    origin = {key:report.get(key) for key in ("run_id","attempt","sha","request")}
    compilation = compile_cost(report)
    for record in rust:
        data = record.get("author_dependencies",{})
        if data.get("status") == "prepared":
            compilation["author_preparation"] = retention.numbers(data, (
                "generated_seconds","compile_seconds","copy_verify_seconds","verify_seconds",
                "units","files","bytes","copied_bytes"))
    if "compiler_runs" in report and (not report["compiler_runs"] or
                                      any("timing" in r for r in report["compiler_runs"])):
        compilation["timelines"] = [dict(invocation=r["id"], link=r.get("link_observation"),
                                        **r.get("timing",{"status":"unavailable"}))
                                    for r in report["compiler_runs"]]
    return dict(version=1, origin=origin, entry=entry, platform=platform,
                pipeline=report.get("pipeline"), mode=report.get("reuse"), goal=target(entry,platform),
                observations=windows, rust_seconds=measured, executed=ran, tests=tests,
                compilation=compilation, caches=cache_cost(report), resources=resources,
                service={k:intervals(rows)["seconds"] for k,rows in service.items()},
                gaps=errors, performance="unpaired", cost="unpaired")


def quick_report(data, artifact, run, batch, job, platform):
    """PR 提供的是计量数据，不能作为调度或验收依据。只接收固定名称的少量 JSON。"""
    from proof import exact
    from review import require
    origin = artifact["workflow_run"]
    source = batch["candidate"]["source"]
    require(artifact["name"] == "rust-tests-"+platform and not artifact["expired"] and
            origin["id"] == job["run_id"] == run["id"] == batch["quick"]["id"] and
            run["run_attempt"] == job["run_attempt"] == batch["quick"]["attempt"] and
            origin["head_sha"] == run["head_sha"] == source["head_sha"] and
            len(data) == artifact["size_in_bytes"] <= 8 << 20 and
            artifact["digest"] == "sha256:"+hashlib.sha256(data).hexdigest(), "快检工件来源")
    scopes = ("examples","workspace") if platform == "linux-x64" else ("abi","examples","runtime","sdk")
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        def read(name):
            require(z.namelist().count(name)==1 and z.getinfo(name).file_size<=1<<20, "快检字段不完整")
            return json.loads(z.read(name),object_pairs_hook=exact)
        raw = read("performance.json")
        require(raw["entry"]=="quick" and raw["platform"]==platform and raw["pipeline"]=="quick"
                and raw["origin"]["run_id"]==str(run["id"])
                and raw["origin"]["attempt"]==str(run["run_attempt"])
                and raw["origin"]["sha"]==source["sha"], "快检计量批次")
        report = dict(**raw["origin"],platform=platform,pipeline="quick",
                      measurements={k:read(f"resource-{k}.json") for k in ("test-mods","rust-tests")},
                      rust_tests=[read(k+"/result.json") for k in scopes])
        local = document(report,"quick")
        require(raw == local, "快检计量自检")
        remote = document(report,"quick",job["steps"])
        remote.update(artifact=artifact["id"],digest=artifact["digest"],job=job["id"])
        return remote


def render(row):
    def seconds(n):
        return "缺测" if n is None else f"{float(n):.3f} s"
    compilation = row["compilation"]
    counts = compilation["generated"]
    cache = row["caches"]["archive"]
    def value(n):
        return "缺测" if n is None else str(int(n))
    parallel = ", ".join(f"{k} {value(r.get('logical_cpu'))}/{value(r.get('cargo_build_jobs'))}"
                         for k, r in row["resources"].items())
    charts = compilation.get("timelines")
    timing = ("缺测" if charts is None else "本次未生成" if not charts else
              f"已取得 {sum('sha256' in c for c in charts)}/{len(charts)} 份")
    prep = compilation.get("author_preparation")
    author = (f"\n作者依赖生成 {seconds(prep['generated_seconds'])}，"
              f"编译 {seconds(prep['compile_seconds'])}，复制及校验 {seconds(prep['copy_verify_seconds'])}，"
              f"复核 {seconds(prep['verify_seconds'])}，复制 {value(prep['copied_bytes'])} 字节。") if prep else ""
    return "\n".join((
        f"#### Rust · {row['entry']} · {row['platform']} · {row['pipeline']}",
        f"逻辑 CPU / Cargo jobs · {parallel or '缺测'}",
        f"编译时间线 · {timing}{author}",
        f"实跑阶段观测 {seconds(row['rust_seconds'])}，独立 Host 编译 {seconds(compilation['host']['seconds'])}。"
        f"目标 {row['goal']}%，性能 {row['performance']}，成本 {row['cost']}。",
        f"工作区启动 {value(compilation['workspace']['starts'])}，恢复程序 {compilation['restored']}。"
        f"生成项目 Cargo {value(counts['cargo'])}，主包编译 {value(counts['compiles'])}，"
        f"依赖编译 {value(counts['dependencies'])}。缓存命中 {cache['hits']}/{cache['requests']}。",
        f"枚举和执行范围 {len(row['tests'])}，资源采样阶段 {len(row['resources'])}，待核对字段 {len(row['gaps'])}。",
    ))


def paired(pairs, confirmed=False):
    result = compare(pairs, confirmed=confirmed)
    cohort = result["cohort"]
    rate = result.get("median_reduction")
    percent = "缺测" if rate is None else f"{rate:.3f}%"
    growth = result.get("runner_growth")
    change = "缺测" if growth is None else f"{growth:+.3f}%"
    result["summary"] = (
        f"{cohort['entry']} · {cohort['platform']} · {cohort['pipeline']} · {cohort['scenario']} · "
        f"有效配对 {result['count']}/{len(pairs)}，功能异常 {result['functional_failures']}，"
        f"降幅中位数 {percent}，目标 {result['target']}%，性能 {result['performance']}，"
        f"退化 {result['regression']}，累计运行器用时变化 {change}，成本 {result['cost']}。")
    return result


def emit(rows, stream):
    for row in rows:
        print(row["summary"] if "pairs" in row else render(row), file=stream)


def main(argv):
    if argv[0] == "compare":
        result = paired(json.loads(Path(argv[1]).read_bytes()), confirmed=argv[2:] == ["--confirmed"])
        if os.getenv("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
                emit([result], f)
        print(json.dumps(result, ensure_ascii=False, allow_nan=False))
        return
    entry, platform, filename = argv
    path = Path(filename)
    if entry == "quick":
        report = dict(platform=platform, pipeline="quick", measurements={},rust_tests=[],
                      run_id=os.getenv("GITHUB_RUN_ID"),attempt=os.getenv("GITHUB_RUN_ATTEMPT"),
                      sha=os.getenv("GITHUB_SHA"))
        for f in sorted(path.parent.glob("resource-*.json")):
            report["measurements"][f.stem[9:]] = json.loads(f.read_bytes())
        for f in sorted(path.parent.glob("*/result.json")):
            report["rust_tests"].append(json.loads(f.read_bytes()))
    else:
        report = json.loads(path.read_bytes())
    row = document(report, entry)
    retention.keep(report, row)
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            emit([row], f)
    print(json.dumps(row, allow_nan=False))


if __name__ == "__main__":
    main(sys.argv[1:])
