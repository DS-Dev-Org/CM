#!/usr/bin/env bash
set -euo pipefail

rust_host=$1
shift
if [[ ${CM_TEST_COLD:-} == true ]]; then
  export CARGO_HOME="${RUNNER_TEMP:?}/cm-cold-cargo"
  if [[ ${RUNNER_OS:-} == Windows ]]; then
    export CARGO_HOME=C:/cmc-cold CARGO_NET_GIT_FETCH_WITH_CLI=true
    printf '%s\n' "CARGO_NET_GIT_FETCH_WITH_CLI=true" >> "$GITHUB_ENV"
  fi
  # 默认入口和分库试点都在工具安装前复查实际目录。发现旧输入时保留原件并停止。
  for input in "$CARGO_HOME" target/ci-sccache target/ci-workspace target/upstream; do
    if [[ -L $input || -e $input ]]; then
      [[ ! -L $input && -d $input ]] || exit 1
      (shopt -s dotglob nullglob; entries=("$input"/*); (( ${#entries[@]} == 0 ))) || {
        echo "cold input not empty: $input" >&2
        exit 1
      }
    fi
  done
  echo 'CM cold input verified empty: cargo, sccache, workspace, upstream'
  printf '%s\n' "CARGO_HOME=$CARGO_HOME" >> "$GITHUB_ENV"
elif [[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Windows ]]; then
  export CARGO_HOME=C:/cmc CARGO_NET_GIT_FETCH_WITH_CLI=true
  printf '%s\n' "CARGO_HOME=$CARGO_HOME" "CARGO_NET_GIT_FETCH_WITH_CLI=true" >> "$GITHUB_ENV"
fi
if [[ ${AUDITWHEEL_POLICY:-} == manylinux_2_28 ]]; then
  # openssl-src 的 Configure 和 Unix Makefile 模板都需要 Perl 模块。
  if ! rpm -q alsa-lib-devel libcap-devel make zstd >/dev/null ||
     ! perl -MFindBin -MIPC::Cmd -MTime::Piece -e 1 2>/dev/null; then
    dnf install -y alsa-lib-devel libcap-devel make zstd 'perl(FindBin)' 'perl(IPC::Cmd)' 'perl(Time::Piece)'
  fi
  if [[ ${CM_CI_UID:-0} != 0 ]]; then
    command -v runuser >/dev/null || dnf install -y util-linux
    command -v useradd >/dev/null || dnf install -y shadow-utils
    cm_uid=$CM_CI_UID
    cm_gid=$CM_CI_GID
    unset CM_CI_UID CM_CI_GID
    cm_scratch="$(mktemp -d)"
    chown "$cm_uid:$cm_gid" "$cm_scratch"
    getent group "$cm_gid" >/dev/null || groupadd --gid "$cm_gid" cm-build
    useradd --non-unique --uid "$cm_uid" --gid "$cm_gid" --home-dir "$cm_scratch" --no-create-home cm-build
    exec runuser -u cm-build -- bash "$0" "$rust_host" "$@"
  fi
  export PATH="/opt/python/cp312-cp312/bin:$PATH"
  if ! command -v rustup >/dev/null; then
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain none
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
  fi
fi

rustup set default-host "$rust_host"
rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" --profile minimal
if [[ -n ${GITHUB_PATH:-} && ${AUDITWHEEL_POLICY:-} == manylinux_2_28 ]]; then
  printf '%s\n' "/opt/python/cp312-cp312/bin" "${CARGO_HOME:-$HOME/.cargo}/bin" >> "$GITHUB_PATH"
fi
exec "$@"
