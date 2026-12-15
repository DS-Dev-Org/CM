"""第三版单一 plan 输入。控制端与固定入口共用同一份严格校验。"""

import re


def contract(p):
    def check(valid, key):
        if not valid:
            raise ValueError("无效的生产计划字段 " + key)

    def fields(obj, keys, name):
        check(type(obj) is dict and obj.keys() == set(keys.split()), name)

    def number(value):
        return type(value) is int and value > 0

    def hash256(value):
        return type(value) is str and re.fullmatch("[a-f0-9]{64}", value)

    def sha(value):
        return type(value) is str and re.fullmatch("[a-f0-9]{40}", value)

    def key(name):
        return type(name) is str and re.fullmatch("host|aux-cargo-cm|(?:mod|test)-[a-zA-Z0-9_-]+", name)

    fields(
        p,
        "schema purpose source dispatch worker platform pipeline environment toolchain "
        "sccache_version stages suites reuse cache mbx line role request scope generation units origins carry",
        "root",
    )
    check(type(p["schema"]) is int and p["schema"] == 3, "schema")
    check(p["role"] in ("produce", "accept"), "role")
    check(hash256(p["request"]) and hash256(p["scope"]) and number(p["generation"]), "identity")
    check(p["reuse"] in ("auto", "retest", "rebuild", "clean", "cold"), "reuse")
    check(
        p["pipeline"] in ("standard", "mbx")
        and re.fullmatch("(linux|windows|macos)-(x64|arm64)", p["platform"]),
        "platform",
    )
    worker = p["worker"]
    expected = "DS-Dev-Org/CM-build-" + p["platform"] + ("-mbx" if p["pipeline"] == "mbx" else "")
    check(
        worker["repository"] == expected
        and worker["path"] == ".github/workflows/build.yml"
        and sha(worker["sha"])
        and hash256(worker["sha256"]),
        "workflow",
    )
    check(
        type(p["units"]) is dict
        and p["units"]
        and all(key(k) and hash256(fp) for k, fp in p["units"].items()),
        "units",
    )
    check(("aux-cargo-cm" in p["units"]) == ("test-cargo-cm-test-author" in p["units"]), "author")
    check(type(p["origins"]) is list, "origins")
    if p["carry"] is not None:
        check(p["role"] == "accept" and p["reuse"] == "auto", "carry")
        carry = p["carry"]
        fields(carry, "report fingerprint fixture", "carry")
        check(number(carry["report"]) and hash256(carry["fingerprint"]), "carry.identity")
        if carry["fixture"] is not None:
            ref = carry["fixture"]
            fields(ref, "id run attempt digest", "fixture")
            check(
                all(number(ref[k]) for k in ("id", "run", "attempt"))
                and re.fullmatch("sha256:[0-9a-f]{64}", ref["digest"]),
                "fixture.identity",
            )
    if p["role"] == "produce":
        check(
            p["stages"] == ["setup", "compile", "report"] and not p["origins"] and not p["suites"], "produce"
        )
    else:
        check(
            p["stages"]
            in (
                ["setup", "compile", "test", "report"],
                ["setup", "compile", "test", "smoke", "report"],
                ["setup", "compile", "test", "smoke", "package", "report"],
            ),
            "accept",
        )
    members, artifacts = set(), set()
    for item in p["origins"]:
        fields(item, "run attempt id digest name branch worker template source plan programs", "origin")
        check(
            all(number(item[k]) for k in ("id", "run", "attempt")) and item["id"] not in artifacts, "artifact"
        )
        artifacts.add(item["id"])
        check(
            sha(item["source"])
            and sha(item["worker"])
            and hash256(item["template"])
            and item["branch"] in ("main", "ci-test")
            and hash256(item["plan"])
            and re.fullmatch("sha256:[a-f0-9]{64}", item["digest"])
            and re.fullmatch(
                "units|host|mod-[a-zA-Z0-9_-]+|rust-(author|ext|state|runtime|core|sdk|tools)", item["name"]
            ),
            "origin",
        )
        check(
            type(item["programs"]) is dict
            and item["programs"]
            and not members.intersection(item["programs"]),
            "origin.units",
        )
        check(
            ("aux-cargo-cm" in item["programs"]) == ("test-cargo-cm-test-author" in item["programs"]),
            "origin.author",
        )
        for name, ref in item["programs"].items():
            fields(ref, "sha256 size fingerprint", "program")
            check(
                name in p["units"]
                and hash256(ref["sha256"])
                and number(ref["size"])
                and hash256(ref["fingerprint"]),
                "program",
            )
            members.add(name)
    if p["role"] == "accept":
        check(members == p["units"].keys(), "incomplete")
    return p


def split_plan(plan, role, token, generation, scope, units, records=(), *, carry=None):
    groups = {}
    for row in records:
        origin = row["origin"]
        if row["scope"] != scope or origin["repository"] != plan["worker"]["repository"]:
            raise ValueError("不能跨范围恢复")
        name = row["key"]
        ref = {k: origin[k] for k in ("run", "attempt", "id", "digest", "name", "plan")}
        worker = origin["worker"]
        ref.update(
            source=origin["source"]["sha"],
            worker=worker["sha"],
            template=worker["sha256"],
            branch=worker["branch"],
        )
        packet = groups.setdefault(ref["id"], dict(ref, programs={}))
        if any(packet[k] != value for k, value in ref.items()) or name in packet["programs"]:
            raise ValueError("原始记录冲突")
        packet["programs"][name] = {k: row[k] for k in ("sha256", "size", "fingerprint")}
    data = dict(
        plan,
        schema=3,
        role=role,
        request=token,
        generation=generation,
        scope=scope,
        units=units,
        origins=[groups[i] for i in sorted(groups)],
        carry=carry,
    )
    if role == "produce":
        data.update(suites=[], stages=["setup", "compile", "report"])
    return contract(data)
