#!/usr/bin/env bash
# 只在免费的 Linux x64 托管作业启动。控制系统和四个被测用户空间互不共享系统目录。
set -euo pipefail
test "$RUNNER_OS/$RUNNER_ARCH" = Linux/X64
test -c /dev/kvm
test "$(id -u)" != 0
work=$(mktemp -d "$RUNNER_TEMP/cm-vm.XXXXXX")
root=$work/system
mkdir -p "$root" target/distro
vm=$(docker create ubuntu@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd /bin/bash -euc '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y --no-install-recommends linux-image-virtual initramfs-tools python3 git iproute2 bubblewrap binutils
  set -- /boot/vmlinuz-*
  test "$#" = 1 && test -s "$1"
  k=${1#/boot/vmlinuz-}
  echo RESUME=none >/etc/initramfs-tools/conf.d/resume
  update-initramfs -u -k "$k"
  test -s "/boot/initrd.img-$k"
  dpkg-query -W linux-image-virtual bubblewrap python3
')
trap 'docker rm "$vm" >/dev/null' EXIT
docker start -a "$vm"
test "$(docker inspect "$vm" --format '{{.State.ExitCode}}')" = 0
extract() {
  docker export "$1" | tar --no-same-owner --no-same-permissions --exclude='dev/*' -xf - -C "$2"
}
extract "$vm" "$root"
mkdir -p "$root/guest" "$root/images" "$root/work"
cp -r xtask/src/ci/linux "$root/guest/"
cp -r "$1/." "$root/work"
for image in \
  ubuntu=ubuntu@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd \
  debian=debian@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 \
  arch=archlinux@sha256:2ae190ae22928877ca9c8c3b6f4843db3462597fea2c376958402e05715f731c \
  alpine=alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
do
  os=${image%%=*}
  ref=${image#*=}
  echo "$os $ref" | tee -a target/distro/images
  docker pull --platform linux/amd64 "$ref"
  test "$(docker image inspect "$ref" --format '{{.Architecture}}')" = amd64
  id=$(docker create --platform linux/amd64 --entrypoint /bin/sh "$ref")
  mkdir "$root/images/$os"
  extract "$id" "$root/images/$os"
  docker rm "$id"
done
set -- "$root"/boot/vmlinuz-*
test "$#" = 1
kernel=$1
initrd=${kernel/vmlinuz-/initrd.img-}
sha256sum "$kernel" "$initrd" | sed "s|$root/||" > target/distro/boot
chmod +x "$root/guest/linux/guest.sh"
disk=$work/guest.ext4
truncate -s 9G "$disk"
mkfs.ext4 -q -F -m 0 -d "$root" "$disk"
df -h "$work"
# 只给此普通用户进程 kvm 组，保持设备权限及运行器内核策略不变。
id
ls -l /dev/kvm
sudo systemd-run --quiet --pipe --wait --collect --uid="$(id -u)" --gid="$(id -g)" \
  -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p SupplementaryGroups=kvm \
  -p PrivateNetwork=yes -p RuntimeMaxSec=45min /usr/bin/qemu-system-x86_64 \
  -nodefaults -no-reboot -display none -nic none -serial stdio \
  -accel kvm -cpu host -smp "$(nproc)" -m 6144 \
  -kernel "$kernel" -initrd "$initrd" -drive "file=$disk,format=raw,if=virtio" \
  -append "root=/dev/vda rw console=ttyS0 init=/guest/linux/guest.sh quiet panic=5" | tee "$work/console"
tr -d '\r' < "$work/console" > target/distro/console.log
debugfs -R 'rdump /work/results target/distro' "$disk"
grep -Fx 'CM_GUEST_PASS' target/distro/console.log
test "$(cat target/distro/results/status)" = ok
