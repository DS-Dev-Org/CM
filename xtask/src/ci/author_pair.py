"""用已核验来源的标准构建库原始报告核对作者断言。冷热对照不进入性能配对。"""
import hashlib
import json
import os
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from author_deps import CASES
from review import digest, sha256


def observe(raw, cold):
    out = dict(sha256=hashlib.sha256(raw).hexdigest(), errors=[])
    errors = out["errors"]
    try:
        doc = json.loads(raw)
        out.update({k: doc.get(k) for k in ("sha", "platform", "pipeline", "run_id", "attempt", "reuse")})
        worker = doc["worker"]
        out["repository"] = worker["repository"]
        out["workflow"] = worker["sha"]
        if (doc["source"]["repository"] != "DS-Dev-Org/CM" or doc["source"]["sha"] != doc["sha"]
                or not all(re.fullmatch("[0-9a-f]{40}", value) for value in (doc["sha"], worker["sha"]))
                or not all(type(doc[k]) is int and doc[k] > 0 for k in ("run_id","attempt"))
                or out["repository"] != "DS-Dev-Org/CM-build-" + doc["platform"]
                or doc["pipeline"] not in ("standard", "sccache")):
            errors.append("source")
        if doc["required_stages_passed"] is not True or doc["tests"] != "passed":
            errors.append("failure")
        if doc.get("test_source") or not doc.get("rust_tests"):
            errors.append("no-execution")
            return out
        row, = doc["rust_tests"]
        data, proof = row["inputs"], row["evidence"]
        out.update(result=row["counts"], exit=row["exit"], evidence=row["evidence_sha256"],
                   uuid=row["uuid"], selection=data["selection"])
        if (row["starts"] != 1 or row["retries"] != 0 or row["list_exit"] != 0 or row["exit"] != 0
                or row.get("error") or row["failures"] or not row["counts"]["passed"]
                or sum(status == "selected" for _,_,status in row["selection"]) != row["counts"]["passed"]
                or any(row["counts"][k] for k in ("unrun","filtered","abort","failed","timeout"))):
            errors.append("incomplete")
        if (digest(data) != row["fingerprint"] or digest(row["selection"]) != data["selection"]
                or not sha256(row["sha256"]) or not row["uuid"]
                or data["domain"] != "cm/execution/rust/1" or proof["domain"] != "cm/evidence/rust/1"
                or data["fail_fast"] is not False or data["retries"] != 0
                or data["platform"] != doc["platform"] or data["scope"] != "worker"
                or proof["passed"] is not True or proof["exit"] != 0 or proof["uuid"] != row["uuid"]
                or proof["execution"] != row["fingerprint"] or proof["junit"] != row["sha256"]
                or digest(proof) != out["evidence"] or proof["repository"] != out["repository"]
                or proof["workflow"] != out["workflow"] or proof["run"] != str(doc["run_id"])
                or proof["attempt"] != str(doc["attempt"])):
            errors.append("binding")
        programs = doc["programs"]
        traces = row["trace"]["commands"]
        if cold:
            if (doc["reuse"] != "cold" or doc["cache_write"] is not False
                    or any(doc["cache_policy"][k] != "skipped" for k in ("compiler", "dependencies"))
                    or any(doc["restore"][k]["status"] != "miss" for k in ("deps", "sccache"))
                    or "prepare" in traces
                    or any(record["action"] != "compiled" for record in programs.values())
                    or ("author_dependencies" in row and row["author_dependencies"]["status"] != "cold")):
                errors.append("cold-restore")
        elif doc["reuse"] not in ("auto", "retest"):
            errors.append("warm-mode")
        # 允许独立构建产生不同字节。原始证据保留各自程序摘要，配对核对编译指纹。
        units = {name: p["fingerprint"] for name,p in programs.items()}
        if (not all(sha256(fp) for fp in units.values()) or "host" not in units
                or any(not sha256(p["sha256"]) or p["action"] not in ("compiled", "restored")
                       for p in programs.values())
                or programs["test-cargo-cm-test-author"]["sha256"] != data["binaries"]["cargo-cm::author"]
                or programs["aux-cargo-cm"]["sha256"] != data["binaries"]["aux-cargo-cm"]
                or set(data["mods"].values()) != {v["sha256"] for k,v in programs.items() if k.startswith("mod-")}):
            errors.append("programs")
        out["programs"] = digest(units)
        out["inputs"] = digest({k:v for k,v in data.items() if k not in ("binaries", "mods")})
        out["commands"] = {}
        for case, path in CASES.items():
            commands = [(e["action"],e["success"]) for e in traces[path]]
            out["commands"][path] = commands
            if (["cargo-cm::author", case, "selected"] not in row["selection"]
                    or not all(type(ok) is bool for _,ok in commands)
                    or [ok for action,ok in commands if action == "test"] != [True, False]
                    or ("new", True) not in commands or ("pack", True) not in commands):
                errors.append(path)
    except (ValueError, KeyError, TypeError, AttributeError, OverflowError, RecursionError):
        errors.append("incomplete-report")
    return out


def compare(cold, warm):
    left, right = observe(cold, True), observe(warm, False)
    fields = ("sha", "platform", "pipeline", "repository", "workflow", "selection", "result",
              "programs", "inputs", "commands")
    differences = [k for k in fields if left.get(k) != right.get(k)]
    if left.get("run_id") == right.get("run_id") or left.get("uuid") == right.get("uuid"):
        differences.append("not-independent")
    blocked = differences or left["errors"] or right["errors"]
    return dict(cold=left, warm=right, differences=differences,
                decision="block-rollout" if blocked else "matched")


def main(cold, warm):
    result = compare(Path(cold).read_bytes(), Path(warm).read_bytes())
    print(json.dumps(result, ensure_ascii=False, allow_nan=False))
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as output:
            print("作者冷热断言核对", result["decision"], file=output)
    return 0 if result["decision"] == "matched" else 1


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
