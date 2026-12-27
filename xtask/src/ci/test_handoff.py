"""从原始用例与故障证据生成只读移交样例。"""
from collections import defaultdict
from copy import deepcopy
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import sys
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import case_links
import nextest
from storage_inventory import digest, check

HEAD = "c8c34de18ee071b2ad79f09c748983f7fa79c927"
SOURCE = "e1aa6785b61707411b20a5bbd578eb8ee9f0a4d1"
SCHEMA = "cm/test-handoff/1"
ABI = "cm.abi.layout"
NEW = "cm.author.missing-receipt"


def artifact(oid, sha, run, head):
    root = Path(os.environ["RUNNER_TEMP"])
    file = root / f"{oid}.zip"
    meta = json.loads((root / f"{oid}.json").read_bytes())
    check(meta["id"] == oid and meta["workflow_run"]["id"] == run and meta["workflow_run"]["head_sha"] == head
          and not meta["expired"] and datetime.fromisoformat(meta["expires_at"]) > datetime.now(timezone.utc)
          and meta["size_in_bytes"] == file.stat().st_size and meta["digest"] == "sha256:" + sha
          and hashlib.sha256(file.read_bytes()).hexdigest() == sha, "移交来源")
    return file, {k: meta[k] for k in ("id", "digest", "expires_at")}


def candidates(rows):
    groups = defaultdict(set)
    for row in rows:
        groups[row["behavior"], row["fault"], row["stage"], row["expect"], row["platform"]].add(row["implementation"])
    return [dict(behavior=key[0], implementations=sorted(ids), disposition="review")
            for key, ids in groups.items() if len(ids) > 1]


def export(links, evidence, tests):
    source = links["source"]
    check(links["schema"] == "cm/test-links/1" and source["sha"] == HEAD and source["repository"] == "DS-Dev-Org/CM"
          and source["tests"]["id"] == evidence["id"] and source["tests"]["digest"] == evidence["digest"], "清单来源")
    result = json.loads(tests.read("workspace/result.json"))
    selection = {(b, n): state for b, n, state in result["selection"]}
    raw = nextest.parse(tests.read("workspace/junit.xml"), selection, False)
    run = links["executions"][raw["uuid"]]
    proof = run["evidence"]
    check(len(selection) == len(result["selection"]) and result["starts"] == 1 and result["retries"] == 0
          and nextest.passed(dict(raw, exit=result["exit"])) and raw["uuid"] == result["uuid"]
          and raw["sha256"] == result["sha256"] == proof["junit"] and proof["source"] == HEAD
          and proof["run"] == "52179875617" and proof["attempt"] == "1" and not proof["inherited"], "工作区执行")
    proof = dict(proof, artifact=evidence, job_id=161354515522, runner="ubuntu-26.04")
    rows = []
    for rule in links["bindings"]:
        for behavior, fault in rule["faults"].items():
            for key in links["behaviors"][behavior]["implementations"]:
                item = links["implementations"][key]
                check(item["entry"] == rule["entry"] and digest(item) == key and item["source"] == HEAD
                      and run["results"][key] == "passed" and selection[tuple(item["entry"][1:])] == "selected",
                      "断言与实际执行漂移")
                rows.append(dict(behavior=behavior, implementation=key, execution=proof["execution"], entry=item["entry"],
                                 platform=item["platform"], features=item["features"], group=item["group"],
                                 assertion=rule["assertion"], blob=rule["blob"], reason=rule["trigger"],
                                 fault=fault, stage=rule["stage"], expect=rule["expect"], release=rule["release"],
                                 layer=rule["layer"], coverage="passed", decision="retain"))
    check({NEW, ABI} <= {r["behavior"] for r in rows}, "样例行为缺失")
    return dict(schema=SCHEMA, project=source["repository"], source=HEAD, authority="read-only", rows=rows,
                evidence={proof["execution"]: proof}, unregistered=links["diagnostics"]["unregistered"],
                duplicates=candidates(rows))


def history(links, row, fault):
    calls = []
    for uuid, run in links["executions"].items():
        for key, status in run["results"].items():
            item = links["implementations"][key]
            if run["new_starts"] and item["entry"][1:] == row["entry"][1:]:
                calls.append(dict(uuid=uuid, run=run["evidence"]["run"], status=status))
    case, = (c for c in fault["cases"] if c["input"] == "CellStyle" and c["fault"] == "offsets")
    records = case["executions"]
    check(fault["verified"] and fault["source"]["sha"] == SOURCE
          and all(e["verified"] and e["selector"] == row["entry"][2] for e in records)
          and [(e["role"], e["result"], e["exit"]) for e in records] ==
          [("original", "pass", 0), ("replacement", "pass", 0),
           ("original", "hit", 101), ("replacement", "miss", 0)], "故障证据")
    check(len(calls) >= 3 and all(x["status"] == "passed" for x in calls), "历史执行缺项")
    return dict(behavior=ABI, observations=calls, fault=case, decision="retain",
                reason="字段偏移交换只被原断言捕获。历史通过率不能决定删除。")


def replay(sample, links):
    row, = (r for r in sample["rows"] if r["behavior"] == NEW)
    rule, = (r for r in links["bindings"] if NEW in r["faults"])
    old = tuple(row["entry"])
    moved = (old[0], "moved::author", "renamed")
    table = {}
    new = case_links.implementation(table, moved, source="fixture", features=row["features"])
    ids, changes, issues, _ = case_links.associate(
        [dict(rule, entry=moved, previous=[old])], {rule["assertion"]: rule["blob"]},
        {old}, {moved: new}, table)
    check(ids[NEW] == [new] and changes[0]["kind"] == "renamed" and new != row["implementation"]
          and not issues.get("invalid_previous"), "改名映射")
    altered = dict(row, implementation=new, entry=moved, execution=None, coverage="unrun")
    possible = candidates([row, altered])
    check(len(possible) == 1 and possible[0]["disposition"] == "review", "重复候选")
    reference = digest(sample)
    rejected = []
    for name in ("old-schema", "missing-evidence", "missing-assertion", "changed-implementation"):
        trial = deepcopy(sample)
        if name == "old-schema":
            trial["schema"] = "cm/test-handoff/0"
        elif name == "missing-evidence":
            del trial["evidence"][row["execution"]]
        elif name == "missing-assertion":
            trial["rows"].remove(row)
        else:
            trial["rows"][trial["rows"].index(row)] = altered
        restored = accept(trial, sample)
        check(restored is sample and digest(restored) == reference, "未回退 " + name)
        rejected.append(name)
    check(accept(deepcopy(sample), sample) is not sample, "正例未被读取")
    return dict(behavior=NEW, prior=row["implementation"], changes=changes, proposed=altered, duplicates=possible,
                fallback=rejected, reference=reference, synthetic=True)


def accept(candidate, verified):
    # 迁移回放要求与原始核验输出一致，未知字段和旧版也回退。
    if candidate.get("schema") != SCHEMA or digest(candidate) != digest(verified):
        return verified
    return candidate


if __name__ == "__main__":
    index, a = artifact(18005000217, "443fffa4b029d3998fbdbb108a2cc2b39e8d67bddf53f8c06d6bfa66248acbff", 52179875617, HEAD)
    raw, b = artifact(18005025006, "ac6b97afdbcaaf4c39b1290b7225e4c1b7ad5c64eb4f15305839d68ae4c54923", 52179875617, HEAD)
    source, c = artifact(17833262003, "d36914150d46f6261fe61ad6e2413c5f80d55cd836c0b867df38fa569b72cefd", 51747044575, SOURCE)
    with zipfile.ZipFile(index) as bundle, zipfile.ZipFile(raw) as tests, zipfile.ZipFile(source) as proofs:
        links = json.loads(bundle.read("test-links.json"))
        sample = export(links, b, tests)
        layout, = (row for row in sample["rows"] if row["behavior"] == ABI)
        report = dict(schema="cm/handoff-review/1", sources=[a, b, c], replay=replay(sample, links),
                      protection=history(links, layout, json.loads(proofs.read("fault-coverage.json"))))
    out = Path("target/handoff")
    out.mkdir(parents=True)
    for key, data in (("sample", sample), ("review", report)):
        (out / (key + ".json")).write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
