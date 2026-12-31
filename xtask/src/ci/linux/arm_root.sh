#!/usr/bin/env bash
# 构建原生用户空间。只在发行版根内安装系统 bwrap，运行器策略与加载器保持原样。
set -euo pipefail
os=$1
dir=$2
test "$RUNNER_OS/$RUNNER_ARCH/$(uname -m)" = Linux/ARM64/aarch64
test "$(id -u)" != 0
mkdir -p "$dir/root" "$dir/probe/private"
case "$os" in
  ubuntu|debian)
    image=ubuntu@sha256:a8417def3fc37c2d8cf513fe69ef871d415a45a27847779fae461c5047710edd
    if test "$os" = debian; then image=debian@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979; fi
    install='apt-get update -qq && apt-get install -y --no-install-recommends bubblewrap && dpkg-query -W bubblewrap'
    ;;
  alpine)
    image=alpine@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
    install='apk add --no-cache bubblewrap && apk info -v bubblewrap'
    ;;
  arch)
    key=68B3537F39A313B3E574D06777193F152BDBE6A6
    export GNUPGHOME="$dir/gpg"
    mkdir -m 700 "$GNUPGHOME"
    curl -fsSL --retry 2 "https://keyserver.ubuntu.com/pks/lookup?op=get&search=0x$key" -o "$dir/key"
    gpg --batch --import "$dir/key"
    gpg --batch --export "$key" > "$dir/signing.gpg"
    test -s "$dir/signing.gpg"
    file=ArchLinuxARM-aarch64-latest.tar.gz
    for base in http://os.archlinuxarm.org/os; do
      if curl -fsSL --max-time 40 "$base/$file.sig" -o "$dir/sig" &&
         curl -fsSL --max-time 420 "$base/$file" -o "$dir/arch.tar.gz" &&
         gpgv --keyring "$dir/signing.gpg" "$dir/sig" "$dir/arch.tar.gz"; then
        sha256sum "$dir/arch.tar.gz" | cut -d' ' -f1 > "$dir/arch.sha256"
        break
      fi
    done
    test -s "$dir/arch.sha256"
    grep -Fx '42a4eeaa038994ffd31fa173256ef2f0ef511358eeb41b9ea1f8626391b9b319' "$dir/arch.sha256"
    # 容器内的 pacman 下载进程无法启用 Landlock。预取后双重验签，保留 pacman 的安装检查。
    pkg=bubblewrap-0.13.1-1-aarch64.pkg.tar.xz
    mkdir "$dir/offline"
    for item in "$pkg" "$pkg.sig"; do
      curl -fsSL --retry 2 "http://mirror.archlinuxarm.org/aarch64/extra/$item" -o "$dir/offline/$item"
    done
    gpgv --keyring "$dir/signing.gpg" "$dir/offline/$pkg.sig" "$dir/offline/$pkg"
    sha256sum "$dir/offline/$pkg" | cut -d' ' -f1 > "$dir/bubblewrap.sha256"
    grep -Fx 'd00ed77381839a07ba254c096242466c46aebe93e4f411842baf72fb24da5329' "$dir/bubblewrap.sha256"
    image=$(docker import --platform linux/arm64 "$dir/arch.tar.gz")
    install='pacman-key --init && pacman-key --populate archlinuxarm && pacman -U --noconfirm /tmp/*.pkg.tar.xz && pacman -Q bubblewrap'
    ;;
  *) exit 1 ;;
esac
if test "$os" != arch; then docker pull --platform linux/arm64 "$image"; fi
test "$(docker image inspect --format '{{.Architecture}}' "$image")" = arm64
echo "$image" | tee "$dir/image"
id=$(docker create --platform linux/arm64 --entrypoint /bin/sh "$image" -ec "$install")
trap 'docker rm "$id" >/dev/null' EXIT
if test "$os" = arch; then docker cp "$dir/offline/." "$id:/tmp/"; fi
docker start -a "$id"
test "$(docker inspect -f '{{.State.ExitCode}}' "$id")" = 0
docker export "$id" | tar --no-same-owner --no-same-permissions --exclude='dev/*' -xf - -C "$dir/root"
test -f "$dir/root/usr/bin/bwrap"
sha256sum "$dir/root/usr/bin/bwrap" | cut -d' ' -f1 > "$dir/system.sha256"
