#!/usr/bin/env bash
set -euo pipefail
dir=$1
cp "$2" "$dir/probe/bwrap"
chmod 755 "$dir/probe/bwrap"
sha256sum "$dir/probe/bwrap" | cut -d' ' -f1 > "$dir/bundled.sha256"
for kind in system bundled; do
  exe=/usr/bin/bwrap
  if test "$kind" = bundled; then exe=/tmp/probe/bwrap; fi
  rc=0
  sudo systemd-run --quiet --wait --pipe --collect --expand-environment=no \
    --uid="$(id -u)" --gid="$(id -g)" -p NoNewPrivileges=yes -p CapabilityBoundingSet= \
    -p RootDirectory="$dir/root" -p MountAPIVFS=yes -p PrivateDevices=yes -p PrivatePIDs=yes \
    -p ProtectSystem=strict -p ReadWritePaths=/tmp -p BindPaths="$dir/probe:/tmp/probe" \
    -p WorkingDirectory=/tmp/probe --setenv=PATH=/usr/bin:/bin \
    /bin/sh -eu -c '
      . /etc/os-release
      echo "$ID $(uname -m) $1"
      test "$(id -u)" != 0
      "$1" --version
      "$1" --unshare-user --unshare-pid --unshare-net --ro-bind / / --dev /dev --proc /proc \
        --bind /tmp/probe /tmp/probe --ro-bind /tmp/probe/private /tmp/probe/private --chdir /tmp/probe -- \
        /bin/sh -eu -c "echo ok > $2.control && ! (echo no > private/denied)"
    ' probe "$exe" "$kind" > "$dir/$kind.log" 2>&1 || rc=$?
  cat "$dir/$kind.log"
  echo "$rc" > "$dir/$kind.status"
  if test "$rc" = 0; then test -f "$dir/probe/$kind.control"; fi
  test ! -e "$dir/probe/private/denied"
done
test "$(cat "$dir/system.status")" = 0
