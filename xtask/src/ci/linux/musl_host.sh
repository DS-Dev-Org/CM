#!/usr/bin/env bash
# 在独立的原生 Linux 构建库里消费固定上游生成的环境，禁止复用程序或覆盖 profile。
set -euo pipefail
test "$RUNNER_OS" = Linux
arch=$(uname -m)
test "$(git rev-parse HEAD)" = "$CM_SOURCE"
test "$TARGET" = "$arch-unknown-linux-musl"
case "$arch" in
  x86_64)
    test "$RUNNER_ARCH" = X64
    test "$RUSTFLAGS" = '-Cllvm-args=--addrsig -Clink-arg=-fuse-ld=lld -Clink-arg=-Wl,--icf=safe,-z,pack-relative-relocs'
    ;;
  aarch64)
    test "$RUNNER_ARCH" = ARM64
    test -z "${RUSTFLAGS:-}"
    ;;
  *) exit 1 ;;
esac
test -z "${RUSTC_WRAPPER:-}${CARGO_ENCODED_RUSTFLAGS:-}${CODEX_BWRAP_SHA256:-}"
if env | grep -q '^CARGO_PROFILE_RELEASE_'; then exit 1; fi
root=$PWD
repo=$root/target/upstream/codex
out=$root/target/musl-host
tools=$RUNNER_TEMP/codex-musl-tools-$TARGET
mkdir -p "$out/licenses"
test "$(git -C "$GITHUB_WORKSPACE" rev-parse HEAD)" = "$UPSTREAM"
test "$(git -C "$repo" rev-parse HEAD)" = "$(git -C "$repo" rev-parse refs/cm/materialized)"
test "$(git -C "$repo" rev-parse HEAD)" != "$UPSTREAM"
git -C "$repo" merge-base --is-ancestor "$UPSTREAM" HEAD
cp LICENSE-APACHE LICENSE-MIT LICENSE-MPL NOTICE "$out/licenses/"
cp "$repo/LICENSE" "$out/licenses/codex"
cp "$repo/NOTICE" "$out/licenses/codex-NOTICE"
cp "$repo/codex-rs/vendor/bubblewrap/COPYING" "$out/licenses/"
cp "$repo/codex-rs/vendor/bubblewrap/LICENSE" "$out/licenses/bwrap"
cp "$tools/openssl-3.6.4/openssl-3.6.4/LICENSE.txt" "$out/licenses/openssl"
cp "$tools/libcap-2.75/src/libcap-2.75/License" "$out/licenses/libcap"
cp /usr/share/doc/musl/copyright "$out/licenses/musl"
cd "$repo/codex-rs"
export CARGO_TARGET_DIR=$PWD/target
export RUSTUP_TOOLCHAIN=1.99.1
test ! -e "$CARGO_TARGET_DIR/$TARGET/release/cm"
STABLE_GIT_COMMIT=$(git rev-parse HEAD)
SOURCE_DATE_EPOCH=$(git show -s --format=%ct "$UPSTREAM")
export STABLE_GIT_COMMIT SOURCE_DATE_EPOCH
{
  printf '%s\n' "$CM_SOURCE" "$UPSTREAM" "$STABLE_GIT_COMMIT" "$SOURCE_DATE_EPOCH"
  git rev-parse 'HEAD^{tree}'
  rustc -vV
  zig version
  echo "jobs=$CARGO_BUILD_JOBS target=$TARGET flags=${RUSTFLAGS:-}"
  dpkg-query -W musl musl-tools
  sha256sum .cargo/config.toml Cargo.lock "$GITHUB_WORKSPACE"/.github/scripts/install-musl-*.sh \
    "$tools/openssl-3.6.4/openssl-3.6.4.tar.gz" "$tools/libcap-2.75/libcap-2.75.tar.xz" \
    "$tools/libcap-2.75/prefix/lib/libcap.a"
} | tee "$out/inputs"
cargo tree --locked -p codex-cli --target "$TARGET" -e normal --prefix none -f '{p}|{f}' |
  grep -F 'rustix v1.1.6|' | sort -u | tee "$out/rustix-features"
if grep -F 'use-libc' "$out/rustix-features"; then exit 1; fi
dist=$CARGO_TARGET_DIR/$TARGET/release
case "${CM_MUSL_LANE:-standard}" in
  standard) builder=cargo ;;
  mbx) builder=mbx ;;
  *) exit 1 ;;
esac
"$builder" --version | tee "$out/builder"
"$builder" build --locked --target "$TARGET" --release --timings --bin bwrap
strip --strip-debug --strip-unneeded "$dist/bwrap"
CODEX_BWRAP_SHA256=$(sha256sum "$dist/bwrap" | cut -d' ' -f1)
export CODEX_BWRAP_SHA256
ln "$dist/bwrap" "$out/bwrap"
"$out/bwrap" --version
echo "$CODEX_BWRAP_SHA256" > "$out/bwrap.sha256"
log=$RUNNER_TEMP/build.log
RUSTC_LOG=rustc_codegen_ssa::back::link=info \
  strace -f -qq --seccomp-bpf -e execve -s 128 -o "$RUNNER_TEMP/tools.log" \
  "$builder" build --locked --release -p codex-cli --bin cm --target "$TARGET" --timings -vv 2>&1 |
  tee "$log" | grep --line-buffered -E '^[[:space:]]*(Compiling |Finished |error|warning:|[0-9]+ \||--> |Caused by:)' | cut -c1-360
ln "$dist/cm" "$out/cm"
for file in cm bwrap; do
  readelf -WhldV "$out/$file" > "$out/$file.elf"
done
cd "$out"
sha256sum cm bwrap | tee binaries.sha256
if test "$arch" = aarch64; then
  python3 -I -B "$root/xtask/src/ci/linux/musl_sections.py" "$out"
fi
grep -F "rustc-link-lib=static=ssl" "$log" | cut -c1-180 > openssl-static
grep -F "rustc-link-lib=static=crypto" "$log" | cut -c1-180 >> openssl-static
mkdir -p "$RUNNER_TEMP/host-home/codex"
export HOME=$RUNNER_TEMP/host-home CODEX_HOME=$RUNNER_TEMP/host-home/codex
./cm --version | tee version
python3 -I -B "$root/xtask/src/ci/linux/musl_audit.py" host "$out"
# 沿用原有工作区写入和受保护目录拒写断言。此处不切换原生 mod 的生产加载路径。
cd "$root/integration/codex/tests"
python3 -B - "$out" <<'PY' | tee "$out/sandbox.log"
from pathlib import Path
import shutil
import sys
from security_checks import project, configure, sandbox

out = Path(sys.argv[1])
with project() as work:
    (work / "bin/nested").mkdir(parents=True)
    for exe in ("cm", "bwrap"):
        shutil.copy2(out / exe, work / "bin" / exe)
    fixture = work / "empty"
    (fixture / "mods").mkdir(parents=True)
    (fixture / "cm-runtime.toml").touch()
    _, cm, _, run = configure(work / "bin/cm", fixture, work, "http://127.0.0.1:1/v1")
    sandbox(work, run, cm, False)
PY
if test "$arch" = aarch64; then
  # 只给新系统两个已核验程序，不带构建机的 musl 工具或库。
  image=ubuntu@sha256:342e1ed93443c2aa3cc044a6aea80973526c163f0944115564890a18de7d2ace
  docker pull "$image"
  docker image inspect "$image" --format '{{.Id}} {{.Architecture}} {{join .RepoDigests ","}}' > "$out/runtime-image"
  docker run --rm --network none --read-only --user "$(id -u):$(id -g)" \
    --tmpfs /tmp:rw,mode=1777 -e HOME=/tmp/home -e CODEX_HOME=/tmp/home/codex \
    --volume "$out/cm:/opt/cm:ro" --volume "$out/bwrap:/opt/bwrap:ro" "$image" sh -eu -c '
      mkdir -p "$CODEX_HOME"
      . /etc/os-release
      test "$VERSION_ID" = 26.04
      test "$(uname -m)" = aarch64
      test ! -e /lib/ld-musl-aarch64.so.1
      echo "ubuntu=$VERSION_ID arch=$(uname -m) system_musl=absent"
      sha256sum /opt/cm /opt/bwrap
      /opt/cm --version
      /opt/bwrap --version
    ' | tee "$out/runtime.log"
  grep -Fx "$(cat "$out/version")" "$out/runtime.log"
  sed 's|  |  /opt/|' "$out/binaries.sha256" | grep -Fxf - "$out/runtime.log" > "$out/runtime-digests"
  test "$(wc -l < "$out/runtime-digests")" -eq 2
fi
