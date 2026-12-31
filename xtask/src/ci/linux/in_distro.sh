#!/usr/bin/env bash
# 只有当前项目、同一份解包目录和两个只读 mod 进入原始根。外部控制端仅提供回环模型与 PTY。
set -euo pipefail
case "$PWD" in /tmp/cm-*) ;; *) exit 1 ;; esac
test "$CODEX_HOME" = "$PWD/.codex"
env=()
arch=$(uname -m)
for key in TERM COLORTERM NO_COLOR CODEX_TUI_DISABLE_KEYBOARD_ENHANCEMENT CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED; do
  [[ -v $key ]] || continue
  if [[ $arch == aarch64 ]]; then
    env+=("--setenv=$key=${!key}")
  else
    env+=(--setenv "$key" "${!key}")
  fi
done
mkdir -p host
if [[ $arch == aarch64 ]]; then
  test "$(id -u)" != 0
  # 不套第二层 bwrap。测试进程在独立根内以当前普通用户运行，沿用系统策略。
  exec sudo -n systemd-run --quiet --wait --pipe --collect --expand-environment=no \
    --uid="$(id -u)" --gid="$(id -g)" -p NoNewPrivileges=yes -p CapabilityBoundingSet= \
    -p RootDirectory="$CM_TEST_IMAGE" -p MountAPIVFS=yes -p PrivateDevices=yes -p PrivatePIDs=yes \
    -p ProtectSystem=strict -p TemporaryFileSystem=/tmp:rw,mode=1777 -p BindPaths="$PWD:$PWD" \
    -p BindPaths="$CM_TEST_INSTALL:$PWD/host" -p BindReadOnlyPaths="$CM_TEST_MODS:/tmp/mods" \
    -p WorkingDirectory="$PWD" --setenv=PATH=/usr/bin:/bin --setenv=HOME="$PWD" \
    --setenv=CODEX_HOME="$CODEX_HOME" --setenv=TMPDIR=/tmp --setenv=LANG=C.UTF-8 --setenv=SHELL=/bin/sh \
    "${env[@]}" /bin/sh -eu -c '
      test -x "$PWD/host/bin/cm" || { echo "missing mounted cm" >&2; exit 126; }
      test "$CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED" = 1
      # 上游在临时目录内建立沙箱挂载登记。工作区写权限无法证明这个目录可用。
      scratch=$(mktemp -d "$TMPDIR/cm-verify.XXXXXX")
      rmdir "$scratch"
      exec "$PWD/host/bin/cm" "$@"
    ' launch "$@"
fi
exec /usr/bin/bwrap --ro-bind "$CM_TEST_IMAGE" / --unshare-pid --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$PWD" "$PWD" --bind "$CM_TEST_INSTALL" "$PWD/host" --ro-bind /work/mods /tmp/mods \
  --chdir "$PWD" --die-with-parent --clearenv --setenv PATH /usr/bin:/bin \
  --setenv HOME "$PWD" --setenv CODEX_HOME "$CODEX_HOME" --setenv LANG C.UTF-8 --setenv SHELL /bin/sh \
  "${env[@]}" "$PWD/host/bin/cm" "$@"
