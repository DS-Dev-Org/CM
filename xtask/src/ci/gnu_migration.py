"""只用隔离的管理程序和临时受管安装对照 GNU 与 musl 的列表诊断。"""
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tomllib

from package_cases import packaged_cli, read, save, sha, unpack


def snapshot(root):
    records = {}
    for path in [root, *root.rglob("*")]:
        assert not path.is_symlink()
        stat = path.stat()
        records[path.relative_to(root).as_posix()] = (
            stat.st_ino, stat.st_mode, stat.st_ctime_ns, stat.st_mtime_ns,
            sha(path.read_bytes()) if path.is_file() else None,
        )
    return sha(json.dumps(records, sort_keys=True).encode())


def check(work, gnu_cli, musl_cli, bundle=None):
    out = Path("target/gnu-migration")
    old, new = os.environ["CM_HOST"], os.environ["CM_TARGET"]
    assert old == os.uname().machine + "-unknown-linux-gnu"
    assert old.removesuffix("-gnu") + "-musl" == new
    package = work / "gnu.cmod"
    rebuilt = work / "rebuilt.cmod"
    evidence = {"source": os.environ["CM_SOURCE"], "target": new, "host": old}
    manifests = []
    for archive, target in [(package, old), (rebuilt, new)]:
        files = unpack(archive)
        manifest = tomllib.loads(files["mod.toml"].decode())
        binary = manifest["binary"]
        lib = files["payload.so"]
        assert binary["target"] == target and binary["sha256"] == sha(lib)
        assert (b"libc.so.6" in lib) == ("glibc_min" in binary) == (target == old)
        assert (f"libc.musl-{os.uname().machine}.so.1".encode() in lib) == (target == new)
        evidence[target] = {"archive": sha(archive.read_bytes()), "binary": binary}
        manifests.append(manifest)
    for field in ("id", "version", "state", "settings"):
        assert manifests[0][field] == manifests[1][field]
    caps = sorted(set(manifests[0]["compat"]["required_capabilities"]) | {"ui.theme"})
    assert "state.files.v1" in caps
    gnu = packaged_cli(work / "prior", gnu_cli, capabilities=caps)
    musl = packaged_cli(work / "next", musl_cli, capabilities=caps, bundle=bundle)
    evidence["programs"] = {old: sha(gnu.read_bytes()), new: sha(musl.read_bytes())}
    secret, state, setting = (secrets.token_hex(18) for _ in range(3))
    home = work / "private-profile"
    destination = work / "empty"
    env = dict(os.environ, CODEX_HOME=str(work / "test-codex"), HOME=str(work))
    for name in ("LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT", "DBUS_SESSION_BUS_ADDRESS"):
        env.pop(name, None)

    def mod(cli, root, *args, params=None, data=None, fails=False):
        proc = subprocess.run([cli, "mod", *args], cwd=work, input=data, capture_output=True,
                              text=True, timeout=60, env=dict(env, CM_FIXTURE_HOME=str(root), **(params or {})))
        output = proc.stdout + proc.stderr
        assert secret not in output and state not in output and str(work) not in output
        assert "private-origin-marker" not in output
        if params and "CM_FIXTURE_GNU_HOME" in params:
            assert setting not in output and "private-profile" not in output
        assert proc.returncode == int(fails), (args[0], proc.returncode, proc.stderr[:400])
        if "--json" in args and proc.stdout:
            return json.loads(proc.stdout)
        return output

    theme = work / "ink/ink-1.0.0-any.cmod"
    assert mod(gnu, home, "install", theme, "--json")["committed"]
    receipt = mod(gnu, home, "install", package, "--json", params={"CM_FIXTURE_SEED": state})
    assert receipt["committed"]
    mod(gnu, home, "config", "translate", "backend=" + setting, "--json")
    mod(gnu, home, "config", "translate", "--stdin", "api_key", "--json", data=secret + "\n")
    settings = mod(gnu, home, "config", "translate", "--json")["translate"]
    assert settings["backend"]["value"] == setting and settings["api_key"]["value"] == "<redacted>"
    assert secret in (home / "secrets/translate.toml").read_text()
    notes, = (p for p in (home / "state").rglob("notes") if p.is_file())
    assert notes.read_text() == state
    listing = mod(gnu, home, "list", "--json")
    generation = listing["generation"]
    item = listing["mods"]["translate"]
    assert generation == receipt["generation"] and item["enabled"]
    assert item["metadata"]["binary"]["target"] == old and listing["mods"]["ink"]["enabled"]
    assert read(home / "current")["host"]["executable_sha256"] == evidence["programs"][old]
    payload = "store/" + item["content_sha256"] + "/payload.so"
    assert sha((home / payload).read_bytes()) == evidence[old]["binary"]["sha256"]
    evidence["generation"] = generation
    before = snapshot(home)
    snapshots = {"before": before}

    def unchanged(label):
        snapshots[label] = snapshot(home)
        assert snapshots[label] == before, label

    for args in [("list",), ("install", rebuilt)]:
        assert "host_identity" in mod(musl, home, *args, fails=True)
        unchanged("bind_" + args[0])
    source = dict(CM_FIXTURE_GNU_HOME=str(home), CM_FIXTURE_GNU_HOST=str(gnu))
    text = mod(musl, destination, "list", params=source)
    unchanged("text")
    report = mod(musl, destination, "list", "--json", params=source)
    unchanged("json")
    assert report["command"] == "list" and report["generation"] == generation
    assert report["already_native_executed"] is False
    action = f"Rebuild with the {new} toolchain."
    assert report["mods"] == {
        "translate": {"file": payload, "field": "binary.target", "actual": old,
                      "expected": new, "rebuild_required": True, "next_action": action},
        "ink": {"rebuild_required": False},
    }
    assert all(word in text for word in (payload, old, new, action, "ink  Data only."))
    (out / "list.txt").write_text(text)
    save(out / "list.json", report)

    def reject(name, params, expected, *args):
        result = mod(musl, destination, *args, "--json", params=params, fails=True)
        assert result["code"] == expected and result["already_native_executed"] is False
        evidence.setdefault("refusals", {})[name] = result["code"]
        unchanged(name)

    reject("remove", source, "migration", "remove", "translate")
    reject("wrong_program", dict(source, CM_FIXTURE_GNU_HOST=str(gnu_cli)), "host_identity", "list")
    # 只破坏临时副本。先证实该副本能独立通过，防止误把复制时的身份变化算作拒绝。
    copy = work / "damaged"
    shutil.copytree(home, copy)
    other = dict(source, CM_FIXTURE_GNU_HOME=str(copy))
    assert mod(musl, destination, "list", "--json", params=other) == report
    (copy / payload).write_bytes(b"changed")
    reject("changed_library", other, "managed_profile", "list")
    shutil.copyfile(home / payload, copy / payload)
    assert mod(musl, destination, "list", "--json", params=other) == report
    (copy / "current").write_bytes(b"invalid")
    reject("invalid_current", other, "managed_profile", "list")
    duplicate = packaged_cli(work / "replace", gnu_cli, capabilities=caps)
    other_home = work / "replaced"
    assert mod(duplicate, other_home, "install", package, "--json")["committed"]
    other = dict(CM_FIXTURE_GNU_HOME=str(other_home), CM_FIXTURE_GNU_HOST=str(duplicate))
    assert mod(musl, destination, "list", "--json", params=other)["mods"]["translate"] == report["mods"]["translate"]
    shutil.copyfile(musl, duplicate)
    reject("replaced_host", other, "host_identity", "list")
    assert not destination.exists()
    if bundle is not None:
        from whole_rollback import rehearse
        evidence["rollback"] = rehearse(work, gnu, home, musl, rebuilt, theme, mod, snapshot)
        assert secret in (home / "secrets/translate.toml").read_text()
        unchanged("rollback")
    assert mod(gnu, home, "list", "--json") == listing
    assert mod(gnu, home, "config", "translate", "--json")["translate"] == settings
    assert notes.read_text() == state
    unchanged("reopened")
    evidence["profile"] = snapshots
    evidence["preserved"] = ["current", "store", "generations", "config", "secrets", "state"]
    save(out / "verified.json", evidence)
    print("Read-only GNU profile verified", old, new, generation)


if __name__ == "__main__":
    check(*(Path(arg).resolve() for arg in sys.argv[1:]))
