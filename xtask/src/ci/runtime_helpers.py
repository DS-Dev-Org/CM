"""完整运行时范围的独立清单。发现和 JUnit 同时漏掉父用例时仍要拒绝。"""
import json
from pathlib import Path
import sys


def required(platform):
    parents = {
        ("cm-runtime", "state::tests::helper_exec_does_not_inherit_the_state_lease"),
        ("cm-runtime", "state::tests::state_live_process_lease_is_released_by_sigkill"),
        ("cm-runtime::state", "restart_and_rollback"),
        ("cm-runtime::state", "stdio_lease_and_interruption"),
        ("cm-runtime::state", "terminal_lease"),
        ("cm-runtime::crash", "fault_then_two_restarts"),
    }
    children = {
        ("cm-runtime", "state::tests::state_unrelated_child"),
        ("cm-runtime", "state::tests::state_lease_child"),
        ("cm-runtime::state", "read_after_restart"),
        ("cm-runtime::state", "lease_holder"),
        ("cm-runtime::state", "terminal_owner"),
        ("cm-runtime::state", "busy_writer"),
        ("cm-runtime::crash", "run_fault"),
        ("cm-runtime::crash", "run_recovered"),
        ("cm-runtime::crash", "run_enabled"),
    }
    if platform.startswith("windows-"):
        parents.add(("cm-runtime", "trust::windows::tests::verifier_native_job_preserves_arguments_and_bounds_process_tree"))
        children.add(("cm-runtime", "trust::windows::tests::controlled_child"))
    cases = dict.fromkeys(parents, "selected")
    cases.update(dict.fromkeys(children, "ignored"))
    cases["cm-runtime::state", "rejects_skipped_or_incomplete_helper"] = "selected"
    return cases


def verify(selection, platform, *, receipts=True):
    cases = required(platform)
    if not receipts:
        del cases["cm-runtime::state", "rejects_skipped_or_incomplete_helper"]
    for key, status in cases.items():
        if selection.get(key) != status:
            raise ValueError(f"{platform} 必需测试状态异常 {key[0]} {key[1]}，要求 {status}")


def quick(platform):
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import nextest

    scope = {"linux-x64": "workspace", "windows-x64": "runtime"}[platform]
    folder = Path("target/rust-tests") / platform / scope
    row = json.loads((folder / "result.json").read_bytes())
    selection = {(target, name): status for target, name, status in row["selection"]}
    if (row["scope"] != scope or row["platform"] != platform or len(selection) != len(row["selection"])
            or row["starts"] != 1 or row["retries"] != 0 or not nextest.passed(row)):
        raise ValueError("运行时快检记录不完整")
    verify(selection, platform)
    actual = nextest.parse((folder / "junit.xml").read_bytes(), selection, platform.startswith("windows-"))
    if actual["sha256"] != row["sha256"] or not nextest.passed(dict(actual, exit=row["exit"])):
        raise ValueError("运行时 JUnit 缺少本次必需测试")
    print(f"{platform} 运行时父用例、助手和负例均已核对")


if __name__ == "__main__":
    quick(sys.argv[1])
