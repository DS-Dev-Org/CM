#!/usr/bin/env python3
"""Shared manifest and archive helpers retained for the existing worker recipes."""
import hashlib
import json
import re
import subprocess
import tomllib
import zipfile


CANARIES = ("M01_OWN_SECRET", "M01_OTHER_SECRET", "M01_BAD_SECRET", "CM_M05_DIAGNOSTIC_SECRET")
REPORTS = ("binary-mod-manifest.json", "runtime-lock-determinism.json", "manifest-rejection-matrix.json",
           "runtime-lock-integrity.json", "mod-config-contract.json", "metadata-only-resolution.json")


def redact(text):
    for secret in CANARIES:
        text = text.replace(secret, "<configuration redacted>")
    return text


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, sort_keys=True, indent=2) + "\n", encoding="utf-8")


def read(path):
    return json.loads(path.read_text())


def toml_value(value):
    if isinstance(value, dict):
        return "{ " + ", ".join(json.dumps(key) + " = " + toml_value(v) for key, v in value.items()) + " }"
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    return json.dumps(value)


def write_toml(path, fields):
    text = "\n".join(json.dumps(k) + " = " + toml_value(v) for k, v in fields.items()) + "\n"
    assert tomllib.loads(text) == fields
    path.write_text(text, encoding="utf-8")
    return text


def manifest(package, fields):
    write_toml(package / "mod.toml", fields)


def native_glibc_min(payload):
    # Trusted author output only; user installation never executes readelf or ldd.
    text = subprocess.check_output(["readelf", "--version-info", str(payload)], text=True)
    versions = [tuple(map(int, value.split("."))) for value in re.findall(r"\bGLIBC_(\d+[.]\d+(?:[.]\d+)?)\b", text)]
    required = max(versions, default=(2, 2))
    # The manifest has major.minor precision: round patch requirements up.
    return f"{required[0]}.{required[1] + int(any(required[2:]))}"


def zip_package(package, destination, *, reverse=False, method=zipfile.ZIP_DEFLATED, extra=()):
    files = sorted(path for path in package.rglob("*") if path.is_file())
    with zipfile.ZipFile(destination, "w", compression=method) as archive:
        for path in (reversed(files) if reverse else files):
            archive.writestr(path.relative_to(package).as_posix(), path.read_bytes())
        for name, data in extra:
            archive.writestr(name, data)
