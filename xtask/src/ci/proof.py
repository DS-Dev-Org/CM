"""按 GitHub 返回的运行、工件 ID 和传输摘要核验结果。特权端不解包可执行文件。"""
from datetime import datetime, timezone, timedelta
import hashlib
import io
import json
import zipfile

from review import matches, require, validate_report
from cost import consumption


def date(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def exact(pairs):
    values = dict(pairs)
    require(len(values) == len(pairs), "重复的 JSON 字段")
    return values


def artifact(rows, run, kind, now):
    key = f"cm-{kind}-{run['id']}-{run['run_attempt']}"
    items = [x for x in rows if x["name"] == key]
    require(len(items) == 1, "工件缺失或重复 " + key)
    item = items[0]
    source = item["workflow_run"]
    require(source["id"] == run["id"] and source["head_sha"] == run["head_sha"]
            and source["head_branch"] == "ci-test" and item["id"] > 0, "工件来源 " + key)
    created = date(item["created_at"])
    require(not item["expired"] and created <= now < min(date(item["expires_at"]), created + timedelta(days=7)),
            "工件过期 " + key)
    return item


def decode(data, item, name):
    require(len(data) == item["size_in_bytes"] and
            "sha256:" + hashlib.sha256(data).hexdigest() == item["digest"], "工件传输摘要")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(archive.namelist() == [name] and archive.getinfo(name).file_size <= 8 << 20, "工件清单")
        return json.loads(archive.read(name), object_pairs_hook=exact)


def checked(api, repo, run):
    now = datetime.now(timezone.utc)
    base = f"repos/{repo}/actions/"
    rows = api(base + f"runs/{run['id']}/artifacts?per_page=100")["artifacts"]

    def get(kind, filename):
        item = artifact(rows, run, kind, now)
        require(item["size_in_bytes"] < 8 << 20, "报告过大")
        return decode(api(base + f"artifacts/{item['id']}/zip", binary=True), item, filename), item

    route, _ = get("route", "route.json")
    require(route["run"] == str(run["id"]) and route["attempt"] == str(run["run_attempt"]), "路由尝试号")
    report, item = get("test-report", "cache-report.json")
    return route["plan"], report, item, rows


def check_upload(report, rows, run, now):
    upload = report["artifact"]
    if upload["status"] != "success":
        require(not upload["reusable"], "上传未成功的程序不可复用")
        return
    item = artifact(rows, run, "units", now)
    require(upload["id"] == item["id"] and upload["name"] == item["name"]
            and "sha256:" + upload["sha256"] == item["digest"] and upload["retention_days"] == 7,
            "测试程序上传记录")


def verify_results(api, plan, run, actor):
    repo = plan["worker"]["repository"]
    require(matches(plan, run, actor) and run["conclusion"] == "success", "构建库运行身份或结论")
    received, report, item, rows = checked(api, repo, run)
    require(received == plan, "路由计划有差异")
    validate_report(plan, run, report)
    now = datetime.now(timezone.utc)
    check_upload(report, rows, run, now)
    if plan["platform"].startswith("linux-") and "smoke" in plan["stages"]:
        handoff = artifact(rows, run, "native", now)
        require(report["native_smoke"]["artifact_id"] == handoff["id"], "原生作业输入与运行不符")
    require(all(v["status"] == "not_allowed" for v in report["save"].values()), "测试写入了正式缓存")
    prior = {}

    downloads = {}

    def origin(record, binary):
        rid = record["run"]
        require(type(rid) is int and rid > 0 and rid != run["id"], "来源运行编号")
        if rid not in prior:
            old = api(f"repos/{repo}/actions/runs/{rid}")
            require(old["status"] == "completed" and old["id"] == rid
                    and date(old["created_at"]) <= date(run["created_at"]), "来源运行状态")
            previous, data, output, files = checked(api, repo, old)
            require(matches(previous, old, actor) and previous["worker"] == plan["worker"]
                    and previous["platform"] == plan["platform"] and previous["environment"] == plan["environment"]
                    and previous["source"]["pr"] == plan["source"]["pr"]
                    and previous["source"]["base_ref"] == plan["source"]["base_ref"]
                    and previous["source"]["repository"] == plan["source"]["repository"]
                    and data["sha"] == previous["source"]["sha"] and data["dispatch"] == previous["dispatch"]
                    and data["run_id"] == rid and data["attempt"] == old["run_attempt"], "来源计划")
            prior[rid] = old, data, output, files
        old, data, output, files = prior[rid]
        if binary:
            output = artifact(files, old, "units", datetime.now(timezone.utc))
            require(data["artifact"]["reusable"] is True, "来源程序未获准复用")
            check_upload(data, files, old, datetime.now(timezone.utc))
            downloads[output["id"]] = output["size_in_bytes"]
        require(record["sha"] == data["sha"] and record["attempt"] == old["run_attempt"]
                and output["id"] == record["id"] and output["digest"] == record["digest"], "来源工件身份")
        return data

    for key, program in report["programs"].items():
        if program["action"] == "restored":
            original = origin(program["source"], True)["programs"][key]
            require(original["action"] == "compiled" and original["fingerprint"] == program["fingerprint"]
                    and original["sha256"] == program["sha256"], "原始程序摘要或指纹")
    for name, row in report.get("suites", {}).items():
        if row["action"] == "reused":
            data = origin(row["source"], False)
            original = data["suites"][name]
            require(data["tests"] == "passed" and original["action"] == "executed"
                    and original["status"] == "passed" and original["inputs"] == row["inputs"]
                    and original["fingerprint"] == row["fingerprint"], "原始执行证据")
    return dict(report=report, artifact_id=item["id"], digest=item["digest"],
                usage=consumption(report, rows, downloads))
