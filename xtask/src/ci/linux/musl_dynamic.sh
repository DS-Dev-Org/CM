#!/usr/bin/env bash
# 只在 Linux x64 构建库的隔离作业中使用。静态测试父进程不加载动态库。
set -euo pipefail
test "$RUNNER_OS" = Linux
test "$(uname -m)" = x86_64
out=$PWD/target/musl
mkdir -p "$out"/{bin,mods/debug,licenses}
test "$(git rev-parse HEAD)" = "$CM_SOURCE"
printf '%s\n' "$CM_SOURCE" > "$out/source"
image=rust:1.95.0-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2
docker pull "$image"
docker image inspect "$image" --format '{{.Id}} {{.Architecture}} {{join .RepoDigests ","}}' > "$out/image"
docker run --rm --volume "$PWD:/src:ro" --volume "$out:/out" --workdir /src \
  -e CARGO_BUILD_JOBS -e CARGO_TARGET_DIR=/tmp/cm-target "$image" sh -eu -c '
    . ./xtask/src/ci/jobs.sh
    rustc -vV > /out/rustc
    grep -Fx "host: x86_64-unknown-linux-musl" /out/rustc
    target=x86_64-unknown-linux-musl
    export RUSTFLAGS="-C target-feature=-crt-static"
    echo "$RUSTFLAGS" > /out/dynamic-flags
    cargo build --locked --release --target "$target" --features mod-host-prototype -p cm-runtime --bin cm-mod-host
    cargo build --locked --release --target "$target" --manifest-path tests/mods/example-tool/Cargo.toml --lib
    cp "$CARGO_TARGET_DIR/$target/release/cm-mod-host" /out/bin/
    cp "$CARGO_TARGET_DIR/$target/release/libexample_tool.so" /out/mods/debug/
    cp -L /lib/ld-musl-x86_64.so.1 /usr/lib/libgcc_s.so.1 /out/bin/
    chmod 755 /out/bin/*
    apk info -a musl libgcc > /out/packages
    cat /lib/apk/db/installed > /out/apk-db
    apk info -L musl libgcc > /out/installed
    cat /etc/alpine-release > /out/alpine
    export CARGO_TARGET_DIR=/tmp/cm-test-parent
    export RUSTFLAGS="-C target-feature=+crt-static"
    echo "$RUSTFLAGS" > /out/test-parent-flags
    cargo test --locked --target "$target" -p cm-runtime --features mod-host-prototype --test mod_host --no-run
    set -- "$CARGO_TARGET_DIR/$target"/debug/deps/mod_host-*
    for f in "$@"; do if test -f "$f" && test -x "$f"; then cp "$f" /out/parent; fi; done
    test -x /out/parent
    for filter in musl_ fs::directory::tests:: seals_pin_bytes_and_disallow_writes; do
      cargo test --locked --target "$target" -p cm-runtime --features mod-host-prototype --lib "$filter" >> /out/guards.log
    done
    cat /out/guards.log
    grep -F "seals_pin_bytes_and_disallow_writes ... ok" /out/guards.log
    grep -F "staging_cleanup_preserves_a_replacement_directory ... ok" /out/guards.log
    grep -F "enumerating_twice_preserves_directory_position_and_conflicting_publish ... ok" /out/guards.log
    grep -F "musl_rename_preserves_exclusive_publication ... ok" /out/guards.log
    grep -F "musl_static_host_refuses_direct_load_and_glibc ... ok" /out/guards.log
  '
if test -e /lib/ld-musl-x86_64.so.1; then echo present; else echo absent; fi > "$out/system-loader"
"$out/bin/ld-musl-x86_64.so.1" --library-path "$out/bin" --list "$out/bin/cm-mod-host" | tee "$out/loaded"
grep -F "$out/bin/libgcc_s.so.1" "$out/loaded"
for file in "$out"/bin/* "$out"/mods/debug/*.so "$out"/parent; do
  readelf -WhldV "$file" > "$out/$(basename "$file").elf"
done

export CM_TEST_MUSL_BUNDLE="$out/bin" CM_TEST_MODS_TARGET_DIR="$out/mods"
"$out/parent" --test-threads 2 --nocapture 2>&1 | tee "$out/parent.log"
grep -F '9 passed; 0 failed; 0 ignored' "$out/parent.log"
cp LICENSE-APACHE LICENSE-MIT LICENSE-MPL NOTICE "$out/licenses/"

# 许可证随验证记录保存，版本取自包含实际二进制的 Alpine 镜像。
musl=$(awk '/^P:musl$/{getline;print substr($0,3)}' "$out/apk-db")
gcc=$(awk '/^P:libgcc$/{getline;print substr($0,3)}' "$out/apk-db")
test -n "$musl" && test -n "$gcc" || exit 1
musl=${musl%-r*}
gcc=${gcc%-r*}
gcc=${gcc%%_git*}
curl -fsSL --retry 2 "https://musl.libc.org/releases/musl-$musl.tar.gz" |
  tar -xzO "musl-$musl/COPYRIGHT" > "$out/licenses/musl"
for f in COPYING3 COPYING.RUNTIME; do
  curl -fsSL --retry 2 "https://raw.githubusercontent.com/gcc-mirror/gcc/releases/gcc-$gcc/$f" -o "$out/licenses/$f"
done
python3 -I -B xtask/src/ci/linux/musl_audit.py dynamic "$out"
