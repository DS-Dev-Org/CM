"""由默认分支独立还原输入。只解析数据，不导入或启动候选代码。"""

from collections import Counter
import hashlib
import json

import nextest
import runtime_helpers
from review import digest, require, sha256


def fingerprint(version, fields, files):
    """与 Rust 的分域、排序及 UTF-8 字节长度编码一致。"""
    result = hashlib.sha256()

    def add(text):
        data = text.encode()
        result.update(len(data).to_bytes(8, "big"))
        result.update(data)

    add(f"cm/build/{version}")
    for prefix, table in (("input/", fields), ("source/", files)):
        for key in sorted(table):
            add(prefix + key)
            add(table[key])
    return result.hexdigest()


def builds(plan, report, manifest):
    require(manifest["sha"] == plan["source"]["sha"] == report["sha"], "源码提交")
    platform = plan["platform"]
    units = manifest["units"]
    require(
        units.keys()
        == report["programs"].keys()
        == report["build_inputs"].keys()
        == report["compile_counts"].keys(),
        "编译目标与源码清单不符",
    )
    launches = Counter()
    for index, row in enumerate(report["compiler_runs"], 1):
        require(
            row["id"] == index
            and row["status"] == "passed"
            and row["exit"] == 0
            and row["units"]
            and len(set(row["units"])) == len(row["units"])
            and row["started_ms"] > 0
            and row["seconds"] >= 0,
            "编译入口没有完成",
        )
        launches.update(row["units"])
    require(launches == Counter(report["compile_counts"]), "启动与计数不一致")
    for key, source in units.items():
        expected = source["unit"]
        program, record = report["programs"][key], report["build_inputs"][key]
        fields = record["inputs"]
        require(
            record["version"] == manifest["version"] == 2
            and fields["owner"] == source["dir"]
            and json.loads(fields["unit"]) == expected
            and fields["recipe"] == source["recipe"]
            and fields["profile"] == source["profile"]
            and fields["features"] == "default",
            "目标或编译配方 " + key,
        )
        require(
            fields["platform"] == platform
            and fields["pipeline"] == report["pipeline"]
            and fields["triple"] == plan["environment"]["target"]
            and json.loads(fields["environment"]) == plan["environment"]
            and fields["rustc"].split()[1] == plan["toolchain"]
            and fields["cargo"].startswith("cargo "),
            "构建环境 " + key,
        )
        if expected["kind"] == "host":
            require(
                all(
                    sha256(fields["upstream/" + path])
                    for path in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml")
                ),
                "上游版本与锁文件",
            )
        require(
            source["unknown"] == record["unknown"]
            and (not record["unknown"] or program["action"] == "compiled"),
            "不明输入 " + key,
        )
        require(
            program["fingerprint"] == fingerprint(record["version"], fields, source["files"]),
            "源码或指纹 " + key,
        )
        require(program["size"] > 0 and sha256(program["sha256"]), "缺少程序摘要 " + key)


def binary_id(unit):
    package, kind, name = (unit[k] for k in ("package", "kind_name", "target"))
    if kind == "test":
        return f"{package}::{name}"
    if kind == "bin":
        return f"{package}::bin/{name}"
    require(kind in ("lib", "proc-macro"), "测试类型")
    return package


def rust(plan, run, report, manifest):
    require(len(report["rust_tests"]) == 1, "缺少工作区执行范围")
    (row,) = report["rust_tests"]
    fields, proof = row["inputs"], row["evidence"]
    require(
        row["scope"] == fields["scope"] == "worker"
        and row["starts"] == 1
        and row["platform"] == fields["platform"] == plan["platform"]
        and row["list_exit"] == row["exit"] == row["retries"] == fields["retries"] == 0
        and fields["domain"] == "cm/execution/rust/1"
        and fields["profile"] == "ci"
        and fields["arguments"]
        == ["--cargo-metadata", "target/ci-cargo.json", "--binaries-metadata", "target/ci-binaries.json"]
        and fields["config"] == row["config_sha256"]
        and fields["fail_fast"] is False
        and sha256(fields["nextest"])
        and sha256(fields["runner"]),
        "执行器或过滤参数",
    )
    binaries = {
        binary_id(v["unit"]): report["programs"][k]["sha256"]
        for k, v in manifest["units"].items()
        if v["unit"]["kind"] == "test"
    }
    require(sorted(binaries) == row["targets"] == report["nextest_inputs"]["targets"], "缺少测试目标")
    if "aux-cargo-cm" in report["programs"]:
        binaries["aux-cargo-cm"] = report["programs"]["aux-cargo-cm"]["sha256"]
    require(
        fields["binaries"] == binaries
        and sorted(fields["mods"].values())
        == sorted(v["sha256"] for k, v in report["programs"].items() if k.startswith("mod-")),
        "测试程序、作者程序或动态库摘要",
    )
    expected = {(target, case): status for target, case, status in row["selection"]}
    require(
        len(expected) == len(row["selection"])
        and "selected" in expected.values()
        and set(expected.values()) <= {"selected", "ignored"}
        and all(target in row["targets"] and name for target, name in expected)
        and fields["selection"] == digest(row["selection"])
        and sorted((t, n) for t, n, why in fields["exclusions"] if why)
        == sorted(k for k, v in expected.items() if v == "ignored"),
        "空选集、漏测或忽略依据",
    )
    # 仅兼容 1f1f038 的旧测试源码。删除或改名两个回执文件不能豁免其他版本。
    files = manifest["units"]["test-cm-runtime-test-state"]["files"]
    legacy = (
        files.get("crates/cm-runtime/tests/state.rs") == "fb4988b3cb1877c7d52376e4c7c10d22722e70dab2cd02714f4dcb2ee2f9ab65"
        and "crates/cm-runtime/tests/fixture/receipt.rs" not in files
        and "xtask/src/ci/runtime_helpers.py" not in manifest["execution"]
    )
    runtime_helpers.verify(expected, plan["platform"], receipts=not legacy)
    raw = row["junit"].encode()
    actual = nextest.parse(raw, expected, plan["platform"].startswith("windows-"))
    require(
        nextest.passed(dict(actual, exit=row["exit"]))
        and nextest.passed(row)
        and all(row[k] == actual[k] for k in ("uuid", "counts", "failures", "sha256")),
        "原始 JUnit 与结论不一致",
    )
    require(
        proof
        == dict(
            domain="cm/evidence/rust/1",
            execution=digest(fields),
            repository=plan["worker"]["repository"],
            run=str(run["id"]),
            attempt=str(run["run_attempt"]),
            workflow=run["head_sha"],
            junit=actual["sha256"],
            uuid=actual["uuid"],
            exit=0,
            passed=True,
        )
        and digest(fields) == row["fingerprint"]
        and digest(proof) == row["evidence_sha256"],
        "执行证据不属于本次运行",
    )


def verify(plan, run, jobs, report, manifest):
    # 这里读取的是 GitHub 作业状态。即使候选返回了完整的通过 JSON，阶段失败也不允许使用。
    steps = [s for job in jobs for s in job["steps"] if s.get("conclusion") == "success"]
    names = Counter(s["name"] for s in steps)
    required = ["核对源码提交", "准备并编译" if plan["pipeline"] == "standard" else "编译"]
    if "test" in plan["stages"] and not plan.get("carry"):
        required.append("工作区测试")
        rust(plan, run, report, manifest)
    if "smoke" in plan["stages"]:
        required.append(
            "在原生 Ubuntu 上验证 Host" if plan["platform"].startswith("linux-") else "验证 Host 套件"
        )
        for name, result in report["suites"].items():
            require(result["starts"] == int(result["action"] == "executed"), "冒烟启动次数 " + name)
    require(all(names[name] == 1 for name in required), "入口未确认实际检出或执行阶段")
    builds(plan, report, manifest)
