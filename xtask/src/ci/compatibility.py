"""默认分支独立核对环境。候选的规则文件只作为数据参与对照。"""
import json
from pathlib import Path
import re
import subprocess

import environment
from review import digest, require, required_suites

PATH = "xtask/src/ci/environment-rules.json"
MAX_RULE_BYTES = 64 * 1024
SYSTEM = {
    "windows": {"msvc", "linker", "windows_sdk"},
    "macos": {"xcode", "clang", "apple_sdk", "linker"},
    "linux": {"cc", "glibc", "linker"},
}
TARGETS = {"x64": "x86_64", "arm64": "aarch64"}


def number(text):
    require(isinstance(text, str) and re.fullmatch(environment.VERSION, text), "工具版本格式不符")
    return tuple(map(int, text.split(".")))


def parse(raw):
    def exact(items):
        obj = dict(items)
        require(len(obj) == len(items), "规则字段重复")
        return obj

    require(len(raw) <= MAX_RULE_BYTES, "环境规则过大")
    data = json.loads(raw, object_pairs_hook=exact)
    require(type(data) is dict and data.keys() == {"version", "enabled", "exceptions"}
            and type(data["version"]) is int and data["version"] > 0
            and type(data["enabled"]) is bool and type(data["exceptions"]) is list, "规则格式不符")
    seen = set()
    for row in data["exceptions"]:
        require(type(row) is dict and row.keys() == set(
            "id stage tool platform arch from to evidence status".split())
            and re.fullmatch("[a-z0-9-]{1,64}", row["id"]) and row["id"] not in seen, "规则标识不符")
        seen.add(row["id"])
        system, _, arch = row["platform"].partition("-")
        require(system in SYSTEM and arch in TARGETS and TARGETS[arch] == row["arch"]
                and row["status"] in ("active", "revoked") and isinstance(row["evidence"], str)
                and row["evidence"].strip() and len(row["evidence"]) <= 512, "规则范围或证据缺失")
        # 项目锁、ABI、部署目标、文件内容和指纹永远不进入版本例外。
        require(row["tool"] in SYSTEM[system] | {"python"} and re.fullmatch("[a-z][a-z0-9_-]*", row["stage"]),
                "工具不允许使用版本例外")
        for field in ("from", "to"):
            bounds = row[field]
            require(isinstance(bounds, list) and len(bounds) == 2
                    and number(bounds[0]) <= number(bounds[1]), "规则范围不符")
    return data


def metadata(data, sha):
    require(re.fullmatch("[a-f0-9]{40}", sha), "规则来源提交无效")
    return dict(sha=sha, version=data["version"], digest=digest(data), enabled=data["enabled"])


def trusted(sha):
    # 只从调度器自己的固定检出读取，不使用计划指定的路径。
    data = parse(Path(__file__).with_name("environment-rules.json").read_bytes())
    return data, metadata(data, sha)


def proposal(sha):
    """只读普通 Git blob。缺失、格式错误和越权提案不能影响实际判定。"""
    require(re.fullmatch("[a-f0-9]{40}", sha), "候选提交无效")
    ref = sha + ":" + PATH
    size = subprocess.run(["git", "cat-file", "-s", ref], capture_output=True, check=False)
    if size.returncode:
        return None
    if int(size.stdout) > MAX_RULE_BYTES:
        return {"rejected": "size"}
    try:
        raw = subprocess.check_output(["git", "cat-file", "blob", ref], stderr=subprocess.DEVNULL)
        return parse(raw)
    except (subprocess.CalledProcessError, ValueError, TypeError, AttributeError, RecursionError):
        return {"rejected": "format"}


def exception(data, identity, phase, tool, delta):
    if delta["reason"] != "different" or not all(
            re.fullmatch(environment.VERSION, str(delta[k])) for k in ("from", "to")):
        return None
    stages = {phase}
    if tool == "python":
        # 主仓逐对核对，不从反向或中间版本推导。组名不是可派发的套件。
        suites = required_suites({"platform": identity["platform"], "suites": ["cli", "extensions", "model-io"]})
        series = environment.python_series(delta["from"])
        if (not data["enabled"] or phase not in suites or not series
                or series != environment.python_series(delta["to"])):
            return None
        stages.add("host-smoke")
    matches = []
    for row in data["exceptions"]:
        if (row["stage"] not in stages or (identity["platform"], identity["arch"], tool) !=
                (row["platform"], row["arch"], row["tool"])):
            continue
        if all(number(row[k][0]) <= number(delta[k]) <= number(row[k][1]) for k in ("from", "to")):
            matches.append(row)
    if len(matches) == 1 and matches[0]["status"] == "active":
        row = matches[0]
        return {"id": row["id"], "digest": digest(row), "evidence": row["evidence"]}
    return None


def compare(data, source, target, phase, libraries=(), consumed=()):
    require(source["format"] == target["format"] == environment.FORMAT, "快照版本不支持")
    delta = environment.differences(source, target, phase, libraries)
    audit = {}
    for key in sorted(source["audit"].keys() | target["audit"].keys() | set(consumed)):
        a, b = (s["audit"].get(key) for s in (source, target))
        if a != b or (key in consumed and not a):
            if key in consumed:
                delta["input." + key] = {"from": a, "to": b, "reason": "embedded" if a and b else "unknown"}
            else:
                audit[key] = [a, b]
    rules = {}
    for key, diff in delta.items():
        rule = exception(data, target["identity"], phase, key, diff)
        if rule:
            rules[key] = rule
    missing = sorted(delta.keys() - rules.keys())
    status = ("insufficient" if any(delta[k]["reason"] == "unknown" for k in missing)
              else "miss" if missing else "compatible" if delta or audit else "exact")
    return dict(stage=phase, status=status, changes=delta, audit=audit, rules=rules, missing=missing)


def assess(sha, source, target, phase, *, candidate=None, **args):
    data, basis = trusted(sha)
    result = compare(data, source, target, phase, **args)
    result["policy"] = basis
    if candidate:
        result["shadow"] = (candidate if "rejected" in candidate else
                            compare(candidate, source, target, phase, **args))
    return result


# 旧清单保留字节级指纹。仅在已核对同一单元的实测工具后投影这些环境字段。
AUDIT_INPUTS = {"env/ImageOS", "env/ImageVersion", "/etc/os-release", "/etc/redhat-release"}
TOOL_INPUTS = {"env/VCToolsVersion", "env/WindowsSDKVersion", "env/SDKROOT"}


def checked(plan, snapshot, native=False):
    require(snapshot["format"] == environment.FORMAT and snapshot["metrics"]["collections"] == 1,
            "快照版本或采集次数不符")
    expected = environment.identity(plan["platform"], plan["pipeline"], plan["environment"], native)
    actual = snapshot["identity"]
    require(actual.get("series") and dict(expected, series=actual["series"]) == actual,
            "环境快照与计划的架构、流水线或执行方式不符")
    return snapshot


def seal(basis, key, fingerprint, snapshot):
    """只有控制端签发的验收输入可使用例外。生产请求保持原有精确身份。"""
    projection = [snapshot["identity"], environment.dependencies(snapshot, "compile")] if snapshot else None
    return digest(["cm/restore/1", basis, key, fingerprint, projection])


def acceptance(task, records):
    basis = task["environment_policy"]
    if not basis["enabled"]:
        return task["units"]
    return {k: seal(basis, k, r["fingerprint"], r.get("snapshot")) for k, r in records.items()}


def eligible(task, record):
    # 查找时没有目标机器。此时仅能检查已有证据和固定计划，不猜测下一台 runner。
    if not task.get("environment_policy", {}).get("enabled"):
        return True
    source = record.get("snapshot")
    if not source:  # 旧记录必须在控制端补读后再判定。
        return True
    checked(task["plan"], source)
    return all(environment.dependencies(source, "compile").values())


def inputs(fields):
    return {k: v for k, v in fields.items() if k not in AUDIT_INPUTS | TOOL_INPUTS}


def build(data, source, target, before, after):
    if not source or not target:
        return dict(status="insufficient", stage="compile", missing=["snapshot"], rules={})
    result = compare(data, source, target, "compile")
    changed = sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))
    result["changed_inputs"] = changed
    if inputs(before) != inputs(after):
        result["missing"] += [k for k in changed if k not in AUDIT_INPUTS | TOOL_INPUTS]
        result["status"] = "miss"
    elif changed and result["status"] == "exact":
        result["status"] = "compatible"
    return result


def confirm(plan, report, records):
    """核对生产时登记的输入与验收机实测值。候选仅提供原始观测。"""
    data, basis = trusted(plan["dispatch"]["sha"])
    actual = checked(plan, report["environments"]["worker"])
    result = {}
    for key, original in records.items():
        source = original.get("snapshot")
        row = report["environment_checks"][key]
        require(row["original"] == original["fingerprint"] and
                row["artifact"] == original["origin"]["id"], "恢复摘要或来源不符 " + key)
        if not source:
            require(not basis["enabled"], "缺少生产环境 " + key)
            continue
        decision = compare(data, checked(plan, source), actual, "compile")
        if basis["enabled"]:
            require(plan["units"][key] == seal(basis, key, original["fingerprint"], source)
                    and row["active"] and row["policy"] == basis and row["allowed"]
                    and original["effective"] == row["effective"]
                    and not decision["missing"] and decision["rules"] == row["rules"],
                    "当前规则未授权恢复 " + key)
        result[key] = dict(decision, policy=basis, original=original["fingerprint"],
                           origin=original["origin"], sha256=original["sha256"])
    return result



def conflict(plan, records, actual=None):
    """先尝试现有生产环境中覆盖范围最大的组合。没有新 runner 时不预测它的版本。"""
    data, basis = trusted(plan["dispatch"]["sha"])
    if not basis["enabled"]:
        return None
    sources = {k: checked(plan, r["snapshot"]) for k, r in records.items()}
    targets = [checked(plan, actual)] if actual else list({digest(s): s for s in sources.values()}.values())
    candidates = []
    for target in targets:
        gaps = {}
        for key, source in sources.items():
            row = compare(data, source, target, "compile")
            if row["missing"]:
                # 身份、未知、摘要和配方冲突均不能借用环境回退预算。
                require(all(k in SYSTEM[target["identity"]["system"]]
                            and row["changes"][k]["reason"] == "different" for k in row["missing"]),
                        "无法证明同平台工具差异 " + key + " " + str(row["missing"]))
                gaps[key] = row["changes"]
        if not gaps:
            return None
        candidates.append((len(gaps), digest(target["tools"]), gaps, target))
    _, _, gaps, target = min(candidates, key=lambda v: v[:2])
    return dict(gaps=gaps, target=target, observed=actual is not None, policy=basis,
                origins={k: r["origin"]["id"] for k, r in records.items()})
