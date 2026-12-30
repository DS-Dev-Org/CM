#!/usr/bin/env bash
# Ubuntu 上运行 GNU 版作者工具。只有目标动态库的链接使用封存的 musl 工具链。
set -euo pipefail
root=$PWD
out=$root/target/author-targets
mkdir -p "$out"
git rev-parse HEAD > "$out/source"
test "$(cat "$out/source")" = "$CM_SOURCE"
export RUSTUP_TOOLCHAIN=1.95.0
rustc -vV | tee "$out/rustc"
grep -Fx "host: $CM_HOST" "$out/rustc"
work=$(mktemp -d)
export CM_SDK_PATH=$root/crates/codex-modloader
export CARGO_TARGET_DIR=$work/build CODEX_HOME=$work/config
export TMPDIR=$work
if test "$RUNNER_OS" = Windows; then
  export CM_SDK_PATH=$(cygpath -m "$CM_SDK_PATH")
  export CARGO_TARGET_DIR=$(cygpath -m "$CARGO_TARGET_DIR")
  export TMPDIR=$(cygpath -m "$work")
  export TEMP=$TMPDIR TMP=$TMPDIR
fi
if test "$RUNNER_OS" = Linux; then
  test "$CM_TARGET" = "$(uname -m)-unknown-linux-musl"
  export CM_SYSROOT=$(rustc --print sysroot)
  export CM_TOOL_IMAGE=rust:1.95.0-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2
  docker pull "$CM_TOOL_IMAGE"
  docker image inspect "$CM_TOOL_IMAGE" --format '{{.Id}} {{.Architecture}} {{join .RepoDigests ","}}' > "$out/image"
  cat > "$work/musl-link" <<'LINK'
#!/bin/sh
set -eu
exec docker run --rm --network=none --user "$(id -u):$(id -g)" \
  --volume "$TMPDIR:$TMPDIR" --volume "$CM_SYSROOT:$CM_SYSROOT:ro" \
  --workdir "$PWD" "$CM_TOOL_IMAGE" gcc "$@"
LINK
  chmod +x "$work/musl-link"
  name=$(echo "$CM_TARGET" | tr '[:lower:]-' '[:upper:]_')
  export "CARGO_TARGET_${name}_LINKER=$work/musl-link"
elif test "$CM_TARGET" = x86_64-apple-darwin; then
  arch -x86_64 /usr/sbin/sysctl -in sysctl.proc_translated | tee "$out/translated"
  grep -Fx 1 "$out/translated"
  export CARGO_BUILD_TARGET=$CM_TARGET
else
  test "$CM_HOST" = "$CM_TARGET"
fi

author=$CM_HOST
if test "$RUNNER_OS" != Linux; then author=$CM_TARGET; fi
cargo build --locked -p cargo-cm --target "$author"
tool="$work/build/$author/debug"
export PATH="$tool:$PATH"
(cd "$work" && cargo cm new hello)
for dir in "$work/hello" "$root/examples/mods/translate"; do
  (
    cd "$dir"
    cargo cm test
    cargo cm pack
    cargo cm check
    set -- ./*.cmod
    test "$#" -eq 1
    cargo cm check "$1"
    cp "$1" "$out/"
  )
done
if test "$RUNNER_OS" = Linux; then
  cargo build --locked --lib --manifest-path examples/mods/translate/Cargo.toml --target "$CM_HOST"
  control="$work/build/$CM_HOST/debug/libtranslate.so"
  readelf -WhdV "$control" > "$out/gnu-elf"
  python3 xtask/src/ci/author_targets.py "$out" "$control"
else
  if test "$RUNNER_OS" = Windows; then
    python xtask/src/ci/author_targets.py "$(cygpath -m "$out")"
  else
    python3 xtask/src/ci/author_targets.py "$out"
  fi
fi
cargo test --locked -p cargo-cm --test author --target "$author" -- commands_and_portable_package
if test "$RUNNER_OS" = Linux; then
  cargo test --locked -p cargo-cm --test author --target "$CM_HOST" -- new_test_pack_update_and_rejections
  docker run --rm --volume "$root:/src:ro" --workdir /src \
    -e CARGO_BUILD_JOBS -e CARGO_TARGET_DIR=/tmp/cm-author-test -e CARGO_PROFILE_DEV_DEBUG \
    -e RUSTFLAGS="-C target-feature=-crt-static" -e CM_TARGET "$CM_TOOL_IMAGE" sh -eu -c '
      . ./xtask/src/ci/jobs.sh
      cargo fetch --locked --target "$CM_TARGET"
      cargo test --locked -p cargo-cm --target "$CM_TARGET" --test author -- new_test_pack_update_and_rejections
    '
fi
echo "author targets passed $CM_TARGET"
