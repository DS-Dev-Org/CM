"""调度器对构建库返回的运行、尝试和测试证据的独立判断。"""
import hashlib
import json
import re

import readiness

RUN_QUEUE_TIMEOUT_SECONDS = 45 * 60


def require(value, message):
    if not value:
        raise ValueError(message)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def sha256(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value)


def worker_identity(run, repository, actor, branch="ci-test"):
    return (run["event"] == "workflow_dispatch" and run["head_branch"] == branch
            and run["repository"]["full_name"] == run["head_repository"]["full_name"] == repository
            and run["actor"]["id"] == actor and run["path"] == ".github/workflows/build.yml")


def awaiting_title(plan, attempt, run, now):
    """派发编号和入口已核对。默认标题只允许继续 GET，不表示已经识别该批次。"""
    platform = plan["platform"]
    kind = plan["pipeline"]
    backend = "sccache" if kind == "standard" else "mbx"
    titles = {"build.yml", "CM test", f"CM test {platform} {kind}", f"CM {platform} {backend}"}
    if (run["id"] != attempt["id"] or run["run_attempt"] != attempt["attempt"]
            or run.get("display_title") not in titles or attempt.get("title_confirmed")):
        return False
    started = attempt.setdefault("title_first_seen",now)
    if not 0 <= now - started < RUN_QUEUE_TIMEOUT_SECONDS:
        return False
    if run["status"] == "queued":
        return not attempt.get("title_running_checks")
    if run["status"] == "in_progress":
        attempt["title_running_checks"] = attempt.get("title_running_checks",0) + 1
        return attempt["title_running_checks"] < 3
    return False


def binding(run, repository, actor):
    if not worker_identity(run, repository, actor):
        return None
    found = re.fullmatch(r"CM test ([a-z0-9-]+) ([1-9]\d*)-([1-9]\d*) ([a-f0-9]{40}) PR([1-9]\d*)(?: accept [0-9a-f]{64} [1-9]\d*)?",
                         run["display_title"])
    if not found:
        return None
    platform, control, attempt, merge, number = found.groups()
    if repository != "DS-Dev-Org/CM-build-" + platform:
        return None
    return int(number), int(control), int(attempt), merge


def matches(plan, run, actor):
    worker, source, dispatch = (plan[k] for k in ("worker", "source", "dispatch"))
    branch = "main" if plan["purpose"] == "push" and plan.get("schema") == 3 else "ci-test"
    if worker["branch"] != branch or worker["sha"] != run["head_sha"]:
        return False
    if plan.get("schema") == 3:
        title = (f"CM test {plan['platform']} {dispatch['run_id']}-{dispatch['attempt']} {source['sha']} "
                 f"PR{source['pr'] or ''} {plan['role']} {plan['request']} {plan['generation']}")
        return worker_identity(run, worker["repository"], actor, branch) and run["display_title"] == title
    if plan["purpose"] == "pr":
        return (plan["pipeline"] == "standard" and binding(run, worker["repository"], actor)
                == (source["pr"], dispatch["run_id"], dispatch["attempt"], source["sha"]))
    title = f"CM test {plan['platform']} {dispatch['run_id']}-{dispatch['attempt']} {source['sha']} PR"
    return (plan["purpose"] in ("manual", "compare", "mbx-upgrade") and source["pr"] is None
            and worker_identity(run, worker["repository"], actor) and run["display_title"] == title)


def cancel_target(run, repository, actor, number, control, attempt, include_older=False):
    if run["status"] == "completed":
        return False
    bound = binding(run, repository, actor)
    if not bound or bound[0] != number:
        return False
    pair = bound[1:3]
    return pair == (control, attempt) or (include_older and pair < (control, attempt))


def resource_failure(message, *, unassigned=False):
    if unassigned:
        return "no-runner"
    lower = message.lower()
    for label, signs in (
        ("disk-full", ("no space left on device", "enospc", "disk full", "not enough space on the disk")),
        ("memory-error", ("out of memory", "oom-kill", "oom_kill", "cannot allocate memory")),
        ("sigkill", ("sigkill", "signal: 9", "signal 9")),
        ("exit-137", ("exit code 137", "exit status 137")),
    ):
        if any(s in lower for s in signs):
            return label
    return None


def infrastructure(conclusion, message):
    if conclusion != "failure":
        return None
    lower = message.lower()
    if resource_failure(message) or any(s in lower for s in ("assertion", "test result: failed", "test timeout", "could not compile",
            "error[e", "out of memory", "oom", "sigkill", "exit code 137", "cancelled")):
        return None
    for name, signals in (
        ("runner", ("runner has lost communication", "runner lost communication",
                    "runner disconnected unexpectedly")),
        ("network", ("temporary failure in name resolution", "connection timed out", "eai_again")),
        ("github", ("github is temporarily unavailable", "github service unavailable",
                    "api.github.com returned 503")),
    ):
        if any(signal in lower for signal in signals):
            return name
    return None


def retry_allowed(attempts):
    # 使用整个目标的历史，禁止在阶段或上层调度中分别计数。
    return len(attempts) == 1 and attempts[0].get("infrastructure") in {"runner", "network", "github"}


def required_suites(plan):
    result = set(plan["suites"])
    if "model-io" in result:
        result.remove("model-io")
        result.update(("resume", "tools"))
        if not plan["platform"].startswith("windows-"):
            result.update(("translation", "budget"))
    return result


def validate_report(plan, run, report):
    require(report["run_id"] == run["id"] and report["attempt"] == run["run_attempt"], "运行和尝试号")
    require(report["sha"] == plan["source"]["sha"] and report["trigger"] == plan["purpose"]
            and all(report[k] == plan[k] for k in ("source", "dispatch", "platform", "worker", "reuse")),
            "计划身份")
    require(report["cache_write"] is False and report["cache_policy"]["write"] is False, "缓存权限")
    require(report["pipeline"] == ("sccache" if plan["pipeline"] == "standard" else "mbx"), "流水线")
    require(sha256(report["manifest_sha256"]), "程序清单")
    programs = report["programs"]
    workspace = (readiness.workspace(plan) and report.get("workspace_only") is True
                 and plan["units"].keys() == programs.keys())
    require(("host" in programs or plan.get("role") == "produce" or workspace) and all(sha256(v["sha256"]) and sha256(v["fingerprint"])
            for v in programs.values()), "编译输入或二进制摘要")
    counts = report["compile_counts"]
    require(counts.keys() == programs.keys(), "实际编译清单")
    for key, program in programs.items():
        count = counts[key]
        require(type(count) is int and (count, program["action"]) in ((0, "restored"), (1, "compiled")),
                "实际编译次数")
        if plan.get("schema") == 3:
            require(count == int(plan["role"] == "produce"), "编译与验收角色不符")
        if count:
            require("source" not in program, "实编程序不能标注恢复来源")
        else:
            require((plan.get("role") == "accept" or (plan["purpose"] == "pr" and plan["reuse"] == "auto"
                    and plan["pipeline"] == "standard")) and isinstance(program.get("source"), dict),
                    "未核对的程序来源")
    if plan.get("schema") != 3 and (plan["reuse"] != "auto" or plan["pipeline"] == "mbx"):
        require(all(n == 1 for n in counts.values()), "要求实编译")
    require(report["required_stages_passed"] is True and all(report["steps"][s]["status"] == "passed"
            for s in plan["stages"]), "阶段未通过")
    require(all(type(report["steps"][s]["seconds"]) in (float, int) and report["steps"][s]["seconds"] >= 0
                for s in plan["stages"]), "阶段时间")
    if "test" in plan["stages"]:
        require(report["tests"] == "passed", "实际测试失败")
    if "smoke" in plan["stages"]:
        if plan["platform"].startswith("linux-"):
            native = report.get("native_smoke", {})
            require(native.get("runner") == plan["environment"]["runner"]
                    and type(native.get("artifact_id")) is int and native["artifact_id"] > 0,
                    "缺少原生 Ubuntu 作业的交接证据")
        require(not report.get("debug_suites") and report["suites"].keys() == required_suites(plan),
                "必需套件不完整")
        for name, row in report["suites"].items():
            inputs = row["inputs"]
            require(row["status"] == "passed" and inputs["case"] == name
                    and row["fingerprint"] == digest(inputs), "套件失败或指纹不符")
            binaries = {k: v["sha256"] for k, v in programs.items()
                        if k == "host" or (name != "cli" and (k == "bwrap" or k.startswith("mod-")))}
            require(inputs["binaries"] == binaries, "执行的程序摘要不符")
            if row["action"] == "reused":
                require(plan["purpose"] == "pr" and plan["reuse"] == "auto" and row.get("source"),
                        "未核对的套件来源")
            else:
                require(row["action"] == "executed" and not row.get("source"), "未知的套件执行方式")


def decision(batch, current, quick, results):
    """结果只对本批次的完整候选有效。普通 mbx 对照不降低标准库的要求。"""
    candidate = batch["candidate"]
    if current != candidate:
        return "stale"
    if quick["id"] != batch["quick"]["id"] or quick["run_attempt"] != batch["quick"]["attempt"]:
        return "stale"
    if "merge_sha" in batch["quick"]:
        # pull_requests 会反映更新后的基线，实际执行的可复用工作流仍绑定原合并提交。
        source = candidate["source"]
        merge = batch["quick"]["merge_sha"]
        path = f"{source['repository']}/.github/workflows/cm-quick.yml@{merge}"
        reference = f"refs/pull/{source['pr']}/merge"
        if (source["sha"] != merge or not any(
                row.get("sha") == merge and row.get("ref") == reference and row.get("path") == path
                for row in (quick.get("referenced_workflows") or []))):
            return "stale"
    if quick["status"] != "completed":
        return "pending"
    if quick["conclusion"] != "success":
        return "failure"
    targets = batch["route"]["targets"]
    if not targets:
        return "success" if batch["route"]["reasons"] else "failure"
    if not current["authorized"]:
        return "pending"
    required = {t["platform"]: set(t["suites"]) for t in targets if not t["blocked_by"]}
    passed = set()
    for entry in results:
        plan = entry["plan"]
        if plan["dispatch"] != batch["dispatch"] or plan["source"] != current["source"]:
            return "stale"
        if plan["purpose"] == "compare" and plan["pipeline"] == "mbx":
            continue
        if not entry.get("verified"):
            return "failure"
        if plan["purpose"] == "mbx-upgrade" and plan["pipeline"] == "mbx":
            continue
        if (plan not in batch["plans"] or plan["purpose"] != "pr" or plan["pipeline"] != "standard"
                or required.get(plan["platform"]) != set(plan["suites"])):
            return "failure"
        passed.add(plan["platform"])
    if passed != required.keys():
        return "failure"
    return "pending" if any(t["blocked_by"] for t in targets) else "success"
