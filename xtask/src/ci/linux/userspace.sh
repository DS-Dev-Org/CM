#!/usr/bin/env bash
# 只取发行版的用户空间。CM、命令沙箱和所有 mod 都在该根目录内以普通用户运行。
set -euo pipefail
image=$1
dir=$2
test "$(uname -m)" = x86_64
test "$(id -u)" != 0
mkdir -p "$dir/root" "$dir/probe/private"
docker pull --platform linux/amd64 "$image"
docker image inspect --format '{{.Id}} {{.Architecture}} {{index .RepoDigests 0}}' "$image" | tee "$dir/image"
container=$(docker create --platform linux/amd64 --entrypoint /bin/sh "$image")
trap 'docker rm "$container" >/dev/null' EXIT
docker export "$container" | tar --no-same-owner --no-same-permissions --exclude='dev/*' -xf - -C "$dir/root"
# 预检不能依赖发行版提供 bwrap。使用同版的静态辅助程序，隔离根目录之外的工具不进入实际验收。
cp "$CM_PROBE_BWRAP" "$dir/probe/bwrap"
chmod 755 "$dir/probe/bwrap"
/usr/bin/bwrap --ro-bind "$dir/root" / --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$dir/probe" /tmp/probe --chdir /tmp/probe --die-with-parent --clearenv --setenv PATH /usr/bin:/bin \
  /bin/sh -eu -c '
    . /etc/os-release
    printf "%s %s\n" "$ID" "${VERSION_ID:-rolling}"
    for path in /lib64/ld-linux-x86-64.so.2 /lib/ld-musl-x86_64.so.1; do
      if test -e "$path"; then echo "system:$path"; fi
    done
    ./bwrap --unshare-user --unshare-pid --unshare-net --ro-bind / / --dev /dev --proc /proc \
      --bind /tmp/probe /tmp/probe --ro-bind /tmp/probe/private /tmp/probe/private --chdir /tmp/probe -- /bin/sh -eu -c \
      "echo ok > control && ! (echo no > private/denied)"
    test -f control && test ! -e private/denied
  ' | tee "$dir/system"
test -f "$dir/probe/control"
test ! -e "$dir/probe/private/denied"
