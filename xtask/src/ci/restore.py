"""在候选检出前验证受信任的 GitHub 元数据。只把核验过的普通文件交给准备阶段。"""
from datetime import datetime, timedelta, timezone
import hashlib
import shutil
import socket
import stat
import time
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


def retry_read(operation, delay=time.sleep):
    # 只重试无副作用的网络读取。404 为缺项，权限、证书和数据完整性错误立即抛出。
    try:
        return operation()
    except OSError as exc:
        if not unavailable(exc) or getattr(exc,"code",None) == 404:
            raise
        delay(1)
        return operation()


def query(path):
    def read():
        with api(path) as stream:
            return json.load(stream,object_pairs_hook=unique)
    return retry_read(read)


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
    def transfer():
        with tempfile.NamedTemporaryFile(dir=dest.parent, delete=False) as output:
            partial = Path(output.name)
        try:
            with api("artifacts/" + str(item["id"]) + "/zip") as stream, partial.open("wb") as output:
                shutil.copyfileobj(stream, output)
            require(partial.stat().st_size == item["size_in_bytes"] and
                    "sha256:" + digest_file(partial) == item["digest"], "artifact.zip")
            partial.replace(dest)
        finally:
            partial.unlink(missing_ok=True)
    retry_read(transfer)


def unpack(path, directory, previous, run, selected=None):
    with zipfile.ZipFile(path) as archive:
        info = archive.getinfo("programs.json")
        require(info.file_size <= 8 << 20 and all(
            stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG) and not entry.flag_bits & 1
            for entry in archive.infolist()), "programs.type")
        index = json.loads(archive.read(info), object_pairs_hook=unique)
        require(index["version"] == (2 if previous["schema"] == 3 else 1)
                and index["plan"] == previous and index["run_id"] == run["id"]
                and index["attempt"] == run["run_attempt"], "programs.source")
        entries = index["programs"]
        require(set(entries) <= set(index["required"]), "programs.required")
        names = {"programs.json"} | {key + ".bin" for key in entries}
        require(entries and len(archive.infolist()) == len(names) and set(archive.namelist()) == names,
                "programs.files")
        require(len({name.casefold() for name in names}) == len(names), "programs.alias")
        if selected is not None:
            require(selected and selected.keys() <= entries.keys(), "programs.selected")
        for key, record in entries.items():
            require(re.fullmatch("[a-zA-Z0-9_-]+", key) and record["restored"] is None, "unit.key")
            name = key + ".bin"
            require(archive.getinfo(name).file_size == record["size"] > 0, "unit.size")
            if selected is not None:
                if key not in selected:
                    continue
                proof = selected[key]
                require(record["sha256"] == proof["sha256"] and record["size"] == proof["size"]
                        and record["fingerprint"]["digest"] == proof["fingerprint"], "unit.production")
                if index["version"] == 2 and key.startswith("test-"):
                    require(record.get("nextest"), "unit.metadata")
            with archive.open(name) as src, (directory / name).open("xb") as out:
                shutil.copyfileobj(src, out)
            require(digest_file(directory / name) == record["sha256"], "unit.sha256")
        if selected is not None:
            index["programs"] = {k:entries[k] for k in selected}
        (directory / "programs.json").write_text(json.dumps(index), encoding="utf-8")
        return list(index["programs"]), index["required"]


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
    compiler = mode in ("auto","retest", "rebuild")
    reason = "allowed" if compiler else "dependencies only" if deps else "cold start"
    if plan.get("schema") == 3 and plan["role"] == "accept":
        # contract 已逐一核对完整的程序清单。验收入口不能自行补编。
        compiler = False
        if deps:
            reason = "verified program set"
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


def load_selected(plan, base, now):
    # 逐份核对控制端指定的原始运行，只取本轮需要的归档。
    import concurrent.futures
    items = {}
    for ref in plan["origins"]:
        identity = (ref["run"], ref["attempt"])
        if identity not in items:
            rid, attempt = identity
            run = query(f"runs/{rid}/attempts/{attempt}")
            require(run["id"] == rid and run["run_attempt"] == attempt and run["status"] == "completed"
                    and run["head_branch"] == ref["branch"] and run["head_sha"] == ref["worker"]
                    and run["actor"]["id"] == @APP_ID@ and run["event"] == "workflow_dispatch"
                    and run["path"] == plan["worker"]["path"]
                    and run["repository"]["full_name"] == run["head_repository"]["full_name"]
                    == plan["worker"]["repository"], "production.identity")
            listing = query(f"runs/{rid}/artifacts?per_page=100")
            require(listing["total_count"] == len(listing["artifacts"]), "production.history")
            items[identity] = (run, listing["artifacts"])

    def fetch(ref):
        started = time.monotonic()
        run, listing = items[(ref["run"], ref["attempt"])]
        rid, attempt = ref["run"], ref["attempt"]
        require(run["head_sha"] == ref["worker"] and run["head_branch"] == ref["branch"], "production.template")
        matched = [a for a in listing if a["id"] == ref["id"]]
        if not matched:
            return None
        item, = matched
        require(item["digest"] == ref["digest"] and item["name"] == f"cm-{ref['name']}-{rid}-{attempt}"
                and item["workflow_run"]["head_sha"] == ref["worker"]
                and item["workflow_run"]["head_branch"] == ref["branch"]
                and item["workflow_run"]["id"] == rid, "production.file")
        ttl = 7 if ref["name"]=="units" else 30 if ref["name"]=="host" else 14
        created = datetime.fromisoformat(item["created_at"].replace("Z","+00:00"))
        expires = datetime.fromisoformat(item["expires_at"].replace("Z","+00:00"))
        if item["expired"] or now >= min(created + timedelta(days=ttl), expires):
            return None
        require(created <= now, "production.future")
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch)/"data.zip"
            download(item,path)
            with zipfile.ZipFile(path) as packet:
                require(packet.getinfo("programs.json").file_size <= 8 << 20, "production.metadata")
                previous = json.loads(packet.read("programs.json"),object_pairs_hook=unique)["plan"]
            canonical = json.dumps(previous,sort_keys=True,separators=(",",":")).encode()
            require(hashlib.sha256(canonical).hexdigest() == ref["plan"]
                    and previous["platform"] == plan["platform"] and previous["pipeline"] == plan["pipeline"]
                    and previous["worker"]["repository"] == plan["worker"]["repository"]
                    and previous["worker"]["path"] == plan["worker"]["path"]
                    and previous["worker"]["branch"] == ref["branch"]
                    and previous["source"]["repository"] == plan["source"]["repository"]
                    and previous["worker"]["sha256"] == ref["template"] and previous["worker"]["sha"] == ref["worker"]
                    and previous["source"]["sha"] == ref["source"], "production.plan")
            if previous["schema"] == 3:
                require(previous["role"]=="produce" and previous["scope"]==plan["scope"],"production.scope")
            else:
                require(previous["schema"] == 2 and ref["name"] == "units"
                        and previous["source"]["pr"] == plan["source"]["pr"] and previous["purpose"]=="pr",
                        "production.legacy")
            directory=base/str(ref["id"])
            directory.mkdir()
            unpack(path,directory,previous,run,ref["programs"])
        return dict(run=rid,attempt=attempt,id=ref["id"],digest=ref["digest"],sha=ref["source"],
                    bytes=item["size_in_bytes"],started=started,seconds=time.monotonic()-started)

    # 一个归档一个独立目录，最多两路只读传输，退出线程池后才允许准备清单。
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        refs = list(pool.map(fetch,plan["origins"]))
    return [ref for ref in refs if ref is not None]


def restore_fixtures(plan,base,now):
    destination=base/"fixtures"
    destination.mkdir()
    if plan["carry"]["fixture"] is None:
        require(not (set(plan["suites"])-{"cli"}),"missing fixtures")
        return
    ref=plan["carry"]["fixture"]
    rid,attempt=ref["run"],ref["attempt"]
    item=query(f"artifacts/{ref['id']}")
    run=query(f"runs/{rid}/attempts/{attempt}")
    require(run["id"]==rid and run["run_attempt"]==attempt and run["conclusion"]=="success"
            and run["actor"]["id"]==@APP_ID@ and run["event"]=="workflow_dispatch"
            and run["path"]==plan["worker"]["path"] and run["head_sha"]==plan["worker"]["sha"]
            and run["head_branch"]==plan["worker"]["branch"],"fixture.run")
    created=datetime.fromisoformat(item["created_at"].replace("Z","+00:00"))
    expires=datetime.fromisoformat(item["expires_at"].replace("Z","+00:00"))
    require(item["name"]==f"cm-fixtures-{rid}-{attempt}" and item["workflow_run"]["id"]==rid
            and item["id"]==ref["id"] and item["digest"]==ref["digest"] and not item["expired"]
            and created<=now<min(expires,created+timedelta(days=14)),"fixture.origin")
    with tempfile.TemporaryDirectory() as folder:
        path=Path(folder)/"fixtures.zip"
        download(item,path)
        with zipfile.ZipFile(path) as z:
            used=set()
            for info in z.infolist():
                name=info.filename
                parts=name.split("/")
                require(name.casefold() not in used and len(parts)<=2
                        and (len(parts)==1 or parts[0] in ("mods","model-io"))
                        and all(re.fullmatch("[a-zA-Z0-9_][a-zA-Z0-9_.-]*",k) for k in parts)
                        and name.endswith((".toml",".cmod"))
                        and stat.S_IFMT(info.external_attr>>16) in (0,stat.S_IFREG),
                        "fixture.path")
                used.add(name.casefold())
                target=destination/name
                target.parent.mkdir(exist_ok=True)
                with z.open(info) as src, target.open("xb") as out:
                    shutil.copyfileobj(src,out)
            require(used,"fixture.empty")


def restore(plan):
    base = Path("cm-verified")
    base.mkdir()
    sources, reports = [], []
    reason = "binary reuse disabled"
    if plan["schema"] == 3:
        reason = "production"
        if plan["role"] == "accept":
            try:
                sources = load_selected(plan,base,datetime.now(timezone.utc))
                if plan["carry"] is not None:
                    restore_fixtures(plan,base,datetime.now(timezone.utc))
                reason = "verified" if len(sources)==len(plan["origins"]) else "missing or expired"
            except OSError as exc:
                if not unavailable(exc):
                    raise
                reason = "temporary input failure"
    elif plan["purpose"] == "pr" and plan["reuse"] == "auto":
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
