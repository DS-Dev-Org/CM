"""在只读分支复核 Windows 快检。首对与后续五对分别判定。"""
import hashlib
import io
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess
import sys
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from environment import execution_inputs
from monitor import CM, api
from nextest import digest, parse, passed
from performance import document, paired, emit, rust_intervals, service_times
from proof import decode, exact
from retention import summary
from review import require
from timeline import job_times, timestamp

BASE = "271b476b9fd194f3cf88adf6024bb7ce9abd0c80"
SHA = "127f5c0453fbd35ef831f8b43e40e0a41d40b3af"
ROOT = f"repos/{CM}/actions"
RUN = 53112950250
PAIRS = 5
PATH = f"{ROOT}/runs/{RUN}"
run = api(PATH)
require(run["repository"]["full_name"] == CM and run["id"] == RUN and run["run_attempt"] == 1
        and run["event"] == "push" and run["head_sha"] == SHA and run["status"] == "completed"
        and run["head_branch"] == "validation/m1-13-quick-repro-five" and run["path"] == ".github/workflows/m1-13-quick-repro.yml", "运行来源")
jobs = api(f"{PATH}/attempts/1/jobs?per_page=100")["jobs"]
items = api(f"{PATH}/artifacts?per_page=100")["artifacts"]
require(len({j["id"] for j in jobs}) == len(jobs) == 2*PAIRS, "作业范围")
require(len(items) == 6*PAIRS, "工件范围")
seen = set()
stages = {}


def receipt(job, platform, key):
    name = f"rust-tests-{platform}-{key}"
    item, = [a for a in items if a["name"] == name]
    source = item["workflow_run"]
    require(source["head_sha"] == SHA and source["id"] == RUN and source["head_branch"] == run["head_branch"]
            and not item["expired"] and 0 < item["size_in_bytes"] <= 8 << 20 and item["id"] not in seen, name)
    seen.add(item["id"])
    data = api(f"{ROOT}/artifacts/{item['id']}/zip", binary=True)
    require(len(data) == item["size_in_bytes"] and "sha256:" + hashlib.sha256(data).hexdigest() == item["digest"], name)
    scopes = ["abi", "examples", "runtime", "sdk"]
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        def read(field):
            require(z.namelist().count(field) == 1 and z.getinfo(field).file_size <= 1 << 20, field)
            raw = z.read(field)
            return raw if field.endswith(".xml") else json.loads(raw, object_pairs_hook=exact)
        raw = read("performance.json")
        require(raw["origin"] == dict(run_id=str(RUN), attempt="1", sha=SHA, request=None), name)
        measurements = {k: read(f"resource-{k}.json") for k in ("test-mods", "rust-tests")}
        for m in measurements.values():
            require(m["success"] and m["logical_cpu"] == m["cargo_build_jobs"] == m["bootstrap_jobs"] == 4, "并行度")
        commands = read("commands.json")
        require(sorted(commands) == scopes and commands["examples"]["pack"] ==
                {"tool-concurrency": 0, "turn-budget": 0, "translate": 0}, "打包")
        reports = []
        for scope in scopes:
            r = read(f"{scope}/result.json")
            c = commands[scope]
            require(c["exit"] == c["list_exit"] == c["metadata_exit"] == 0 and
                    (scope in ("abi", "examples") or c["doc_exit"] == 0), scope)
            sel = {(target, case): state for target, case, state in r["selection"]}
            parsed = parse(read(f"{scope}/junit.xml"), sel, platform == "windows-x64")
            ev = r["evidence"]
            require(r["scope"] == scope and r["platform"] == platform and r["retries"] == 0
                    and r["starts"] == 1 and passed(r) and len(sel) == len(r["selection"])
                    and all(r[k] == v for k, v in parsed.items())
                    and digest(r["selection"]) == r["inputs"]["selection"]
                    and digest(r["inputs"]) == r["fingerprint"] == ev["execution"]
                    and r["sha256"] == ev["junit"] and ev["workflow"] == SHA and ev["repository"] == CM
                    and ev["run"] == str(RUN) and ev["attempt"] == "1" and digest(ev) == r["evidence_sha256"], scope)
            reports.append(r)
    report = dict(**raw["origin"], platform=platform, pipeline="quick", measurements=measurements, rust_tests=reports)
    require(document(report, "quick") == raw, "原计量与原件不符")
    row = document(report, "quick", job["steps"])
    summary_name = f"cm-performance-{platform}-{RUN}-1-{key}"
    meta, = [a for a in items if a["name"] == summary_name]
    require(meta["workflow_run"] == source and not meta["expired"] and meta["id"] not in seen
            and 0 < meta["size_in_bytes"] <= 1 << 20, "汇总来源")
    seen.add(meta["id"])
    compact = api(f"{ROOT}/artifacts/{meta['id']}/zip", binary=True)
    require(decode(compact, meta, "summary.json") == summary(raw), "汇总指标不一致")
    row["summary_artifact"] = {k: meta[k] for k in ("id", "name", "digest", "size_in_bytes")}
    # 引导探测、缓存和快检步骤按并集计入。
    pre = [s for s in job["steps"] if s["name"].startswith(("探测引导编译并行度", "Run cargo clippy ", "对照十二库"))]
    require(len(pre) == 1, "引导准备")
    service = service_times(job["steps"])
    service["prepare"].extend((timestamp(s["started_at"]), timestamp(s["completed_at"])) for s in pre)
    row["full"] = rust_intervals(measurements, [], service)["rust"]
    row["artifact"] = {k: item[k] for k in ("id", "name", "digest", "size_in_bytes")}
    mods = measurements["test-mods"]["resources"]
    row["job_clock"] = mods.get("job_clock", {})
    row["sampled_cpu_seconds"] = mods.get("sampled_cpu_seconds")
    row["commands"] = commands
    return row, reports


def split_stages(lines, reports):
    """将 Cargo 自报总时长与本次枚举关联。文档测试也有 test 标记，必须另行消费。"""
    groups = {r["scope"]: r for r in reports}
    sequence = ["abi", "sdk", "doc-sdk", "runtime", "doc-runtime", "examples"]
    rows, pending = {}, None
    for line in lines:
        message = line.partition(" ")[2].strip()
        if m := re.fullmatch(r"Finished `test` profile .* target\(s\) in (\d+\.\d+)s", message):
            require(pending is None, "重复的 Cargo 完成标记")
            pending = float(m[1])
            continue
        run = re.match(r"Starting (\d+) tests? across (\d+) binar(?:y|ies)\b", message)
        doc = re.fullmatch(r"文档测试 (\w+) · exit (?:status|code): 0", message)
        if not run and not doc:
            continue
        require(sequence and pending is not None, "缺少对应的 Cargo 计时")
        key = sequence.pop(0)
        seconds, pending = pending, None
        if doc:
            require(key == "doc-" + doc[1], "文档与枚举混淆")
            rows[doc[1]]["doc_cargo_s"] = seconds
            continue
        require(key in groups, "非预期的测试组")
        r = groups[key]
        require((int(run[1]), int(run[2])) == (r["counts"]["passed"], len(r["targets"])), "测试或程序数不符")
        require(0 < seconds <= r["list_seconds"], "编译时长超出枚举区间")
        rows[key] = dict(build_including_link_s=seconds,
                         other_list_s=round(r["list_seconds"]-seconds, 6), run_s=round(r["wall_seconds"], 6))
    require(not sequence and pending is None and rows.keys() == groups.keys(), "未完成分组核对")
    return rows


def logs(job, reports):
    url = f"{ROOT}/jobs/{job['id']}/logs"
    try:
        data = api(url, binary=True)
    except subprocess.CalledProcessError as exc:
        if b"--allow-escape-sequences" not in exc.stderr:
            raise
        data = subprocess.check_output(["gh", "api", url, "--allow-escape-sequences"])
    lines = re.sub(r"\x1b\[[0-9;]*[a-zA-Z]", "", data.decode(errors="replace")).splitlines()
    def one(pattern):
        result, = [m.group(1) for line in lines if (m := re.match(r"^\S+ " + pattern, line))]
        return result
    cache = one(r'Restored from cache key "([^"]+)" full match: true\.')
    tools = [one(r"(rustc 1\..*)"), one(r"(cargo 1\..*)"), one(r"image=(.+)")]
    proof = json.loads(one(r"CM QUICK PROOF (\{.*\})"), object_pairs_hook=exact)
    require(len(proof["packages"]) == 3 and proof["mods"] and len(set(proof["profiles"])) > 0, "包及夹具")
    # 相邻日志标记间包含切换和报告开销，只是核对分段，不在总计上再次加算。
    elapsed = {}
    for line in lines:
        stamp, _, message = line.partition(" ")
        if re.match(r"\s*Summary\s+\[.* tests run:", message):
            start = timestamp(stamp)
        elif match := re.fullmatch(r"(?:文档测试 (\w+) · exit (?:status|code): 0|Packed (.+\.cmod))", message):
            end = timestamp(stamp)
            key = match[1] or match[2]
            require(key not in elapsed and end >= start, "计时标记")
            elapsed[key] = round(end-start, 6)
            start = end
    require(set(elapsed) == set(proof["packages"]) | {"sdk", "runtime"}, "文档、打包缺测")
    stages[job["id"]] = dict(log_sha256=hashlib.sha256(data).hexdigest(), groups=split_stages(lines, reports))
    return cache, tools, proof, elapsed


def collect(number, arm):
    platform, prefix, label = "windows-x64", "abi-layout-windows", "windows-2025"
    job, = [j for j in jobs if j["name"] == f"{prefix} ({number}, {arm})"]
    require(job["head_sha"] == SHA and job["labels"] == [label], "作业来源")
    cost = job_times(run, [job])
    s = dict(entry="quick", platform=platform, pipeline="quick", scenario="warm", mode="auto",
             experiment="87e3b5c",
             origin=f"{CM}/{RUN}/1/{job['id']}", status=job["conclusion"], source=SHA, baseline=BASE,
             queue=cost["queue"], runner=cost["job"], wall=cost["total"], pair=number, arm=arm,
             issues=cost["jobs"][0]["gaps"] + [g for step in cost["steps"] for g in step["gaps"]])
    if s["status"] != "success":
        s["issues"].append("failed-job")
        return s
    row, reports = receipt(job, platform, f"{number}-{arm}")
    cache, tools, proof, elapsed = logs(job, reports)
    env = reports[0]["inputs"]["environment"]
    require(tools[2] == f"{env['ImageOS']}/{env['ImageVersion']}" and
            all(report["inputs"]["environment"] == env for report in reports), "镜像记录")
    inputs, programs = {}, {}
    for r in reports:
        effective = execution_inputs(r["inputs"], "rust")
        require(digest(effective) == r["effective"], "执行指纹")
        binaries = effective.pop("binaries")
        require(sorted(binaries) == sorted(r["targets"]), "程序范围")
        inputs[r["scope"]] = effective
        for name, value in binaries.items():
            programs[r["scope"] + "/" + name] = value
    authors = next(r for r in reports if r["scope"] in ("workspace", "sdk"))
    slots = authors["trace"]["jobs"]
    if slots["unknown"] or slots["observed"] != [4] or slots["slots"] != [4] or not 0 < slots["peak"] <= 4:
        s["issues"].append("author-slots")
    require(row["commands"]["examples"]["helper"] == {"source": "nextest", "sha256": authors["pack_helper"]},
            "打包工具来源")
    require(len(programs) == 21, "编译影响范围")
    key = f"{number}-{arm}"
    meta, = [a for a in items if a["name"] == f"fields-{key}"]
    require(meta["workflow_run"] == next(a for a in items if a["id"] == row["artifact"]["id"])["workflow_run"]
            and 0 < meta["size_in_bytes"] <= 1 << 20 and not meta["expired"] and meta["id"] not in seen, "PE 来源")
    seen.add(meta["id"])
    pe = decode(api(f"{ROOT}/artifacts/{meta['id']}/zip", binary=True), meta, f"{arm}.json")
    require(pe["arm"] == arm and pe["source"] == pe["workflow"] == SHA and pe["run"] == str(RUN)
            and pe["attempt"] == "1" and pe["selection"] == digest({r["scope"]:r["selection"] for r in reports})
            and pe["coverage"] == {r["scope"]: [r["counts"]["passed"], r["counts"]["ignored"]] for r in reports}, "PE 身份")
    files = programs | {"helper/cargo-cm.exe": authors["pack_helper"]} | proof["mods"]
    for name, (archive, members) in proof["packages"].items():
        package = pe["packages"][name]
        require(package["sha256"] == archive and package["manifest"] == members["mod.toml"]
                and package["license"] == members["LICENSE"] and package["notice"] == members["NOTICE"], "包内清单")
        files[name + "/payload.dll"] = members["payload.dll"]
    require(len(files) == 26 and {k:v["sha256"] for k,v in pe["files"].items()} == files, "整文件摘要")
    row["pe_receipt"] = {k:meta[k] for k in ("id","digest","size_in_bytes")}
    row["repro"] = sum(v["repro"] for v in pe["files"].values())
    for phase in ("test-mods", "rust-tests"):
        data = row["resources"][phase]
        if (data["samples"] < 2 or not data["cpu_seconds"] or data["gaps"]
                or not all(data["peak"].get(k) for k in ("tree_rss_bytes","disk_used_bytes","cpu_cores"))):
            s["issues"].append(phase+"-sampling")
    clock = row["job_clock"]
    if (clock.get("children", 0) <= 0 or clock.get("seconds", 0) <= 0 or
            (clock["end_ticks"]-clock["start_ticks"])/10_000_000 != row["resources"]["test-mods"]["cpu_seconds"]):
        s["issues"].append("short-step-clock")
    row["markers_s"] = elapsed
    row["kernel"] = env["release"]
    row["products"] = proof
    row["programs"] = programs
    row["fingerprints"] = {r["scope"]: r["effective"] for r in reports}
    row["coverage"] = {r["scope"]: [r["counts"]["passed"], r["counts"]["ignored"]] for r in reports}
    s["issues"].extend(row["gaps"])
    s.update(selection=digest({r["scope"]:r["selection"] for r in reports}), resources=[label, 4, tools[2]],
             cache=cache, toolchain=tools, assertions=digest(inputs), case_inventory=digest(row["coverage"]),
             artifacts=digest([files, proof["packages"]]),
             result=digest({r["scope"]:r["counts"] for r in reports}), executed=row["executed"],
             rust_us=row["full"]["duration_us"], rust=row["full"]["seconds"], evidence=row)
    return s


groups = [[collect(i, arm) for arm in ("base", "candidate")] for i in range(1, PAIRS + 1)]
require(len(seen) == len(items), "工件未全部核验")
results = [paired(groups)]
print(results[0]["summary"])
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
    for result in results:
        emit([result], f)
        print("\n| 配对 | 基线 Rust 秒 | 候选 Rust 秒 | 判定 |\n|---|---:|---:|---|", file=f)
        for pair in result["pairs"]:
            left, right = pair["baseline"], pair["candidate"]
            status = ", ".join(pair["excluded"]) or f"{pair['reduction']:.3f}%"
            print(f"| {left['pair']} | {left.get('rust')} | {right.get('rust')} | {status} |", file=f)
        print(file=f)
# 原件中含全部身份、区间、计数和排除规则。补充分段不得改变原判。
meta = api(f"{ROOT}/artifacts/18391632482")
require(meta["workflow_run"]["id"] == 53114194182 and meta["workflow_run"]["head_sha"] ==
        "c75b9802f58d5caf58704f32182cf79f842fa96b" and not meta["expired"] and
        meta["digest"] == "sha256:fc3b9c65d1894e7f719f383101bfe0472458a5585be521f775972b308b28acde", "旧汇总来源")
original = decode(api(f"{ROOT}/artifacts/{meta['id']}/zip", binary=True), meta, "quick-pairs.json")
require(results == original and len(stages) == 10, "原判或来源改变")
report = dict(source=SHA, run=RUN, attempt=1, previous=meta["digest"], jobs=stages, pairs=[], medians={})
for p in results[0]["pairs"]:
    left, right = [int(p[k]["origin"].split("/")[-1]) for k in ("baseline", "candidate")]
    report["pairs"].append([left, right])
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
    print("各组时长中位数（秒）。Cargo 列包含编译和链接，余项包括元数据、枚举与交接。", file=f)
    print("\n| 范围 | 侧别 | Cargo | 枚举余项 | 执行 |\n|---|---|---:|---:|---:|", file=f)
    for group in ("abi", "sdk", "runtime", "examples"):
        report["medians"][group] = []
        for side, ids in zip(("基线", "候选"), zip(*report["pairs"])):
            rows = [stages[i]["groups"][group] for i in ids]
            times = {k: median(r[k] for r in rows) for k in rows[0]}
            report["medians"][group].append(times)
            print(f"| {group} | {side} | {times['build_including_link_s']:.3f} | "
                  f"{times['other_list_s']:.3f} | {times['run_s']:.3f} |", file=f)
Path("quick-stages.json").write_text(json.dumps(report, indent=2, allow_nan=False), encoding="utf-8")
