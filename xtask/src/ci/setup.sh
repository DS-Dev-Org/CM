#!/usr/bin/env bash
set -euo pipefail

rust_host=$1
shift
if [[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_OS:-} == Windows ]]; then
  export CARGO_HOME=C:/cmc CARGO_NET_GIT_FETCH_WITH_CLI=true
  printf '%s\n' "CARGO_HOME=$CARGO_HOME" "CARGO_NET_GIT_FETCH_WITH_CLI=true" >> "$GITHUB_ENV"
fi
if [[ ${AUDITWHEEL_POLICY:-} == manylinux_2_28 ]]; then
  if ! rpm -q alsa-lib-devel libcap-devel >/dev/null; then
    dnf install -y alsa-lib-devel libcap-devel
  fi
  if [[ -n ${CM_CI_UID:-} ]]; then
    command -v setpriv >/dev/null || dnf install -y util-linux
    cm_uid=$CM_CI_UID
    cm_gid=$CM_CI_GID
    unset CM_CI_UID CM_CI_GID
    cm_scratch="$(mktemp -d)"
    chown "$cm_uid:$cm_gid" "$cm_scratch"
    export CARGO_HOME="$cm_scratch/cargo" RUSTUP_HOME="$cm_scratch/rustup" GIT_CONFIG_GLOBAL=/dev/null
    exec setpriv --reuid "$cm_uid" --regid "$cm_gid" --clear-groups bash "$0" "$rust_host" "$@"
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
