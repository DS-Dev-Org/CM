"""复核固定候选的冻结样本和消费位置。缺少运行消费者不自动批准删除。"""
import json
import os
from pathlib import Path
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from storage_inventory import check, load

SOURCE = "c2814a93527add2a45bce8b3f07f26730bffe93e"


def references(pattern):
    cmd = ["git", "grep", "-I", "-l", "-F", "-e", pattern, SOURCE, "--"]
    result = subprocess.run(cmd, capture_output=True, text=True)
    check(result.returncode in (0, 1), result.stderr)
    return [name.split(":", 1)[1] for name in result.stdout.splitlines()]


if __name__ == "__main__":
    inventory = load(HERE / "fixtures/case-inventory.json")
    counts = {k: len(ids) for k, ids in inventory.items()}
    check(counts == dict(pending=238, partial=8, migrated=141, removed_abi=20, inapplicable=4)
          and len(set().union(*inventory.values())) == 411, "冻结清单漂移")
    samples = {}
    for name, prefix, group in (("binary-index/cases", "s03-", "pending"),
                                ("compatibility-policy/policy", "s02-", "migrated")):
        path = "fixtures/" + name + ".json"
        cases = sorted(prefix + k for k in load(path)["cases"])
        check(cases == sorted(k for k in inventory[group] if k.startswith(prefix)), path)
        samples[path] = dict(ids=cases, references=references(path), keep=True)

    stale = {}
    for name in ("runtime-consumer", "runtime-sdk", "sdk-seams", "tool-concurrency",
                 "binary-index", "compatibility-policy"):
        driver = f"fixtures/{name}/driver.py"
        stale[driver] = references(driver)
        check(not Path(driver).exists() and not stale[driver], driver)
    check(not Path("ci/scripts").exists() and references("ci/scripts/") == ["docs/test-inventory.md"],
          "旧入口意外恢复")
    consumers = {s: references(s) for s in ("fixture/receipt.rs", "abi-snapshot.json", "runtime_helpers.verify",
                                            "invoke_native", "case-inventory.json")}
    for file in ("state", "crash"):
        check(f"crates/cm-runtime/tests/{file}.rs" in consumers["fixture/receipt.rs"], file)
    check("xtask/src/gen/snapshot.rs" in consumers["abi-snapshot.json"]
          and "xtask/src/ci/witness.py" in consumers["runtime_helpers.verify"]
          and "crates/cargo-cm/tests/author.rs" in consumers["invoke_native"]
          and "xtask/src/ci/inventory.rs" in consumers["case-inventory.json"], "缺少已确认的消费者")
    for original, paths in (
        ("24242bfbb7d5e4e0625c15f03fcc6995b5a8b40f", ["crates/cargo-cm/tests/author.rs"]),
        ("57d6d700e63fa0ecc911354a59a85169492f1496", ["crates/cm-runtime/tests",
          "crates/cm-runtime/src/state", "crates/cm-runtime/src/trust", "xtask/src/ci/runtime_helpers.py"]),
    ):
        subprocess.run(["git", "diff", "--exit-code", original, SOURCE, "--", *paths], check=True)
    report = dict(schema="cm/dispositions/1", source=SOURCE, workflow=os.environ["GITHUB_SHA"],
                  run=os.environ["GITHUB_RUN_ID"], frozen=counts, samples=samples, drivers=stale,
                  consumers=consumers, deletions=[])
    Path("target").mkdir(exist_ok=True)
    Path("target/dispositions.json").write_text(json.dumps(report, indent=2) + "\n")
