"""按 GitHub 返回的运行、工件 ID 和传输摘要核验结果。特权端不解包可执行文件。"""
from datetime import datetime, timezone, timedelta
import hashlib
import io
import json
import re
import subprocess
import zipfile

from review import matches, require, sha256, validate_report
import execution
from cost import consumption
import catalog
import compatibility
import lineage
import witness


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
            and source["head_branch"] == run["head_branch"] and item["id"] > 0, "工件来源 " + key)
    created = date(item["created_at"])
    days = 1 if kind == "native" else 7 if kind == "units" else 14 if kind.startswith(("rust-","mod-")) else 30
    require(not item["expired"] and created <= now < min(date(item["expires_at"]), created + timedelta(days=days)),
            "工件过期 " + key)
    return item


def decode(data, item, name, *, limit=8 << 20):
    require(len(data) == item["size_in_bytes"] and
            "sha256:" + hashlib.sha256(data).hexdigest() == item["digest"], "工件传输摘要")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        require(archive.namelist() == [name] and archive.getinfo(name).file_size <= limit, "工件清单")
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
    if route["plan"].get("purpose") == "compare" and route["plan"].get("reuse") == "cold":
        require(route.get("isolation") == dict(checkout="empty", cargo="empty", backend="local",restore=False),
                "缺少检出前的冷测空目录记录")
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


def with_container_audit(api, plan, job, report):
    """托管作业只把容器标签放入计划。按同一作业的拉取日志补充审计，保留原报告。"""
    tag = plan["environment"].get("container")
    phases = report.get("environments", {})
    worker = phases.get("worker")
    if not tag or not worker or worker["audit"].get("container_digest"):
        return report
    require(job["name"] == "verify", "容器记录必须来自编译作业")
    path = f"repos/{plan['worker']['repository']}/actions/jobs/{job['id']}/logs"
    try:
        prelude = api(path, binary=True)[:512 * 1024].decode(errors="replace")
    except (subprocess.SubprocessError, TimeoutError):
        return report
    # Docker 拉取结果连续两行，严格绑定标签。原始日志和其他环境值不进入索引。
    pattern = (r"(?m)^\S+ Digest: (sha256:[a-f0-9]{64})\r?\n\S+ Status: "
               r"(?:Downloaded newer image for|Image is up to date for) " + re.escape(tag) + r"\r?$")
    found = re.findall(pattern, prelude)
    if len(found) != 1:
        return report
    audit = dict(worker["audit"], container_digest=found[0])
    updated = dict(worker, audit=audit, container_job=job["id"])
    return dict(report, environments=dict(phases, worker=updated))


def checked_split(api, plan, run, jobs, batch, report, rows, item, now):
    import bundles
    import readiness
    from contract import contract
    from review import digest
    contract(plan)
    base, = [p for p in batch["plans"] if p["platform"] == plan["platform"]]
    require(all(plan[k] == v for k,v in base.items() if k not in ("schema","stages","suites")), "派发版本漂移")
    policy = catalog.access(base,batch["candidate"],[base["worker"]])
    require(plan["scope"] == policy["scope"] and all(report[k] == plan[k] for k in ("role","request","generation")),
            "任务或生产代次错误")
    inputs = batch["manifest"]
    producing = plan["role"] == "produce"
    if producing:
        inputs = dict(inputs,units={k:inputs["units"][k] for k in plan["units"]})
    elif readiness.workspace(plan):
        require(readiness.CAPABILITY in inputs["execution"] and "host" in inputs["units"]
                and batch.get("workspace_only") and batch["choice"]["missing"] == ["rust"]
                and not batch["choice"]["hits"] and policy["inherit"], "工作区验收未授权")
        inputs = dict(inputs, units={k:v for k,v in inputs["units"].items() if k != "host"})
    require(plan["units"].keys() == inputs["units"].keys(), "计划目标与源码不符")
    witness.verify(plan,run,jobs,report,inputs)
    report = with_container_audit(api, plan, jobs[0], report)
    require(all(v["status"] == "not_allowed" for v in report["save"].values()),"测试写入了正式缓存")
    records, downloads, proofs, checks = [], {}, {}, {}
    transfer = None
    if producing:
        outputs = {}
        for key in plan["units"]:
            group = bundles.group(key)
            expected = f"cm-{group}-{run['id']}-{run['run_attempt']}"
            if any(a["name"] == expected for a in rows):
                outputs[key] = (group,artifact(rows,run,group,now))
        # 受限样本可在同一批次传递文件，不能进入维护者索引。
        records = catalog.published(plan,run,report,outputs,dict(policy,publish=True))
        for record in records:
            record.update(shareable=policy["publish"], compilation=plan["units"][record["key"]])
            if report.get("environments"):
                record["snapshot"] = compatibility.checked(plan, report["environments"]["worker"])
                record["effective"] = digest(compatibility.inputs(report["build_inputs"][record["key"]]["inputs"]))
    else:
        choice=batch["choice"]
        if batch.get("selected"):
            if report.get("environments"):
                checks = compatibility.confirm(plan, report, batch["selected"])
            else:
                require(not compatibility.trusted(plan["dispatch"]["sha"])[1]["enabled"],
                        "缺少验收作业的实测快照")
        selected = dict(base, stages=readiness.TEST) if readiness.workspace(plan) else base
        require((plan["stages"],plan["suites"])==execution.stages(selected,choice),"验收范围不符")
        origin=catalog.location(plan,run,item,"report","test-report")
        fixture=None
        if "rust" in choice["missing"] and any(a["name"]==f"cm-fixtures-{run['id']}-{run['run_attempt']}" for a in rows):
            fixture=catalog.location(plan,run,artifact(rows,run,"fixtures",now),"rust","fixtures")
        proofs=execution.facts(plan,report,origin,fixture,{k:choice["keys"][k] for k in choice["missing"]},
                               batch.get("consumed"))
        if "rust" in choice["hits"]:
            require(plan["carry"]["report"]==choice["hits"]["rust"]["origin"]["id"]
                    and plan["carry"]["fingerprint"]==choice["hits"]["rust"]["fingerprint"]
                    and report["test_source"]==plan["carry"] and not report.get("rust_tests"),
                    "Rust 继承来源不符")
        for ref in plan["origins"]:
            for key, expected in ref["programs"].items():
                row = report["programs"][key]
                source = row["source"]
                require(all(row[k] == expected[k] for k in ("sha256","fingerprint","size"))
                        and all(source[k] == ref[k] for k in ("run","attempt","digest","id"))
                        and source["sha"] == ref["source"],"恢复来源与计划不符")
                if ref["id"] not in downloads:
                    target=api(f"repos/{plan['worker']['repository']}/actions/artifacts/{ref['id']}")
                    require(target["digest"] == ref["digest"] and target["id"] == ref["id"]
                            and target["workflow_run"]["id"] == ref["run"] and not target["expired"]
                            and now < catalog.expiry(target,catalog.storage(key)), "工件身份已变")
                    downloads[ref["id"]] = target["size_in_bytes"]
        if plan["platform"].startswith("linux-") and "smoke" in plan["stages"]:
            native = artifact(rows, run, "native", now)
            require(report["native_smoke"]["artifact_id"] == native["id"],
                    "原生作业输入与运行不符")
            transfer = catalog.location(plan, run, native, "transfer", "native")
    references = {}
    if not producing and batch.get("selected"):
        references = lineage.annotate(plan, batch["selected"], checks, proofs, choice["hits"])
    return dict(report=report,artifact_id=item["id"],digest=item["digest"],productions=records,proofs=proofs,
                program_references=references, transfer=transfer,
                usage=consumption(report,rows,downloads), environment_checks=checks)


def failed_environment(api, plan, run, selected, evidence):
    """只接受已认证、未启动编译和测试的恢复阶段工具差异。普通失败维持原结论。"""
    data, basis = compatibility.trusted(plan["dispatch"]["sha"])
    if not basis["enabled"]:
        return None
    repo = plan["worker"]["repository"]
    received, report, item, _ = checked(api, repo, run)
    require(received == plan and report["run_id"] == run["id"] and report["attempt"] == run["run_attempt"]
            and report["source"] == plan["source"] and report["worker"] == plan["worker"]
            and report["dispatch"] == plan["dispatch"] and report["request"] == plan["request"],
            "验收冲突来源不符")
    # 失败报告只用作诊断，不生成通过凭据。原文留在绑定到该次运行的工件内。
    evidence.update(artifact_id=item["id"], digest=item["digest"])
    failures = []
    for row in report.get("rust_tests", []):
        require(isinstance(row, dict), "失败报告格式")
        for target, case, reason in row.get("failures", []):
            if (reason in ("failed", "timeout", "abort") and isinstance(target, str)
                    and isinstance(case, str) and sha256(row["inputs"]["binaries"][target])):
                failures.append(dict(target=target, case=case, status=reason,
                                     sha256=row["inputs"]["binaries"][target]))
    if failures:
        evidence["failed_cases"] = failures
        return None
    if (not report.get("missing_units") or report.get("compiler_runs") or report.get("rust_tests")
            or report.get("suites") or report.get("test_misses")):
        return None
    target = compatibility.checked(plan, report["environments"]["worker"])
    conflict = compatibility.conflict(plan, selected, target)
    if not conflict or set(report["missing_units"]) != conflict["gaps"].keys():
        return None
    for key, source in selected.items():
        row = report["environment_checks"][key]
        require(row["active"] and row["policy"] == basis and row["original"] == source["fingerprint"]
                and row["effective"] == source["effective"] and row["artifact"] == source["origin"]["id"]
                and row["allowed"] == (key not in conflict["gaps"])
                and plan["units"][key] == compatibility.seal(basis, key, source["fingerprint"], source["snapshot"]),
                "环境冲突与已登记输入不符 " + key)
    return target


def verify_results(api, plan, run, actor, jobs, batch):
    repo = plan["worker"]["repository"]
    require(matches(plan, run, actor) and run["conclusion"] == "success", "构建库运行身份或结论")
    received, report, item, rows = checked(api, repo, run)
    require(received == plan, "路由计划有差异")
    validate_report(plan, run, report)
    if plan["schema"] == 3:
        return checked_split(api,plan,run,jobs,batch,report,rows,item,datetime.now(timezone.utc))
    if plan["purpose"] in ("pr", "compare"):
        require(batch and batch.get("manifest") and plan in batch["plans"], "缺少受信任源码清单")
        witness.verify(plan, run, jobs, report, batch["manifest"])
        if plan["purpose"] == "compare":
            report = with_container_audit(api, plan, jobs[0], report)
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
    records = []
    if plan["purpose"] == "pr":
        # 注册信息由默认分支的 test_heads 比对远端模板后固定，不能从报告中读取。
        policy = catalog.access(plan, batch["candidate"], [p["worker"] for p in batch["plans"]])
        if report["artifact"]["reusable"]:
            units = artifact(rows, run, "units", now)
            records = catalog.published(plan, run, report, {k: ("units", units) for k in report["programs"]}, policy)
    return dict(report=report, artifact_id=item["id"], digest=item["digest"], productions=records,
                usage=consumption(report, rows, downloads))
