"""恢复前一次核对整批输入。调度器仍按原始生产记录独立复核。"""
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compatibility as compat
import lineage
from review import digest, require
from witness import fingerprint


def restore(plan, target, units, staged, rules, api=lineage.public):
    basis = compat.metadata(rules, plan["dispatch"]["sha"])
    compat.checked(plan, target)
    result = {}
    fetched = False
    for ref in plan["origins"]:
        packet = staged[str(ref["id"])]
        source = packet.get("environment")
        if source:
            compat.checked(plan, source)
        for key, proof in ref["programs"].items():
            require(key not in result, "重复的恢复来源")
            wanted = units[key]
            old = packet["programs"][key]["fingerprint"]
            require(fingerprint(old["version"], old["inputs"], old["files"])
                    == old["digest"] == proof["fingerprint"], "生产指纹不符 " + key)
            # 旧包没有快照时，仅在可信端已从同次报告补证，且本机条件逐项完全相同时可用。
            bound = plan["units"][key] == compat.seal(basis, key, old["digest"], source or target)
            previous = packet.get("plan", {}).get("units", {}).get(key)
            legacy = plan["units"][key] == previous or packet.get("plan", {}).get("schema") == 2
            if not bound and not legacy and not fetched:
                # 候选可以修改自己的规则文件。实际判定只允许计划签发者绑定的版本。
                rules, basis = lineage.restore_rules(api, plan["dispatch"]["sha"])
                fetched = True
                bound = plan["units"][key] == compat.seal(basis, key, old["digest"], source or target)
            prior = source or (target if bound else None)
            row = compat.build(rules, prior, target, old["inputs"], wanted["inputs"])
            same = all(wanted[k] == old[k] for k in ("version", "unit", "dir", "files", "unknown"))
            active = bound and rules["enabled"]
            decision = not row["missing"] if active else legacy and old == wanted
            row.update(policy=basis, active=active, allowed=decision and same and not old["unknown"],
                       original=old["digest"], requested=wanted["digest"],
                       effective=digest(compat.inputs(wanted["inputs"])),
                       run=ref["run"], attempt=ref["attempt"], artifact=ref["id"])
            result[key] = row
    references = {}
    for ref in plan["origins"]:
        for name in ref["programs"]:
            row = result[name]
            if row["active"] and row["rules"]:
                origin = dict(ref, platform=plan["platform"], repository=plan["worker"]["repository"])
                references[name] = [lineage.link(rule, origin, name, "compile") for rule in row["rules"].values()]
    revoked = lineage.evaluate(api, {}, references, "restore")
    for key, refs in revoked.items():
        result[key].update(allowed=False, status="revoked", revoked=refs)
    return result


def main():
    request = json.load(sys.stdin)
    plan = request["plan"]
    staging = Path(request["staging"])
    packets = {}
    for ref in plan["origins"]:
        require(type(ref["id"]) is int and ref["id"] > 0, "缺少来源编号")
        packets[str(ref["id"])] = json.loads((staging / str(ref["id"]) / "programs.json").read_bytes())
    try:
        rules, _ = compat.trusted(plan["dispatch"]["sha"])
    except (ValueError, TypeError, OSError, AttributeError, RecursionError):
        rules = dict(version=1, enabled=False, exceptions=[])
    print(json.dumps(restore(plan, request["target"], request["units"], packets, rules), sort_keys=True))


if __name__ == "__main__":
    main()
