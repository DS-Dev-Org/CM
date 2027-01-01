"""完整阶段、内部编译和逐项配对。所有输入均是本地数据。"""
import json
import os
from copy import deepcopy
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import author_pair
import comparison
import measurements
import performance
import resources
import retention


def pair(i, seconds, **values):
    a = dict.fromkeys(comparison.PROOFS+comparison.KEYS, "verified")
    a.update(entry="quick", platform="windows-x64",pipeline="quick", scenario="warm",mode="auto",
             rust=200, wall=250,runner=300,queue=10,status="success",executed=True,origin=f"old/{i}")
    return a, dict(a, **dict(dict(origin=f"new/{i}",rust=seconds), **values))


class Performance(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "darwin", "macOS 构建库采集")
    def test_darwin_bounds_account_for_reaped_child_and_empty_report(self):
        import platform
        import resource
        arch = os.environ.get("CM_SAMPLE_ARCH", platform.machine())
        self.assertIn(arch, ("arm64", "x86_64"))
        self.assertIsNone(resources.family_clock(os.getpid()))
        for busy in (True, False):
            command = [sys.executable, "-I", "-B", resources.__file__, str(os.getpid()), "bounds"]
            with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as meter:
                self.assertEqual(meter.stdout.read(1), b"+")
                if busy:
                    before = resource.getrusage(resource.RUSAGE_CHILDREN)
                    observed = subprocess.check_output([
                        "/usr/bin/arch", "-" + arch, "/bin/bash", "-c",
                        "uname -m; sysctl -in sysctl.proc_translated; for ((i=0;i<30000;i++)); do :; done"
                    ], text=True).split()
                    after = resource.getrusage(resource.RUSAGE_CHILDREN)
                    self.assertEqual(observed[0], arch)
                    if arch == "x86_64" and platform.machine() == "arm64":
                        self.assertEqual(observed[1:], ["1"])
                meter.stdin.close()
                row = json.load(meter.stdout)
                self.assertEqual(meter.wait(), 0)
            start, end = row["family_clock_ns"]
            self.assertEqual(row["gaps"], [])
            self.assertGreaterEqual(end, start)
            self.assertGreaterEqual(row["samples"], 2)
            self.assertGreater(row["peak"]["tree_rss_bytes"], 0)
            self.assertEqual(row["family_cpu_seconds"], (end - start) / 1_000_000_000)
            self.assertEqual(row["cpu_seconds"], max(row["sampled_cpu_seconds"], row["family_cpu_seconds"]))
            if busy:
                cpu = after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
                self.assertGreater(cpu, 0)
                self.assertGreaterEqual(row["family_cpu_seconds"], cpu * 0.8)
                self.assertAlmostEqual(row["family_cpu_seconds"], cpu, delta=0.05 + cpu * 0.2)
            print("CM CLOCK", platform.machine(), observed if busy else [], busy, row["samples"],
                  row["family_clock_ns"], row["family_cpu_seconds"], cpu if busy else None, flush=True)

    @unittest.skipUnless(sys.platform == "win32", "Windows 构建库采集")
    def test_worker_clock_within_one_monotonic_tick(self):
        import windows_resources
        sampler = resources.Sampler()
        for _ in range(2):
            sampler.observe({1: ("xtask", 128, 0)}, 1, None)
        self.assertNotIn("cpu_cores", sampler.peak)
        for ticks, expected in ((0, 0), (20_000, 0.5)):
            row = deepcopy(sampler.result())
            windows_resources.account(row, (0, 1, 0, 1), (ticks, 1, 4_000_000, 1))
            self.assertEqual(row["gaps"], [])
            self.assertEqual(row["peak"]["cpu_cores"], expected)
            self.assertEqual(row["job_clock"]["monotonic_seconds"], 0)

    @unittest.skipUnless(sys.platform == "win32", "Windows 构建库采集")
    def test_worker_clock_handles_exited_children_and_an_empty_report(self):
        import windows_resources
        row = dict(cpu_seconds=0, peak=dict(cpu_cores=0), gaps=[])
        windows_resources.account(row, (5, 1, 1, 1), (4, 1, 2, 2))
        self.assertEqual(row["gaps"], ["job-clock-incomplete"])
        # setup 与 compile 在同一 xtask 进程连续采集，report 允许没有子进程。
        for busy in (True, False):
            command = [sys.executable, "-I", "-B", str(Path(resources.__file__)), str(os.getpid()), "bounds"]
            with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as meter:
                self.assertEqual(meter.stdout.read(1), b"+")
                if busy:
                    subprocess.check_call([sys.executable, "-I", "-c", "sum(i*i for i in range(2000000))"])
                meter.stdin.close()
                result = json.loads(meter.stdout.read())
                self.assertEqual(meter.wait(), 0)
            print("CM CLOCK", busy, result["samples"], result["job_clock"], flush=True)
            self.assertEqual(result["gaps"], [], result["job_clock"])
            self.assertGreaterEqual(result["samples"], 2)
            self.assertGreater(result["peak"]["tree_rss_bytes"], 0)
            clock = result["job_clock"]
            self.assertEqual(result["cpu_seconds"], (clock["end_ticks"]-clock["start_ticks"])/10_000_000)
            if busy:
                self.assertGreater(clock["children"], 0)
                self.assertGreater(result["cpu_seconds"], 0)

    def test_author_pair_uses_both_original_runs_and_blocks_stale_passes(self):
        # #40 的真实冷测和 auto 报告只摘取对照字段。选择清单相同，在文件中保留一份。
        sample = json.loads((Path(__file__).parent / "fixtures/author-pair.json").read_bytes())
        cold, warm = sample["cold"], sample["warm"]
        for side in (cold, warm):
            side["rust_tests"][0]["selection"] = sample["selection"]

        def compare(a, b):
            return author_pair.compare(json.dumps(a).encode(), json.dumps(b).encode())

        accepted = compare(cold, warm)
        self.assertEqual(accepted["decision"], "matched", accepted)
        self.assertEqual(accepted["cold"]["result"]["passed"], 245)
        self.assertNotEqual(accepted["cold"]["evidence"], accepted["warm"]["evidence"])
        self.assertEqual(compare(cold, dict(warm, reuse="retest"))["decision"], "matched")
        for fault in ("assertion", "input", "program", "evidence", "restore", "seed", "different", "attempt"):
            with self.subTest(fault=fault):
                wrong = deepcopy(cold)
                row = wrong["rust_tests"][0]
                if fault == "assertion":
                    row["trace"]["commands"]["cargo"][2]["success"] = True
                elif fault == "input":
                    row["selection"].pop()
                elif fault == "program":
                    wrong["programs"]["host"]["fingerprint"] = "a"*64
                elif fault == "evidence":
                    row["evidence"]["run"] = str(warm["run_id"])
                elif fault == "restore":
                    wrong["restore"]["sccache"]["status"] = "prefix"
                elif fault == "seed":
                    row["author_dependencies"] = dict(status="prepared")
                elif fault == "different":
                    wrong["source"]["sha"] = wrong["sha"] = "a"*40
                else:
                    wrong["attempt"] += 1
                self.assertEqual(compare(wrong, warm)["decision"], "block-rollout")

        failed = deepcopy(cold)
        failed.update(tests="failed", required_stages_passed=False)
        failed["rust_tests"][0].update(exit=1, failures=["template_without_nextest"])
        reused = dict(warm, test_source=dict(report=warm["artifact"]["id"]), rust_tests=[])
        with tempfile.TemporaryDirectory() as work:
            left, right = Path(work)/"cold.json", Path(work)/"warm.json"
            left.write_text(json.dumps(failed))
            right.write_text(json.dumps(reused))
            before = left.read_bytes(), right.read_bytes()
            run = subprocess.run([sys.executable, "-I", "-B", author_pair.__file__, left, right],
                                 env={k:v for k,v in os.environ.items() if k != "GITHUB_STEP_SUMMARY"},
                                 capture_output=True)
            self.assertEqual(run.returncode, 1, run.stderr)
            blocked = json.loads(run.stdout)
            self.assertEqual(blocked["decision"], "block-rollout")
            self.assertIn("failure", blocked["cold"]["errors"])
            self.assertIn("no-execution", blocked["warm"]["errors"])
            self.assertEqual((left.read_bytes(), right.read_bytes()), before)
            self.assertEqual((blocked["cold"]["run_id"], blocked["warm"]["run_id"]),
                             (cold["run_id"], warm["run_id"]))

    def test_bounded_summary_and_failure_diagnostic_are_separate(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            key = "not-a-credential"
            report = dict(platform="linux-x64",pipeline="standard",run_id=123,attempt=1,sha="a"*40,
                          steps={"compile":{"status":"passed"}},measurements={})
            row = performance.document(report,"worker")
            row["compilation"]["timelines"] = [dict(secret=key)]
            row["resources"] = {"compile":dict(env=key)}
            saved = retention.keep(report,row,root)
            self.assertEqual(saved,(root/"summary.json").stat().st_size)
            self.assertFalse((root/"diagnostic.json").exists())
            report["steps"]["compile"].update(status="failed", error=key)
            retention.keep(report,row,root)
            self.assertIn("compile",json.loads((root/"diagnostic.json").read_bytes())["failed"])
            quick = dict(row, entry="quick", pipeline="quick", job=41, artifact=42)
            state = dict(batch=dict(dispatch=report,candidate=dict(source=dict(sha="b"*40))),
                         controller_jobs=[dict(plan=dict(role="quick"), performance=quick)],
                         results=[{"plan":{},"performance":row}],
                         flow=dict(productions={"p":dict(verified=True, performance=row)}))
            retention.controller(state, root/"control")
            control = json.loads((root/"control/summary.json").read_bytes())
            self.assertEqual(control["source"], "b"*40)
            saved_row = json.loads((root/"summary.json").read_bytes())
            self.assertEqual(control["rows"], [
                dict(saved_row, entry="quick", pipeline="quick", job=41, artifact=42, role="quick"),
                dict(saved_row, role="accept"), dict(saved_row, role="produce")])
            self.assertNotIn(key,"".join(f.read_text() for f in root.rglob("*.json")))

    def test_linker_observation_excludes_gaps_and_counts_overlap_once(self):
        times = [(0, {2}), (.05, {2,3}), (.1, {2,3}), (.15, {4}), (.2, set()), (.25, {4})]
        result = resources.link_intervals(times, 50)
        self.assertEqual(result["observed_wall_ms"], 100)
        self.assertEqual(result["processes"], 3)
        self.assertIsNone(resources.link_intervals(times[3:], 50)["observed_wall_ms"])
        self.assertIsNone(resources.link_intervals([], 50)["observed_wall_ms"])

    def test_cgroup_events_are_optional_and_separate_from_exit_codes(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "memory.events"
            self.assertEqual(resources.memory_events(p), {})
            p.write_text("max 31\noom 2\noom_kill 1\n", encoding="ascii")
            self.assertEqual(resources.memory_events(p), {"oom":2, "oom_kill":1})
            p.write_text("oom invalid\n", encoding="ascii")
            self.assertEqual(resources.memory_events(p), {})

    def test_partial_table(self):
        damaged = b"23 44    process exited\n"
        self.assertEqual(list(resources.parse_table(damaged+b"28 44 4000 10000000 ld.exe\n",True)),
                         [(28,44,"ld.exe",4000,1)])
        self.assertEqual(list(resources.parse_table(damaged+b"32 10 12 1:02.50 /usr/bin/ld\n",False)),
                         [(32,10,"/usr/bin/ld",12288,62.5)])

    def test_archive_transfer_needs_both_receipts(self):
        sample = (b"time Received 123 of 123 (100.0%), 91.7 MBs/sec\n"
                  b"time Cache Size: ~1 MB (123 B)\ntime Cache restored successfully\n")
        self.assertEqual(measurements.transfer(sample,1),123)
        self.assertIsNone(measurements.transfer(sample,2))
        self.assertIsNone(measurements.transfer(sample.replace(b"123 B",b"121 B"),1))
        self.assertIsNone(measurements.transfer(sample*2,1))

    def test_private_resources(self):
        rows = [(1,0,"xtask",100,0),(2,1,"/temp/secret",120,2),(3,2,"rustc",80,3),
                (4,1,"sampler",22,2),(5,4,"child",1000,60),(6,0,"unrelated",8000,500)]
        s = resources.Sampler()
        one = resources.tree(rows,1,4)
        s.observe(one,10,100)
        s.observe(one | {3:("rustc",90,5)},11,220)
        result = s.result()
        self.assertEqual(result["peak"], dict(tree_rss_bytes=310,cpu_cores=2,disk_used_bytes=220,
                                             disk_initial_bytes=100))
        self.assertNotIn("secret", json.dumps(result))
        self.assertEqual(result["cpu_seconds"],2)
        s = resources.Sampler()
        s.observe({},1,None)
        self.assertIsNone(s.result()["cpu_seconds"])
        self.assertIn("process-table-unavailable",s.result()["gaps"])

    def test_nested_parallelism_does_not_count_wait_as_execution(self):
        with tempfile.TemporaryDirectory() as t:
            root = Path(t)
            for i,case in enumerate(("cargo","nextest")):
                (root / f"author-{case}-1.csv").write_text(
                    f"jobs,4,4,{i}\nwait,100,90,1\nslot,{200+i},40,1\nslot,210,10,1\n")
            actual = measurements.traces(root)
            self.assertEqual(actual["jobs"],dict(observed=[4],slots=[4],unknown=False,makeflags=True,peak=4))
            self.assertEqual(actual["author"]["wait"]["count"],2)
            (root / "author-cargo-1.csv").write_text("jobs,0,0,0\nexclusive,300,100,1\n")
            self.assertTrue(measurements.traces(root)["jobs"]["unknown"])

    def test_nested_builds_and_scope(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t)
            for case in ("cargo","nextest"):
                (p/f"author-{case}-1.csv").write_text("new,1,100,1\ntest,101,400,0\npack,501,20,1\n"
                   "cargo,101,200,0\ncompile,120,100,1\ndependency,110,4,1\nprobe,112,1,1\n")
            (p/"fixture-1.csv").write_text("copy,1,1,1\narchive,2,3,1\nload,9,2,1\n")
            trace = measurements.traces(p)
            self.assertAlmostEqual(trace["command_overlap"],.000520)
            self.assertEqual(trace["fixture"]["archive"]["count"],1)
            (p/"hidden.csv").write_text("password,1,20,1\n")
            with self.assertRaises(ValueError):
                measurements.traces(p)
        report = dict(rust_tests=[dict(trace=trace,starts=1)],platform="windows-x64",pipeline="sccache",
                      compile_counts={"host":0},compiler_runs=[],programs={str(i):{"action":"restored"} for i in range(26)},
                      restore={"deps":dict(status="exact"),"sccache":dict(status="miss")},
                      measurements={"test":dict(started_ms=20000,seconds=60),"setup":dict(started_ms=0,seconds=30)})
        platform = performance.document(report, "worker")
        via_json = json.loads(json.dumps(platform))
        self.assertEqual(performance.render(platform), performance.render(via_json))
        self.assertEqual(platform["rust_seconds"],80)
        self.assertEqual(platform["observations"]["rust"]["overlap"],10)
        self.assertEqual(platform["compilation"]["workspace"]["starts"],0)
        self.assertEqual(platform["compilation"]["restored"],26)
        self.assertEqual(platform["compilation"]["generated"],dict(cargo=2,compiles=2,dependencies=2,probes=2,link_requests=0))
        trace.pop("format")
        self.assertIsNone(measurements.compile_cost(report)["generated"]["link_requests"])
        self.assertEqual(platform["caches"]["archive"],dict(hits=1,requests=2,rate=.5))
        self.assertIsNone(platform["caches"]["sccache"]["requests"])
        timed = performance.document(report,"worker",[dict(name="恢复 sccache 快照",
                                                             started_at=-2,completed_at=0,conclusion="success")])
        self.assertEqual(timed["service"]["restore"],2)
        self.assertEqual(timed["rust_seconds"],82)

    def test_jobs_are_measured_not_filled_from_a_default(self):
        for n, jobs in ((1,1), (4,4), (6,6), (12,12), (12,4), (None,None)):
            row = dict(logical_cpu=n, cargo_build_jobs=jobs, cpu_source="std::thread::available_parallelism",
                       cpu_error=None if n else "Unsupported", started_ms=0, seconds=1)
            doc = performance.document(dict(platform="linux-x64", measurements=dict(compile=row)), "worker")
            self.assertEqual("compile-jobs" in doc["gaps"], n is None or n != jobs)
            self.assertEqual(doc["resources"]["compile"]["logical_cpu"], n)
            self.assertEqual(doc["resources"]["compile"]["cargo_build_jobs"], jobs)
            self.assertIn(f"{n}/{jobs}" if n else "缺测/缺测", performance.render(doc))

    def test_host_is_independent(self):
        rows = dict(compile=dict(started_ms=0,seconds=140),test=dict(started_ms=40_000,seconds=60))
        call = dict(units=["host"],started_ms=30000,seconds=110)
        times = performance.rust_intervals(rows,[call],{})
        self.assertEqual(times["rust"]["seconds"],90)
        self.assertEqual(times["host"]["seconds"],110)
        result = performance.document(dict(platform="linux-x64",rust_tests=[],measurements={}),"worker")
        self.assertIsNone(result["rust_seconds"])
        restored = performance.document(dict(platform="linux-x64", compiler_runs=[], measurements={},
                                             compile_counts={"host":0}), "worker")
        self.assertEqual(restored["compilation"]["timelines"], [])
        self.assertIn("本次未生成", performance.render(restored))

    def test_five_pairs_and_boundary(self):
        rows = [pair(i,v) for i,v in enumerate((110,120,130,140,150))]
        stats = comparison.compare(rows)
        self.assertEqual([stats["count"],stats["median_reduction"],stats["performance"]],[5,35,"met"])
        self.assertEqual(comparison.target("worker","windows-x64"),20)
        self.assertEqual(comparison.target("worker","macos-x64"),50)
        rows[2][1]["rust"] = 130.00001
        self.assertEqual(comparison.compare(rows)["performance"],"missed")
        rows = rows[:4]+[pair(6,120,status="cancelled"),pair(7,0,executed=False,scenario="reused")]
        for key in ("case_inventory","assertions","artifacts","toolchain","selection","resources","pipeline"):
            rows.append(pair(8,20,**{key:"different"}))
        rows.append(rows[0])
        stats = comparison.compare(rows)
        self.assertEqual(stats["count"],4)
        self.assertEqual(stats["performance"],"insufficient")
        self.assertIn("duplicate-origin",stats["pairs"][-1]["excluded"])

    def test_regressions(self):
        for percent,expected in [(5,"record"),(10,"warn"),(20,"investigate"),(21,"block-rollout")]:
            rows = [pair(i,200+percent*2,wall=200,runner=453) for i in range(5)]
            stats = comparison.compare(rows,confirmed=True)
            self.assertEqual(stats["regression"],expected)
            self.assertEqual(stats["cost"],"review")
        self.assertEqual(comparison.compare(rows)["regression"],"repeat-pair")
        self.assertEqual(comparison.compare(rows[:1])["regression"],"insufficient")
        self.assertEqual(comparison.compare([pair(i,150,runner=450) for i in range(5)])["cost"],"record")

    def test_raw_microseconds_decide(self):
        rows = [pair(i,130) for i in range(5)]
        for old,new in rows:
            old["rust_us"],new["rust_us"] = 200000000,130000001
        self.assertEqual(comparison.compare(rows)["performance"],"missed")
        self.assertEqual(performance.rust_intervals(
            {"test":dict(started_ms=1797612345678,duration_us=130000001)},[],{}
        )["rust"]["duration_us"],130000001)

    def test_platform_and_controller_summary(self):
        import io
        cases = [pair(i,n) for i,n in enumerate((110,120,130,140,150))]
        for rows in (cases,cases[:4],cases+[pair(6,0,executed=False,scenario="reused")]):
            stats = performance.paired(rows)
            saved = json.loads(json.dumps(stats))
            job, controller = io.StringIO(), io.StringIO()
            performance.emit([stats], job)
            performance.emit([saved], controller)
            self.assertEqual(job.getvalue(), controller.getvalue())
            self.assertEqual(saved["summary"]+"\n", controller.getvalue())
            self.assertEqual(saved["performance"], "insufficient" if len(rows)<5 else "met")

    def test_checked_quick_receipt(self):
        import io
        import hashlib
        import zipfile
        for platform in ("linux-x64","windows-x64"):
            scopes = ("examples","workspace") if platform=="linux-x64" else ("abi","examples","runtime","sdk")
            measures = {"test-mods":dict(started_ms=0,seconds=30), "rust-tests":dict(started_ms=20000,seconds=60)}
            report = dict(platform=platform,pipeline="quick",measurements=measures,
                          run_id="90",attempt="1",sha="b"*40,rust_tests=[dict(scope=k,starts=1) for k in scopes])
            record = performance.document(report,"quick")
            raw = io.BytesIO()
            with zipfile.ZipFile(raw,"w") as z:
                z.writestr("performance.json",json.dumps(record))
                for key,value in measures.items():
                    z.writestr(f"resource-{key}.json",json.dumps(value))
                for r in report["rust_tests"]:
                    z.writestr(r["scope"]+"/result.json",json.dumps(r))
            data = raw.getvalue()
            run = dict(id=90,head_sha="a"*40,run_attempt=1)
            job = dict(id=91,run_id=90,run_attempt=1,steps=[])
            batch = dict(candidate=dict(source=dict(head_sha=run["head_sha"],sha=report["sha"])),
                         quick=dict(id=90,attempt=1))
            item = dict(id=101,name="rust-tests-"+platform,expired=False,workflow_run=run,
                        size_in_bytes=len(data),digest="sha256:"+hashlib.sha256(data).hexdigest())
            checked = performance.quick_report(data,item,run,batch,job,platform)
            self.assertEqual(performance.render(checked),performance.render(dict(record,
                gaps=[k for k in record["gaps"] if k!="pending-service-steps"])))
            self.assertEqual(checked["observations"]["rust"]["duration_us"],80000000)
            for bad in [dict(item,expired=True),dict(item,digest="sha256:"+"b"*64),dict(item,name="unexpected")]:
                with self.assertRaises(ValueError):
                    performance.quick_report(data,bad,run,batch,job,platform)


if __name__ == "__main__":
    unittest.main()
