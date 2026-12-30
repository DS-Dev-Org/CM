#!/usr/bin/env bash
# Ubuntu 上运行 GNU 版作者工具。只有目标动态库的链接使用封存的 musl 工具链。
set -euo pipefail
root=$PWD
out=$root/$1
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
