#!/bin/bash
set -euo pipefail
test "$(id -u)" = 1801
for os in ubuntu debian arch alpine; do
  dir=$PWD/$os
  mkdir -p "$dir/private"
  cp bwrap "$dir/bwrap"
  /usr/bin/bwrap --ro-bind "/images/$os" / --unshare-pid --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$dir" /tmp/probe --chdir /tmp/probe --die-with-parent --clearenv --setenv PATH /usr/bin:/bin \
    /bin/sh -eu -c '
      . /etc/os-release
      echo "$ID ${VERSION_ID:-rolling}"
      for path in /lib64/ld-linux-x86-64.so.2 /lib/ld-musl-x86_64.so.1; do
        if test -e "$path"; then echo "system:$path"; fi
      done
      ./bwrap --unshare-user --unshare-pid --unshare-net --ro-bind / / --dev /dev --proc /proc \
        --bind /tmp/probe /tmp/probe --ro-bind /tmp/probe/private /tmp/probe/private --chdir /tmp/probe -- /bin/sh -eu -c \
        "echo ok > control && ! (echo no > private/denied)"
    ' | tee "results/$os"
  grep -E "^$os " "results/$os"
  test "$(cat "$dir/control")" = ok && test ! -e "$dir/private/denied"
done
