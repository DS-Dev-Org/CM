#!/usr/bin/env bash
# 输入与输出都在本次作业的临时目录。Linux 的作者进程与安装入口分别使用各自的目标。
set -euo pipefail
source xtask/src/ci/author_toolchain.sh target/package-cases
case "$1" in
  pack)
    case "$CM_TARGET" in
      aarch64-pc-windows-msvc) name=meter ;;
      x86_64-pc-windows-msvc|x86_64-unknown-linux-musl) name=relay ;;
      *) exit 1 ;;
    esac
    (
      cd "$work"
      cargo cm new "$name"
      cd "$name"
      sed -i 's/^version = "0[.]1[.]0"/version = "1.0.0"/' Cargo.toml mod.toml
      cargo cm pack
      set -- ./*.cmod
      test "$#" -eq 1
      cargo cm check "$1"
      cp "$1" "$out/"
    )
    if test "$RUNNER_OS" = Linux; then
      cp -R xtask/src/ci/fixtures/package-cases/ink "$work/"
      (
        cd "$work/ink"
        cargo cm pack
        cargo cm check ink-1.0.0-any.cmod
        cp ink-1.0.0-any.cmod "$out/"
      )
    fi
    ;;
  install)
    cargo build --locked -p cm-cli --example package-case --target "$CM_TARGET"
    exe="$work/build/$CM_TARGET/debug/examples/package-case"
    if test "$RUNNER_OS" = Windows; then
      python xtask/src/ci/package_cases.py install "$(cygpath -m "$exe.exe")"
    else
      python3 xtask/src/ci/package_cases.py install "$exe"
    fi
    ;;
  *) exit 1 ;;
esac
