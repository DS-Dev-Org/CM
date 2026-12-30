"""独立临时项目验证 nextest 失败语义，不把受控失败混入工作区的报告。"""
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
import nextest

ROOT = Path(__file__).resolve().parents[3]


class Evidence(unittest.TestCase):
    def test_mod_host_requires_selected_cases_and_one_matching_binary(self):
        suite = "cm-runtime::mod_host"
        cases = [[suite, case, "selected"] for case in
                 ("worker_requires_package", "native_plans_have_separate_workers")]
        with tempfile.TemporaryDirectory() as target, patch.dict(os.environ, CARGO_TARGET_DIR=target):
            path = Path(target, "debug", "cm-mod-host.exe" if os.name == "nt" else "cm-mod-host")
            path.parent.mkdir()
            row = {"name": "cm-mod-host", "kind": "bin-exe", "build-platform": "target",
                   "path": str(path.relative_to(target))}
            helpers = {"runtime": [row]}
            data = {"rust-suites": {suite: {"package-id": "runtime", "binary-path": TOOL}},
                    "rust-build-meta": {"target-directory": target, "non-test-binaries": helpers}}
            with self.assertRaises(ValueError):
                nextest.mod_host_digest(data, cases)
            path.write_bytes(b"worker")
            proof = nextest.execution(TOOL, "mod-host", "linux-x64", "ci", [], data, cases)
            self.assertEqual(proof["binaries"]["aux-cm-mod-host"], nextest.checksum(path))
            with self.assertRaises(ValueError):
                nextest.mod_host_digest(data, cases[:1])
            for invalid in ([], [row, row], [dict(row, path="../cm-mod-host")],
                            [dict(row, name="cargo-cm")], [dict(row, kind="dylib")],
                            [dict(row, **{"build-platform": "host"})]):
                helpers["runtime"] = invalid
                with self.assertRaises(ValueError):
                    nextest.mod_host_digest(data, cases)

    def test_inventory_and_xml(self):
        with self.assertRaises(ValueError):
            nextest.inventory({"rust-suites": {}})
        expected = {}
        tree = ET.Element("testsuites", tests="14", skipped="2", failures="0", errors="0", uuid="fixture", time="13.0")
        for target in ["pkg1::common", "pkg2::common"]:
            suite = ET.SubElement(tree, "testsuite", name=target)
            for i in range(7):
                state = "selected" if i else "ignored" if target.startswith("pkg1") else "filtered"
                name = f"<test|{i}>"
                expected[target, name] = state
                case = ET.SubElement(suite, "testcase", name=name, classname=target,
                                     time=str(i), timestamp="2026-01-01T00:00:00.000+00:00")
                if not i:
                    ET.SubElement(case, "skipped")
        record = nextest.parse(ET.tostring(tree), expected, False)
        self.assertEqual(record["counts"]["passed"], 12)
        self.assertEqual(record["counts"]["ignored"], 1)
        self.assertEqual(record["counts"]["filtered"], 1)
        self.assertEqual(record["seconds"], 13)
        self.assertEqual([t for _, _, t in record["slowest"]], [6,6,5,5,4,4,3,3,2,2])
        record.update(scope="fixture", platform="local", exit=100)
        self.assertFalse(nextest.passed(record))
        summary = io.StringIO()
        nextest.emit(record, summary)
        self.assertNotIn("<test|", summary.getvalue())
        self.assertIn("&lt;test&#124;", summary.getvalue())
        record.update(nextest.parse(ET.tostring(tree), {**expected, ("extra", "missing"): "selected"}, False))
        record["exit"] = 0
        self.assertFalse(nextest.passed(record))
        suite.append(case)
        with self.assertRaises(ValueError):
            nextest.parse(ET.tostring(tree), expected, False)
        with self.assertRaises(ET.ParseError):
            nextest.parse(b"<broken", expected, False)

    def test_missing_report_after_zero_exit(self):
        listing = {"rust-suites": {"a": {"binary-id": "a", "status": "listed", "binary-path": TOOL,
                   "testcases": {"case": {"ignored": False, "filter-match": {"status": "matches"}}}}}}
        outputs = [subprocess.CompletedProcess([], 0, json.dumps(listing)), subprocess.CompletedProcess([], 0)]
        with patch.object(subprocess, "run", side_effect=outputs), patch.object(subprocess, "Popen") as proc:
            proc.return_value.__enter__.return_value.wait.return_value = 0
            self.assertNotEqual(nextest.run(TOOL, "missing", "local", Path("missing"), []), 0)
            row = json.loads(Path("missing/result.json").read_bytes())
            self.assertIn("error", row)
            self.assertEqual(row["starts"], 1)
            self.assertFalse(row["evidence"]["passed"])

    def test_execution_and_evidence_have_distinct_identities(self):
        Path("fixture").write_bytes(b"rust")
        data = {"rust-suites": {"a": {"binary-path": "fixture", "testcases": {
            "excluded": {"ignore-reason": "slow", "filter-match": {"reason": "ignored"}}}}}}
        selected = [["a", "test", "selected"], ["a", "excluded", "ignored"]]

        def key(**kw):
            args = dict(tool=TOOL, scope="probe", target="windows-x64", config="timeout=1 group=A",
                        args=[], data=data, selection=selected)
            return nextest.digest(nextest.execution(**{**args, **kw}))

        first = key()
        for field in [dict(tool="fixture"), dict(args=["-E", "test(=x)"]),
                      dict(config="timeout=2 group=A"), dict(config="timeout=1 group=B"),
                      dict(target="windows-arm64"), dict(selection=selected[:1])]:
            self.assertNotEqual(first, key(**field))
        with patch.dict(os.environ, ImageVersion="new"):
            self.assertNotEqual(first, key())
        raw = nextest.execution(TOOL, "probe", "windows-x64", "ci", [], data, selected)
        changed = dict(raw, environment=dict(raw["environment"], ImageVersion="new", python="3.14.0"))
        self.assertEqual(nextest.execution_inputs(raw, "rust"), nextest.execution_inputs(changed, "rust"))
        self.assertNotEqual(nextest.execution_inputs(raw, "rust", ["ImageVersion"]),
                            nextest.execution_inputs(changed, "rust", ["ImageVersion"]))
        self.assertNotEqual(nextest.execution_inputs(raw, "rust"),
                            nextest.execution_inputs(dict(changed, retries=1), "rust"))
        row = dict(exit=1, fingerprint=first)
        origin = nextest.evidence(row)
        with patch.dict(os.environ, GITHUB_RUN_ATTEMPT="999999"):
            self.assertEqual(first, key())
            self.assertNotEqual(origin, nextest.evidence(row))
        data["rust-suites"]["a"]["testcases"]["excluded"]["ignore-reason"] = "new"
        self.assertNotEqual(first, key())

    def test_real_failures_and_docs(self):
        code = """
//! \x60\x60\x60
//! assert_eq!(1, 2);
//! \x60\x60\x60
#[cfg(test)]
fn mark(name:&str){std::fs::OpenOptions::new().create_new(true).write(true).open(name).unwrap();}
#[test] fn bad_one(){mark("one");assert!(false)}
#[test] fn bad_two(){mark("two");assert!(false)}
#[test] fn abort(){mark("aborted");std::process::abort()}
#[test] fn slow(){mark("timeout");std::thread::sleep(std::time::Duration::from_secs(15))}
#[test] fn successful(){mark("pass")}
#[test] #[ignore="probe"] fn skipped(){panic!()}
"""
        Path("src").mkdir()
        Path("src/lib.rs").write_text(code, encoding="utf-8")
        Path("Cargo.toml").write_text("[workspace]\n[package]\nname='probe'\nversion='0.1.0'\nedition='2024'\n")
        self.assertNotEqual(nextest.run(TOOL, "probe", "local", Path("probe"), []), 0)
        data = json.loads(Path("probe/result.json").read_bytes())
        self.assertEqual(data["counts"], dict(passed=1, failed=2, timeout=1, abort=1, ignored=1, filtered=0, unrun=0))
        self.assertTrue(all(Path(f).is_file() for f in ["one", "two", "aborted", "timeout", "pass"]))
        for marker in ["one", "two", "aborted", "timeout", "pass"]:
            Path(marker).unlink()
        self.assertNotEqual(nextest.run(TOOL, "workspace", "local", Path("reuse"), ["--locked", "--workspace"]), 0)
        reused = json.loads(Path("reuse/result.json").read_bytes())
        self.assertEqual(reused["metadata_exit"], 0)
        self.assertEqual(reused["listed_binaries"], 1)
        for field in ("selection", "targets", "counts", "exit", "starts", "retries", "list_exit"):
            self.assertEqual(data[field], reused[field])
        self.assertTrue(all(Path(f).is_file() for f in ["one", "two", "aborted", "timeout", "pass"]))
        docs = subprocess.run(["cargo", "test", "--locked", "--doc"], capture_output=True)
        self.assertNotEqual(docs.returncode, 0)
        self.assertIn(b"assertion", docs.stdout + docs.stderr)


if __name__ == "__main__":
    TOOL = str(Path(sys.argv.pop(1)).resolve())
    os.environ.pop("GITHUB_STEP_SUMMARY", None)
    os.environ.pop("CARGO_TARGET_DIR", None)
    os.environ["RUSTUP_TOOLCHAIN"] = subprocess.check_output(["rustup", "show", "active-toolchain"], text=True).split()[0]
    with tempfile.TemporaryDirectory() as tmp:
        os.chdir(tmp)
        Path(".config").mkdir()
        base = (ROOT / "examples/mods/.config/nextest.toml").read_text(encoding="utf-8")
        custom = "\n[[profile.ci.overrides]]\nfilter='test(=slow)'\nslow-timeout={period='1s',terminate-after=1}\n"
        Path(".config/nextest.toml").write_text(base + custom, encoding="utf-8")
        try:
            unittest.main()
        finally:
            os.chdir(ROOT)
