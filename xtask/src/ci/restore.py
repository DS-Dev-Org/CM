"""在候选检出前验证受信任的 GitHub 元数据。只把核验过的普通文件交给准备阶段。"""
from datetime import datetime, timedelta, timezone
import hashlib
import shutil
import socket
import tempfile
import urllib.error
import zipfile


def digest_file(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def api(path):
    repo = os.environ["GITHUB_REPOSITORY"]
    request = urllib.request.Request("https://api.github.com/repos/" + repo + "/actions/" + path)
    request.add_unredirected_header("Authorization", "Bearer " + os.environ["CM_READ_TOKEN"])
    return urllib.request.urlopen(request, timeout=90)


def query(path):
    with api(path) as stream:
        return json.load(stream)


def scope(plan, previous):
    require(plan["purpose"] == previous["purpose"] == "pr" and plan["reuse"] == "auto", "scope.purpose")
    for key in ("schema", "worker", "platform", "pipeline", "environment"):
        require(plan[key] == previous[key], "scope." + key)
    for field in ("pr", "base_ref", "repository"):
        require(previous["source"][field] == plan["source"][field], "scope." + field)


def eligible(plan, run, item, kind, now):
    worker = plan["worker"]
    require(run["repository"]["full_name"] == worker["repository"] and
            run["head_repository"]["full_name"] == worker["repository"], "run.repository")
    require(run["event"] == "workflow_dispatch" and run["status"] == "completed"
            and run["actor"]["id"] == @APP_ID@, "run.origin")
    require(run["head_branch"] == worker["branch"] and run["head_sha"] == worker["sha"]
            and run["path"] == worker["path"], "run.workflow")
    require(item["workflow_run"]["id"] == run["id"] and item["workflow_run"]["head_sha"] == run["head_sha"]
            and item["workflow_run"]["head_branch"] == run["head_branch"], "artifact.run")
    require(item["name"] == f"cm-{kind}-{run['id']}-{run['run_attempt']}"
            and type(item["id"]) is int and item["id"] > 0, "artifact.identity")
    require(re.fullmatch("sha256:[a-f0-9]{64}", item["digest"]), "artifact.digest")
    created = datetime.fromisoformat(item["created_at"].replace("Z", "+00:00"))
    expires = datetime.fromisoformat(item["expires_at"].replace("Z", "+00:00"))
    return not item["expired"] and created <= now < min(created + timedelta(days=7), expires)


def download(item, dest):
    with api("artifacts/" + str(item["id"]) + "/zip") as stream, dest.open("xb") as output:
        shutil.copyfileobj(stream, output)
    require(dest.stat().st_size == item["size_in_bytes"] and
            "sha256:" + digest_file(dest) == item["digest"], "artifact.zip")


def unpack(path, directory, previous, run):
    with zipfile.ZipFile(path) as archive:
        index = json.loads(archive.read("programs.json"), object_pairs_hook=unique)
        require(index["version"] == 1 and index["plan"] == previous and index["run_id"] == run["id"]
                and index["attempt"] == run["run_attempt"], "programs.source")
        entries = index["programs"]
        require(set(entries) <= set(index["required"]), "programs.required")
        names = {"programs.json"} | {key + ".bin" for key in entries}
        require(entries and len(archive.infolist()) == len(names) and set(archive.namelist()) == names,
                "programs.files")
        for key, record in entries.items():
            require(re.fullmatch("[a-zA-Z0-9_-]+", key) and record["restored"] is None, "unit.key")
            name = key + ".bin"
            require(archive.getinfo(name).file_size == record["size"] > 0, "unit.size")
            with archive.open(name) as src, (directory / name).open("xb") as out:
                shutil.copyfileobj(src, out)
            require(digest_file(directory / name) == record["sha256"], "unit.sha256")
        (directory / "programs.json").write_text(json.dumps(index), encoding="utf-8")
        return list(entries), index["required"]


def prior(plan, run, root, now):
    rid, number = run["id"], run["run_attempt"]
    rows = query(f"runs/{rid}/artifacts?per_page=100")["artifacts"]
    found = {}
    for kind in ("route", "units"):
        items = [item for item in rows if item["name"] == f"cm-{kind}-{rid}-{number}"]
        if not items:
            return None
        require(len(items) == 1, "artifact.duplicate")
        if not eligible(plan, run, items[0], kind, now):
            return None
        found[kind] = items[0]
    with tempfile.TemporaryDirectory() as scratch:
        tmp = Path(scratch)
        download(found["route"], tmp / "route.zip")
        with zipfile.ZipFile(tmp / "route.zip") as archive:
            require(archive.namelist() == ["route.json"], "route.files")
            route = json.loads(archive.read("route.json"), object_pairs_hook=unique)
        require(route["run"] == str(rid) and route["attempt"] == str(number), "route.attempt")
        previous = route["plan"]
        if previous["source"]["base_ref"] != plan["source"]["base_ref"]:
            return None
        scope(plan, previous)
        download(found["units"], tmp / "units.zip")
        directory = root / str(rid)
        directory.mkdir()
        available, required = unpack(tmp / "units.zip", directory, previous, run)
    return {"run": rid, "attempt": number, "id": found["units"]["id"],
            "digest": found["units"]["digest"], "sha": previous["source"]["sha"]}, available, required


def unavailable(exc):
    # 无条目或上游服务临时不可用可以降级。鉴权、TLS 和完整性异常必须终止。
    if isinstance(exc, urllib.error.HTTPError):
        return exc.code in (404, 408, 429, 500, 502, 503, 504)
    if isinstance(exc, urllib.error.URLError):
        return isinstance(exc.reason, (TimeoutError, ConnectionError, socket.gaierror))
    return isinstance(exc, (TimeoutError, ConnectionError))


def cache_policy(plan, lookup):
    mode = plan["reuse"]
    deps = mode != "cold"
    compiler = mode in ("auto", "rebuild")
    reason = "allowed" if compiler else "dependencies only" if deps else "cold start"
    if deps:
        try:
            lookup("caches?per_page=1")
        except OSError as exc:
            if not unavailable(exc):
                raise
            reason = "cache service unavailable"
            deps = compiler = False
    return {"deps": str(deps).lower(), "compiler": str(compiler).lower(), "reason": reason}


def gather(plan, runs, load, sources):
    needed = None
    for run in runs:
        if not run["display_title"].endswith(" PR" + str(plan["source"]["pr"])):
            continue
        if run["head_sha"] != plan["worker"]["sha"] or run["actor"]["id"] != @APP_ID@:
            continue
        found = load(run)
        if found is None:
            continue
        origin, available, required = found
        if needed is None:
            needed = set(required)
        if needed.intersection(available):
            sources.append(origin)
            needed.difference_update(available)
        if not needed:
            break


def report_entry(previous, run, item, report):
    require(report["source"] == previous["source"] and report["worker"] == previous["worker"]
            and report["dispatch"] == previous["dispatch"] and report["platform"] == previous["platform"]
            and report["sha"] == previous["source"]["sha"] and report["run_id"] == run["id"]
            and report["attempt"] == run["run_attempt"], "report.identity")
    created = datetime.fromisoformat(item["created_at"].replace("Z", "+00:00"))
    expires = datetime.fromisoformat(item["expires_at"].replace("Z", "+00:00"))
    origin = dict(run=run["id"], attempt=run["run_attempt"], sha=report["sha"],
                  id=item["id"], digest=item["digest"], url=run["html_url"])
    suites = {}
    if report.get("tests") == "passed" and report["steps"].get("report", {}).get("status") == "passed":
        for name, record in report.get("suites", {}).items():
            suites[name] = {k: record.get(k) for k in ("fingerprint", "status", "action")}
    return dict(created=created.timestamp(), expires=min(created + timedelta(days=7), expires).timestamp(),
                origin=origin, suites=suites)


def history(plan, runs, now):
    result = []
    for run in runs:
        if not run["display_title"].endswith(" PR" + str(plan["source"]["pr"])):
            continue
        if run["head_sha"] != plan["worker"]["sha"] or run["actor"]["id"] != @APP_ID@:
            continue
        # 中断的报告也必须挡住更早的通过。只跟踪有限条复用链，缺证就重跑。
        if len(result) >= 8 or run["conclusion"] not in ("success", "failure"):
            break
        rid, attempt = run["id"], run["run_attempt"]
        rows = query(f"runs/{rid}/artifacts?per_page=100")["artifacts"]
        data = {}
        with tempfile.TemporaryDirectory() as scratch:
            for kind, filename in (("route", "route.json"), ("test-report", "cache-report.json")):
                found = [x for x in rows if x["name"] == f"cm-{kind}-{rid}-{attempt}"]
                if not found:
                    return result
                require(len(found) == 1, "history.duplicate")
                item = found[0]
                if not eligible(plan, run, item, kind, now):
                    return result
                archive = Path(scratch) / (kind + ".zip")
                download(item, archive)
                with zipfile.ZipFile(archive) as z:
                    require(z.namelist() == [filename] and z.getinfo(filename).file_size <= 8 << 20,
                            "history.files")
                    data[kind] = json.loads(z.read(filename), object_pairs_hook=unique)
        route = data["route"]
        require(route["run"] == str(rid) and route["attempt"] == str(attempt), "history.attempt")
        previous = route["plan"]
        if previous["source"]["base_ref"] != plan["source"]["base_ref"]:
            break
        scope(plan, previous)
        result.append(report_entry(previous, run, item, data["test-report"]))
        if not any(v["action"] == "reused" for v in result[-1]["suites"].values()):
            break
    return result


def restore(plan):
    base = Path("cm-verified")
    base.mkdir()
    sources, reports = [], []
    reason = "binary reuse disabled"
    if plan["purpose"] == "pr" and plan["reuse"] == "auto":
        reason = "no matching test artifact"
        now = datetime.now(timezone.utc)
        try:
            runs = query("workflows/build.yml/runs?event=workflow_dispatch&branch=ci-test&status=completed&per_page=100")
            ordered = sorted(runs["workflow_runs"], key=lambda r: (r["created_at"], r["id"]), reverse=True)
            gather(plan, ordered, lambda run: prior(plan, run, base, now), sources)
            reports = history(plan, ordered, now)
            if sources:
                reason = "verified"
        except OSError as exc:
            if not unavailable(exc):
                raise
            reason = "artifact service unavailable: " + type(exc).__name__
    (base / "sources.json").write_text(json.dumps({"sources": sources, "reason": reason, "history": reports}), encoding="utf-8")
