"""默认分支短作业持有 Actions 互斥。快照使用原始作业身份，丢失响应不重复派发。"""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0,str(Path(__file__).resolve().parent))
from catalog import CM, timepoint
from coordination import Ledger, empty, consumer
from proof import decode, exact
from review import digest, require

ACTOR = 367684286
PATH = ".github/workflows/cm-coordinate.yml"
BASE = f"repos/{CM}/actions"


def read(path, *, binary=False):
    data = subprocess.check_output(["gh","api",path], timeout=60)
    return data if binary else json.loads(data,object_pairs_hook=exact)


def trusted(run):
    return (run["repository"]["full_name"] == run["head_repository"]["full_name"] == CM
            and run["head_branch"] == "main" and run["event"] == "workflow_dispatch"
            and run["actor"]["id"] == ACTOR and run["run_attempt"] == 1 and run["path"] == PATH)


def receipt(api, run, item):
    require(trusted(run) and item["name"] == "cm-coordination" and not item["expired"]
            and item["workflow_run"]["id"] == run["id"]
            and item["workflow_run"]["head_sha"] == run["head_sha"], "非协调作业的记录")
    row=decode(api(f"{BASE}/artifacts/{item['id']}/zip",binary=True),item,"reservation.json")
    require(row["run"] == run["id"] and run["display_title"] == "CM reserve "+row["ticket"]
            and row["sha"] == run["head_sha"] and row["digest"] == digest(row["state"]), "协调快照不符")
    return row


def latest(api):
    # 不按派发编号排序。前一个串行作业的最后一次写入才是当前状态。
    page = 1
    while True:
        data=api(f"{BASE}/artifacts?name=cm-coordination&per_page=100&page={page}")
        for item in data["artifacts"]:
            if item["expired"] or item["workflow_run"]["head_branch"] != "main":
                continue
            run=api(f"{BASE}/runs/{item['workflow_run']['id']}")
            if trusted(run):
                return receipt(api,run,item)["state"]
        if page*100>=data["total_count"]:
            return empty()
        require(len(data["artifacts"])==100,"协调记录缺页")
        page+=1


def operation(db, msg, now):
    command=msg["action"]
    if command == "reserve":
        for task in msg["tasks"]:
            plan, policy, desired = task["plan"],task["policy"],task["units"]
            require(msg["caller"] == plan["dispatch"], "登记批次不符")
            available = {}
            if policy["read"]:
                for p in db.producers.values():
                    if p["phase"] not in ("partial","published"):
                        continue
                    for rec in p["records"]:
                        key = rec["key"]
                        if (rec["shareable"] and rec["scope"] == policy["scope"]
                                and desired.get(key) == rec["compilation"]
                                and timepoint(rec["origin"]["expires"]).timestamp() > now):
                            available[key]=rec
            # 配套程序的来源必须相同，缺一个就重新生产一对。
            pair=("test-cargo-cm-test-author","aux-cargo-cm")
            if any(k in available for k in pair) and (not all(k in available for k in pair)
                    or available[pair[0]]["origin"] != available[pair[1]]["origin"]):
                for key in pair:
                    available.pop(key,None)
            requests=db.reserve(plan,policy,{k:v for k,v in desired.items() if k not in available},now)
            current=db.consumers[consumer(plan)]
            current.setdefault("available",available)
            current.setdefault("caller",msg["caller"])
            for token in requests:
                p=db.producers[token]
                if p["phase"]=="reserved":
                    db.requesting(token,p["generation"],now)
                    p.update(owner=msg["ticket"],scope=policy["scope"],candidate=task["candidate"])
        return
    if command == "leave":
        for cid,sub in db.consumers.items():
            if sub["caller"]==msg["control"]:
                db.unsubscribe(cid,now)
        return
    for update in msg["updates"]:
        token,generation = update["request"],update["generation"]
        p=db.producers[token]
        if command=="publish" and p["phase"] in ("published","partial"):
            require(p["records"]==update["records"],"已发布记录矛盾")
            continue
        if command=="cancel" and p["phase"] not in ("reserved","dispatched","running"):
            continue
        db.live(token,generation)
        if command=="cancel":
            if p["run"] is None:
                db.attach(token,generation,[update["run"]],now)
            db.cancel(token,generation,now,update["observation"])
            continue
        require(any(db.consumers[c]["caller"]==msg["caller"] for c in p["subscribers"]), "批次未订阅")
        db.attach(token,generation,[update["run"]],now)
        if command=="publish":
            db.publish(token,generation,update["records"],now)
        elif command=="failure":
            result=db.poll(token,generation,update["observation"],now)
            if result in db.producers:
                db.requesting(result,generation+1,now)
                db.producers[result].update(owner=msg["ticket"],scope=p["scope"],candidate=p["candidate"])
        else:
            require(command=="attach","未知协调操作")


def commit(state, msg, run, sha, now):
    expected = digest({k:v for k,v in msg.items() if k!="ticket"})
    require(expected==msg["ticket"] and msg["caller"]["sha"]==sha,"协调版本或请求摘要不同")
    ledger=Ledger(state)
    operation(ledger,msg,now)
    ledger.validate()
    return dict(run=run,sha=sha,ticket=expected,state=ledger.data,digest=digest(ledger.data))


def exchange(api, caller, action, **fields):
    msg=dict(action=action,caller=caller,**fields)
    ticket=msg["ticket"]=digest(msg)
    body={"ref":"main","return_run_details":True,"inputs":{"plan":json.dumps(msg,separators=(",",":"))}}
    try:
        rid=api(f"{BASE}/workflows/cm-coordinate.yml/dispatches",body)["workflow_run_id"]
    except (subprocess.SubprocessError, KeyError, TimeoutError):
        data=api(f"{BASE}/workflows/cm-coordinate.yml/runs?event=workflow_dispatch&branch=main&per_page=100")
        ids=[r["id"] for r in data["workflow_runs"] if r["display_title"]=="CM reserve "+ticket and trusted(r)]
        require(len(ids)==1,"协调派发未确认，禁止重复登记")
        rid=ids[0]
    for _ in range(65):
        run=api(f"{BASE}/runs/{rid}")
        if run["status"]=="completed":
            require(run["conclusion"]=="success" and run["head_sha"]==caller["sha"],"登记未完成或主线前移")
            item,=api(f"{BASE}/runs/{rid}/artifacts")["artifacts"]
            output=receipt(api,run,item)
            require(output["ticket"]==ticket,"登记请求不符")
            return output
        time.sleep(5)
    raise TimeoutError("等待登记超时，必须先核对原始运行")


if __name__=="__main__":
    msg=json.loads(os.environ["CM_COORDINATE"],object_pairs_hook=exact)
    source=msg["caller"]
    controller=read(f"{BASE}/runs/{source['run_id']}/attempts/{source['attempt']}")
    require(controller["head_branch"]=="main" and controller["head_sha"]==source["sha"]
            and controller["repository"]["full_name"]==CM
            and controller["path"] in (".github/workflows/cm-acceptance.yml",".github/workflows/cm-cleanup.yml",
                                       ".github/workflows/cm-build.yml",".github/workflows/cm-test.yml"),
            "不接受候选作业的协调请求")
    snapshot=commit(latest(read),msg,int(os.environ["GITHUB_RUN_ID"]),os.environ["GITHUB_WORKFLOW_SHA"],
                    int(datetime.now(timezone.utc).timestamp()))
    path=Path("target/reservation.json")
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps(snapshot,separators=(",",":")),encoding="utf-8")
