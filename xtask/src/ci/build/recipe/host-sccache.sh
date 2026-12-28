#!/bin/sh
# sccache 0.21.0 会移除 SOURCE_DATE_EPOCH。资源宏在使用方的 rustc 进程里读取它。
set -eu
for arg in "$@"; do
    case "$arg" in
        rust_embed=*|--extern=rust_embed=*)
            : "${SOURCE_DATE_EPOCH:?missing pinned epoch}"
            exec "$@"
            ;;
    esac
done
exec "${CM_HOST_SCCACHE:?missing sccache}" "$@"
