"""不执行编译器的作者隔离与故障回放。真实模板由原有两个集成测试执行。"""
from pathlib import Path
import hashlib
import json
import os
import stat
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0,str(Path(__file__).resolve().parent))
import author_deps as deps
import performance


class Preparation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.target = self.root/"seed"
        self.library = self.target/"debug/deps/lib.rlib"
        self.library.parent.mkdir(parents=True)
        self.library.write_bytes(b"fixed")

    def test_both_cases_must_be_selected_and_cold_wins(self):
        env = dict(CM_TEST_METER="xtask")
        cases = {("cargo-cm::author",k):"selected" for k in deps.CASES}
        self.assertEqual(deps.selection("windows-x64", cases, env), "not-piloted")
        self.assertEqual(deps.selection("macos-arm64", cases, env), "not-piloted")
        for platform in ("linux-x64","windows-x64","macos-x64"):
            env["CM_CI_AUTHOR_DEPS"] = "pilot" if platform == "windows-x64" else ""
            for mode in ("auto","retest","rebuild","clean","cold"):
                plan = json.dumps(dict(reuse=mode))
                self.assertEqual(deps.selection(platform,cases,dict(env,CM_PLAN=plan)),
                                 "cold" if mode in ("clean","cold") else "prepare")
            self.assertEqual(deps.selection(platform,cases,dict(env,CM_TEST_COLD="true")), "cold")
            release = json.dumps(dict(reuse="auto", line="release/0.1"))
            self.assertEqual(deps.selection(platform, cases, dict(env, CM_PLAN=release)), "cold")
            self.assertEqual(deps.selection(platform,cases,dict(env,CM_CI_AUTHOR_DEPS="off")), "disabled")
        cases["cargo-cm::author","template_without_nextest"] = "ignored"
        self.assertEqual(deps.selection("linux-x64",cases,env),"not-selected")

    def test_mac_rollback_is_local_to_the_selected_job(self):
        cases = {("cargo-cm::author", case):"selected" for case in deps.CASES}
        targets = ("linux-x64", "macos-x64", "windows-x64")
        windows = dict(CM_TEST_METER="xtask", CM_CI_AUTHOR_DEPS="pilot")
        jobs = {target:dict(CM_TEST_METER="xtask") for target in targets}
        jobs["windows-x64"] = windows.copy()
        self.assertTrue(all(deps.selection(k, cases, env) == "prepare" for k, env in jobs.items()))
        jobs["macos-x64"]["CM_CI_AUTHOR_DEPS"] = "off"
        self.assertEqual([deps.selection(k, cases, jobs[k]) for k in targets],
                         ["prepare", "disabled", "prepare"])
        self.assertEqual(jobs["windows-x64"], windows)
        self.assertEqual(deps.selection("windows-x64", cases, dict(CM_TEST_METER="xtask")), "not-piloted")

    def test_no_shared_writes_or_links_and_both_projects_must_compile(self):
        original = deps.copies(self.target,self.root)
        self.assertEqual(self.library.stat().st_mode & stat.S_IWUSR,0)
        record = dict(dependencies=hashlib.sha256(json.dumps(original,sort_keys=True).encode()).hexdigest())
        rel = self.library.relative_to(self.target)
        a,b = [self.root/key/rel for key in deps.CASES.values()]
        self.assertFalse(a.samefile(b) or a.samefile(self.library) or b.samefile(self.library))
        a.write_bytes(b"test-one")
        self.assertEqual(b.read_bytes(),b"fixed")
        self.assertEqual(self.library.read_bytes(),b"fixed")
        (a.parent/"hello-1.d").write_bytes(b"one")
        with self.assertRaisesRegex(ValueError,"missing generated"):
            deps.verify(self.root,record)
        (b.parent/"hello-2.d").write_bytes(b"two")
        deps.verify(self.root,record)
        self.library.chmod(0o600)
        self.library.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError,"source changed"):
            deps.verify(self.root,record)

    def test_broken_copy_and_hard_link_refused_before_any_test(self):
        with patch.object(deps.shutil,"copy2",side_effect=lambda src,dst:Path(dst).write_bytes(b"bad")):
            with self.assertRaisesRegex(ValueError,"copy mismatch"):
                deps.copies(self.target,self.root/"bad")
        with patch.object(deps.shutil,"copy2",side_effect=os.link):
            with self.assertRaisesRegex(ValueError,"not private"):
                deps.copies(self.target,self.root/"links")

    def test_summary_keeps_preparation_outside_nextest_clock(self):
        record = dict(starts=1,wall_seconds=3,author_dependencies=dict(status="prepared",generated_seconds=.5,
            compile_seconds=7,copy_verify_seconds=1,verify_seconds=.1,copied_bytes=1234))
        report = dict(platform="linux-x64",pipeline="standard",rust_tests=[record],measurements={
            "test":dict(started_ms=1000,seconds=11.6,resources={})})
        row = performance.document(report,"worker")
        self.assertEqual(row["tests"][0]["run"],3)
        self.assertEqual(row["rust_seconds"],11.6)
        self.assertIn("1234",performance.render(row))


if __name__ == "__main__":
    unittest.main()
