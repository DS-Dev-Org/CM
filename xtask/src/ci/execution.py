"""逐项选择最近的真实执行。未完成的意图也是屏障，不能越过它去查旧通过。"""

from datetime import datetime, timezone
import ast
import hashlib
import subprocess
import tempfile
from pathlib import Path

import smoke
import compatibility
import environment
from catalog import timepoint
from review import digest, require, required_suites, sha256


def sources(plan, manifest, consumed=None):
    # 仅从固定的 Git 对象读取文本，调用默认分支上的 AST 分类器。
    fields = manifest["execution"]
    shared = {
        k: v
        for k, v in fields.items()
        if k.startswith("integration/codex/tests/")
        and k.rsplit("/", 1)[-1] not in ("host_smoke.py", "extensions.py", "model_io.py")
    }
    platform = plan["platform"]
    result = {}
    if consumed is None:
        consumed = {}
    if "test" in plan["stages"]:
        consumed["rust"] = manifest.get("runtime", [])
        result["rust"] = digest(
            {
                k: v
                for k, v in fields.items()
                if k
                in (
                    ".config/nextest.toml",
                    "xtask/src/ci/nextest.py",
                    "xtask/src/ci/rust_tests.rs",
                    "xtask/src/ci/tools.rs",
                )
            }
        )
    if "smoke" not in plan["stages"]:
        return result
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp)
        common = set()
        for path in shared:
            body = subprocess.check_output(["git", "cat-file", "blob", manifest["sha"] + ":" + path])
            require(hashlib.sha256(body).hexdigest() == fields[path], "共享脚本输入变化")
            common.update(smoke.reads(ast.parse(body)))
        for name in ("host_smoke.py", "extensions.py", "model_io.py"):
            path = "integration/codex/tests/" + name
            body = subprocess.check_output(["git", "cat-file", "blob", manifest["sha"] + ":" + path])
            (base / name).write_bytes(body)
            require(smoke.file_hash(base / name) == fields[path], "脚本输入变化")
        for name in sorted(required_suites(plan)):
            used = set(common)
            code = smoke.scripts(name, base, not platform.startswith("windows-"), used)
            consumed[name] = sorted(used)
            if name == "cli" and platform == "linux-x64":
                code["author"] = manifest["author"]
            if name == "translation" and platform.startswith("macos-"):
                code["author"] = manifest["author"]
                code["example"] = {k: v for k, v in fields.items() if k.startswith("examples/mods/translate/")}
            result[name] = digest(
                [code, shared, fields["xtask/src/ci/smoke.py"], fields["upstream.toml"], fields["Cargo.toml"]]
            )
    return result


def relevant(plan, name, values):
    if name == "rust":
        return {k: v for k, v in values.items() if k != "host"}
    selected = {k: v for k, v in values.items() if k == "host" or name != "cli" and (
        k.startswith("mod-") or k.startswith("test-cm-runtime-test-ext_"))}
    if name == "translation" and plan["platform"].startswith("macos-"):
        selected["aux-cargo-cm"] = values["aux-cargo-cm"]
    return selected


def requests(task, programs):
    plan = task["plan"]
    values = {k: v["sha256"] for k, v in programs.items()}
    keys = {}
    for name, version in task["scripts"].items():
        # 执行环境与编译环境分开核对。模板变更时先重验执行。
        keys[name] = digest(
            [
                task["policy"]["scope"],
                name,
                version,
                relevant(plan, name, values),
                plan["environment"],
                task.get("execution_template", plan["worker"]["sha256"]),
                plan["toolchain"],
            ]
        )
    return keys


def select(keys, history, now, *, force=(), repeats=1):
    require(type(repeats) is int and repeats > 0 and keys, "必需执行范围为空")
    reuse = {}
    missing = {}
    for name, key in keys.items():
        found = {}
        if name not in force:
            for row in history.get(key, []):
                if (
                    row.get("status") != "passed"
                    or row.get("key") != key
                    or row.get("name") != name
                    or not row.get("complete")
                    or not sha256(row.get("fingerprint"))
                    or not timepoint(row["created"]) <= now < timepoint(row["expires"])
                ):
                    break
                where = row["origin"]
                identity = where["repository"], where["run"], where["attempt"]
                found.setdefault(identity, row)
                if len(found) == repeats:
                    break
        if found:
            reuse[name] = list(found.values())
        if len(found) < repeats:
            missing[name] = repeats - len(found)
    return reuse, missing


def begin(state, request, keys, now):
    history = state.setdefault("executions", {})
    for name, key in keys.items():
        items = history.setdefault(key, [])
        if any(e.get("request") == request for e in items):
            continue
        items.insert(0, dict(name=name, key=key, request=request, status="pending", started=now))
        del items[8:]


def finish(state, request, proofs):
    for name, proof in proofs.items():
        history = state["executions"][proof["key"]]
        (row,) = [v for v in history if v.get("request") == request]
        require(row["name"] == name and row["status"] == "pending", "重复或无关执行结论")
        row.update(proof)


def observed(plan, name, snapshots):
    native = name != "rust" and plan["platform"].startswith("linux-")
    snapshot = snapshots.get("native-smoke" if native else "worker")
    return compatibility.checked(plan, snapshot, native) if snapshot else None


def libraries(plan, name, report):
    programs = report.get("programs", {})
    rows = report.get("program_libraries", {})
    used = set()
    for key in relevant(plan, name, programs):
        names = rows.get(key)
        if names is None:
            return None
        require(isinstance(names, list) and all(isinstance(v, str) for v in names)
                and set(names) <= set(environment.RUNTIMES.get(plan["platform"].split("-")[0], ())),
                "依赖库未登记 " + key)
        used.update(names)
    return sorted(used)


def recheck(task, hits, snapshots):
    """仅复核实际已分配的作业。历史快照不能用另一作业的实时值补齐。"""
    plan = task["plan"]
    policy, _ = compatibility.trusted(plan["dispatch"]["sha"])
    changes = {}
    for name, hit in hits.items():
        target = observed(plan, name, snapshots)
        if target:
            source = hit.get("snapshot")
            if not source or hit.get("libraries", []) is None:
                changes[name] = dict(status="insufficient", missing=["snapshot"])
            else:
                changes[name] = compatibility.compare(policy, source, target, name,
                    libraries=hit.get("libraries", []), consumed=hit.get("consumed", []))
    return changes


def decision(task, programs, history, now=None):
    keys = requests(task, programs)
    force = () if task["policy"]["inherit"] else keys
    hits, missing = select(keys, history, now or datetime.now(timezone.utc), force=force)
    if task.get("environment_policy", {}).get("enabled"):
        for name, (hit,) in list(hits.items()):
            if hit.get("snapshot"):
                libs = hit.get("libraries", [])
                used = task.get("consumed", {}).get(name, [])
                if (libs is None or not all(environment.dependencies(hit["snapshot"], name, libs).values())
                        or used != hit.get("consumed", [])
                        or not all(hit["snapshot"]["audit"].get(k) for k in used)):
                    del hits[name]
                    missing[name] = 1
    # 通过记录可以独立有效，执行新的 Host 断言还需要上一次 Rust 产出的夹具。
    if "rust" in hits and any(k != "rust" and k != "cli" for k in missing):
        fixture = hits["rust"][0].get("fixture")
        if (
            not fixture
            or fixture.get("worker") != task["plan"]["worker"]
            or timepoint(fixture["expires"]) <= (now or datetime.now(timezone.utc))
        ):
            del hits["rust"]
            missing["rust"] = 1
    return dict(keys=keys, hits={k: v[0] for k, v in hits.items()}, missing=sorted(missing))


def built_image(report, name):
    value = report["build_inputs"][name]["inputs"]["env/ImageVersion"]
    require(sha256(value), "缺少编译镜像摘要")
    return value


def tested_image(row):
    value = row["inputs"]["environment"]["ImageVersion"]
    require(isinstance(value, str) and value, "缺少执行镜像版本")
    return hashlib.sha256(value.encode()).hexdigest()


def original_report(api, record, run, items, now, reports):
    """只从同一次受信任运行补读报告。身份、压缩包摘要或已知输入冲突应立即终止。"""
    from proof import artifact, decode

    source = record["origin"]
    rid = source["run"]
    identity = source["repository"], rid, source["attempt"]
    if identity not in reports:
        item = artifact(items.values(), run, "test-report", now)
        require(item["size_in_bytes"] <= 8 << 20, "原始报告过大")
        raw = api(f"repos/{source['repository']}/actions/artifacts/{item['id']}/zip", binary=True)
        data = decode(raw, item, "cache-report.json")
        require(
            (data["run_id"], data["attempt"], data["sha"], data["platform"], data["worker"], data["dispatch"])
            == (
                rid,
                source["attempt"],
                source["source"]["sha"],
                source["platform"],
                source["worker"],
                source["dispatch"],
            ),
            "原始镜像记录身份不符",
        )
        reports[identity] = data
    return reports[identity]


def origin_image(api, record, run, items, now, reports):
    if record.get("image"):
        require(sha256(record["image"]), "镜像摘要不合法")
        return record["image"]
    data = original_report(api, record, run, items, now, reports)
    source = record["origin"]
    if source["name"] == "test-report":
        name = record["name"]
        row = data["rust_tests"][0] if name == "rust" else data["suites"][name]
        require(row["fingerprint"] == record["fingerprint"] == digest(row["inputs"]), "执行环境指纹不符")
        return tested_image(row)
    key = record["key"]
    require(
        all(record[k] == data["programs"][key][k] for k in ("fingerprint", "sha256", "size")),
        "编译环境指纹不符",
    )
    return built_image(data, key)


def image_changes(records, known):
    """按工件实际创建时间选择最近的已验证镜像。时间相同且冲突时停止。"""
    versions = {}
    for record in records:
        source = record["origin"]
        image = record.get("image") or known.get(str(source["id"]))
        require(sha256(image), "未核对生产镜像")
        versions.setdefault(image, {})[source["id"]] = timepoint(source["created"])
    latest = max(max(items.values()) for items in versions.values())
    current = [version for version, items in versions.items() if latest in items.values()]
    require(len(current) == 1, "生产镜像顺序不明确")
    return current[0], sorted(
        i for version, items in versions.items() if version != current[0] for i in items
    )


def migrate(record, data, plan, manifest):
    """生成派生记录，不修改旧工件、原始摘要或有效期。"""
    import witness
    where = record["origin"]
    if where["name"] == "test-report":
        phase = record["name"]
        row = data["rust_tests"][0] if phase == "rust" else data["suites"][phase]
        require(row["fingerprint"] == record["fingerprint"] == digest(row["inputs"]), "旧执行摘要不符")
        if not data.get("environments"):
            return None
        measured = observed(plan, phase, data["environments"])
        used = libraries(plan, phase, data)
        if used is None:
            return None
        record = dict(record, libraries=used)
        effective = digest(environment.execution_inputs(row["inputs"], phase))
    else:
        phase = "compile"
        key = record["key"]
        row = data["programs"][key]
        details = data["build_inputs"][key]
        require(all(record[k] == row[k] for k in ("fingerprint", "sha256", "size"))
                and row["action"] == "compiled" and not details["unknown"]
                and record["fingerprint"] == witness.fingerprint(
                    details["version"], details["inputs"], manifest["units"][key]["files"]),
                "旧编译清单不符 " + key)
        measured = data.get("environments", {}).get("worker")
        effective = digest(compatibility.inputs(details["inputs"]))
        if measured:
            compatibility.checked(plan, measured)
    if not measured or not all(environment.dependencies(measured, phase, record.get("libraries", [])).values()):
        return None
    return dict(record, snapshot=measured, effective=effective, migrated=1)


def verify_locations(api, records, now, *, images=None, expected_image=None, plan=None,
                     derived=None, manifest=None):
    """先按原始运行和尝试号核对工件。未发现与到期表示失效，篡改立即终止。"""
    checked, reports = {}, {}
    missing = set()
    for record in records:
        source = record["origin"]
        if plan:
            worker = source["worker"]
            require(source["repository"] == worker["repository"] == plan["worker"]["repository"]
                    and worker["path"] == plan["worker"]["path"] == ".github/workflows/build.yml"
                    and source["pipeline"] == plan["pipeline"] and source["platform"] == plan["platform"]
                    and source["source"]["repository"] == "DS-Dev-Org/CM"
                    and sha256(worker["sha256"]) and sha256(source["plan"]),
                    "原始工作流、平台或流水线不符")
        key = source["repository"], source["run"], source["attempt"]
        if key not in checked:
            repo, rid, attempt = key
            run = api(f"repos/{repo}/actions/runs/{rid}/attempts/{attempt}")
            require(
                run["id"] == rid
                and run["run_attempt"] == attempt
                and run["status"] == "completed"
                and run["event"] == "workflow_dispatch"
                and run["path"] == ".github/workflows/build.yml"
                and run["actor"]["id"] == 367684286
                and run["head_sha"] == source["worker"]["sha"]
                and run["head_branch"] == source["worker"]["branch"]
                and run["conclusion"] == "success"
                and run["repository"]["full_name"] == run["head_repository"]["full_name"] == repo,
                "原始生产或执行权限不符",
            )
            reply = api(f"repos/{repo}/actions/runs/{rid}/artifacts?per_page=100")
            require(reply["total_count"] == len(reply["artifacts"]), "原始工件页不完整")
            checked[key] = run, {a["id"]: a for a in reply["artifacts"]}
        run, items = checked[key]
        item = items.get(source["id"])
        if not item:
            missing.add(source["id"])
            continue
        require(
            item["workflow_run"]["id"] == source["run"]
            and item["workflow_run"]["head_branch"] == source["worker"]["branch"] == run["head_branch"]
            and item["digest"] == source["digest"]
            and item["workflow_run"]["head_sha"] == run["head_sha"] == source["worker"]["sha"]
            and item["name"] == f"cm-{source['name']}-{source['run']}-{source['attempt']}"
            and item["size_in_bytes"] == source["bytes"],
            "原始工件摘要冲突",
        )
        if item["expired"] or now >= min(timepoint(source["expires"]), timepoint(item["expires_at"])):
            missing.add(source["id"])
            continue
        if derived is not None and "fingerprint" in record and not record.get("snapshot"):
            name = record.get("name", record["key"])
            reports_found = [a for a in items.values()
                             if a["name"] == f"cm-test-report-{source['run']}-{source['attempt']}"]
            if not reports_found or reports_found[0]["expired"] or now >= timepoint(reports_found[0]["expires_at"]):
                derived[name] = None
            else:
                data = original_report(api, record, run, items, now, reports)
                derived[name] = migrate(record, data, plan, manifest)
        if images is not None:
            image = origin_image(api, record, run, items, now, reports)
            require(images.setdefault(str(source["id"]), image) == image, "同一工件的生产镜像不符")
        if expected_image and source["name"] == "test-report":
            if origin_image(api, record, run, items, now, reports) != expected_image:
                missing.add(source["id"])
    return missing


def facts(plan, report, where, fixture, keys, consumed=None):
    output = {}
    for name, key in keys.items():
        if name == "rust":
            (row,) = report["rust_tests"]
            require(
                row["starts"] == 1
                and row["exit"] == 0
                and row["counts"]["passed"] > 0
                and not row["counts"]["unrun"]
                and not row["counts"]["filtered"]
                and not row["failures"]
                and row["selection"],
                "Rust 执行不完整",
            )
        else:
            row = report["suites"][name]
            require(
                row["action"] == "executed" and row["starts"] == 1 and row["status"] == "passed",
                "继承不能生成新执行记录",
            )
        require(digest(row["inputs"]) == row["fingerprint"], "原始执行输入不符")
        effective = digest(environment.execution_inputs(row["inputs"], name))
        require(row.get("effective", effective) == effective, "派生执行输入不符")
        used = (consumed or {}).get(name, [])
        if used:
            effective = digest(environment.execution_inputs(row["inputs"], name, used))
        output[name] = dict(
            status="passed",
            complete=True,
            origin=where,
            key=key,
            name=name,
            fingerprint=row["fingerprint"],
            created=where["created"],
            expires=where["expires"],
            environment=digest(row["inputs"]["environment"]),
            effective=effective,
            consumed=used,
            fixture=fixture if name == "rust" else None,
        )
        if report.get("environments"):
            snapshot = observed(plan, name, report["environments"])
            require(snapshot, "缺少实际执行环境 " + name)
            output[name]["snapshot"] = snapshot
            output[name]["libraries"] = libraries(plan, name, report)
        if plan.get("platform", "").startswith("windows-"):
            output[name]["image"] = tested_image(row)
    return output


def stages(plan, choice):
    required = set(choice["missing"])
    suites = sorted(required - {"rust"})
    package = "package" in plan["stages"]
    if not required and not package:
        return [], []
    result = ["setup", "compile", "test"]
    if suites or package:
        result.append("smoke")
    if package:
        result.append("package")
    return result + ["report"], suites
