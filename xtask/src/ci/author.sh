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
if cargo cm test > negative.log 2>&1; then exit 1; fi
test -s mock-ran
grep -Fq 'hello, cm' negative.log
grep -Fq 'wrong' negative.log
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
grep -Fq '"version":"0.1.0"' installed.json
sed -i 's/^version = "0.1.0"/version = "0.1.1"/' Cargo.toml mod.toml
sed -i 's/hello, {}/hi, {}/' src/lib.rs
cargo cm pack
updated=./hello-0.1.1-linux-x64.cmod
sha256sum "$updated"
if cm mod install "$updated" --json > rejected.json; then exit 1; fi
grep -Fq '"code":"installation_conflict"' rejected.json
grep -Fq '"already_native_executed":false' rejected.json
cm mod list --json > unchanged.json
cmp installed.json unchanged.json
cm mod remove hello --json
cm mod install "$updated" --json
cm mod list --json > updated.json
grep -Fq '"version":"0.1.1"' updated.json
grep -Fq '"greet"' updated.json
grep -Fq '"enabled":true' updated.json
grep -Fq '"tier":"unlisted"' updated.json
cm mod list > updated.txt
cat updated.txt
grep -Fx 'hello 0.1.1  unlisted  enabled' updated.txt
echo 'CM author acceptance passed'
