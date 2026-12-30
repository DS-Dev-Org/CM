#!/usr/bin/env bash
# 两端都在原生 GNU runner 上准备旧包。候选管理程序静态链接 musl。
source xtask/src/ci/author_toolchain.sh target/gnu-migration
old=8012498d73ac25bd597c7eef3d9c32a545d899bb
git merge-base --is-ancestor "$old" HEAD
printf '%s\n' "$old" > "$out/gnu-source"
mkdir "$work/old"
git archive "$old" | tar -x -C "$work/old"
(
  cd "$work/old"
  export CARGO_TARGET_DIR="$work/old-build"
  cargo build --locked -p cargo-cm
  export PATH="$CARGO_TARGET_DIR/debug:$PATH"
  test "$(command -v cargo-cm)" = "$CARGO_TARGET_DIR/debug/cargo-cm"
  cd examples/mods/translate
  # 只在临时副本为示例声明文件状态，加入不得出现在诊断中的自由文本。
  sed -i '/^\[compat\]$/a required_capabilities = ["state.files.v1"]' mod.toml
  sed -i 's/^release_notes = .*/release_notes = "private-origin-marker"/' mod.toml
  cat >> mod.toml <<'END'

[state]
owner = "translate"
schema = "notes"
version = 1
preserve = true
END
  cargo cm pack
  mv ./*.cmod "$work/gnu.cmod"
)
(
  cd "$work/old/examples/mods/translate"
  cargo cm pack
  cargo cm check ./*.cmod
  mv ./*.cmod "$work/rebuilt.cmod"
)
cp -R xtask/src/ci/fixtures/package-cases/ink "$work/"
(cd "$work/ink" && cargo cm pack)
args=()
if [[ "${1:-}" == --rollback ]]; then
  prior=2e52a6c7ebc95b2bb1191831d6b21deb8b658c00
  git merge-base --is-ancestor "$prior" HEAD
  echo "$prior" > "$out/prior-source"
  mkdir "$work/previous"
  git archive "$prior" | tar -x -C "$work/previous"
  (cd "$work/previous" && CARGO_TARGET_DIR="$work/prior-build" cargo build --locked \
    -p cm-cli --example package-case --features gnu-migration --target "$CM_HOST")
  gnu="$work/prior-build/$CM_HOST/debug/examples/package-case"
  cargo build --locked -p cm-cli --example package-case --features gnu-migration,shared-host --target "$CM_TARGET"
  args+=("$root/target/musl/bin")
else
  cargo build --locked -p cm-cli --example package-case --features gnu-migration \
    --target "$CM_HOST" --target "$CM_TARGET"
  gnu="$CARGO_TARGET_DIR/$CM_HOST/debug/examples/package-case"
fi
musl="$CARGO_TARGET_DIR/$CM_TARGET/debug/examples/package-case"
readelf -Whld "$gnu" > "$out/gnu-elf"
readelf -Whld "$musl" > "$out/musl-elf"
grep -F INTERP "$out/gnu-elf"
if grep -E 'INTERP|NEEDED' "$out/musl-elf"; then exit 1; fi
python3 -B xtask/src/ci/gnu_migration.py "$work" "$gnu" "$musl" "${args[@]}"
if (( ${#args[@]} )); then exit 0; fi
for name in translate tool-concurrency turn-budget; do
  (
    cd "$root/examples/mods/$name"
    cargo cm test
    cargo cm pack
    set -- ./*.cmod
    test "$#" -eq 1
    cargo cm check "$1"
    sha256sum "$1" >> "$out/examples.sha256"
  )
done
echo "GNU migration passed $CM_TARGET"
