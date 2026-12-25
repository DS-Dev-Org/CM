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
if [[ ${RUNNER_OS:-} != macOS || ${GITHUB_REF:-} != refs/heads/ci-test ||
      ${6:-} != setup,compile || ${8:-} != sccache ]]; then
  exec "$@"
fi
"$@"
# 仅在验证分支按 actions/cache 6682284 的格式计量，归档不上传。
python3 -I - <<'PY'
import hashlib, json, os, pathlib, shutil, subprocess, tempfile

plan = json.loads(os.environ["CM_PLAN"])
cache = plan["cache"]
assert plan["purpose"] == "manual" and plan["reuse"] == "rebuild" and cache["write"] is False
assert plan["platform"] in ("macos-arm64", "macos-x64") and plan["worker"]["branch"] == "ci-test"
workspace = pathlib.Path(os.environ["GITHUB_WORKSPACE"])
deps = cache["deps"]["paths"].splitlines()
assert deps == ["~/.cargo/registry/index", "~/.cargo/registry/cache", "~/.cargo/git/db", "cm/target-xtask"]
assert cache["sccache"]["dir"] == "cm/target/ci-sccache"
tar = shutil.which("gtar") or shutil.which("tar")
flags = ["--delay-directory-restore"] if pathlib.Path(tar).name == "gtar" else []
for name, paths in [("sccache", [cache["sccache"]["dir"]]), ("deps", deps)]:
    sources = [workspace / pathlib.Path(p).expanduser() for p in paths]
    assert all(p.is_dir() and not p.is_symlink() and any(p.iterdir()) for p in sources)
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as temp:
        manifest = pathlib.Path(temp, "manifest.txt")
        manifest.write_text("\n".join(os.path.relpath(p, workspace) for p in sources))
        archive = pathlib.Path(temp, "cache.tzst")
        subprocess.run([tar, "--posix", "-cf", archive.name, "--exclude", archive.name,
                        "-P", "-C", workspace, "--files-from", manifest.name, *flags,
                        "--use-compress-program", "zstdmt"], cwd=temp, check=True)
        subprocess.run(["zstd", "-qt", archive], check=True)
        with archive.open("rb") as f:
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        print("CM-M0-04", plan["platform"], plan["source"]["sha"], name, archive.stat().st_size, digest, flush=True)
PY
