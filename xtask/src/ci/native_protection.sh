#!/usr/bin/env bash
# 只编译运行时、原生示例和独立工作进程。
set -euo pipefail
out=target/protection
mkdir -p "$out" target/protection-temp
rustc -vV | tee "$out/rustc"
grep -Fx "host: $CM_HOST" "$out/rustc"
case "$CM_TARGET" in
  x86_64-apple-darwin)
    arch -x86_64 /usr/bin/uname -m | tee "$out/arch"
    arch -x86_64 /usr/sbin/sysctl -in sysctl.proc_translated | tee "$out/translated"
    grep -Fx x86_64 "$out/arch"
    grep -Fx 1 "$out/translated"
    ;;
  aarch64-apple-darwin|x86_64-pc-windows-msvc|aarch64-pc-windows-msvc)
    test "$CM_HOST" = "$CM_TARGET"
    echo "$CM_TARGET" > "$out/arch"
    ;;
  *) exit 1 ;;
esac
(cd tests/mods/example-tool && cargo build --locked --lib --target "$CM_TARGET" --target-dir ../../../target/protection-mod)
mods=$PWD/target/protection-mod/$CM_TARGET
worker=cm-mod-host
library=libexample_tool.dylib
if test "$RUNNER_OS" = Windows; then
  worker=cm-mod-host.exe
  library=example_tool.dll
  mods=$(cygpath -m "$mods")
  private=$(cygpath -m "$PWD/target/protection-temp")
  export TEMP=$private TMP=$private TMPDIR=$private
fi
export CM_TEST_MODS_TARGET_DIR=$mods
cp "$mods/debug/$library" "$out/"
args=(--locked --target "$CM_TARGET" -p cm-runtime --features shared-host)
cargo test "${args[@]}" --lib loader::security:: -- --test-threads 2 | tee "$out/security.log"
grep -F "verified_bytes_survive_replacement_and_source_is_unlocked ... ok" "$out/security.log"
grep -F "native_library_rejects_wrong_machine_before_loading ... ok" "$out/security.log"
if test "$RUNNER_OS" = macOS; then
  cargo test "${args[@]}" --lib loader::dl::macho:: | tee "$out/macho.log"
  grep -F 'only_system_libraries_without_rpath ... ok' "$out/macho.log"
  grep -F 'fat_headers_must_match_the_actual_native_slice ... ok' "$out/macho.log"
fi
cargo test "${args[@]}" --test mod_host -- --test-threads 2 --nocapture 2>&1 | tee "$out/parent.log"
grep -F 'worker_waits_for_successful_dependencies ... ok' "$out/parent.log"
grep -F 'fifty_mods_one_trip_and_early_stop ... ok' "$out/parent.log"
grep -F 'listeners_reload_and_host_owns_original ... ok' "$out/parent.log"
grep -F 'worker_checkpoint_and_failed_handoff ... ok' "$out/parent.log"
grep -F 'worker_respects_restart_only ... ok' "$out/parent.log"
grep -F 'panic_stays_local ... ok' "$out/parent.log"
grep -F 'located_fault_requires_enable ... ok' "$out/parent.log"
grep -F 'abort_has_no_owner ... ok' "$out/parent.log"
grep -F 'hung_worker_is_reaped ... ok' "$out/parent.log"
if test "$RUNNER_OS" = macOS; then
  grep -F 'shared_keychain_settings ... ok' "$out/parent.log"
  grep -F '23 passed; 0 failed; 0 ignored' "$out/parent.log"
else
  grep -F '22 passed; 0 failed; 0 ignored' "$out/parent.log"
fi
grep -F 'worker_rejects_loader_overrides_and_ignores_path ... ok' "$out/parent.log"
cp "target/$CM_TARGET/debug/$worker" "$out/"
if test "$RUNNER_OS" = macOS; then
  for img in "$worker" "$library"; do
    lipo -archs "$out/$img" | tee "$out/$img.arch"
    if test "$CM_TARGET" = x86_64-apple-darwin; then
      grep -Fx x86_64 "$out/$img.arch"
    else
      grep -Fx arm64 "$out/$img.arch"
    fi
  done
fi
git rev-parse HEAD > "$out/source"
if test "$RUNNER_OS" = macOS; then
  (cd "$out" && shasum -a 256 "$worker" "$library") > "$out/sha256"
else
  (cd "$out" && sha256sum "$worker" "$library") > "$out/sha256"
fi
