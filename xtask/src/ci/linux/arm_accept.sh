#!/usr/bin/env bash
# 每套用户空间从同一份签收包和两版 mod 开始。单独保留系统和包内沙箱的退出记录。
set -euo pipefail
test "$RUNNER_OS/$RUNNER_ARCH/$(uname -m)" = Linux/ARM64/aarch64
test "$(id -u)" != 0
mkdir -p target/distro/results guest/{home,results,images}
out=$PWD/target/distro
cd guest
mkdir -p probe
python3 -I -B - <<'PY'
from pathlib import Path
import hashlib, json, tarfile
inputs = Path("inputs")
binding = json.loads((inputs / "accept.json").read_bytes())
for name, digest in binding["files"].items():
    with (inputs / name).open("rb") as stream:
        assert hashlib.file_digest(stream, "sha256").hexdigest() == digest
release = json.loads((inputs / "release.json").read_bytes())
assert release["binding"] == binding["origin"]
assert release["plan"]["target"] == "aarch64-unknown-linux-musl"
with tarfile.open(inputs / "cm-linux-arm64.tar.gz") as tar:
    entry, = [m for m in tar if m.name == "codex-resources/bwrap"]
    assert entry.isfile()
    tar.extract(entry, "probe", filter="data")
path = Path("probe") / entry.name
with path.open("rb") as stream:
    assert hashlib.file_digest(stream, "sha256").hexdigest() == release["elf"]["bwrap"]["sha256"]
PY
for os in ubuntu debian arch alpine; do
  dir="$PWD/images/$os"
  bash xtask/src/ci/linux/arm_root.sh "$os" "$dir"
  status=0
  bash xtask/src/ci/linux/arm_probe.sh "$dir" probe/codex-resources/bwrap || status=$?
  for file in "$dir/image" "$dir/"*.sha256 "$dir/"*.log "$dir/"*.status; do
    cp "$file" "$out/$os-$(basename "$file")"
  done
  test "$status" = 0
done
trap 'cp -r results/. "$out/results/"' EXIT
env -i RUNNER_ARCH=ARM64 PATH=/usr/bin:/bin HOME="$PWD/home" LANG=C.UTF-8 TMPDIR=/tmp \
  python3 -I -B -u xtask/src/ci/linux/accept.py 2>&1 | tee "$out/console.log"
echo ok > results/status
