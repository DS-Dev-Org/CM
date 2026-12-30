"""仅在隔离验收目录切换一对完整安装和受管数据。旧版始终保留原路径。"""
import os
import shutil

from package_cases import read, save, sha


def rehearse(work, gnu, prior, musl, rebuilt, theme, mod, snapshot):
    if not __debug__:
        raise RuntimeError("rollback assertions required")
    fresh = work / "next-profile"
    assert mod(musl, fresh, "install", theme, "--json")["committed"]
    assert mod(musl, fresh, "install", rebuilt, "--json")["committed"]
    result = mod(musl, fresh, "list", "--json")
    assert result["mods"]["translate"]["metadata"]["binary"]["target"] == os.environ["CM_TARGET"]
    assert result["mods"]["ink"]["enabled"]
    assert "host_identity" in mod(gnu, fresh, "list", fails=True)
    assert "host_identity" in mod(musl, prior, "list", fails=True)
    # 先封存两组输入。只按一份记录选择程序和数据，禁止从当前安装补齐缺件。
    pairs = {"gnu": (gnu, prior), "musl": (musl, fresh)}
    active = work / "selected.json"
    pending = work / "pending.json"

    def seal(program, home):
        return dict(package=snapshot(program.parents[1]), profile=snapshot(home))

    expected = {key: seal(*pair) for key, pair in pairs.items()}
    history = []

    def select(key, program, home):
        if seal(program, home) != expected[key]:
            return False
        save(pending, dict(version=key, **expected[key]))
        pending.replace(active)
        history.append(key)
        return True

    def selected():
        record = read(active)
        key = record.pop("version")
        assert record == expected[key] == seal(*pairs[key])
        return pairs[key]

    assert select("gnu", gnu, prior)
    assert selected() == (gnu, prior)
    before = active.read_bytes()
    assert not select("gnu", gnu, fresh)
    assert not select("musl", musl, prior)
    assert active.read_bytes() == before
    assert select("musl", musl, fresh)
    cli, directory = selected()
    probe = {"CM_FIXTURE_TRANSLATE": "1"}
    output = mod(cli, directory, "list", params=probe)
    assert "SWITCH translated and stopped" in output
    print("SWITCH translated and stopped")
    assert mod(cli, directory, "list", "--json")["mods"]["translate"]["enabled"]
    assert select("gnu", gnu, prior)
    assert selected() == (gnu, prior)
    assert active.read_bytes() == before

    # 对非活动的新版本逐件替换。受管安装再次校验清单，失败时旧版仍可完整使用。
    refused = ["old-program-new-data", "new-program-old-data"]
    root = musl.parents[1]
    for member in ("cm-mod-host", f"ld-musl-{os.uname().machine}.so.1", "libgcc_s.so.1"):
        target = musl.with_name(member)
        backup = work / member
        target.rename(backup)
        try:
            shutil.copy2(gnu, target)
            assert not select("musl", musl, fresh)
            mod(musl, fresh, "list", params=probe, fails=True)
            refused.append(member)
        finally:
            backup.replace(target)
        assert selected() == (gnu, prior)
    assert sha(musl.read_bytes()) == read(fresh / "current")["host"]["executable_sha256"]
    inventory = read(root / "cm-runtime-files.json")
    components = {item["path"]: item["sha256"] for item in inventory["files"] if item["mode"] == "100755"}
    assert all(sha((root / name).read_bytes()) == digest for name, digest in components.items())
    assert history == ["gnu", "musl", "gnu"]
    print("ROLLBACK", " -> ".join(history), "refused", refused)
    return dict(order=history, refused=refused, components=components, sealed=expected,
                restored=seal(*selected()), translation="Hello world", worker_stopped=True)
