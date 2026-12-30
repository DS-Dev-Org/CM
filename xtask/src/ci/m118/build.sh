#!/usr/bin/env bash
# 只在两台同架构的 Ubuntu 26.04 托管机运行，不编译或安装 Codex Host。
set -euo pipefail
test "$(uname -m)" = "$CM_ARCH"
root="$PWD/target/m118"
out="$root/results"
tool=tests/mods/example-tool
mkdir -p "$out/formatted" "$root/glibc" "$root/musl" "$root/fixture/debug"
version=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
rustup toolchain install "$version" --profile minimal --component rustfmt
rustc -vV > "$out/rust-gnu.txt"
for source in benchmarks/native/pipe.rs crates/cm-runtime/examples/m118*.rs "$tool"/examples/m118*.rs; do
  cp "$source" "$out/formatted/"
done
rustfmt --edition 2024 --config skip_children=true "$out"/formatted/*.rs
cargo build --locked --release -p cm-runtime --example m118_prepare --example m118
cargo build --locked --release --manifest-path "$tool/Cargo.toml" --lib --examples --target-dir "$root/gnu"
cp "$root/gnu/release/libexample_tool.so" "$root/glibc/"
cp "$root/gnu/release/examples/"m118_{abi,program} "$root/glibc/"
cp "$root/glibc/libexample_tool.so" "$root/fixture/debug/"

# 在独立的原生 musl 工具链中构建同源夹具。运行阶段回到 Ubuntu，只用本轮提取的加载器和依赖。
image="rust:$version-alpine@sha256:606fd313a0f49743ee2a7bd49a0914bab7deedb12791f3a846a34a4711db7ed2"
docker pull "$image"
docker image inspect "$image" --format '{{.Id}} {{.Architecture}} {{join .RepoDigests ","}}' > "$out/alpine-image.txt"
docker run --rm --volume "$PWD:/src:ro" --volume "$root/musl:/out" --workdir /src \
  -e CM_ARCH -e CARGO_BUILD_JOBS -e CARGO_TARGET_DIR=/tmp/cm-target "$image" sh -eu -c '
    test "$(uname -m)" = "$CM_ARCH"
    target="$CM_ARCH-unknown-linux-musl"
    rustc -vV
    RUSTFLAGS="-C target-feature=-crt-static" cargo build --target "$target" --locked --release \
      --lib --examples --manifest-path tests/mods/example-tool/Cargo.toml
    bin="$CARGO_TARGET_DIR/$target/release"
    cp "$bin/libexample_tool.so" "$bin/examples/m118_abi" "$bin/examples/m118_program" /out/
    cp -L "/lib/ld-musl-$CM_ARCH.so.1" /out/ld-musl.so
    cp -L /usr/lib/libgcc_s.so.1 /out/
  ' > "$out/rust-musl.txt"
grep -F "host: $CM_ARCH-unknown-linux-musl" "$out/rust-musl.txt"
"$root/musl/ld-musl.so" 2> "$out/musl.txt" || test "$?" -eq 1
grep 'musl libc' "$out/musl.txt"
for file in target/release/examples/m118 "$root"/{glibc,musl}/*; do
  name="$(basename "$(dirname "$file")")-$(basename "$file")"
  readelf -hldV "$file" > "$out/$name.elf"
  case "$file" in
    */musl/*)
      if grep -Eq 'libc\.so\.6|ld-linux' "$out/$name.elf"; then exit 1; fi
      case "$file" in */m118_*) grep -F 'ld-musl-' "$out/$name.elf";; esac ;;
    *) grep -Fq 'libc.so.6' "$out/$name.elf" ;;
  esac
  sha256sum "$file" >> "$out/sha256.txt"
done
python3 -I -B xtask/src/ci/m118/providers.py
