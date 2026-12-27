#!/usr/bin/env bash
set -euo pipefail

rust_host=$1
shift
if [[ ${CM_TEST_COLD:-} == true ]]; then
  previous_cargo_home=${CARGO_HOME:-}
  cold_job="${GITHUB_RUN_ID:?}/${GITHUB_RUN_ATTEMPT:?}/${GITHUB_JOB:?}"
  export CARGO_HOME="${RUNNER_TEMP:?}/cm-cold-cargo"
  if [[ ${RUNNER_OS:-} == Windows ]]; then
    export CARGO_HOME=C:/cmc-cold CARGO_NET_GIT_FETCH_WITH_CLI=true
    printf '%s\n' "CARGO_NET_GIT_FETCH_WITH_CLI=true" >> "$GITHUB_ENV"
  fi
  # 同一作业的 report 会再次调用 setup.sh。只有汇总可以沿用本次准备的目录。
  if [[ $# == 8 && $1 == cargo && $2 == xtask && $3 == ci && $5 == --stage &&
        $6 == report && $7 == --cache ]]; then
    [[ ${CM_COLD_PREPARED:-} == "$cold_job/$4/$8" && $previous_cargo_home == "$CARGO_HOME" ]] || {
      echo 'cold report missing matching setup' >&2
      exit 1
    }
  else
    for input in "$CARGO_HOME" target/ci-sccache target/ci-workspace target/upstream; do
      if [[ -L $input || -e $input ]]; then
        [[ ! -L $input && -d $input && -r $input && -x $input ]] || exit 1
        (shopt -s dotglob nullglob; entries=("$input"/*); (( ${#entries[@]} == 0 ))) || {
          echo "cold input not empty: $input" >&2
          exit 1
        }
      fi
    done
    echo 'CM cold input verified empty: cargo, sccache, workspace, upstream'
    printf 'CM_COLD_PREPARED=%s\n' "$cold_job/$4/$8" >> "$GITHUB_ENV"
  fi
  printf '%s\n' "CARGO_HOME=$CARGO_HOME" >> "$GITHUB_ENV"
elif [[ ${GITHUB_REF:-} == refs/heads/ci-test && ${GITHUB_JOB:-} == verify &&
        ${CM_PLAN:-} =~ '"purpose"'[[:space:]]*:[[:space:]]*'"manual"' &&
        ${CM_PLAN:-} =~ '"reuse"'[[:space:]]*:[[:space:]]*'"rebuild"' ]]; then
  # M1-14 独立验证分支。依赖归档已下载，隔离解包结果，不改变编译器后端。
  [[ $# == 8 && $1 == cargo && $2 == xtask && $3 == ci && $5 == --stage && $7 == --cache ]]
  home="${RUNNER_TEMP:?}/cm-cold-cargo"
  if [[ ${RUNNER_OS:-} == Windows ]]; then
    home=C:/cmc-cold
    export CARGO_NET_GIT_FETCH_WITH_CLI=true
    printf 'CARGO_NET_GIT_FETCH_WITH_CLI=true\n' >> "$GITHUB_ENV"
  fi
  if [[ $6 == report ]]; then
    [[ ${CARGO_HOME:-} == "$home" && ${CM_PROBE_RUN:-} == "${GITHUB_RUN_ID:?}" ]]
  else
    [[ $6 == setup || $6 == setup,compile ]]
    [[ $(pwd -P) == "$(cd "${GITHUB_WORKSPACE:?}/cm" && pwd -P)" ]]
    [[ ! -e "$home" && ! -L "$home" && ! -L target-xtask && ! -L target ]]
    mkdir "$home"
    if [[ -e target-xtask ]]; then
      mkdir -p target
      [[ -d target-xtask && ! -e target/ci-held-bootstrap && ! -L target/ci-held-bootstrap ]]
      mv target-xtask target/ci-held-bootstrap
    fi
    [[ ! -e target-xtask && ! -e "$home/registry" && ! -e "$home/git" ]]
    export CARGO_HOME="$home"
    printf 'CARGO_HOME=%s\nCM_PROBE_RUN=%s\n' "$home" "${GITHUB_RUN_ID:?}" >> "$GITHUB_ENV"
    echo "CM compiler-only probe: isolated cargo and bootstrap run=$GITHUB_RUN_ID cache=$8"
  fi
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
