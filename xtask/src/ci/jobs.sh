#!/bin/sh
# 仅供首次 Cargo 启动前使用。每个 runner、容器和干净作者环境独立取值。
unset CARGO_BUILD_JOBS
case "$(uname -s)" in
  Linux)
    cm_source=nproc
    cm_count=$(nproc 2>/dev/null || true)
    ;;
  Darwin)
    cm_source=hw.logicalcpu
    cm_count=$(sysctl -n hw.logicalcpu 2>/dev/null || true)
    ;;
  MINGW*|MSYS*|CYGWIN*)
    cm_source=Environment.ProcessorCount
    cm_count=$(pwsh -NoLogo -NoProfile -NonInteractive -Command '[System.Environment]::ProcessorCount' 2>/dev/null | tr -d '\r')
    ;;
  *)
    cm_source=unavailable
    cm_count=
    ;;
esac
case "$cm_count" in
  ''|0*|*[!0-9]*)
    echo "CM bootstrap cpu_source=$cm_source probe_failed=true jobs=default" >&2
    ;;
  *)
    export CARGO_BUILD_JOBS="$cm_count"
    echo "CM bootstrap cpu_source=$cm_source logical_cpu=$cm_count jobs=$CARGO_BUILD_JOBS"
    if [ -n "${GITHUB_ENV:-}" ]; then
      printf 'CARGO_BUILD_JOBS=%s\n' "$CARGO_BUILD_JOBS" >> "$GITHUB_ENV"
    fi
    ;;
esac
if [ "${1:-}" = '--' ]; then
  shift
  exec "$@"
fi
