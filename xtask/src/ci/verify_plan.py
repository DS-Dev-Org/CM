"""固定入口只把计划当作数据，在检出候选和恢复任何缓存前运行。"""
import json
import os
import re
import urllib.request
from pathlib import Path


def require(value, field):
    if not value:
        raise ValueError("invalid plan field " + field)


def fields(obj, keys, field):
    expected = set(keys.split())
    require(type(obj) is dict, field)
    require(obj.keys() == expected, field + " " + str(sorted(obj.keys() ^ expected)))


def sha(value):
    return type(value) is str and re.fullmatch("[0-9a-f]{40}", value)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate key")
    return obj


# @CONTRACT@


def verify(raw, env, registered):
    p = json.loads(raw, object_pairs_hook=unique)
    split = p.get("schema") == 3
    if split:
        contract(p)
    else:
        fields(p, "schema purpose source dispatch worker platform pipeline environment toolchain "
              "sccache_version stages suites reuse cache mbx line", "root")
    require(type(p["schema"]) is int and p["schema"] in (2,3), "schema")
    fixed = json.loads(r'''@POLICY@''')
    for k in ("platform", "pipeline", "environment", "sccache_version"):
        require(p[k] == fixed[k], k)
    require(env["GITHUB_REPOSITORY"] == fixed["repository"], "repository")
    require(env["GITHUB_ACTOR_ID"] == "@APP_ID@", "dispatch actor")
    require(env["GITHUB_REF"] == "refs/heads/@BRANCH@", "branch")
    require(sha(env["GITHUB_SHA"]) and env["GITHUB_SHA"] == env["CM_WORKFLOW_SHA"], "workflow sha")
    require(re.fullmatch("[0-9a-f]{64}", p["worker"]["sha256"]), "worker.sha256")
    require(p["worker"] == {"sha256": p["worker"]["sha256"], "branch": "@BRANCH@", "repository": fixed["repository"],
            "path": ".github/workflows/build.yml", "sha": env["GITHUB_SHA"]}, "worker")
    src, ctl = p["source"], p["dispatch"]
    fields(src, "repository sha pr base_ref base_sha head_sha", "source")
    fields(ctl, "sha run_id attempt", "dispatch")
    require(src["repository"] == fixed["source"] and sha(src["sha"]), "source.repository/sha")
    require(sha(ctl["sha"]), "dispatch.sha")
    for k in ("run_id", "attempt"):
        require(type(ctl[k]) is int and ctl[k] > 0, "dispatch." + k)
    purpose, stages, suites, mode = (p[k] for k in ("purpose", "stages", "suites", "reuse"))
    require(@PURPOSE@, "purpose")
    require(mode in ("auto", "retest", "rebuild", "clean", "cold"), "reuse")
    require(purpose != "mbx-upgrade" or p["pipeline"] == "mbx", "purpose.pipeline")
    if purpose in ("compare", "mbx-upgrade"):
        require(not split and mode in ("rebuild", "cold")
                and stages == ["setup", "compile", "test", "smoke", "report"]
                and suites == fixed["full"], "forced execution")
    line = "main"
    if purpose == "pr":
        require(type(src["pr"]) is int and src["pr"] > 0 and sha(src["base_sha"])
                and sha(src["head_sha"]), "source.pr")
        base = src["base_ref"]
        require(type(base) is str and base and all(c.isprintable() for c in base), "source.base_ref")
        if re.fullmatch(r"release/[A-Za-z0-9._-]+", base):
            line = base
    else:
        require(all(src[k] is None for k in ("pr", "base_ref", "base_sha", "head_sha")), "source.pr")
    require(p["line"] == line, "line")
    require(type(suites) is list and all(type(s) is str for s in suites)
            and len(suites) == len(set(suites)), "suites")
    if purpose == "protocol":
        require(stages == ["report"] and not suites and mode == "cold", "protocol")
    else:
        phases = ["setup", "compile", "test", "smoke", "package"]
        require(stages in [phases[:i] + ["report"] for i in range(2, 6)], "stages")
        require(bool(suites) == ("smoke" in stages) and (purpose != "pr" or suites or split), "suites")
    version = r"[0-9]+\.[0-9]+\.[0-9]+"
    toolchain = p["toolchain"]
    require(re.fullmatch(version, toolchain), "toolchain")
    cache = p["cache"]
    fields(cache, "write generation deps sccache", "cache")
    require(cache["write"] is False and cache["generation"] == fixed["generation"], "cache.write/generation")
    prefix = "cm-" + fixed["generation"] + "-"
    deps = cache["deps"]
    fields(deps, "paths key restore_keys", "cache.deps")
    dep_key = prefix + "deps-" + p["platform"] + "-"
    require(deps["paths"] == fixed["paths"] and deps["restore_keys"] == dep_key
            and re.fullmatch(re.escape(dep_key) + "[0-9a-f]{64}", deps["key"]), "cache.deps")
    if p["pipeline"] == "mbx":
        mbx = p["mbx"]
        fields(mbx, "version generation toolchain", "mbx")
        require(cache["sccache"] is None and mbx["toolchain"] == toolchain and
                mbx["generation"] == fixed["generation"] and re.fullmatch(version, mbx["version"]), "mbx")
    else:
        stem = prefix + "sccache-" + p["platform"] + "-" + toolchain + "-"
        key = stem + line.replace("/", "-") + "-"
        restore = key if line == "main" else key + "\n" + stem + "main-"
        require(p["mbx"] is None and cache["sccache"] == {
            "dir": fixed["dir"], "size": fixed["size"], "key_prefix": key, "restore_keys": restore,
        }, "cache.sccache")
    if "artifact-probe" in suites:
        require(purpose == "manual" and suites == ["artifact-probe"] and mode == "rebuild", "artifact-probe")
    if suites:
        require(set(suites) <= registered(ctl["sha"]), "unregistered suites")
    return p


def registered(commit):
    url = "https://raw.githubusercontent.com/@SOURCE@/" + commit + "/xtask/src/ci/suites.txt"
    with urllib.request.urlopen(url, timeout=20) as response:
        return set(response.read().decode("utf-8").splitlines()) - {""}


# @RESTORE@

def verify_producer(plan, env, lookup):
    # 仅允许首次派发。每次接管须持有新请求号和代次，原编号的重跑不能再生产。
    require(plan["role"]=="produce" and env["GITHUB_RUN_ATTEMPT"]=="1", "production.attempt")
    request=f" produce {plan['request']} {plan['generation']}"
    expected = (f"CM test {plan['platform']} {plan['dispatch']['run_id']}-{plan['dispatch']['attempt']} "
                f"{plan['source']['sha']} PR{plan['source']['pr'] or ''}"+request)
    current=int(env["GITHUB_RUN_ID"])
    found=[]
    page=1
    while page<=10:
        path="workflows/build.yml/runs?event=workflow_dispatch&branch=@BRANCH@&per_page=100"
        body=lookup(path+f"&page={page}")
        rows=body["workflow_runs"]
        found.extend(r for r in rows if r["actor"]["id"]==@APP_ID@ and r["display_title"].endswith(request))
        if len(rows)<100 or found:
            break
        page+=1
    require(found and min(r["id"] for r in found)==current,"production.duplicate")
    row,=[r for r in found if r["id"]==current]
    require(row["display_title"]==expected and row["head_sha"]==env["GITHUB_SHA"]
            and row["path"]==plan["worker"]["path"] and row["run_attempt"]==1,"production.generation")


def cold_paths(plan, env, workspace, cargo_home):
    require(env.get("CM_TEST_COLD") == "true" and plan["reuse"] == "cold", "cold.mode")
    for name, folder in (("checkout",workspace), ("cargo",cargo_home)):
        require(not folder.is_symlink() and (not folder.exists() or
                folder.is_dir() and not any(folder.iterdir())), "cold." + name)
    return dict(checkout="empty", cargo="empty", backend="local", restore=False)


if __name__ == "__main__":
    plan = verify(os.environ["CM_PLAN"], os.environ, registered)
    row = {"plan": plan, "run": os.environ["GITHUB_RUN_ID"], "attempt": os.environ["GITHUB_RUN_ATTEMPT"]}
    if plan.get("reuse") == "cold":
        home = (Path("C:/cmc-cold") if os.environ["RUNNER_OS"] == "Windows" else
                Path(os.environ["RUNNER_TEMP"]) / "cm-cold-cargo")
        row["isolation"] = cold_paths(plan,os.environ,Path("cm"),home)
    Path("route.json").write_text(json.dumps(row), encoding="utf-8")
    if plan["purpose"] != "protocol":
        if plan.get("role")=="produce":
            verify_producer(plan,os.environ,query)
        policy = cache_policy(plan, query)
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            for key, value in policy.items():
                print(f"{key}={value}", file=output)
        restore(plan)
