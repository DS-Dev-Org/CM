#!/usr/bin/env bash
# 两路各自生成与实际测试目标一致的双版本翻译包、故障和终端测试输入。
set -euo pipefail
source xtask/src/ci/author_toolchain.sh target/cases
python=python3
export CM_AUTHOR_BIN=$tool/cargo-cm
if test "$RUNNER_OS" = Windows; then
  python=python
  export CM_AUTHOR_BIN="$(cygpath -m "$tool/cargo-cm.exe")"
  # 与平台保护回归相同，避免测试程序从 RUNNER~1 短路径绑定安装身份。
  work="$(cygpath -m "$PWD/target/case-temp")"
  mkdir "$work"
  export TEMP="$work" TMP="$work" TMPDIR="$work" CARGO_TARGET_DIR="$work/build"
fi
export CM_HOST_FIXTURES_DIR=$work/fixtures
export CM_TEST_MODS_TARGET_DIR=$CARGO_TARGET_DIR/$CM_TARGET
"$python" -X utf8 -I -B - "$work" "$out" "$CM_TARGET" <<'PY'
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path("integration/codex/tests").resolve()))
from macos.translation import packages
for path in packages(Path.cwd(), Path(sys.argv[1]), sys.argv[3]):
    shutil.copyfile(path, Path(sys.argv[2]) / path.name)
PY
mkdir -p crates/cm-runtime/examples
test ! -e crates/cm-runtime/examples/print_capabilities.rs
echo 'fn main() { println!("{}", serde_json::to_string(&cm_runtime::ext::capabilities()).unwrap()); }' > crates/cm-runtime/examples/print_capabilities.rs
# 从测试 mod 目录读取 tests/mods/.cargo 中的 MSVC 静态 CRT 配置。
(cd tests/mods/example-tool && cargo build --locked --target "$CM_TARGET" --lib)
cargo run --quiet --locked --target "$CM_TARGET" -p cm-runtime --features shared-host --example print_capabilities > "$out/capabilities.json"
cargo test --locked --target "$CM_TARGET" -p cm-runtime --test ext_tools --test ext_model_io \
  --test ext_model_request -- three_mod_host_fixture translation_preserves_history_and_attributes_both_layers \
  project_request_and_terminal_budget_fixture --nocapture
cd "$work/fixtures"
test -f cm-runtime.toml
for mod in translator writer budget project supplement; do
  test -n "$(find model-io -name "$mod-*.cmod")"
done
test -n "$(find . -name "faulty-*.cmod")"
tar -czf "$out/fixtures.tar.gz" .
cd "$out"
if test "$RUNNER_OS" = Windows; then
  sha256sum *.cmod fixtures.tar.gz capabilities.json > sha256
else
  shasum -a 256 *.cmod fixtures.tar.gz capabilities.json > sha256
fi
cat sha256
