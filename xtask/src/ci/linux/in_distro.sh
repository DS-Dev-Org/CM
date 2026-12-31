#!/usr/bin/env bash
# 只有当前项目、同一份解包目录和两个只读 mod 进入原始根。外部控制端仅提供回环模型与 PTY。
set -euo pipefail
case "$PWD" in /tmp/cm-*) ;; *) exit 1 ;; esac
test "$CODEX_HOME" = "$PWD/.codex"
env=()
for key in TERM COLORTERM NO_COLOR CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED; do
  if [[ -v $key ]]; then env+=(--setenv "$key" "${!key}"); fi
done
mkdir -p host
exec /usr/bin/bwrap --ro-bind "$CM_TEST_IMAGE" / --unshare-pid --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$PWD" "$PWD" --bind "$CM_TEST_INSTALL" "$PWD/host" --ro-bind /work/mods /tmp/mods \
  --chdir "$PWD" --die-with-parent --clearenv --setenv PATH /usr/bin:/bin \
  --setenv HOME "$PWD" --setenv CODEX_HOME "$CODEX_HOME" --setenv LANG C.UTF-8 --setenv SHELL /bin/sh \
  "${env[@]}" "$PWD/host/bin/cm" "$@"
