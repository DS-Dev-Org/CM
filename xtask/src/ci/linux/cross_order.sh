#!/usr/bin/env bash
# 在临时工作区编译使用不同 JSON 特性的父子进程。编译出的验证程序不进入发行包。
set -euo pipefail
out=$PWD/target/order
mkdir -p "$out/src" "$out/bin" "$out/mods/debug"
git archive HEAD | tar -x -C "$out/src"
git rev-parse HEAD > "$out/source"
image=rust:1.95.0-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2
docker run --rm -v "$out:/out" -w /out/src -e CARGO_TARGET_DIR=/tmp/build -e CARGO_PROFILE_DEV_DEBUG=0 "$image" sh -eu -c '
  . ./xtask/src/ci/jobs.sh
  target=$(uname -m)-unknown-linux-musl
  export RUSTFLAGS="-C target-feature=-crt-static"
  cargo build --locked --target "$target" -p cm-runtime --features shared-host --bin cm-mod-host
  cargo build --locked --target "$target" --manifest-path tests/mods/example-tool/Cargo.toml --lib
  cp "/tmp/build/$target/debug/cm-mod-host" /out/bin/
  cp -L "/lib/ld-musl-$(uname -m).so.1" /usr/lib/libgcc_s.so.1 /out/bin/
  chmod 755 /out/bin/*
  cp "/tmp/build/$target/debug/libexample_tool.so" /out/mods/debug/
  cargo tree --locked --target "$target" -p cm-runtime -e features --features shared-host > /tmp/worker
  if grep -F "serde_json feature \"preserve_order\"" /tmp/worker; then exit 1; fi
  sed -i "s/^serde_json.workspace = true$/serde_json = { workspace = true, features = [\"preserve_order\"] }/" crates/cm-runtime/Cargo.toml
  export RUSTFLAGS="-C target-feature=+crt-static"
  cargo tree --target "$target" -p cm-runtime -e features --features shared-host > /tmp/parent
  grep -F "serde_json feature \"preserve_order\"" /tmp/parent
  cargo test --locked --target "$target" -p cm-runtime --features shared-host --test mod_host --no-run
  for f in /tmp/build/"$target"/debug/deps/mod_host-*; do
    if test -f "$f" && test -x "$f"; then cp "$f" /out/parent; fi
  done
'
export CM_TEST_MUSL_BUNDLE="$out/bin" CM_TEST_MODS_TARGET_DIR="$out/mods"
"$out/parent" native::shared:: --test-threads 2 2>&1 | tee "$out/shared.log"
grep -F '3 passed; 0 failed; 0 ignored' "$out/shared.log"
