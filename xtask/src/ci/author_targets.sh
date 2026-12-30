#!/usr/bin/env bash
source xtask/src/ci/author_toolchain.sh target/author-targets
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
