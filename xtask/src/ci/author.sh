#!/bin/sh
# 在全新 Rust 容器内从同一候选的源码安装工具，最后才引入已校验的 Host。
set -eu
umask 077
export HOME=/tmp/author CARGO_HOME=/tmp/author/.cargo CODEX_HOME=/tmp/author/.codex
export PATH="$CARGO_HOME/bin:$PATH" CM_SDK_PATH=/src/crates/codex-modloader
export CARGO_TARGET_DIR="$HOME/target" CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
. /src/xtask/src/ci/jobs.sh
mkdir -p "$HOME" "$CODEX_HOME"
cd "$HOME"
set -x
rustc --version
cargo install --locked --debug --path /src/crates/cargo-cm
cargo cm new hello
cd hello
if command -v cargo-nextest; then exit 1; fi
cp src/lib.rs original.rs
sed -i '/let host = MockHost::new();/a\        std::fs::write("mock-ran", "yes").unwrap();' src/lib.rs
cargo cm test
test -s mock-ran
rm mock-ran
sed -i 's/hello, cm/wrong/' src/lib.rs
if cargo cm test; then exit 1; fi
test -s mock-ran
mv original.rs src/lib.rs
cargo cm pack
sha256sum hello-0.1.0-linux-x64.cmod
cp /host/cm "$CARGO_HOME/bin/cm"
sha256sum "$CARGO_HOME/bin/cm"
cm mod install ./hello-0.1.0-linux-x64.cmod --json
cm mod list --json > installed.json
cat installed.json
grep -q '"hello"' installed.json
grep -q '"greet"' installed.json
echo 'CM author acceptance passed'
