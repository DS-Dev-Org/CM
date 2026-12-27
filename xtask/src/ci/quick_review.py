"""只读复核 52165904019 的预定配对。每份原件只接收一次，绝不执行工件。"""
import hashlib
import io
import json
import os
from pathlib import Path
import re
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
SHA = "e2f69f079fb19d26ff52dd5e6dbcec2251c86a66"
ROOT = f"repos/{CM}/actions"
RUN = 52165904019
PATH = f"{ROOT}/runs/{RUN}"
run = api(PATH)
require(run["repository"]["full_name"] == CM and run["id"] == RUN and run["run_attempt"] == 1
        and run["event"] == "push" and run["head_sha"] == SHA and run["status"] == "completed"
        and run["head_branch"] == "validation/m1-13-quick-pairs" and run["path"] == ".github/workflows/m1-13-quick-pairs.yml", "运行来源")
jobs = api(f"{PATH}/attempts/1/jobs?per_page=100")["jobs"]
items = api(f"{PATH}/artifacts?per_page=100")["artifacts"]
require(len({j["id"] for j in jobs}) == len(jobs) == 20, "作业范围")
require(len(items) < 100, "工件分页")
seen = set()


def receipt(job, platform, key):
    name = f"rust-tests-{platform}-{key}"
    item, = [a for a in items if a["name"] == name]
    source = item["workflow_run"]
    require(source["head_sha"] == SHA and source["id"] == RUN and source["head_branch"] == run["head_branch"]
            and not item["expired"] and 0 < item["size_in_bytes"] <= 8 << 20 and item["id"] not in seen, name)
    seen.add(item["id"])
    data = api(f"{ROOT}/artifacts/{item['id']}/zip", binary=True)
    require(len(data) == item["size_in_bytes"] and "sha256:" + hashlib.sha256(data).hexdigest() == item["digest"], name)
    scopes = ["examples", "workspace"] if platform == "linux-x64" else ["abi", "examples", "runtime", "sdk"]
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
    # Linux 的首次 xtask 编译在分路计划内。计入完整步骤及 Clippy，保留原统计。
    pre = [s for s in job["steps"] if s["name"].startswith(("探测引导编译并行度", "Run cargo clippy ", "对照十二库"))]
    require(len(pre) == (3 if platform == "linux-x64" else 1), "引导准备")
    service = service_times(job["steps"])
    service["prepare"].extend((timestamp(s["started_at"]), timestamp(s["completed_at"])) for s in pre)
    row["full"] = rust_intervals(measurements, [], service)["rust"]
    row["artifact"] = {k: item[k] for k in ("id", "name", "digest", "size_in_bytes")}
    row["commands"] = commands
    return row, reports


def logs(job, linux):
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
    require(set(elapsed) == set(proof["packages"]) | ({"workspace"} if linux else {"sdk", "runtime"}), "文档、打包缺测")
    return cache, tools, proof, elapsed


def collect(linux, number, arm):
    platform, prefix, label = (("linux-x64", "quick", "ubuntu-26.04") if linux else
                               ("windows-x64", "abi-layout-windows", "windows-2025"))
    job, = [j for j in jobs if j["name"] == f"{prefix} ({number}, {arm})"]
    require(job["head_sha"] == SHA and job["labels"] == [label], "作业来源")
    cost = job_times(run, [job])
    s = dict(entry="quick", platform=platform, pipeline="quick", scenario="warm", mode="auto",
             experiment="test.zlib-rs.opt-level=2" if linux else "87e3b5c",
             origin=f"{CM}/{RUN}/1/{job['id']}", status=job["conclusion"], source=SHA, baseline=BASE,
             queue=cost["queue"], runner=cost["job"], wall=cost["total"], pair=number, arm=arm,
             issues=cost["jobs"][0]["gaps"] + [g for step in cost["steps"] for g in step["gaps"]])
    if s["status"] != "success":
        s["issues"].append("failed-job")
        return s
    row, reports = receipt(job, platform, f"{number}-{arm}")
    cache, tools, proof, elapsed = logs(job, linux)
    env = reports[0]["inputs"]["environment"]
    require(tools[2] == f"{env['ImageOS']}/{env['ImageVersion']}" and
            all(report["inputs"]["environment"] == env for report in reports), "镜像记录")
    if linux:
        profiles = {686167958550422538, 7918770378468074317}
        if arm == "candidate":
            profiles.add(14609292193607121868)
        require(set(proof["profiles"]) == profiles, "zlib-rs 配置")
    inputs, programs, linked = {}, {}, {}
    for r in reports:
        effective = execution_inputs(r["inputs"], "rust")
        require(digest(effective) == r["effective"], "执行指纹")
        binaries = effective.pop("binaries")
        require(sorted(binaries) == sorted(r["targets"]), "程序范围")
        inputs[r["scope"]] = effective
        for name, value in binaries.items():
            # 只有这三个包链接本次重新编译的压缩依赖。保留并按每个编译配置逐个比对。
            affected = linux and name.split("::")[0] in ("cm-runtime", "cm-cli", "cargo-cm")
            (linked if affected else programs)[r["scope"] + "/" + name] = value
    authors = next(r for r in reports if r["scope"] in ("workspace", "sdk"))
    slots = authors["trace"]["jobs"]
    if slots["unknown"] or slots["observed"] != [4] or slots["slots"] != [4] or not 0 < slots["peak"] <= 4:
        s["issues"].append("author-slots")
    require(row["commands"]["examples"]["helper"] == {"source": "nextest", "sha256": authors["pack_helper"]},
            "打包工具来源")
    if linux:
        require(len(linked) == 16 and len(programs) == 10, "编译影响范围")
    row["markers_s"] = elapsed
    row["kernel"] = env["release"]
    row["products"] = proof
    row["linked"] = linked
    row["programs"] = programs
    row["fingerprints"] = {r["scope"]: r["effective"] for r in reports}
    row["coverage"] = {r["scope"]: [r["counts"]["passed"], r["counts"]["ignored"]] for r in reports}
    s["issues"].extend(row["gaps"])
    s.update(selection=digest({r["scope"]:r["selection"] for r in reports}), resources=[label, 4, tools[2]],
             cache=cache, toolchain=tools, assertions=digest(inputs), case_inventory=digest(row["coverage"]),
             artifacts=digest([programs, sorted(linked), proof["mods"], proof["packages"]]),
             result=digest({r["scope"]:r["counts"] for r in reports}), executed=row["executed"],
             rust_us=row["full"]["duration_us"], rust=row["full"]["seconds"], evidence=row)
    return s


results = []
for linux in [True, False]:
    groups = [[collect(linux, i, arm) for arm in ("base", "candidate")] for i in range(1, 6)]
    if linux:
        for side in zip(*groups):
            variants = {(digest(s["evidence"]["linked"]), s["evidence"]["commands"]["examples"]["helper"]["sha256"])
                        for s in side if "evidence" in s}
            if len(variants) > 1:
                for s in side:
                    s["issues"].append("unstable-linked-programs")
        for left, right in groups:
            if all("evidence" in s for s in (left, right)):
                before, after = (s["evidence"]["linked"] for s in (left, right))
                if before.keys() != after.keys() or any(before[k] == after[k] for k in before):
                    left["issues"].append("unexpected-profile-impact")
    result = paired(groups)
    results.append(result)
    print(result["summary"])
with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as f:
    for result in results:
        emit([result], f)
        print("\n| 配对 | 基线 Rust 秒 | 候选 Rust 秒 | 判定 |\n|---|---:|---:|---|", file=f)
        for pair in result["pairs"]:
            left, right = pair["baseline"], pair["candidate"]
            status = ", ".join(pair["excluded"]) or f"{pair['reduction']:.3f}%"
            print(f"| {left['pair']} | {left.get('rust')} | {right.get('rust')} | {status} |", file=f)
        print(file=f)
Path("quick-pairs.json").write_text(json.dumps(results, ensure_ascii=False, allow_nan=False), encoding="utf-8")
