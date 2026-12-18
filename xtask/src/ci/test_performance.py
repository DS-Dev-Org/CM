"""完整阶段、内部编译和逐项配对。所有输入均是本地数据。"""
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import comparison
import measurements
import performance
import resources


def pair(i, seconds, **values):
    a = dict.fromkeys(comparison.PROOFS+comparison.KEYS, "verified")
    a.update(entry="quick", platform="windows-x64",pipeline="quick", scenario="warm",mode="auto",
             rust=200, wall=250,runner=300,queue=10,status="success",executed=True,origin=f"old/{i}")
    return a, dict(a, **dict(dict(origin=f"new/{i}",rust=seconds), **values))


class Performance(unittest.TestCase):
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
        self.assertEqual(platform["compilation"]["generated"],dict(cargo=2,compiles=2,dependencies=2,probes=2))
        self.assertEqual(platform["caches"]["archive"],dict(hits=1,requests=2,rate=.5))
        self.assertIsNone(platform["caches"]["sccache"]["requests"])
        timed = performance.document(report,"worker",[dict(name="恢复 sccache 快照",
                                                             started_at=-2,completed_at=0,conclusion="success")])
        self.assertEqual(timed["service"]["restore"],2)
        self.assertEqual(timed["rust_seconds"],82)

    def test_host_is_independent(self):
        rows = dict(compile=dict(started_ms=0,seconds=140),test=dict(started_ms=40_000,seconds=60))
        call = dict(units=["host"],started_ms=30000,seconds=110)
        times = performance.rust_intervals(rows,[call],{})
        self.assertEqual(times["rust"]["seconds"],90)
        self.assertEqual(times["host"]["seconds"],110)
        result = performance.document(dict(platform="linux-x64",rust_tests=[],measurements={}),"worker")
        self.assertIsNone(result["rust_seconds"])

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


if __name__ == "__main__":
    unittest.main()
