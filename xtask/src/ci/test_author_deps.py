"""不执行编译器的作者隔离与故障回放。真实模板由原有两个集成测试执行。"""
from pathlib import Path
import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0,str(Path(__file__).resolve().parent))
import author_deps as deps
import author_warmup as warmup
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


class TrustedPreparation(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.checkout = Path(tmp.name).resolve()
        self.cli = self.checkout / "target/ci-workspace/debug/cargo-cm"
        self.tool = self.checkout / "target/ci-tools/pinned/sccache"
        for path in (self.cli, self.tool):
            path.parent.mkdir(parents=True)
            path.write_bytes(b"tool")
        self.cache = self.checkout / "target/ci-sccache"
        self.cache.mkdir()
        self.target = self.checkout / "target/ci-author-warmup"
        self.proof = dict(size=4, sha256=hashlib.sha256(b"tool").hexdigest())
        self.report = dict(programs={"aux-cargo-cm":self.proof})
        self.env = dict(CM_AUTHOR_SCCACHE=str(self.tool), RUSTUP_TOOLCHAIN="1.95.0", CARGO_BUILD_JOBS="4",
                        GH_TOKEN="no", GITHUB_TOKEN="no", ACTIONS_RUNTIME_TOKEN="no", GITHUB_OUTPUT="no",
                        CM_PLAN="no", CARGO_REGISTRY_TOKEN="no", SCCACHE_BUCKET="no", RUSTC_WRAPPER="no")
        self.stats = dict(cache_read_errors=0,cache_write_errors=0,cache_timeouts=0,cache_writes=1,
                          cache_hits=dict(counts={"Rust":27}),cache_misses=dict(counts={"Rust":1}),
                          cache_errors=dict(counts={}),compile_requests=48)
        self.calls = []
        self.case = "ok"

    def replay(self, args, *, cwd, env, check, stdout):
        self.assertTrue(check)
        self.assertFalse(set(env.values()) & {"no"})
        self.assertEqual((env["CARGO_NET_OFFLINE"], env["CARGO_BUILD_JOBS"]), ("true", "4"))
        self.assertEqual((env["SCCACHE_DIR"],env["RUSTC_WRAPPER"]), (str(self.cache),str(self.tool)))
        self.assertEqual(env["CARGO_INCREMENTAL"],"0")
        self.assertEqual(env["CARGO_TARGET_DIR"], str(cwd/"seed" if args[1] == "cm" else self.target))
        self.calls.append(args[1:])
        output = b""
        if args[1] == "cm":
            self.assertEqual(args, [self.cli,"cm","new","hello"])
            self.project_root = cwd
            (cwd/"hello").mkdir()
        elif args[1] == "generate-lockfile":
            (cwd/"Cargo.lock").write_bytes(b"lock")
        elif args[1] == "build":
            (self.target/"compiled").touch(exist_ok=False)
            if self.case == "failure":
                raise subprocess.CalledProcessError(17, args)
            sdk = Path(env["CM_SDK_PATH"])
            manifest = (cwd if self.case == "project" else sdk) / "Cargo.toml"
            output = json.dumps(dict(reason="compiler-artifact",target=dict(name="codex_modloader"),
                                     manifest_path=str(manifest))).encode()
        elif args[1] == "--show-stats":
            output = json.dumps(dict(stats=self.stats)).encode()
        return subprocess.CompletedProcess(args, 0, stdout=output)

    def run_isolated(self):
        with patch.object(subprocess, "run", side_effect=self.replay):
            return warmup.prepare(self.checkout, self.report, self.env, "1536M")

    def test_only_dependency_commands_and_temporary_target(self):
        result = self.run_isolated()
        self.assertEqual((result["hits"],result["misses"],result["units"]), (27,1,1))
        self.assertEqual(result["lock"],hashlib.sha256(b"lock").hexdigest())
        self.assertEqual(self.calls, [["cm","new","hello"], ["--start-server"], ["generate-lockfile","--offline"],
                         ["build","--offline","--locked","--package","codex-modloader",
                          "--message-format=json-render-diagnostics"],
                         ["--show-stats","--stats-format","json"], ["--stop-server"]])
        self.assertFalse(self.project_root.exists())
        self.assertFalse(self.target.exists())

    def test_fixed_build_path_is_fresh_and_exclusive(self):
        self.run_isolated()
        first = self.project_root
        self.run_isolated()
        self.assertNotEqual(first, self.project_root)
        self.assertFalse(first.exists() or self.project_root.exists() or self.target.exists())
        self.calls.clear()
        self.target.mkdir()
        marker = self.target/"owner"
        marker.write_bytes(b"other job")
        with self.assertRaises(FileExistsError):
            self.run_isolated()
        self.assertFalse(self.calls)
        self.assertEqual(marker.read_bytes(), b"other job")

    def test_bad_cli_or_failed_build_never_yields_a_snapshot(self):
        self.cli.write_bytes(b"fake")
        with self.assertRaisesRegex(ValueError,"摘要"):
            self.run_isolated()
        self.assertFalse(self.calls)
        self.cli.write_bytes(b"tool")
        for self.case, error in (("project",ValueError),("failure",subprocess.CalledProcessError)):
            self.calls.clear()
            with self.assertRaises(error):
                self.run_isolated()
            self.assertEqual(self.calls[-1],["--stop-server"])
            self.assertEqual(sum(cmd[0]=="build" for cmd in self.calls),1)
            self.assertFalse(self.project_root.exists())
            self.assertFalse(self.target.exists())

    def test_no_credit_for_missing_measurements_or_failed_writes(self):
        for key, value in (("cache_read_errors",1), ("cache_write_errors",1), ("cache_timeouts",1),
                           ("cache_writes",0), ("compile_requests",0), ("cache_errors",dict(counts={"Rust":1}))):
            with self.assertRaises(ValueError):
                warmup.counts(dict(self.stats, **{key:value}))


if __name__ == "__main__":
    unittest.main()
