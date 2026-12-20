"""快检只生成计划，比较冻结入口和当前模板。调度仍须重新读取并核验线上入口。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from storage_inventory import CM, POLICY, check, load, registry
import warmup

BASE = Path(__file__).with_name("fixtures") / "lane-baseline.json"
MODES = ("auto", "retest", "rebuild", "clean", "cold")


def selection(data, platform):
    index = data["platforms"].index(platform)
    result = [(binary, case, {"s":"selected", "i":"ignored"}[flags[index]])
              for binary, case, flags in data["cases"] if flags[index] != "-"]
    counts = data["tests"][platform]
    check(len({(b, c) for b, c, _ in result}) == len(result)
          and all(sum(state == key for _, _, state in result) == counts[key]
                  for key in ("selected", "ignored")), "原始测试范围不符")
    return result


def rehearse(workers, directory):
    """只在托管快检的临时 Git 库内撤回。远端只读，订阅和运行号为受控样本。"""
    from coordination import Ledger, consumer, empty

    db = Ledger(empty())
    runs, refs = {}, {}
    workflow = ".github/workflows/build.yml"
    def git(*args):
        return subprocess.check_output(["git", "--git-dir", str(directory), *args])

    subprocess.run(["git","init","--bare","--quiet",str(directory)],check=True)
    for worker in workers:
        repo, rid = worker["name"], worker["id"]
        refs[rid] = {}
        for branch in ("main","ci-test"):
            refs[rid][branch] = f"refs/heads/{rid}/{branch}"
        git("fetch","--quiet","--depth=2","--no-tags",f"https://github.com/{repo}.git",
            *(f"refs/heads/{b}:{ref}" for b,ref in refs[rid].items()))
        for branch, ref in refs[rid].items():
            old = worker["original"][branch]
            check(git("rev-parse",ref+"~1").decode().strip() == old["sha"], "旧入口身份不符")
            check(hashlib.sha256(git("show",ref+":"+workflow)).hexdigest() == worker["current"][branch],
                  "当前入口内容不符")
        plan = dict(platform=worker["platform"],pipeline=worker["backend"],worker=dict(repository=repo),
                    reuse="auto",source=dict(sha="a"*40),dispatch=dict(run_id=1,attempt=1))
        for unit in ("host","mod-example"):
            fp = worker["original"]["main"]["sha256"]
            token, = db.reserve(dict(plan,dispatch=dict(run_id=len(db.producers)+1,attempt=1)),
                                dict(scope="c"*64),{unit:fp},1)
            run = dict(repository=repo,attempt=1,id=len(db.producers),status="in_progress",request=token,generation=1)
            db.requesting(token,1,2)
            db.attach(token,1,[run],3)
            if unit == "host":
                db.publish(token,1,[dict(key=unit,fingerprint=fp,origin=dict(
                    repository=repo,attempt=1,run=run["id"],id=rid))],4)
            else:
                runs[rid] = token,run
    check(len(runs)==12 and len(db.active)==12,"缺少在途订阅")
    def heads():
        return dict(line.split() for line in git("for-each-ref","--format=%(refname) %(objectname)").decode().splitlines())
    original = heads()
    for worker in workers:
        rid = worker["id"]
        token, run = runs[rid]
        current = Ledger(db.data)
        check(current.cancel(token,1,9,run) is None, "不可撤回活跃订阅")
        current.unsubscribe(consumer(current.producers[token]["plan"]),10)
        current = Ledger(json.loads(json.dumps(current.data)))
        check(current.cancel(token,1,309,run) is None and current.cancel(token,1,310,run)==run["id"],
              "宽限或取消对象错误")
        check(all(current.producers[k]==p for k,p in db.producers.items() if k!=token)
              and len(current.active)==11, "其他生产或已发布证据变化")
        expected = dict(original)
        for branch, ref in refs[rid].items():
            old = worker["original"][branch]
            tree = git("rev-parse",old["sha"]+"^{tree}").decode().strip()
            new = git("-c","user.name=CM test","-c","user.email=ci@example.invalid",
                      "commit-tree",tree,"-p",original[ref],"-m","rehearsal").decode().strip()
            git("update-ref",ref,new,original[ref])
            check(hashlib.sha256(git("show",ref+":"+workflow)).hexdigest()==old["sha256"], "旧入口摘要不符")
            expected[ref] = new
        check(heads()==expected,"撤回超出单库")
        for ref in refs[rid].values():
            git("update-ref",ref,original[ref],expected[ref])
        check(heads()==original,"未恢复演练起点")
        worker["rehearsal"] = dict(legacy_templates=2,unaffected_refs=22,remaining_active=11,
                                    published=12,grace_seconds=300)


def inventory(xtask):
    data = load(BASE)
    bindings = {row["repository_id"]:row for row in json.loads(os.environ["CM_LANE_BINDINGS"])}
    registered = {k:v for k,v in registry(load(POLICY)).items() if v["backend"] in ("standard", "mbx")}
    check(len(bindings) == len(registered) == len(data["workers"]) == 12, "构建库清单不完整")
    directory = Path("target/ci-lane-templates")
    directory.mkdir(parents=True,exist_ok=False)
    report = dict(baseline=data["controller"], scope=data["scope"], suites=data["suites"],
                  sha=os.environ["GITHUB_SHA"], run=os.environ["GITHUB_RUN_ID"],
                  attempt=os.environ["GITHUB_RUN_ATTEMPT"], workers=[], budgets=warmup.inventory_replay())
    rows = ["## 双路计划核对", "", f"冻结入口 {data['controller']}，测试范围 {data['scope']}。仅列计划，不派发。",
            "", "|平台|流水线|原 main|原 ci-test|候选入口差异|原测试选中 / 忽略|手动模式|包用途|",
            "|---|---|---|---|---|---:|---|---|"]
    for platform, kind, rid, main, production, test, readonly in data["workers"]:
        repo = registered.pop(rid)
        binding = bindings.pop(rid)
        check((platform, kind) == (repo["platform"], repo["backend"]), "构建库身份不符")
        entry = dict(repo, original={}, current={}, changes=[], tests=data["tests"][platform],
                     modes={}, binding=binding)
        selection(data, platform)
        for branch, sha, template in (("main",main,production), ("ci-test",test,readonly)):
            args = [xtask, "ci", "render-shell", CM, platform, kind]
            if branch == "ci-test":
                args.append("--test")
            rendered = subprocess.check_output(args)
            digest = hashlib.sha256(rendered).hexdigest()
            (directory / f"{rid}-{branch}.yml").write_bytes(rendered)
            entry["original"][branch] = dict(sha=sha, sha256=template)
            entry["current"][branch] = digest
            if digest != template:
                entry["changes"].append(branch)
        tool = json.dumps(binding["tool"], separators=(",", ":")).encode()
        check(binding["tool_identity_sha256"] == hashlib.sha256(tool).hexdigest()
              and binding["project"] == CM and binding["task"] == "manual"
              and binding["builder"] == "cargo" and binding["cache"] == ("mbx" if kind == "mbx" else "sccache")
              and binding["pipeline"] == kind and binding["platform"] == platform
              and binding["path"] == data["entry"] and binding["branch"] == "ci-test"
              and binding["repository"] == repo["name"] and binding["cache_write"] is False
              and binding["template_sha256"] == entry["current"]["ci-test"], "手动目标绑定不符")
        entry["original"].update(push="shared" if kind == "standard" else "full",
                                 manual=list(MODES if kind == "standard" else MODES[2:]),
                                 package="正式" if kind == "standard" else "实验", summary="both")
        request = dict(purpose="manual", source=dict(repository=CM, sha=report["sha"], pr=None,
                       base_ref=None, base_sha=None, head_sha=None),
                       dispatch=dict(sha=report["sha"],run_id=int(report["run"]),attempt=int(report["attempt"])),
                       stages=["setup","compile","test","smoke","report"], suites=data["suites"], worker_sha=test)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"request.json"
            for mode in MODES:
                path.write_text(json.dumps(dict(request, reuse=mode)))
                cmd = [xtask, "ci", "dispatch-plan", platform, kind, "--test", path]
                result = subprocess.run(cmd, capture_output=True, check=False)
                result.check_returncode()
                plan = json.loads(result.stdout)
                check(plan["worker"] == dict(repository=repo["name"], branch="ci-test", sha=test,
                      sha256=entry["current"]["ci-test"], path=data["entry"]) and plan["reuse"] == mode
                      and plan["cache"]["write"] is False and plan["suites"] == data["suites"]
                      and plan["pipeline"] == kind and plan["platform"] == platform, "手动计划不匹配")
                entry["modes"][mode] = hashlib.sha256(result.stdout).hexdigest()
                entry["environment"] = plan["environment"]
                entry["toolchain"] = plan["toolchain"]
                entry["version"] = plan["mbx"]["version"] if plan["mbx"] else plan["sccache_version"]
                check(binding["environment"] == entry["environment"]
                      and binding["tool"]["version"] == entry["version"], "工具或架构漂移")
        report["workers"].append(entry)
        rows.append(f"|{platform}|{kind}|{main[:8]}|{test[:8]}|{', '.join(entry['changes']) or '无'}|"
                    f"{entry['tests']['selected']} / {entry['tests']['ignored']}|"
                    f"{', '.join(entry['modes'])}|{entry['original']['package']}|")
    check(not registered, "遗漏已登记目标")
    with tempfile.TemporaryDirectory() as temp:
        rehearse(report["workers"],Path(temp))
    summary = "\n".join(rows)
    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
        print(summary, file=stream)
    Path("target/ci-lanes.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


if __name__ == "__main__":
    inventory(sys.argv[1])
