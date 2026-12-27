"""使用已锁定的事件与调度接口。不会发起网络请求。"""
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import coordination
import paired
import pair_ledger as ledger
import pair_metrics as metrics
import reservation
from review import digest


class Events(unittest.TestCase):
    def setUp(self):
        self.state = coordination.empty()
        self.caller = dict(run_id=10, attempt=1, sha="c"*40)

    def submit(self, command, **body):
        msg = dict(action="pair-" + command, caller=self.caller, **body)
        msg["ticket"] = digest(msg)
        saved = reservation.commit(self.state, reservation.unpack(reservation.encode(msg)),
                                   42, self.caller["sha"], 150)
        self.state = json.loads(json.dumps(saved["state"]))
        return self.state["pairs"]["events"].get(body.get("key"))

    def count(self, rid):
        self.caller["run_id"] = rid
        self.submit("count", kind="push", origin=rid, sha=self.caller["sha"], parent="d"*40,
                    before="b"*40, initial=rid == 1)
        return self.state["pairs"]["events"][ledger.event("push",rid)]

    def test_counts_fast_forward_and_docs_once_replays_without_fanout(self):
        with self.assertRaisesRegex(ValueError, "历史"):
            self.count(7)
        for i in range(1,10):
            self.assertEqual(self.count(i)["phase"], "counted")
        tenth = self.count(10)
        self.assertNotEqual(tenth["parent"], tenth["before"])
        self.assertEqual(tenth["mode"], "rebuild")
        self.assertEqual(self.count(10), tenth)
        self.caller["attempt"] = 2
        self.assertEqual(self.count(10), tenth)
        self.assertEqual(self.count(11)["sequence"], 11)
        self.assertEqual(self.state["pairs"]["pushes"], 11)
        self.caller.update(run_id=12, attempt=1)
        key = ledger.event("push", 10)
        for _ in range(2):
            self.submit("open", kind="push", origin=10, sha=tenth["sha"])
        item = self.state["pairs"]["events"][key]
        self.assertEqual(item["phase"], "pending")
        self.assertEqual(len(item["targets"]), 12)
        plans = {k:dict(platform=k.split("/")[0],pipeline=k.split("/")[1],reuse=item["mode"],worker=dict(repository=k))
                 for k in item["targets"]}
        def claim(hashes, nonce):
            return self.submit("claim",key=key,sha=item["sha"],plans=hashes,nonce=nonce)
        def bind(hashes, nonce, runs):
            return self.submit("bind",key=key,sha=item["sha"],plans=hashes,nonce=nonce,runs=runs)
        started = []
        def launch(api, plan):
            started.append((plan["platform"],plan["pipeline"]))
            self.assertEqual(plan["reuse"], "rebuild")
            return dict(id=len(started))
        with patch.object(paired.monitor, "enqueue", side_effect=launch):
            first = paired.dispatch(item,plans,claim,bind,None,nonce="first")
            self.caller["attempt"] += 1
            repeated = paired.dispatch(item,plans,claim,bind,None,nonce="next")
            self.assertEqual(first,repeated)
        self.assertEqual(len(started),12)
        self.assertEqual(len(set(started)),12)
        self.assertEqual(self.state["pairs"]["pushes"],11)
        linked = self.state["pairs"]["events"][key]
        results = {name:dict(verified=False,conclusion="cancelled") for name in ledger.TARGETS}
        self.submit("finish", key=key,sha=item["sha"],runs=linked["runs"],results=results)
        self.assertEqual(bind(linked["plans"],linked["claim"],linked["runs"])["phase"], "completed")
        with self.assertRaisesRegex(ValueError, "冲突"):
            self.submit("finish", key=key,sha=item["sha"],runs=linked["runs"],
                        results={k:dict(verified=True) for k in ledger.TARGETS})

    def test_overlapping_month_manual_and_recovery_never_guess_or_retry(self):
        self.count(1)
        fields = dict(sha=self.caller["sha"],parent="d"*40,before="d"*40)
        for _ in range(2):
            self.submit("open",kind="monthly",origin="2026-12",mode="cold",**fields)
        self.caller.update(run_id=100)
        self.submit("open",kind="manual",origin=100,mode="rebuild",**fields)
        self.assertEqual(len(self.state["pairs"]["events"]),3)
        self.assertEqual(self.state["pairs"]["pushes"],1)
        key = ledger.event("monthly", "2026-12")
        item = self.state["pairs"]["events"][key]
        self.assertEqual(item["mode"],"cold")
        plans = {k:dict(worker=dict(repository=k), reuse="cold") for k in ledger.TARGETS}
        hashes = {k:digest(v) for k,v in plans.items()}
        self.submit("claim", key=key,sha=item["sha"],plans=hashes,nonce="lost")
        def claim(hashes, nonce):
            return self.submit("claim",key=key,sha=item["sha"],plans=hashes,nonce=nonce)
        def bind(hashes, nonce, runs):
            return self.submit("bind",key=key,sha=item["sha"],plans=hashes,nonce=nonce,runs=runs)
        with patch.object(paired.monitor,"enqueue") as submit, patch.object(paired.flow,"lookup",return_value=None):
            with self.assertRaisesRegex(ValueError, "缺少回执"):
                paired.dispatch(item,plans,claim,bind,None,nonce="next")
            submit.assert_not_called()
        self.assertFalse(paired.available(lambda path:dict(total_count=int("cm-acceptance" in path))))
        self.assertTrue(paired.available(lambda path:dict(total_count=0)))
        with self.assertRaises(ValueError):
            self.submit("open",kind="manual",origin=100,mode="auto",**fields)
        with self.assertRaises(ValueError):
            self.submit("open",kind="push",origin=300,sha=fields["sha"])

    def test_event_identity_is_separate_from_origin_and_attempt(self):
        message = dict(caller=self.caller,action="pair-count")
        push = dict(event="push",path=ledger.BUILD,id=10,run_attempt=1)
        ledger.authorize(push,message)
        for bad in (dict(event="schedule"),dict(path=ledger.PAIR),dict(id=12),dict(run_attempt=2)):
            with self.assertRaises(ValueError):
                ledger.authorize({**push,**bad},message)
        self.assertEqual(len({ledger.event("push",10), ledger.event("manual",10),ledger.event("push",11)}),3)


class Metrics(unittest.TestCase):
    def test_capture_ansi_only_for_binary_job_logs(self):
        path = "repos/DS-Dev-Org/CM-build-linux-arm64-mbx/actions/jobs/161206838531/logs"
        with patch("monitor.subprocess.run") as run:
            run.return_value.stdout = b"\x1b[32mPASS\x1b[0m"
            self.assertEqual(paired.monitor.api(path, binary=True), run.return_value.stdout)
            self.assertTrue(run.call_args.kwargs["capture_output"])
            self.assertEqual(run.call_args.args[0], ["gh", "api", path, "--allow-escape-sequences"])
            paired.monitor.api("repos/DS-Dev-Org/CM/actions/artifacts/123/zip", binary=True)
            self.assertNotIn("--allow-escape-sequences", run.call_args.args[0])

    def setUp(self):
        self.item = dict(sha="a"*40, parent="b"*40, kind="push", mode="rebuild", created=100)
        facts = {k:"fixed" for k in ("profile","triple","features","recipe","rustc","upstream/Cargo.lock")}
        self.plan = dict(purpose="compare", pipeline="standard", source=dict(sha=self.item["sha"]),
                         reuse="rebuild", platform="windows-x64", worker=dict(repository="standard"),
                         toolchain="fixed", sccache_version="fixed", suites=["cli"])
        counts = dict(compile_requests=20,cache_hits={"counts":{"Rust":20}},cache_misses={"counts":{"Rust":0}})
        self.report = dict(compile_counts={"host":1},programs={"host":{"action":"compiled"}},
                  compiler_runs=[dict(driver="cargo",exit=0)],sccache=dict(stats=counts),
                  rust_tests=[dict(selection=[["unit","one","selected"]],cases_ms=[["unit","one",120,100]],
                                   starts=1,exit=0,retries=0,failures=[])],
                  suites=dict(cli=dict(action="executed",status="passed",starts=1)),
                  build_inputs=dict(host=dict(inputs=facts)),environments=dict(worker=dict(
                      identity=dict(arch="x86_64",execution="native"),tools={},audit={})),
                  steps=dict(test=dict(seconds=2),smoke=dict(seconds=1)),
                  measurements=dict(compile=dict(resources=dict(peak=dict(tree_rss_bytes=4096)))))
        self.entry = dict(plan=self.plan, report=self.report, verified=True, digest="sha256:"+"a"*64,
                          attempts=[dict(id=20,attempt=1,url="url",conclusion="success",
                                         seconds=dict(queue=10,job=40,total=50,jobs=[dict(id=50)]))],
                          pair_cache=dict(sha=self.item["parent"],run=19,repository="standard",runner=50),
                          pair_spans=[["prepare",1,10],["build",7,21]])

    def test_sccache_origin_requires_the_actual_restore_job_and_a_separate_producer(self):
        # 52104794681/1 的恢复键。实际父提交为 b715b36，生产来源为 3c94602。
        repo = "DS-Dev-Org/CM-build-linux-arm64"
        prefix = "cm-g1-sccache-linux-arm64-1.95.0-main-"
        key = prefix + "50022761250-1"
        sha = "3c94602e09c52f3274cc70e8a1ab4f0f5108562c"
        run = dict(id=50022761250,run_attempt=1,event="workflow_dispatch",actor=dict(id=367684286),
                   path=".github/workflows/build.yml",conclusion="success",head_branch="main",
                   repository=dict(full_name=repo),head_repository=dict(full_name=repo),
                   display_title="CM linux-arm64 " + sha,head_sha="d802482c330290cd432ec381644688bc24704d24")
        plan = dict(self.plan,platform="linux-arm64",worker=dict(repository=repo),
                    cache=dict(sccache=dict(key_prefix=prefix)))
        log = f"t Cache hit for restore-key: {key}\r\nt Cache restored successfully\r\n".encode()
        job = dict(id=161113919301,name="verify",run_id=52104794681,
                   steps=[dict(name="恢复 sccache 快照",conclusion="success")])
        def resolve(data=log, status="prefix"):
            def read(path, binary=False):
                self.assertEqual(path, f"repos/{repo}/actions/" + (
                    "jobs/161113919301/logs" if binary else "runs/50022761250/attempts/1"))
                return data if binary else run
            report = dict(cache_policy=dict(compiler="success"), restore=dict(sccache=dict(status=status,key=key)))
            return metrics.cache_origin(read,plan,report,job,367684286)
        self.assertEqual(resolve()["sha"], sha)
        self.assertIsNone(resolve(status="miss"))
        self.assertIsNone(resolve(log.splitlines(keepends=True)[0]))
        self.assertIsNone(resolve(log + log))
        self.assertIsNone(resolve(log.replace(b"50022761250", b"50022761251")))
        job["steps"][0]["conclusion"] = "skipped"
        self.assertIsNone(resolve())
        job["steps"][0]["conclusion"] = "success"
        job["run_id"] = run["id"]
        self.assertIsNone(resolve())

    def test_incremental_key_binds_the_worker_commit_not_the_cm_parent(self):
        worker = "11b2e23e5b31c481f3896e099a23eddcdc31044b"
        parent = "8161c119d766f809b0e772d34af7b7ce511497d6"
        prefix = "linux-x64-mbx-g1-target-rust-0f1e5974425d-deps-21f1a909f3e614e8"
        repo = "DS-Dev-Org/CM-build-linux-x64-mbx"
        log = ("2026-12-20T11:34:30Z   backend: github\n"
               f"2026-12-20T11:34:33Z Cache hit for restore-key: {prefix}-incremental-{worker}-run-50540644128-1\n"
               f"2026-12-20T11:34:40Z Restored mbx cache from {prefix}\n").encode()
        run = dict(id=50540644128, run_attempt=1, event="workflow_dispatch", actor=dict(id=367684286),
                   path=".github/workflows/build.yml", conclusion="success", head_branch="main",
                   repository=dict(full_name=repo), head_repository=dict(full_name=repo),
                   display_title="CM linux-x64 " + parent, head_sha=worker)
        plan = dict(self.plan,pipeline="mbx",platform="linux-x64",worker=dict(repository=repo))
        def resolve(expected=prefix):
            def read(path, binary=False):
                self.assertEqual(path, f"repos/{repo}/actions/" + (
                    "jobs/50/logs" if binary else "runs/50540644128/attempts/1"))
                return log if binary else run
            job = dict(id=50,name="verify",run_id=20,
                       steps=[dict(name="Run jdx/mr-boxington-action@abc",conclusion="success")])
            report = dict(cache_policy=dict(compiler="success"),mbx=dict(cache_key=expected))
            return metrics.cache_origin(read,plan,report,job,367684286)
        self.assertEqual((resolve()["workflow"],resolve()["sha"]), (worker,parent))
        self.assertIsNone(resolve("outdated"))
        run["head_sha"] = parent
        self.assertIsNone(resolve())
        run["head_sha"] = worker
        log = log.replace(b"backend: github", b"backend: local")
        self.assertIsNone(resolve())
        log = log.replace(b"backend: local", b"backend: github")
        log += log
        self.assertIsNone(resolve())

    def test_overlap_and_measurement_boundaries(self):
        sample = metrics.row(self.item,self.entry)
        self.assertFalse(sample["errors"])
        self.assertEqual((sample["cost"],sample["overlap"],sample["misses"]),(20,3,0))
        self.assertEqual(sample["hits"],20)
        self.assertEqual(metrics.row(self.item,dict(self.entry,pair_cache=None))["errors"],["unproven-parent"])
        self.assertIn("unproven-parent", metrics.row(self.item,dict(self.entry,pair_cache=dict(sha="z"*40)))["errors"])
        for wrong in (dict(run=20), dict(repository="other"), dict(runner=51)):
            entry = dict(self.entry, pair_cache=dict(self.entry["pair_cache"], **wrong))
            self.assertIn("unproven-parent", metrics.row(self.item,entry)["errors"])
        self.assertIn("program-reuse", metrics.row(self.item,dict(self.entry,report=dict(
            self.report,compile_counts={"host":0})))["errors"])
        fake = dict(self.report,compiler_runs=[dict(driver="other",exit=0)])
        self.assertIn("executor",metrics.row(self.item,dict(self.entry,report=fake))["errors"])
        stale = deepcopy(self.entry)
        stale["report"]["rust_tests"][0]["cases_ms"] = []
        self.assertIn("test-coverage",metrics.row(self.item,stale)["errors"])
        self.assertIn("smoke-coverage",metrics.row(self.item,dict(self.entry,report=dict(self.report,suites={})))["errors"])
        missed = deepcopy(self.entry)
        missed.update(verified=False)
        missed["attempts"][0].update(conclusion="cancelled",resource_failure="no-runner")
        self.assertEqual(metrics.row(self.item,missed)["errors"],["no-runner"])
        del missed["attempts"][0]["resource_failure"]
        self.assertEqual(metrics.row(self.item,missed)["errors"],["cancelled"])
        missed["attempts"][0]["conclusion"] = "success"
        self.assertEqual(metrics.row(self.item,missed)["errors"],["unconfirmed"])
        missed["attempts"][0]["log_unavailable"] = True
        self.assertEqual(metrics.row(self.item,missed)["errors"],["missing-log"])

    def test_cold_start_keeps_in_job_hits_only_with_empty_local_cache(self):
        # 52108184131 在空目录中先编译，随后命中 69 次汇编和 17 次 Rust 请求。
        cold = dict(self.item, mode="cold")
        plan = dict(self.plan, reuse="cold")
        job = dict(id=50, run_id=20, run_attempt=1, name="verify", steps=[
            dict(name="Run actions/cache/restore@abc", conclusion="skipped"),
            dict(name="恢复 sccache 快照", conclusion="skipped")])
        log = b"2026-12-27T12:26:34.1177494Z CM cold input verified empty: cargo, sccache, workspace, upstream\n"
        def proof(data):
            return metrics.cold_start(lambda path, binary: data, plan, job)
        local = proof(log)
        self.assertIsNone(proof(b""))
        self.assertIsNone(proof(log + log))
        self.assertIsNone(proof(log + b"2026-12-27T12:26:35Z Cache restored successfully\n"))
        for step in job["steps"]:
            step["conclusion"] = "success"
            self.assertIsNone(proof(log))
            step["conclusion"] = "skipped"
        report = dict(self.report, cache_policy=dict(reason="cold start", dependencies="skipped",
                      compiler="skipped"), restore=dict(sccache=dict(status="miss")))
        report["sccache"]["stats"]["cache_hits"]["counts"] = {"Assembler":69, "Rust":17}
        report["sccache"]["stats"]["compile_requests"] = 3463
        report["build_inputs"]["host"]["inputs"]["checkout"] = r"D:\a\cm"
        report["sccache"]["cache_location"] = r'Local disk: "D:\\a\\cm\\target/ci-sccache"'
        entry = dict(self.entry, plan=plan, report=report, pair_cache=None, local_sccache=local)
        sample = metrics.row(cold, entry)
        self.assertEqual((sample["errors"], sample["hits"]), ([], 86))
        for invalid in (None, dict(local, run=21), dict(local, attempt=2), dict(local, repository="mbx"),
                        dict(local, job=51)):
            self.assertIn("warm-input", metrics.row(cold, dict(entry, local_sccache=invalid))["errors"])
        report["sccache"]["stats"]["cache_hits"]["counts"] = {}
        self.assertFalse(metrics.row(cold, entry)["errors"])
        report["restore"]["sccache"]["status"] = "prefix"
        self.assertIn("warm-input", metrics.row(cold, entry)["errors"])
        report["restore"]["sccache"]["status"] = "miss"
        report["build_inputs"]["host"]["inputs"]["checkout"] = "/__w/cm"
        linux = dict(plan, platform="linux-x64")
        self.assertFalse(metrics.cold_compiler(linux, report, entry, self.entry["attempts"][0]))
        report["sccache"]["cache_location"] = 'Local disk: "/__w/cm/target/ci-sccache"'
        self.assertTrue(metrics.cold_compiler(linux, report, entry, self.entry["attempts"][0]))

    def test_cold_mbx_uses_local_tool_without_cache_restore(self):
        # 50637714300 的原始步骤、作业和工具输出。保留零命中，禁止用成功状态推断缓存读取。
        name = "DS-Dev-Org/CM-build-linux-x64-mbx"
        job = dict(id=156250635726,run_id=50637714300,run_attempt=1,name="verify",steps=[
            dict(name="Run actions/cache/restore@668228422ae6a00e4ad889ee87cd7109ec5666a7",conclusion="skipped"),
            dict(name="Run jdx/mr-boxington-action@3f106fb3da31d787c9c05b5b3fdb3f9b4ffca0b6",conclusion="success")])
        log = (b"2026-12-20T14:31:46.7225577Z CM cold input verified empty: cargo, sccache, workspace, upstream\r\n"
               b"2026-12-20T14:32:29.5682145Z   backend: local\r\n"
               b"2026-12-20T14:32:29.5683393Z   save-on-workflow-dispatch: false\r\n")
        plan = dict(self.plan,reuse="cold",pipeline="mbx",worker=dict(repository=name),mbx=dict(version="2.1.0"))
        def read(data):
            def get(path,binary=False):
                self.assertTrue(binary)
                self.assertEqual(path,f"repos/{name}/actions/jobs/156250635726/logs")
                return data
            return metrics.cold_start(get,plan,job)
        local = read(log)
        self.assertEqual(local["job"],job["id"])
        for bad in (log+log, log.replace(b"local",b"github"), log.replace(b"false",b"true"),
                    log+b"2026-12-20T14:32:30Z Cache restored successfully\n"):
            self.assertIsNone(read(bad))
        job["steps"][0]["conclusion"] = "success"
        self.assertIsNone(read(log))
        report = dict(self.report,compiler_runs=[dict(driver="mbx",exit=0)],restore={},
            cache_policy=dict(reason="cold start",dependencies="skipped",compiler="success"),
            mbx=dict(version="2.1.0",cache_key="",cache_hit=None,cache_save_eligible=None,cache_save_reason="",
                     compilations=dict(hits=0,misses=8,bypasses=238)))
        attempt = deepcopy(self.entry["attempts"][0])
        attempt.update(id=job["run_id"])
        attempt["seconds"]["jobs"] = [dict(id=job["id"]), dict(id=51)]
        entry = dict(self.entry,attempts=[attempt],plan=plan,report=report,pair_cache=None,local_mbx=local)
        cold = dict(self.item,mode="cold")
        self.assertFalse(metrics.row(cold,entry)["errors"])
        report["mbx"]["compilations"]["hits"] = 1
        self.assertFalse(metrics.row(cold,entry)["errors"])
        for invalid in (None,dict(local,run=1),dict(local,attempt=2),dict(local,repository="other")):
            self.assertIn("warm-input",metrics.row(cold,dict(entry,local_mbx=invalid))["errors"])
        for key, value in (("cache_hit",True),("cache_key","old"),("cache_save_eligible",True)):
            changed = dict(report,mbx={**report["mbx"],key:value})
            self.assertIn("warm-input",metrics.row(cold,dict(entry,report=changed))["errors"])

    def test_last_five_compare_the_same_pairs_and_keep_exclusions(self):
        history = []
        for n in range(1,8):
            results = {}
            for key in ledger.TARGETS:
                platform,lane = key.split("/")
                data = dict(metrics.row(self.item,self.entry),platform=platform,lane=lane,origin=[key,n,1],
                            cost=(100 if lane=="standard" else 70)+n-3)
                if lane=="mbx" and n==6:
                    data["environment"] = "other"
                if lane=="mbx" and n==7:
                    data["errors"] = ["cancelled"]
                results[key] = data
            history.extend(metrics.pairs(str(n),dict(self.item,created=n),results))
        first = history[0]
        subset = [r for r in history if r["platform"]==first["platform"]]
        report = metrics.summarize(subset[:4]+[first])
        group = report["groups"][first["group"]]
        self.assertEqual(group["missing"],1)
        self.assertIsNone(group["median_delta_seconds"])
        self.assertIsNone(group["reduction"])
        report = metrics.summarize(history+[first])
        self.assertEqual(len(report["history"]),43)
        self.assertEqual(len(report["groups"]),6)
        self.assertEqual(sum("duplicate" in r["excluded"] for r in report["history"]),1)
        for group in report["groups"].values():
            self.assertEqual(group["events"],["1","2","3","4","5"])
            self.assertEqual(group["medians"],dict(standard=100,mbx=70))
            self.assertEqual(group["median_delta_seconds"],30)
            self.assertEqual(group["reduction"],0.3)
        out = StringIO()
        metrics.render(report,out)
        for name in ("30.0%", "duplicate", "cancelled", "mismatch-environment"):
            self.assertIn(name,out.getvalue())
        samples = deepcopy(subset[:5])
        for sample in samples:
            sample["standard"]["cost"] = 0
        self.assertIsNone(metrics.summarize(samples)["groups"][first["group"]]["reduction"])
        samples.append(dict(samples[-1],event="9",created=9,
                            standard=dict(first["standard"],origin=["other",501,1]),
                            mbx=dict(first["mbx"],origin=["other-mbx",502,1])))
        self.assertEqual(metrics.summarize(samples)["groups"][first["group"]]["events"],["2","3","4","5","9"])


if __name__ == "__main__":
    unittest.main()
