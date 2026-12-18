"""平台摘要和主仓读取同一组数值。未取得的服务端字段保留缺测，不能作为零耗时。"""
import json
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from comparison import target, compare
from measurements import compile_cost, cache_cost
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
    for key in ("prepare","restore","rust"):
        work.extend(service.get(key,[]))
    for key, row in measures.items():
        if key not in ("test-mods","rust-tests","setup","compile","test"):
            continue
        start = row["started_ms"]/1000
        end = start + row["seconds"]
        if key == "compile":
            for call in compiler:
                if "host" not in call["units"] or "seconds" not in call:
                    continue
                a = call["started_ms"]/1000
                b = a + call["seconds"]
                if not start <= a <= b <= end + 0.002:
                    raise ValueError("Host 编译时钟不在阶段内")
                work.append((start,a))
                excluded.append((a,b))
                start = min(end,b)
        work.append((start,end))
    return dict(rust=intervals(work), host=intervals(excluded))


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
        if data.get("gaps"):
            errors.append(key+"-resources")
    platform = report["platform"]
    measured = windows["rust"]["seconds"] if ran else None
    origin = {key:report.get(key) for key in ("run_id","attempt","sha","request")}
    return dict(version=1, origin=origin, entry=entry, platform=platform,
                pipeline=report.get("pipeline"), mode=report.get("reuse"), goal=target(entry,platform),
                observations=windows, rust_seconds=measured, executed=ran, tests=tests,
                compilation=compile_cost(report), caches=cache_cost(report), resources=resources,
                service={k:intervals(rows)["seconds"] for k,rows in service.items()},
                gaps=errors, performance="unpaired", cost="unpaired")


def render(row):
    def seconds(n):
        return "缺测" if n is None else f"{float(n):.3f} s"
    compilation = row["compilation"]
    counts = compilation["generated"]
    cache = row["caches"]["archive"]
    def value(n):
        return "缺测" if n is None else str(int(n))
    return "\n".join((
        f"#### Rust · {row['entry']} · {row['platform']} · {row['pipeline']}",
        f"实跑阶段观测 {seconds(row['rust_seconds'])}，独立 Host 编译 {seconds(compilation['host']['seconds'])}。"
        f"目标 {row['goal']}%，性能 {row['performance']}，成本 {row['cost']}。",
        f"工作区启动 {value(compilation['workspace']['starts'])}，恢复程序 {compilation['restored']}。"
        f"生成项目 Cargo {value(counts['cargo'])}，主包编译 {value(counts['compiles'])}，"
        f"依赖编译 {value(counts['dependencies'])}。缓存命中 {cache['hits']}/{cache['requests']}。",
        f"枚举和执行范围 {len(row['tests'])}，资源采样阶段 {len(row['resources'])}，待核对字段 {len(row['gaps'])}。",
    ))


def main(argv):
    if argv[0] == "compare":
        result = compare(json.loads(Path(argv[1]).read_bytes()))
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
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
            print(render(row), file=f)
    print(json.dumps(row, allow_nan=False))


if __name__ == "__main__":
    main(sys.argv[1:])
