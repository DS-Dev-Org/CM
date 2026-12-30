"""按生产工件与调度记录回放 25+1 故障。历史判定只用于对照。"""
from collections import Counter
import hashlib
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import bundles
import execution
import environment as env
import compatibility as compat
import environment_check
import environment_audit
import lineage
import proof
import base64
import witness
from review import digest


def historical():
    data = json.loads((HERE / "fixtures/windows-25-1.json").read_bytes())
    records = {}
    for run in data["producers"]:
        image = hashlib.sha256(run["image"].encode()).hexdigest()
        for item in run["files"]:
            if not item["units"] or not all(bundles.group(k) == item["bundle"] for k in item["units"]):
                raise ValueError("程序与工件分组不符")
            for key in item["units"]:
                if key in records:
                    raise ValueError("重复的编译单元")
                records[key] = dict(key=key, image=image,
                                    origin=dict(run=run["run"], attempt=run["attempt"], id=item["id"],
                                                digest=item["digest"], created=item["created"]))
    return data, records


def rejected_in_original_run(records):
    # 仅回放 49983333743。线上选择器不再根据工件的创建时间决定环境。
    last = max(records.values(), key=lambda row: row["origin"]["created"])
    return last["image"], sorted({row["origin"]["id"] for row in records.values()
                                  if row["image"] != last["image"]})


class History(unittest.TestCase):
    def test_rollout_gate_uses_the_same_inputs_as_history(self):
        _, rows = historical()
        _, stale = rejected_in_original_run(rows)
        proofs = []
        for key, actual in rows.items():
            version = "20261213.340.1" if actual["origin"]["id"] in stale else "20261207.335.1"
            source = snapshot(image=version)
            result = compat.compare(policy(), source, snapshot(image="20261216.1.1"), "compile")
            old = actual["origin"]["id"] not in stale
            proofs.append(dict(result, name=key, comparison=environment_audit.comparison(result, old, True)))
        for a, b, accepted in [(snapshot(), snapshot("19.41.2"), True),
                               (snapshot(), snapshot("19.41.3"), False)]:
            check = compat.compare(policy(), a, b, "compile")
            self.assertEqual(not check["missing"], accepted)
            proofs.append(dict(check, name="msvc", comparison=environment_audit.comparison(check, False, accepted)))
        self.assertEqual(sum(p["comparison"]["new"] for p in proofs), 27)
        environment_audit.gate(proofs)
        unknown = dict(name="forged", status="exact", comparison=dict(old=False, new=True,
                       reasons=["audit-only"], unexplained=False))
        with self.assertRaisesRegex(ValueError, "无法解释"):
            environment_audit.gate([*proofs, unknown])

    def test_original_windows_conflict_before_execution(self):
        sample, programs = historical()
        self.assertEqual(sample["controller"]["result"], "failure")
        self.assertEqual(Counter(x["origin"]["run"] for x in programs.values()),
                         {49984318553: 1, 49984314660: 24, 49983564532: 1})
        self.assertEqual(programs["host"]["image"], programs["aux-cargo-cm"]["image"])
        self.assertNotEqual(programs["host"]["image"], programs["test-xtask-bin-xtask"]["image"])
        # 此前已经按镜像时间补过一轮。按最新工件再次淘汰会拒收刚编好的测试程序。
        current, stale = rejected_in_original_run(programs)
        self.assertEqual(current, programs["host"]["image"])
        self.assertEqual(stale, [17083278849])
        self.assertTrue(stale and sample["controller"]["refreshed_image"])
        self.assertEqual(programs["test-xtask-bin-xtask"]["origin"]["id"], stale[0])


def snapshot(version="19.41.1", arch="x86_64", image="20261207.335.1"):
    triple = arch + "-pc-windows-msvc"
    arm = arch == "aarch64"
    identity = env.identity("windows-arm64" if arm else "windows-x64", "standard",
                            dict(host=triple, target=triple, container=None,
                                 runner="windows-11-arm" if arm else "windows-2025"), False)
    identity["series"] = "2025" if not arm else "11"
    tools = dict(msvc=version, msvc_target="arm64" if arm else "x64",
                 linker="14.41.33", windows_sdk="10.0.26100.0", python="3.13.1")
    return dict(format=1, identity=identity, tools={k: env.value(v, "fixture") for k, v in tools.items()},
                audit=dict(ImageVersion=image), metrics=dict(collections=1, elapsed_us=23))


def policy():
    exceptions = []
    for i in (1, 2):
        exceptions.append({
            "id": f"msvc-{i}", "stage": "compile", "tool": "msvc", "platform": "windows-x64",
            "arch": "x86_64", "from": [f"19.41.{i}"] * 2, "to": [f"19.41.{i + 1}"] * 2,
            "evidence": f"fixture-{i}", "status": "active",
        })
    return compat.parse(json.dumps(dict(enabled=True, version=3, exceptions=exceptions)))


class Rules(unittest.TestCase):
    def test_directed_proof_only(self):
        rules = policy()
        original = snapshot()
        changed = snapshot("19.41.2")
        self.assertEqual(compat.compare(rules, original, original, "compile")["status"], "exact")
        hit = compat.compare(rules, original, changed, "compile")
        self.assertEqual(hit["rules"]["msvc"]["id"], "msvc-1")
        self.assertEqual(hit["missing"], [])
        for a, b in [(changed, original), (original, snapshot("19.41.3")),
                     (original, snapshot("19.41.4")),
                     (snapshot(arch="aarch64"), snapshot("19.41.2", "aarch64"))]:
            self.assertEqual(compat.compare(rules, a, b, "compile")["missing"], ["msvc"])
        self.assertEqual(compat.compare(rules, original, changed, "rust")["status"], "exact")
        rules["exceptions"][0]["stage"] = "rust"
        self.assertEqual(compat.compare(rules, original, changed, "compile")["status"], "miss")
        rules = policy()
        rules["exceptions"].append(dict(rules["exceptions"][0], id="conflict", status="revoked"))
        self.assertEqual(compat.compare(rules, original, changed, "compile")["status"], "miss")
        for tool in ("rustc", "cargo", "sccache", "msvc_target", "unknown"):
            sample = policy()
            sample["exceptions"][0]["tool"] = tool
            with self.assertRaisesRegex(ValueError, "不允许"):
                compat.parse(json.dumps(sample))

    def test_pr_cannot_authorize_itself(self):
        sha = "d" * 40
        actual, basis = compat.trusted(sha)
        self.assertEqual(basis["digest"], digest(actual))
        changed = dict(snapshot("19.41.2"), approved=True, policy=policy(), status="exact")
        with patch.object(compat, "trusted", return_value=(dict(actual, exceptions=[]), basis)):
            seen = compat.assess(sha, snapshot(), changed, "compile", candidate=policy())
        self.assertEqual(seen["missing"], ["msvc"])
        self.assertEqual(seen["policy"], basis)
        self.assertEqual(seen["shadow"]["status"], "compatible")
        untrusted = policy()
        untrusted["exceptions"][0]["tool"] = "cargo"
        with patch.object(compat.subprocess, "run", return_value=compat.subprocess.CompletedProcess([], 0, b"1")), \
             patch.object(compat.subprocess, "check_output", return_value=json.dumps(untrusted).encode()):
            self.assertEqual(compat.proposal(sha), {"rejected": "format"})


def latest(data, pinned=None):
    def api(path):
        if path.endswith("git/ref/heads/main"):
            return {"object": {"sha": "b" * 40}}
        is_pinned = path.endswith("environment-rules.json?ref=" + "a" * 40)
        assert is_pinned or path.endswith("environment-rules.json?ref=" + "b" * 40)
        raw = json.dumps(pinned if is_pinned else data).encode()
        return dict(type="file", encoding="base64", size=len(raw), content=base64.b64encode(raw).decode())
    return api


class Revocation(unittest.TestCase):
    def test_actual_dependencies_from_pr_a_to_pr_b_and_main(self):
        rules = policy()
        proof = compat.compare(rules, snapshot(), snapshot("19.41.2"), "compile")
        origin = dict(repository="worker", platform="windows-x64", run=100, attempt=2, id=777)
        programs = {"test-example": dict(origin=origin), "host": dict(origin=dict(origin, id=778))}
        plan = dict(platform="windows-x64", source={"sha": "1" * 40})
        rows = dict(rust=dict(fixture={ "id": 112 }), cli={}, tools={})
        raw = json.dumps(programs)
        links = lineage.annotate(plan, programs, {"test-example": proof}, rows, {})
        self.assertFalse(links["host"])
        self.assertFalse(rows["cli"]["references"])
        reference, = rows["tools"]["references"]
        self.assertEqual(reference["path"], ["compile/test-example", "execution/rust", "fixture", "execution/tools"])
        other = dict(plan, platform="windows-arm64")
        a = dict(plan=plan, verified=True, proofs=rows, program_references=links)
        b = dict(plan=dict(plan, source={"sha": "2"*40}), verified=True, choice=dict(hits=rows))
        main = dict(plan=dict(plan, source={"sha": "3"*40}, purpose="push"), verified=True,
                    choice=dict(hits=b["choice"]["hits"]))
        independent = dict(plan=other, verified=True, choice=dict(hits={"cli": rows["cli"]}))
        history = json.dumps([a, b, main])
        revoked = policy()
        revoked["version"] += 1
        revoked["exceptions"][0]["status"] = "revoked"
        for job in (a, b, main):
            work = {"results": [json.loads(json.dumps(job)), independent]}
            self.assertFalse(lineage.finalize(latest(revoked), work))
            gaps = work["revoked"][0]["gaps"]["windows-x64"]
            self.assertEqual({r["artifact"] for r in gaps}, {777})
            self.assertTrue(all(r["path"][-1] == "summary/" + job["plan"]["source"]["sha"] for r in gaps))
            self.assertTrue(independent["verified"])
            self.assertEqual(lineage.rejected(dict(rules, enabled=False), [reference]), [reference])
        self.assertEqual(history, json.dumps([a, b, main]))
        self.assertEqual(raw, json.dumps(programs))
        self.assertFalse(lineage.rejected(rules, [reference]))

    def test_revoked_after_plan_before_restore_and_after_new_evidence(self):
        active = policy()
        source, newer = snapshot(), snapshot("19.41.2")
        self.assertTrue(measured_restore(source, newer, {}, {}, active)["allowed"])
        revoked = policy()
        revoked["exceptions"][0]["status"] = "revoked"
        stopped = measured_restore(source, newer, {}, {}, active, current=revoked)
        self.assertFalse(stopped["allowed"])
        self.assertEqual(stopped["status"], "revoked")
        row = measured_restore(newer, newer, {}, {}, revoked)
        self.assertTrue(row["allowed"])
        self.assertFalse(row["rules"])


def measured_restore(source, target, before, after, rules, *, candidate=None, current=None, api=None):
    def fp(inputs):
        return dict(version=2, inputs=inputs, files={}, unknown=[], unit={"kind": "host"},
                    dir="crates/cm-codex", digest=witness.fingerprint(2, inputs, {}))
    old = fp(before)
    proof = dict(fingerprint=old["digest"], sha256="1" * 64, size=100)
    plan = dict(platform="windows-x64", pipeline="standard", environment=source["identity"], worker={"repository": "worker"},
                dispatch={"sha": "a" * 40}, origins=[dict(id=7, run=8, attempt=1, programs={"host": proof})])
    basis = compat.metadata(rules, plan["dispatch"]["sha"])
    records = dict(host=dict(proof, origin={"id": 7}, snapshot=source, effective=digest(compat.inputs(before))))
    task = dict(units={"host": "b" * 64}, environment_policy=basis)
    plan["units"] = compat.acceptance(task, records)
    packets = {"7": dict(environment=source, programs=dict(host=dict(fingerprint=old)))}
    rows = environment_check.restore(plan, target, {"host": fp(after)}, packets, candidate or rules,
                                     api=latest(current or rules, rules) if api is None else api)
    if rows["host"]["allowed"] and not candidate:
        report = dict(environment_checks=rows, environments=dict(worker=target))
        with patch.object(compat, "trusted", return_value=(rules, basis)):
            compat.confirm(plan, report, records)
    return rows["host"]


class Builds(unittest.TestCase):
    def test_anonymous_restore_binds_the_dispatch_file_and_not_the_candidate(self):
        sha = "a" * 40
        pinned = dict(version=2, enabled=True, exceptions=[])
        candidate, _ = compat.trusted(sha)
        url = f"https://raw.githubusercontent.com/DS-Dev-Org/CM/{sha}/xtask/src/ci/environment-rules.json"

        def restore():
            return measured_restore(snapshot(), snapshot(), {}, {}, pinned, candidate=candidate, api=lineage.public)

        with patch.object(lineage.urllib.request, "urlopen") as read:
            reply = read.return_value.__enter__.return_value
            reply.status = 200
            reply.geturl.return_value = url
            reply.read.return_value = json.dumps(pinned).encode()
            result = restore()
            read.assert_called_once_with(url, timeout=15)
            reply.read.assert_called_once_with(65537)
            self.assertTrue(result["allowed"])
            self.assertEqual(result["policy"], compat.metadata(pinned, sha))
            reply.read.return_value = json.dumps(candidate).encode()
            self.assertFalse(restore()["allowed"])
            reply.read.return_value = b" " * 65537
            with self.assertRaisesRegex(ValueError, "规则过大"):
                restore()
            reply.geturl.return_value = url.replace(sha, "main")
            with self.assertRaisesRegex(ValueError, "规则来源"):
                restore()
            read.reset_mock()
            with self.assertRaisesRegex(ValueError, "来源提交"):
                lineage.restore_rules(lineage.public, "main")
            read.assert_not_called()
            read.side_effect = OSError("403")
            with self.assertRaisesRegex(OSError, "403"):
                restore()
            read.assert_called_once_with(url, timeout=15)

    def test_revocation_still_resolves_the_current_main_policy(self):
        rules = policy()
        with patch.object(lineage.urllib.request, "urlopen") as read:
            read.return_value.__enter__.return_value.read.side_effect = [
                json.dumps(latest(rules)(path)).encode() for path in (
                    "repos/DS-Dev-Org/CM/git/ref/heads/main", "environment-rules.json?ref=" + "b" * 40)]
            current, basis = lineage.latest(lineage.public)
            self.assertEqual(current, rules)
            self.assertEqual(basis["sha"], "b" * 40)
            self.assertEqual([call.args[0] for call in read.call_args_list], [
                "https://api.github.com/repos/DS-Dev-Org/CM/git/ref/heads/main",
                "https://api.github.com/repos/DS-Dev-Org/CM/contents/xtask/src/ci/environment-rules.json?ref=" + "b" * 40])

    def test_lookup_and_production_do_not_merge_distinct_project_inputs(self):
        import flow
        from coordination import identity
        from test_flow import batch
        item = batch(2)
        plan = item["plans"][0]
        units = item["manifest"]["units"]
        first = flow.expected(plan, item["manifest"])
        units["host"]["files"]["upstream/Cargo.lock"] = "9" * 64
        changed = flow.expected(plan, item["manifest"])
        self.assertEqual([k for k in first if first[k] != changed[k]], ["host"])
        self.assertNotEqual(identity(plan, {"scope": "x"}, "host", first["host"]),
                            identity(plan, {"scope": "x"}, "host", changed["host"]))
        self.assertTrue(all(v != changed[k] for k, v in
                            flow.expected(dict(plan, toolchain="1.96.0"), item["manifest"]).items()))
        source = snapshot()
        task = dict(plan=dict(platform="windows-x64", pipeline="standard", environment=source["identity"]),
                    environment_policy={"enabled": True})
        self.assertTrue(compat.eligible(task, {"snapshot": source}))
        source["tools"]["windows_sdk"] = env.value(None, "files")
        self.assertFalse(compat.eligible(task, {"snapshot": source}))

    def test_original_proof_and_effective_inputs(self):
        a, b = snapshot(), snapshot(image="20261213.340.1")
        old = {"env/ImageVersion": "a" * 64, "rustc": "1.95.0"}
        new = {"env/ImageVersion": "b" * 64, "rustc": "1.95.0"}
        hit = measured_restore(a, b, old, new, policy())
        self.assertNotEqual(hit["original"], hit["requested"])
        self.assertTrue(hit["allowed"])
        self.assertFalse(measured_restore(a, b, old, new, dict(policy(), enabled=False))["allowed"])
        for k in ("embedded/ImageVersion", "upstream/Cargo.lock", "rustc", "cargo", "sccache", "env/CC"):
            miss = measured_restore(a, b, dict(old, **{k: "a"}), dict(new, **{k: "b"}), policy())
            self.assertEqual(miss["missing"], [k])
            self.assertFalse(miss["allowed"])
        b["tools"]["windows_sdk"] = env.value("10.0.28000.0", "fixture")
        self.assertEqual(measured_restore(a, b, old, new, policy())["missing"], ["windows_sdk"])
        self.assertEqual(compat.compare(policy(), a, b, "rust")["missing"], [])
        self.assertFalse(measured_restore(a, snapshot("19.41.2"), old, new,
                                          dict(policy(), exceptions=[]), candidate=policy())["allowed"])
        self.assertTrue(measured_restore(a, snapshot("19.41.2"), old, new, policy(),
                                         candidate=dict(policy(), exceptions=[], enabled=False))["allowed"])


class Snapshots(unittest.TestCase):
    def test_linux_digest_from_current_pull_only(self):
        tag = "quay.io/pypa/manylinux_2_28_aarch64:latest"
        plan = dict(environment={"container": tag}, worker={"repository": "worker"})
        job = dict(name="verify", id=154295777168)
        report = dict(environments={"worker": {"audit": {}}, "native-smoke": {"audit": {}}})
        actual = "sha256:daedec8eee37001857cff8e048a301ccb6b70ac8e3c7200b6c431a8748028e96"
        lines = ("2026-12-17T12:16:14Z Digest: " + actual
                 + "\n2026-12-17T12:16:14Z Status: Downloaded newer image for " + tag + "\n").encode()
        def api(path, binary):
            self.assertTrue(binary and path.endswith("/jobs/154295777168/logs"))
            return lines
        sample = proof.with_container_audit(api, plan, job, report)
        self.assertEqual(sample["environments"]["worker"]["audit"]["container_digest"], actual)
        self.assertEqual(sample["environments"]["native-smoke"]["audit"], {})
        self.assertEqual(report["environments"]["worker"]["audit"], {})
        self.assertEqual(proof.with_container_audit(lambda *a, **kw: lines * 2, plan, job, report), report)
        plan["environment"]["container"] = tag.replace("aarch64", "x86_64")
        self.assertEqual(proof.with_container_audit(api, plan, job, report), report)

    def test_binary_imports_without_executing_the_file(self):
        text = "VCRUNTIME140.dll\n    api-ms-win-crt-math-l1-1-0.dll\nKERNEL32.dll\n"
        self.assertEqual(env.linked("windows", text), ["ucrtbase.dll", "vcruntime140.dll"])
        self.assertEqual(env.linked("linux", "0x01 (NEEDED) Shared library: [libz.so.1]"), ["libz.so.1"])
        self.assertIsNone(env.linked("windows", "cannot read"))
        self.assertIsNone(env.linked("linux", ""))
        self.assertEqual(env.linked("macos", "/usr/lib/libSystem.B.dylib (compatibility version 1.0.0)"), [])
        plan = dict(platform="windows-arm64")
        report = dict(programs={"host": {}, "test-example": {}, "mod-a": {}},
                      program_libraries={"host": ["msvcp140.dll"], "test-example": ["vcruntime140.dll"],
                                         "mod-a": ["ucrtbase.dll"]})
        self.assertEqual(execution.libraries(plan, "rust", report), ["ucrtbase.dll", "vcruntime140.dll"])
        self.assertEqual(execution.libraries(plan, "cli", report), ["msvcp140.dll"])
        report["program_libraries"]["mod-a"] = None
        self.assertIsNone(execution.libraries(plan, "rust", report))
        self.assertEqual(execution.libraries(plan, "cli", report), ["msvcp140.dll"])

    def test_allowlist_and_single_collection(self):
        spec = dict(host="x86_64-pc-windows-msvc", target="x86_64-pc-windows-msvc",
                    runner="windows-2025", container=None)
        class Variables(dict):
            def __iter__(self):
                raise AssertionError("不能枚举环境")
        variables = Variables(ImageVersion="20261213.340.1", GH_TOKEN="never-export")
        with patch.object(env.platform, "machine", return_value="AMD64"), \
             patch.object(env.platform, "system", return_value="Windows"), \
             patch.object(env, "windows", return_value={}) as probe:
            row = env.collect("windows-x64", "sccache", spec, variables=variables)
            for _ in range(26):
                env.dependencies(row, "compile")
            probe.assert_called_once()
        self.assertEqual(row["format"], 1)
        self.assertEqual(row["metrics"]["collections"], 1)
        self.assertGreater(row["metrics"]["elapsed_us"], 0)
        self.assertNotIn("never-export", json.dumps(row))
        self.assertEqual(row["audit"]["ImageVersion"], variables["ImageVersion"])

    def test_msvc_and_sdk_for_both_architectures(self):
        for arch, target in (("x86_64", "x64"), ("aarch64", "arm64")):
            with self.subTest(arch=target), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                kit = "10.0.26100.0"
                for path in (root / "Include" / kit / "um/windows.h",
                             root / "Lib" / kit / "um" / target / "kernel32.lib"):
                    path.parent.mkdir(parents=True)
                    path.touch()
                def query(name, flag):
                    return "19.41.33 " + target if flag == "/Bv" else "14.41.33"
                with patch.object(Path, "rglob", side_effect=AssertionError("SDK 遍历")), \
                     patch.object(env, "windows_kits", return_value=root):
                    tools = env.windows(arch, {}, query, lambda name: name)
                self.assertEqual(tools["msvc_target"]["value"], target)
                self.assertEqual(tools["linker"]["value"], "14.41.33")
                self.assertEqual(tools["windows_sdk"]["value"], kit)
                self.assertIsNone(env.windows_sdk(target, {"WindowsSDKVersion": "10.0.1"}, root)["value"])
                self.assertEqual(env.windows_sdk(target, {}, None)["unknown"], "unavailable")
                worker = dict(identity={"system": "windows"}, tools=tools)
                self.assertIn("windows_sdk", env.dependencies(worker, "compile"))
                self.assertNotIn("windows_sdk", env.dependencies(worker, "rust"))
                self.assertEqual(env.differences(worker, worker, "compile"), {})
                for sdk, expected in [(env.value("10.0.28000.0", "files"), "different"),
                                      (env.windows_sdk(target, {}, None), "unknown")]:
                    after = dict(worker, tools=dict(tools, windows_sdk=sdk))
                    delta = env.differences(worker, after, "compile")
                    self.assertEqual(list(delta), ["windows_sdk"])
                    self.assertEqual(delta["windows_sdk"]["reason"], expected)
                    self.assertEqual(env.differences(worker, after, "rust"), {})
                self.assertTrue(env.differences(after, after, "compile"))

    def test_linux_native_and_container_have_distinct_boundaries(self):
        for arch in ("x86_64", "aarch64"):
            triple = arch + "-unknown-linux-gnu"
            name = "linux-" + ("arm64" if arch == "aarch64" else "x64")
            spec = dict(host=triple, target=arch + "-unknown-linux-musl",
                        runner="ubuntu-26.04" + ("-arm" if arch == "aarch64" else ""),
                        container="manylinux_2_28:latest@sha256:" + "a" * 64)
            with patch.object(env.platform, "machine", return_value=arch), \
                 patch.object(env.platform, "system", return_value="Linux"), \
                 patch.object(env.platform, "freedesktop_os_release", create=True,
                              return_value={"ID": "almalinux", "VERSION_ID": "8.10"}):
                def sample(native):
                    return env.collect(name, "sccache", spec, native, {},
                                       lambda cmd, *_: "glibc 2.28" if cmd == "getconf" else "12.3",
                                       lambda _: None)
                first = sample(False)
                spec["container"] = spec["container"].replace("a" * 64, "b" * 64)
                second = sample(False)
                native = sample(True)
            for row in (first, native):
                self.assertEqual(row["identity"]["execution"], "native")
                self.assertEqual(row["identity"]["target"], arch + "-unknown-linux-musl")
                self.assertEqual(row["identity"]["host"], triple)
            self.assertEqual(first["identity"], second["identity"])
            self.assertNotEqual(first["audit"], second["audit"])
            self.assertNotEqual(native["identity"], first["identity"])
            self.assertIsNone(native["identity"]["container"])
            self.assertNotIn("container_digest", native["audit"])
            self.assertEqual(env.differences(first, second, "compile"), {})
            self.assertIn("identity.stage", env.differences(first, native, "rust"))
            self.assertEqual(env.dependencies(first, "rust"), {"glibc": "2.28"})
            first["tools"]["libz.so.1"] = env.value("a" * 64, "fixture")
            second["tools"]["libz.so.1"] = env.value("b" * 64, "fixture")
            self.assertEqual(env.differences(first, second, "rust"), {})
            self.assertEqual(list(env.differences(first, second, "rust", ["libz.so.1"])), ["libz.so.1"])
            self.assertNotEqual(env.dependencies(first, "rust", ["libz.so.1"]),
                                env.dependencies(second, "rust", ["libz.so.1"]))

    def test_linker_missing_text_has_no_implicit_approval(self):
        def run(*args):
            return '{"version":"1267.0.0"}' if args[-1] == "-version_details" else ""
        self.assertEqual(env.apple_linker(run)["value"], "1267.0.0")
        with tempfile.TemporaryDirectory() as d:
            linker = Path(d) / "ld"
            linker.write_bytes(b"test-only")
            select = lambda *args: str(linker) if args[1] == "--find" else ""
            first = env.apple_linker(select)
            self.assertEqual(first["value"], "sha256:" + hashlib.sha256(b"test-only").hexdigest())
            linker.write_bytes(b"changed")
            self.assertNotEqual(first["value"], env.apple_linker(select)["value"])
            linker.unlink()
            self.assertEqual(env.apple_linker(select)["unknown"], "linker-unconfirmed")

    def test_mac_targets_and_deployment(self):
        host, target = "aarch64-apple-darwin", "x86_64-apple-darwin"
        versions = {"xcodebuild": "Xcode 26.1", "clang": "Apple clang version 17.0.2",
                    "ld": "ld-111.2", "--sdk": "26.1", "rustc": "MACOSX_DEPLOYMENT_TARGET=11.0"}
        def query(cmd, *args):
            return versions[args[0] if cmd == "xcrun" else cmd]
        tools = env.apple(target, {}, query)
        self.assertEqual([v["value"] for v in tools.values()], ["26.1", "17.0.2", "111.2", "26.1", "11.0"])
        def target_id(h, t):
            return env.identity("macos-x64" if t == target else "macos-arm64", "sccache",
                                dict(host=h, target=t, runner="macos-26", container=None), False)
        cross = target_id(host, target)
        self.assertEqual((cross["build"], cross["execution"], cross["arch"]), ("cross", "rosetta2", "x86_64"))
        self.assertNotEqual(cross, target_id(target, target))
        self.assertNotEqual(cross, target_id(host, host))
        for wrong in (target_id(target, target), target_id(host, host), dict(cross, execution="native")):
            for phase in ("rust", "compile"):
                delta = env.differences(dict(identity=cross, tools=tools),
                                        dict(identity=wrong, tools=tools), phase)
                self.assertIn("identity.execution", delta)
        with patch.object(env.platform, "machine", return_value="x86_64"), \
             patch.object(env.platform, "system", return_value="Darwin"):
            with self.assertRaisesRegex(ValueError, "宿主架构"):
                env.collect("macos-x64", "sccache", cross, variables={})


if __name__ == "__main__":
    unittest.main()
