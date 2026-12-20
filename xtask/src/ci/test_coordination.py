"""模拟独立的调度进程，所有操作之间都可以从 JSON 重建。"""

from copy import deepcopy
import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from coordination import Ledger, consumer, empty, PROBES
from review import infrastructure


class Coordination(unittest.TestCase):
    def setUp(self):
        self.plan = dict(
            platform="linux-x64",
            pipeline="standard",
            reuse="auto",
            source={"sha": "a" * 40},
            dispatch={"run_id": 1, "attempt": 1},
            worker={"repository": "DS-Dev-Org/CM-build-linux-x64"},
        )
        self.policy = {"scope": "c" * 64}
        self.db = Ledger(empty())
        self.run = dict(
            repository=self.plan["worker"]["repository"], attempt=1, id=901, status="in_progress", step=1
        )
        self.keys = dict(host="1" * 64)

    def subscribe(self, n, now=1, **changes):
        plan = {
            **self.plan,
            "dispatch": dict(run_id=n, attempt=1),
            "source": dict(sha=str(n) * 40),
            **changes,
        }
        requests = self.db.reserve(plan, self.policy, self.keys, now)
        return consumer(plan), next(iter(requests))

    def restore(self):
        self.db = Ledger(json.loads(json.dumps(self.db.data)))

    def begin(self):
        cid, token = self.subscribe(1)
        self.db.requesting(token, 1, 2)
        self.restore()
        with self.assertRaises(ValueError):
            self.db.requesting(token, 1, 3)
        with self.assertRaises(ValueError):
            self.db.attach(token, 1, [], 3)
        self.run.update(request=token, generation=1)
        self.db.attach(token, 1, [self.run], 4)
        self.db.attach(token, 1, [self.run], 4)
        self.restore()
        return cid, token

    def test_unconfirmed_legacy_intent_cannot_own_a_measured_request(self):
        cid, old = self.subscribe(1)
        self.db.requesting(old, 1, 2)
        self.db.unsubscribe(cid, 3)
        self.restore()
        self.policy["environment_format"] = 1
        _, new = self.subscribe(2, now=307)
        _, follow = self.subscribe(3, now=308)
        self.assertNotEqual(old, new)
        self.assertEqual(new, follow)
        self.assertEqual(self.db.producers[old]["phase"], "dispatched")
        self.assertIsNone(self.db.producers[old]["run"])
        self.assertEqual(len(self.db.producers[new]["subscribers"]), 2)
        self.db.validate()

    def test_two_simultaneous_misses_and_lost_response(self):
        a, key = self.begin()
        b, again = self.subscribe(2)
        self.assertEqual(again, key)
        self.assertNotEqual(a, b)
        self.assertEqual(self.subscribe(2), (b, again))
        self.assertEqual(len(self.db.producers), 1)
        for n, opt in enumerate([dict(reuse="cold"), dict(reuse="rebuild"), dict(pipeline="mbx")], 3):
            self.assertNotEqual(self.subscribe(n, **opt)[1], key)
        self.assertEqual(len(self.db.producers), 4)
        self.db.unsubscribe(a, 4)
        self.assertIsNone(self.db.cancel(key, 1, 800, self.run))
        self.restore()
        self.assertEqual(set(self.db.producers[key]["subscribers"]), {b})

    def test_grace_and_maintainer(self):
        a, key = self.begin()
        self.db.unsubscribe(a, 10)
        self.assertIsNone(self.db.cancel(key, 1, 309, self.run))
        b, request = self.subscribe(2, 309)
        self.assertEqual(request, key)
        self.assertIsNone(self.db.cancel(key, 1, 310, self.run))
        self.db.unsubscribe(b, 411)
        self.restore()
        self.assertIsNone(self.db.cancel(key, 1, 711, None))
        self.assertEqual(self.db.cancel(key, 1, 711, self.run), 901)
        self.assertIn("/runs/901/attempts/1", self.db.data["audit"][-1]["url"])
        self.setUp()
        _, token = self.begin()
        self.assertEqual(self.db.cancel(token, 1, 6, self.run, maintainer=True), 901)
        self.assertFalse(self.db.active)

    def test_mbx_prs_and_main_share_only_until_last_subscription_leaves(self):
        self.plan["pipeline"] = "mbx"
        self.plan["worker"]["repository"] += "-mbx"
        self.run["repository"] = self.plan["worker"]["repository"]
        first, key = self.begin()
        second, other = self.subscribe(2)
        third, main = self.subscribe(3, purpose="push")
        self.assertEqual((other, main), (key, key))
        self.assertEqual(len(self.db.producers[key]["subscribers"]), 3)
        standard = self.subscribe(4, pipeline="standard", worker={"repository":"DS-Dev-Org/CM-build-linux-x64"})
        hot = self.subscribe(5, reuse="rebuild")
        cold = self.subscribe(6, reuse="cold")
        self.assertEqual(len({key, standard[1], hot[1], cold[1]}), 4)
        for cid in (first, second):
            self.db.unsubscribe(cid, 8)
        self.assertEqual(set(self.db.producers[key]["subscribers"]), {third})
        self.db.unsubscribe(third, 9)
        self.restore()
        fourth, same = self.subscribe(7, 249)
        self.assertEqual(same, key)
        self.assertIsNone(self.db.cancel(key, 1, 310, self.run))
        self.db.unsubscribe(fourth, 314)
        self.restore()
        self.assertIsNone(self.db.cancel(key, 1, 613, self.run))
        self.assertEqual(self.db.cancel(key, 1, 614, self.run), 901)
        self.assertEqual(len(self.db.active), 3)

    def test_experiment_never_reissues_a_failed_run(self):
        self.plan["pipeline"] = "mbx"
        self.plan["worker"]["repository"] += "-mbx"
        self.run["repository"] = self.plan["worker"]["repository"]
        _, key = self.begin()
        failed = dict(self.run, status="completed", conclusion="failure", cause="network")
        self.assertEqual(self.db.poll(key, 1, failed, 9), "failed")
        self.assertEqual(len(self.db.producers), 1)
        self.assertFalse(self.db.data["retries"])

    def test_worker_success_still_waits_for_explicit_verification(self):
        _, key = self.begin()
        passed = dict(self.run, status="completed", conclusion="success")
        self.assertEqual(self.db.poll(key, 1, passed, 5), "verify")
        self.assertEqual(self.db.producers[key]["phase"], "running")
        self.assertEqual(self.db.poll(key, 1, passed, 6, rejected=True), "failed")
        self.assertFalse(self.db.active)
        self.assertFalse(self.db.data["retries"])

    def test_one_shared_retry_and_fencing(self):
        a, key = self.begin()
        b, _ = self.subscribe(2)
        c, _ = self.subscribe(3)
        self.assertEqual(self.db.poll(key, 1, self.run, 10), 25)
        self.assertEqual(self.db.poll(key, 1, self.run, 3000), "inspect")
        self.assertEqual(self.db.poll(key, 1, None, 6000), "unknown")
        self.assertEqual(len(self.db.producers), 1)
        failed = dict(self.run, status="completed", conclusion="failure", cause="network")
        new = self.db.poll(key, 1, failed, 6001)
        self.restore()
        self.assertEqual(set(self.db.data["retries"]), {a, b, c})
        self.assertEqual(set(self.db.active.values()), {new})
        with self.assertRaises(ValueError):
            self.db.publish(key, 1, [], 6002)
        self.db.requesting(new, 2, 6003)
        next_run = dict(failed, request=new, id=902, generation=2)
        self.db.attach(new, 2, [next_run], 6004)
        self.assertEqual(self.db.poll(new, 2, next_run, 6005), "failed")
        self.assertEqual(len(self.db.producers), 2)
        self.assertFalse(self.db.active)
        self.assertFalse(self.db.budget([c], new))
        self.restore()

    def test_only_explicit_infrastructure_gets_a_retry(self):
        for label in [
            "test timeout",
            "test result: failed",
            "assertion",
            "out of memory",
            "exit code 137",
            "could not compile",
            "unrecognized",
            "cancelled",
        ]:
            self.setUp()
            _, key = self.begin()
            fail = dict(
                self.run, status="completed", conclusion="failure", cause=infrastructure("failure", label)
            )
            self.assertEqual(self.db.poll(key, 1, fail, 35), "failed")
        for name, (period, threshold) in PROBES.items():
            self.assertLess(period, threshold)
            self.assertLessEqual(threshold, 6000)
        self.assertEqual(infrastructure("failure", "Runner has lost communication"), "runner")
        self.assertIsNone(infrastructure("failure", "test timeout: connection timed out"))

    def test_published_program_survives_a_stopped_consumer(self):
        a, token = self.begin()
        record = dict(
            key="host",
            fingerprint=self.keys["host"],
            origin=dict(run=901, attempt=1, repository=self.run["repository"], id=7),
        )
        for bad in [
            dict(record, fingerprint="0" * 64),
            dict(record, origin=dict(record["origin"], attempt=2)),
        ]:
            with self.assertRaises(ValueError):
                self.db.publish(token, 1, [bad], 20)
        self.db.publish(token, 1, [record], 21)
        for reason in ("assertion", "cancelled", "summary interrupted"):
            current = Ledger(deepcopy(self.db.data))
            current.unsubscribe(a, 25)
            self.assertEqual(current.producers[token]["records"], [record], reason)
            self.assertNotIn("passed", current.producers[token])
        self.setUp()
        _, token = self.begin()
        self.db.publish(token, 1, [], 21)
        self.assertEqual(self.db.producers[token]["phase"], "partial")
        self.assertFalse(self.db.producers[token]["records"])


if __name__ == "__main__":
    unittest.main()
