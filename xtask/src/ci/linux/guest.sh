#!/bin/bash
# 独立内核只有回环网络。引导完成即交给无特权测试进程。
set -eu
exec </dev/console >/dev/console 2>&1
finish() {
  sync
  echo o > /proc/sysrq-trigger
}
trap finish EXIT
uname -a
test "$(uname -m)" = x86_64
mountpoint -q /proc || mount -t proc proc /proc
mountpoint -q /sys || mount -t sysfs sysfs /sys
mkdir -p /dev/pts /dev/shm
mountpoint -q /dev/pts || mount -t devpts devpts /dev/pts
mountpoint -q /dev/shm || mount -t tmpfs tmpfs /dev/shm
chmod 1777 /tmp /dev/shm
ip link set lo up
cd /work
mkdir results home
chown -R 1801:1801 /work
setpriv --reuid=1801 --regid=1801 --clear-groups --no-new-privs \
  env -i PATH=/usr/bin:/bin HOME=/work/home LANG=C.UTF-8 /bin/bash /work/run.sh
echo ok > results/status
echo CM_GUEST_PASS
