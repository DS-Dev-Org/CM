"""回放申请、派发、发布、断点恢复和收尾，不需要外部令牌。"""
from copy import deepcopy
from datetime import datetime, timezone, timedelta
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0,str(Path(__file__).resolve().parent))
from catalog import CM
from coordination import empty
import flow
import reservation
from review import digest


def batch(number):
    sha = str(number)*40
    dispatch=dict(sha="c"*40,run_id=number,attempt=1)
    source=dict(sha=sha,base_sha="d"*40,head_sha="e"*40,repository=CM,pr=number,base_ref="main")
    candidate=dict(source=source,head_repo=CM,approval=None,authorized=True)
    repo=CM+"-build-linux-x64"
    worker=dict(repository=repo,branch="ci-test",sha="f"*40,sha256="e"*64,path=".github/workflows/build.yml")
    plan=dict(schema=2,source=source,worker=worker,cache={"write":False},line="main",platform="linux-x64",
              pipeline="standard",purpose="pr",dispatch=dispatch,environment={},reuse="auto",
              stages=["setup","compile","test","smoke","report"],suites=["cli"],toolchain="1.95.0",
              sccache_version="1",mbx=None)
    return dict(plans=[plan],dispatch=dispatch,candidate=candidate,manifest=dict(sha=sha,version=2,
                units={key:dict(files={key:"a"*64},unknown=[]) for key in ["host","mod-example","test-example-lib-example"]}))


class Flow(unittest.TestCase):
    def setUp(self):
        self.ledger=empty()
        self.events=[]
        self.jobs=[]
        self.now=datetime(2026,12,1,tzinfo=timezone.utc)

    def exchange(self,api,caller,action,**body):
        msg=dict(caller=caller,action=action,**body)
        msg["ticket"]=digest(msg)
        value=reservation.commit(self.ledger,msg,len(self.events)+1,caller["sha"],self.now.timestamp())
        self.events.append(action)
        self.ledger=json.loads(json.dumps(value["state"]))
        return deepcopy(value)

    def enqueue(self,api,plan):
        self.jobs.append(plan)
        return dict(id=len(self.jobs),attempt=1,url="link")

    def collect(self,api,entry,actor,context):
        p=entry["plan"]
        row=entry["attempts"][0]
        entry.update(verified=True,productions=[])
        if p["role"]=="produce":
            for name,fp in p["units"].items():
                loc=dict(repository=p["worker"]["repository"],worker=p["worker"],id=row["id"]*100+len(name),
                         run=row["id"],attempt=1,digest="sha256:"+"8"*64,source=p["source"],plan=digest(p),
                         name="rust-core" if name.startswith("test-") else name,
                         expires=(self.now+timedelta(days=1)).isoformat())
                entry["productions"].append(dict(key=name,scope=p["scope"],compilation=fp,shareable=True,
                    fingerprint="4"*64,sha256="5"*64,size=12,origin=loc))
        else:
            self.assertEqual(p["source"],context["candidate"]["source"])

    def test_coordinator_rebuilds_after_response_loss_and_preserves_original(self):
        a,b,c=batch(1),batch(2),batch(3)
        with patch.object(flow,"exchange",side_effect=self.exchange):
            first=flow.reserve(None,a)
            def incomplete(*args):
                pass
            self.assertFalse(flow.advance(None,a,first,7,self.enqueue,incomplete))
            second=flow.reserve(None,b)
            self.assertEqual([p["role"] for p in self.jobs],["produce","produce"])
            self.assertEqual(self.events,["reserve","attach","reserve"])
            self.assertTrue(flow.advance(None,a,first,7,self.enqueue,self.collect))
            flow.withdraw(None,7,a["dispatch"],a["dispatch"])
            def find(api,wire,actor):
                return dict(id=self.jobs.index(wire)+1,attempt=1,url="link")
            with patch.object(flow,"lookup",side_effect=find):
                self.assertTrue(flow.advance(None,b,second,7,self.enqueue,self.collect))
            recovered=flow.reserve(None,c)
            self.assertTrue(flow.advance(None,c,recovered,7,self.enqueue,self.collect))
            self.assertEqual([p["role"] for p in self.jobs],["produce","produce","accept","accept","accept"])
            for p in self.jobs[2:]:
                self.assertEqual({r["run"] for r in p["origins"]},{1,2})
                self.assertEqual({r["source"] for r in p["origins"]},{"1"*40})
            self.assertEqual(self.jobs[2]["origins"],self.jobs[4]["origins"])
            self.assertEqual([p["source"]["pr"] for p in self.jobs[2:]],[1,2,3])

    def test_mismatched_ledger_is_rejected(self):
        request=dict(caller=batch(1)["dispatch"],action="leave",control=batch(1)["dispatch"])
        request["ticket"]=digest(request)
        with self.assertRaises(ValueError):
            reservation.commit(empty(),request,1,"x"*40,0)
        request["action"]="unknown"
        with self.assertRaises(ValueError):
            reservation.commit(empty(),request,1,"c"*40,0)


if __name__ == "__main__":
    unittest.main()
