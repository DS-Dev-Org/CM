"""使用已锁定的事件与调度接口。不会发起网络请求。"""
from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import coordination
import paired
import pair_ledger as ledger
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


if __name__ == "__main__":
    unittest.main()
