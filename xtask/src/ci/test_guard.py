"""直接执行每份生成的 workflow 内嵌的入口校验，不请求外部服务。"""
from copy import deepcopy
import json
from pathlib import Path
import runpy
import sys

verify = runpy.run_path(sys.argv[1])["verify"]
original = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
worker = original["worker"]
env = dict(GITHUB_REPOSITORY=worker["repository"], GITHUB_REF="refs/heads/ci-test",
           GITHUB_SHA=worker["sha"], CM_WORKFLOW_SHA=worker["sha"])


def check(plan, actual=env):
    return verify(json.dumps(plan), actual, lambda _: {"model-io"})


assert check(original) == original
new = deepcopy(original)
new.update(purpose="protocol", stages=["report"], suites=[], reuse="cold")
new["source"].update(pr=None, head_sha=None, base_sha=None, base_ref=None)
assert check(new) == new
for path, value in [
    ("schema", 1), ("schema", 3), ("platform", "other"), ("pipeline", "other"),
    ("purpose", "push"), ("worker.repository", "other/CM-build"),
    ("worker.branch", "main"), ("worker.sha", "3" * 40), ("worker.path", "other.yml"),
    ("command", "unexpected"), ("source.command", "unexpected"),
    ("source.sha", "main"), ("source.repository", "another/CM"),
    ("dispatch.run_id", 0), ("dispatch.attempt", True), ("dispatch.sha", "main"),
    ("stages", ["setup", "exec", "report"]), ("suites", ["other"]),
    ("suites", ["model-io", "model-io"]), ("reuse", "none"), ("cache.write", True),
    ("cache.deps.paths", "../other"), ("cache.deps.key", "other"),
    ("cache.deps.restore_keys", "cm-"), ("cache.generation", "other"),
    ("cache.sccache", {"dir": "../outside"}), ("cache.prune", True),
    ("environment.runner", "other"), ("toolchain", "nightly"),
]:
    p = deepcopy(original)
    *keys, last = path.split(".")
    target = p
    for key in keys:
        target = target[key]
    target[last] = value
    try:
        check(p)
    except ValueError:
        continue
    raise AssertionError(path)

for key in env:
    try:
        check(original, {**env, key: "other"})
    except ValueError:
        continue
    raise AssertionError(key)
