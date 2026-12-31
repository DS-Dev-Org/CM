#!/usr/bin/env bash
# 只在原生 Linux 构建库的隔离作业中使用。静态测试父进程不加载动态库。
set -euo pipefail
test "$RUNNER_OS" = Linux
arch=$(uname -m)
case "$arch" in
  x86_64) test "$RUNNER_ARCH" = X64 ;;
  aarch64) test "$RUNNER_ARCH" = ARM64 ;;
  *) exit 1 ;;
esac
export CM_ARCH=$arch
loader=ld-musl-$arch.so.1
test ! -e "/lib/$loader"
out=$PWD/target/musl
mkdir -p "$out"/{bin,mods/debug,licenses}
test "$(git rev-parse HEAD)" = "$CM_SOURCE"
printf '%s\n' "$CM_SOURCE" > "$out/source"
image=rust:1.95.0-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2
docker pull "$image"
docker image inspect "$image" --format '{{.Id}} {{.Architecture}} {{join .RepoDigests ","}}' > "$out/image"
compiler=cargo
mount=()
case "${CM_MUSL_LANE:-standard}" in
  standard) ;;
  mbx)
    compiler=/tmp/mbx
    mount+=(--volume "$(command -v mbx):/tmp/mbx:ro")
    ;;
  *) exit 1 ;;
esac
docker run --rm --volume "$PWD:/src:ro" --volume "$out:/out" --workdir /src \
  "${mount[@]}" -e CM_BUILDER="$compiler" \
  -e CM_ARCH -e CARGO_BUILD_JOBS -e CARGO_TARGET_DIR=/tmp/cm-target "$image" sh -eu -c '
    . ./xtask/src/ci/jobs.sh
    rustc -vV > /out/rustc
    test "$(uname -m)" = "$CM_ARCH"
    target=$CM_ARCH-unknown-linux-musl
    grep -Fx "host: $target" /out/rustc
    export RUSTFLAGS="-C target-feature=-crt-static"
    echo "$RUSTFLAGS" > /out/dynamic-flags
    "$CM_BUILDER" --version | tee /out/builder
    CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none \
      "$CM_BUILDER" build --locked --release --target "$target" --features shared-host -p cm-runtime --bin cm-mod-host
    cargo build --locked --release --target "$target" --manifest-path tests/mods/example-tool/Cargo.toml --lib
    cp "$CARGO_TARGET_DIR/$target/release/cm-mod-host" /out/bin/
    cp "$CARGO_TARGET_DIR/$target/release/libexample_tool.so" /out/mods/debug/
    cp -L "/lib/ld-musl-$CM_ARCH.so.1" /usr/lib/libgcc_s.so.1 /out/bin/
    chmod 755 /out/bin/*
    apk info -a musl libgcc > /out/packages
    cat /lib/apk/db/installed > /out/apk-db
    apk info -L musl libgcc > /out/installed
    cat /etc/alpine-release > /out/alpine
    export CM_TEST_MODS_TARGET_DIR=/out/mods
    cargo test --locked --target "$target" -p cm-runtime --features shared-host --lib loader::security:: > /out/security.log
    cat /out/security.log
    grep -F "verified_bytes_survive_replacement_and_source_is_unlocked ... ok" /out/security.log
    grep -F "native_library_rejects_wrong_machine_before_loading ... ok" /out/security.log
    grep -F "elf_forbids_search_paths_and_unlisted_dependencies ... ok" /out/security.log
    export CARGO_TARGET_DIR=/tmp/cm-test-parent
    export RUSTFLAGS="-C target-feature=+crt-static"
    echo "$RUSTFLAGS" > /out/test-parent-flags
    cargo test --locked --target "$target" -p cm-runtime --features shared-host --test mod_host --no-run
    set -- "$CARGO_TARGET_DIR/$target"/debug/deps/mod_host-*
    for f in "$@"; do if test -f "$f" && test -x "$f"; then cp "$f" /out/parent; fi; done
    test -x /out/parent
    for filter in musl_ fs::directory::tests:: seals_pin_bytes_and_disallow_writes declarations_bind_the_cpu; do
      cargo test --locked --target "$target" -p cm-runtime --features shared-host --lib "$filter" >> /out/guards.log
    done
    cat /out/guards.log
    if test "$CM_ARCH" = aarch64; then
      grep -F "musl_arm64_requires_the_bundled_frame_provider ... ok" /out/guards.log
    fi
    grep -F "declarations_bind_the_cpu_to_its_declared_target ... ok" /out/guards.log
    grep -F "seals_pin_bytes_and_disallow_writes ... ok" /out/guards.log
    grep -F "staging_cleanup_preserves_a_replacement_directory ... ok" /out/guards.log
    grep -F "enumerating_twice_preserves_directory_position_and_conflicting_publish ... ok" /out/guards.log
    grep -F "musl_rename_preserves_exclusive_publication ... ok" /out/guards.log
    grep -F "musl_static_host_refuses_direct_load_and_glibc ... ok" /out/guards.log
  '
test ! -e "/lib/$loader"
echo absent > "$out/system-loader"
"$out/bin/$loader" --library-path "$out/bin" --list "$out/bin/cm-mod-host" | tee "$out/loaded"
grep -F "$out/bin/libgcc_s.so.1" "$out/loaded"
for file in "$out"/bin/* "$out"/mods/debug/*.so "$out"/parent; do
  readelf -WhldV "$file" > "$out/$(basename "$file").elf"
done

export CM_TEST_MUSL_BUNDLE="$out/bin" CM_TEST_MODS_TARGET_DIR="$out/mods"
"$out/parent" --test-threads 2 --nocapture 2>&1 | tee "$out/parent.log"
grep -F "worker_rejects_loader_overrides_and_ignores_path ... ok" "$out/parent.log"
grep -F 'worker_waits_for_successful_dependencies ... ok' "$out/parent.log"
grep -F 'fifty_mods_one_trip_and_early_stop ... ok' "$out/parent.log"
grep -F 'listeners_reload_and_host_owns_original ... ok' "$out/parent.log"
grep -F 'worker_checkpoint_and_failed_handoff ... ok' "$out/parent.log"
grep -F 'worker_respects_restart_only ... ok' "$out/parent.log"
grep -F 'panic_stays_local ... ok' "$out/parent.log"
grep -F 'located_fault_requires_enable ... ok' "$out/parent.log"
grep -F 'abort_has_no_owner ... ok' "$out/parent.log"
grep -F 'hung_worker_is_reaped ... ok' "$out/parent.log"
grep -F '22 passed; 0 failed; 0 ignored' "$out/parent.log"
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
