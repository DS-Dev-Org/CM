"""逐项选择最近的真实执行。未完成的意图也是屏障，不能越过它去查旧通过。"""

from datetime import datetime, timezone
import subprocess
import tempfile
from pathlib import Path

import smoke
from catalog import timepoint
from review import digest, require, required_suites, sha256


def sources(plan, manifest):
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
    if "test" in plan["stages"]:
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
        for name in ("host_smoke.py", "extensions.py", "model_io.py"):
            path = "integration/codex/tests/" + name
            body = subprocess.check_output(["git", "cat-file", "blob", manifest["sha"] + ":" + path])
            (base / name).write_bytes(body)
            require(smoke.file_hash(base / name) == fields[path], "脚本输入变化")
        for name in sorted(required_suites(plan)):
            code = smoke.scripts(name, base, not platform.startswith("windows-"))
            if name == "cli" and platform == "linux-x64":
                code["author"] = manifest["author"]
            result[name] = digest(
                [code, shared, fields["xtask/src/ci/smoke.py"], fields["upstream.toml"], fields["Cargo.toml"]]
            )
    return result


def requests(task, programs):
    plan = task["plan"]
    values = {k: v["sha256"] for k, v in programs.items()}
    keys = {}
    for name, version in task["scripts"].items():
        if name == "rust":
            relevant = {k: v for k, v in values.items() if k != "host"}
        else:
            relevant = {
                k: v
                for k, v in values.items()
                if k == "host"
                or name != "cli"
                and (k.startswith("mod-") or k.startswith("test-cm-runtime-test-ext_"))
            }
        # 执行环境与编译环境分开核对。模板变更时先重验执行。
        keys[name] = digest(
            [
                task["policy"]["scope"],
                name,
                version,
                relevant,
                plan["environment"],
                plan["worker"]["sha256"],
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


def decision(task, programs, history, now=None):
    keys = requests(task, programs)
    force = () if task["policy"]["inherit"] else keys
    hits, missing = select(keys, history, now or datetime.now(timezone.utc), force=force)
    # 通过记录可以独立有效，执行新的 Host 断言还需要上一次 Rust 产出的夹具。
    if "rust" in hits and any(k != "rust" and k != "cli" for k in missing):
        fixture = hits["rust"][0].get("fixture")
        if not fixture or timepoint(fixture["expires"]) <= (now or datetime.now(timezone.utc)):
            del hits["rust"]
            missing["rust"] = 1
    return dict(keys=keys, hits={k: v[0] for k, v in hits.items()}, missing=sorted(missing))


def verify_locations(api, records, now):
    """先按原始运行和尝试号核对工件。未发现与到期表示失效，篡改立即终止。"""
    checked = {}
    missing = set()
    for record in records:
        source = record["origin"]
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
            and item["digest"] == source["digest"]
            and item["workflow_run"]["head_sha"] == run["head_sha"] == source["worker"]["sha"]
            and item["name"] == f"cm-{source['name']}-{source['run']}-{source['attempt']}"
            and item["size_in_bytes"] == source["bytes"],
            "原始工件摘要冲突",
        )
        if item["expired"] or now >= min(timepoint(source["expires"]), timepoint(item["expires_at"])):
            missing.add(source["id"])
    return missing


def facts(plan, report, where, fixture, keys):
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
            fixture=fixture if name == "rust" else None,
        )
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
