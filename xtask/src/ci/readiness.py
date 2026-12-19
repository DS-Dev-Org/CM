"""以单个作业的文件系统为界。跨作业只传递已核验的工件与断言。"""


CAPABILITY = "xtask/src/ci/readiness.py"
TEST = ["setup", "compile", "test", "report"]


def steps(units):
    workspace = sorted(set(units) - {"host"})
    targets = ["target/ci-workspace", "target/cm-test-mods"]
    host = ["target/upstream/codex/codex-rs/target"]

    def step(needs, reads, writes):
        return dict(needs=needs, reads=reads, writes=writes)

    return {
        "produce-host": step(["source", "toolchain"], ["upstream"], host),
        "produce-tests": step(["source", "toolchain"], ["crates", "xtask", "tests"], targets),
        "restore-tests": step(workspace, ["cm-verified"], targets),
        "restore-host": step(["host"], ["cm-verified"], host),
        "nextest": step(["restore-tests", "environment"], targets, ["target/host-fixtures", "target/nextest"]),
        "native-smoke": step(["restore-host", "fixtures", "native-environment"],
                             host + targets + ["target/host-fixtures"], ["target/ci-suites.json"]),
        "package": step(["restore-host", "nextest", "native-smoke"], host, ["target/ci-output"]),
    }


def waiting(step, verified, active=()):
    """active 只含同一工作目录内尚未结束的操作。目录包含关系也算冲突。"""
    blocked = set(step["needs"]) - set(verified)
    for other in active:
        for left, right in ((step, other), (other, step)):
            for path in left["writes"]:
                for used in right["reads"] + right["writes"]:
                    if (path + "/").startswith(used + "/") or (used + "/").startswith(path + "/"):
                        blocked.add("busy:" + path)
    return sorted(blocked)


def workspace(plan):
    return (plan.get("schema") == 3 and plan.get("role") == "accept"
            and plan.get("stages") == TEST and plan.get("suites") == []
            and plan.get("reuse") == "auto" and plan.get("carry") is None
            and "host" not in plan["units"] and any(k.startswith("test-") for k in plan["units"]))


def ready(task, records, sub, manifest):
    # 旧候选、强制重测及冲突后的整组生产仍使用原有入口。
    plan = task["plan"]
    return (CAPABILITY in manifest.get("execution", {}) and task["policy"]["inherit"]
            and "rust" in task["scripts"] and "smoke" in plan["stages"]
            and not sub.get("workspace") and not sub.get("environment_conflicts")
            and "host" in task["units"] and "host" not in records
            and not waiting(task["steps"]["restore-tests"], records))
