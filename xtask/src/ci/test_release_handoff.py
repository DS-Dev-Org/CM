"""M1-19 交接演练，输入仅限随仓库保存的样本。无签名、建版或上传入口。"""
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import re


def preview(plan, offers):
    manifest = {}
    absent = {}
    for platform, approved in plan["approved"].items():
        try:
            group = offers[platform]
            if group["source"] != plan["commit"] or group["origin"] != approved["origin"]:
                raise ValueError("提交或批准来源不符")
            pair = {}
            for role, suffix in [("runtime", ""), ("symbols", "-symbols")]:
                item = group[role]
                name = f"cm-{platform}{suffix}.tar.gz"
                if item["name"] != name or item["size"] <= 0 or not re.fullmatch("[0-9a-f]{64}", item["sha256"]):
                    raise ValueError(f"{role} 附件无效")
                if item != approved[role] or group["build"] != approved["build"]:
                    raise ValueError(f"{role} 配对失败")
                statement = dict(name=name, digest=item["sha256"], build=group["build"],
                                 source=plan["commit"], origin=approved["origin"])
                if group["mock_proofs"][role] != statement:
                    raise ValueError(f"{role} 证明失败")
                pair[role] = item
            manifest[platform] = dict(build=group["build"], **pair)
        except (KeyError, ValueError) as error:
            absent[platform] = str(error)
    if not manifest:
        return dict(release=None, absent=absent, signature_input=None)
    body = dict(tag=plan["tag"], source=plan["commit"], attachments=manifest)
    canonical = json.dumps(body, sort_keys=True, separators=(",", ":")).encode()
    return dict(release=body, absent=absent, signature_input=hashlib.sha256(canonical).hexdigest())


def exercise(plan):
    assert plan["fixture_only"] is True and len(plan["approved"]) == 6
    offers = deepcopy(plan["approved"])
    for group in offers.values():
        assert group["build"]["source"] == group["source"] == plan["commit"]
        group["mock_proofs"] = {
            k: dict(name=group[k]["name"], digest=group[k]["sha256"], build=group["build"],
                    source=group["source"], origin=group["origin"])
            for k in ("runtime", "symbols")
        }
    target = "windows-arm64"
    partial = deepcopy(offers)
    del partial[target]["symbols"]
    first = preview(plan, partial)
    assert set(first["absent"]) == {target} and len(first["release"]["attachments"]) == 5
    empty = preview(plan, {})
    assert empty["release"] is None and empty["signature_input"] is None and len(empty["absent"]) == 6
    for key in ("source", "origin", "build", "mock_proofs", "symbols"):
        wrong = deepcopy(offers)
        entry = wrong[target]
        if key == "mock_proofs":
            entry[key]["symbols"]["digest"] = "0" * 64
        elif key == "symbols":
            entry[key]["sha256"] = offers["windows-x64"][key]["sha256"]
        else:
            entry[key] = None
        assert set(preview(plan, wrong)["absent"]) == {target}, key
    partial[target] = offers[target]
    fixed = preview(plan, partial)
    assert not fixed["absent"] and len(fixed["release"]["attachments"]) == 6
    assert first["release"]["tag"] == fixed["release"]["tag"]
    assert first["signature_input"] != fixed["signature_input"]
    for name, pair in first["release"]["attachments"].items():
        assert fixed["release"]["attachments"][name] == pair
    return dict(fixture_only=True, partial=first, empty=empty, repaired=fixed,
                proof_examples=offers[target]["mock_proofs"])


if __name__ == "__main__":
    sample = json.loads(Path("docs/m1-19-release-sample.json").read_bytes())
    Path("target/handoff.json").write_text(json.dumps(exercise(sample), ensure_ascii=False, indent=2),
                                            encoding="utf-8")
