#!/usr/bin/env bash
# 在构建库生成实测所需的 musl 原生测试包。发行程序和首版 translate 由各自编译作业提供。
set -euo pipefail
test "$CM_TARGET" = "$(uname -m)-unknown-linux-musl"
source xtask/src/ci/author_toolchain.sh target/cases
export CM_AUTHOR_BIN=$tool/cargo-cm
python3 -I -B - "$work" "$out" "$CM_TARGET" <<'PY'
from pathlib import Path
import shutil
import sys

sys.path.insert(0, str(Path("integration/codex/tests").resolve()))
from macos.translation import packages

_, update = packages(Path.cwd(), Path(sys.argv[1]), sys.argv[3])
shutil.copyfile(update, Path(sys.argv[2]) / update.name)
PY
# 从候选的运行时提取能力列表，避免手录造成清单漂移。
mkdir -p crates/cm-runtime/examples
test ! -e crates/cm-runtime/examples/print_capabilities.rs
echo 'fn main() { println!("{}", serde_json::to_string(&cm_runtime::ext::capabilities()).unwrap()); }' > crates/cm-runtime/examples/print_capabilities.rs
docker run --rm --volume "$PWD:/src:ro" --volume "$out:/out" --workdir /src \
  -e CM_TARGET -e CARGO_TARGET_DIR=/tmp/cm-target -e CARGO_PROFILE_DEV_DEBUG=0 "$CM_TOOL_IMAGE" sh -eu -c '
    . ./xtask/src/ci/jobs.sh
    export RUSTFLAGS="-C target-feature=-crt-static"
    export CM_TEST_MODS_TARGET_DIR=$CARGO_TARGET_DIR/$CM_TARGET CM_HOST_FIXTURES_DIR=/tmp/fixtures
    cargo build --locked --target "$CM_TARGET" --manifest-path tests/mods/example-tool/Cargo.toml --lib
    cargo run --quiet --locked --target "$CM_TARGET" -p cm-runtime --features shared-host --example print_capabilities > /out/capabilities.json
    cargo test --locked --target "$CM_TARGET" -p cm-runtime --test ext_tools --test ext_model_io \
      --test ext_model_request -- three_mod_host_fixture translation_preserves_history_and_attributes_both_layers \
      project_request_and_terminal_budget_fixture --nocapture
    cd /tmp/fixtures
    test -f cm-runtime.toml
    for mod in translator writer budget project supplement; do
      test -n "$(find model-io -name "$mod-*.cmod")"
    done
    test -n "$(find . -name "faulty-*.cmod")"
    tar -czf /out/fixtures.tar.gz .
  '
cd "$out"
sha256sum *.cmod fixtures.tar.gz capabilities.json > sha256
cat sha256
