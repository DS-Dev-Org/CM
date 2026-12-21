// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

mod upgrade;

use super::*;

struct Fixture {
    root: tempfile::TempDir,
    source: PathBuf,
    repo: PathBuf,
    integration: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let repo = root.path().join("target/upstream/codex");
        let integration = root.path().join("integration/codex");
        fs::create_dir_all(&source)?;
        fs::create_dir_all(&integration)?;
        fs::write(integration.join("series"), "")?;
        fs::write(
            integration.join("EXCEPTIONS.md"),
            "| 补丁 | 文件 | 起始行 | 原因 |\n| --- | --- | --- | --- |\n",
        )?;
        git(&source, ["init", "--quiet"])?;
        release_inputs(&source)?;
        fs::write(source.join("first.rs"), "fn first() {}\n")?;
        fs::write(source.join("second.rs"), "fn second() {}\n")?;
        Self::commit(&source, "upstream")?;
        let fixture = Self {
            root,
            source,
            repo,
            integration,
        };
        fixture.pin("rust-v1.0.0")?;
        fixture.run("sync")?;
        Ok(fixture)
    }

    fn run(&self, action: &str) -> Result<()> {
        run(self.root.path(), action)
    }

    fn pin(&self, tag: &str) -> Result<()> {
        git(&self.source, ["tag", "-a", tag, "-m", tag])?;
        let commit = revision(&self.source, "HEAD")?.unwrap();
        let repository = serde_json::to_string(&self.source)?;
        fs::write(
            self.root.path().join("upstream.toml"),
            format!(
                "repository = {repository}\ntag = {tag:?}\ncommit = {commit:?}\nbranch = \"cm/integration\"\n"
            ),
        )?;
        Ok(())
    }

    fn commit(repo: &Path, title: &str) -> Result<()> {
        git(repo, ["add", "--all"])?;
        git(repo, ["commit", "--quiet", "-m", title])?;
        Ok(())
    }

    fn two_patches(&self) -> Result<()> {
        for name in ["first", "second"] {
            fs::write(
                self.repo.join(format!("{name}.rs")),
                format!("fn {name}() {{ cm_codex::{name}(); }}\n"),
            )?;
            Self::commit(&self.repo, name)?;
        }
        self.run("export")
    }

    fn patches(&self) -> Result<Vec<(String, Vec<u8>)>> {
        read_series(&self.integration)?
            .into_iter()
            .map(|name| {
                let bytes = fs::read(self.integration.join("patches").join(&name))?;
                Ok((name, bytes))
            })
            .collect()
    }
}

#[test]
fn exports_two_patches_reproducibly_and_applies_them_in_order() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.two_patches()?;
    let first = fixture.patches()?;
    fixture.run("export")?;
    assert_eq!(first, fixture.patches()?);
    fixture.run("check")?;
    let saved = fixture.repo.with_file_name("original");
    fs::rename(&fixture.repo, &saved)?;
    fixture.run("sync")?;
    for name in ["first.rs", "second.rs"] {
        assert_eq!(
            fs::read(saved.join(name))?,
            fs::read(fixture.repo.join(name))?
        );
    }
    assert!(revision(&fixture.repo, "refs/heads/cm/integration")?.is_some());
    Ok(())
}

#[test]
fn reports_the_second_patch_and_conflict_file() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.two_patches()?;
    fs::write(fixture.source.join("second.rs"), "fn new_upstream() {}\n")?;
    Fixture::commit(&fixture.source, "new upstream")?;
    fixture.pin("rust-v1.1.0")?;
    for action in ["sync", "check"] {
        let error = fixture.run(action).unwrap_err().to_string();
        assert!(error.contains("0002-second.patch"), "{error}");
        assert!(error.contains("second.rs"), "{error}");
    }
    assert!(fixture.repo.join(".git/rebase-apply").exists());
    Ok(())
}

#[test]
fn rejects_a_patch_whose_bytes_do_not_match_reexport() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.two_patches()?;
    let path = fixture.integration.join("patches/0001-first.patch");
    let bytes = fs::read_to_string(&path)?;
    let modified = bytes.replacen(&"0".repeat(40), &"1".repeat(40), 1);
    assert_ne!(bytes, modified);
    fs::write(path, modified)?;
    let error = fixture.run("check").unwrap_err().to_string();
    assert!(
        error.contains("重新导出后") && error.contains("0001-first.patch"),
        "{error}"
    );
    Ok(())
}

#[test]
fn requires_a_call_or_an_explicit_exception_for_each_hunk() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.repo.join("first.rs"),
        "fn first() { println!(\"old\"); } // cm_codex::first()\n",
    )?;
    Fixture::commit(&fixture.repo, "unlisted")?;
    fixture.run("export")?;
    let error = fixture.run("check").unwrap_err().to_string();
    assert!(error.contains("first.rs:1"), "{error}");
    let file = fixture.integration.join("EXCEPTIONS.md");
    let mut table = fs::read_to_string(&file)?;
    table.push_str("| 0001-unlisted.patch | first.rs | 1 | 夹具上游修正 |\n");
    fs::write(file, table)?;
    fixture.run("check")?;
    Ok(())
}

#[test]
fn accepts_a_whole_file_exception_only_for_the_cargo_lock() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.repo.join("codex-rs/Cargo.lock"), "version = 4\n")?;
    Fixture::commit(&fixture.repo, "lock")?;
    fixture.run("export")?;

    let file = fixture.integration.join("EXCEPTIONS.md");
    let mut table = fs::read_to_string(&file)?;
    table.push_str("| 0001-lock.patch | codex-rs/Cargo.lock | * | Cargo 生成的锁文件 |\n");
    fs::write(&file, &table)?;
    fixture.run("check")?;

    fs::write(file, table.replace("codex-rs/Cargo.lock", "first.rs"))?;
    let error = fixture.run("check").unwrap_err().to_string();
    assert!(error.contains("补丁例外起始行无效"), "{error}");
    Ok(())
}

fn release_inputs(source: &Path) -> Result<()> {
    fs::create_dir_all(source.join("codex-rs/.cargo"))?;
    fs::create_dir_all(source.join(".github/workflows"))?;
    fs::create_dir_all(source.join(".github/scripts"))?;
    fs::write(
        source.join("codex-rs/rust-toolchain.toml"),
        "[toolchain]\nchannel='1.2.3'\n",
    )?;
    fs::write(
        source.join("codex-rs/Cargo.toml"),
        "[profile.release]\nlto='thin'\ndebug=1\nstrip=false\ncodegen-units=8\nsplit-debuginfo='off'\n",
    )?;
    fs::write(
        source.join("codex-rs/.cargo/config.toml"),
        r#"[env]
CFLAGS_aarch64_pc_windows_msvc = "-DARM"
CFLAGS_x86_64_pc_windows_msvc = "-DX64"
[target.'cfg(all(windows, target_env = "msvc"))']
rustflags = ["-C", "link-arg=/STACK:8388608", "-C", "target-feature=+crt-static"]
[target.aarch64-pc-windows-msvc]
rustflags = ["-C", "link-arg=/STACK:8388608", "-C", "link-arg=/arm64hazardfree"]
"#,
    )?;
    fs::write(
        source.join(".github/scripts/install-musl-build-tools.sh"),
        r#"x86_64-unknown-linux-musl)
    arch="x86_64"
aarch64-unknown-linux-musl)
    arch="aarch64"
libcap_version="2.70"
libcap_sha256="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
if command -v "${arch}-linux-musl-gcc" >/dev/null; then
  musl_linker="$(command -v "${arch}-linux-musl-gcc")"
elif command -v musl-gcc >/dev/null; then
  musl_linker="$(command -v musl-gcc)"
fi
OPENSSL_CC="${musl_linker}" bash install-musl-openssl.sh
zig_target="${TARGET/-unknown-linux-musl/-linux-musl}"
runner_temp="${RUNNER_TEMP:-/tmp}"
tool_root="${runner_temp}/fixture-${TARGET}"
libcap_root="${tool_root}/libcap-${libcap_version}"
libcap_prefix="${libcap_root}/prefix"
libcap_pkgconfig_dir="${libcap_prefix}/lib/pkgconfig"
if [[ ! -f "${libcap_prefix}/lib/libcap.a" ]]; then
  make -C "${libcap_source_dir}/libcap" \
    CC="${musl_linker}" \
    AR=fixture-ar \
    RANLIB=fixture-ranlib
fi
sysroot=""
if command -v zig >/dev/null; then
  zig_bin="$(command -v zig)"
  cc="${tool_root}/zigcc"
  cxx="${tool_root}/zigcxx"
if [[ "\${arg}" == /usr/include || "\${arg}" == /usr/include/* ]]; then
  args+=("-idirafter" "\${arg}")
else
  args+=("-I" "\${arg}")
fi
-I/usr/include|-I/usr/include/*)
  args+=("-idirafter" "\${arg#-I}")
exec "${zig_bin}" cc -target "${zig_target}" "\${args[@]}" -fno-sanitize=undefined
if [[ "\${arg}" == /usr/include || "\${arg}" == /usr/include/* ]]; then
  args+=("-idirafter" "\${arg}")
else
  args+=("-I" "\${arg}")
fi
-I/usr/include/*|-I/usr/include)
  args+=("-idirafter" "\${arg#-I}")
exec "${zig_bin}" c++ -target "${zig_target}" "\${args[@]}" -fno-sanitize=undefined
  chmod +x "${cc}" "${cxx}"
  sysroot="$("${zig_bin}" cc -target "${zig_target}" -print-sysroot 2>/dev/null || true)"
else
  cc="${musl_linker}"
fi
if [[ -n "${sysroot}" && "${sysroot}" != "/" ]]; then
  echo "BORING_BSSL_SYSROOT=${sysroot}" >> "$GITHUB_ENV"
  boring_sysroot_var="BORING_BSSL_SYSROOT_${TARGET}"
  echo "${boring_sysroot_var}=${sysroot}" >> "$GITHUB_ENV"
fi
cflags="-pthread"
cxxflags="-pthread"
if [[ "${TARGET}" == "aarch64-unknown-linux-musl" ]]; then
    cflags="${cflags} -DARM"
    cxxflags="${cxxflags} -DARM"
fi
if [[ "${TARGET}" == "x86_64-unknown-linux-musl" && "${CODEX_MUSL_RELEASE_LINK_FLAGS:-}" == "1" ]]; then
    link_flags=(-Cllvm-args=--addrsig -Clink-arg=-fuse-ld=lld -Clink-arg=-Wl,--icf=safe,-z,pack-relative-relocs)
    echo "RUSTFLAGS=${RUSTFLAGS:+$RUSTFLAGS }${link_flags[*]}" >> "$GITHUB_ENV"
fi
# RUSTFLAGS 和 cargo_linker_var 出现在说明中，不构成额外赋值。
echo "CC=${cc}" >> "$GITHUB_ENV"
echo "TARGET_CC=${cc}" >> "$GITHUB_ENV"
target_cc_var="CC_${TARGET}"
echo "${target_cc_var}=${cc}" >> "$GITHUB_ENV"
echo "CXX=${cxx}" >> "$GITHUB_ENV"
echo "TARGET_CXX=${cxx}" >> "$GITHUB_ENV"
target_cxx_var="CXX_${TARGET}"
echo "${target_cxx_var}=${cxx}" >> "$GITHUB_ENV"
cargo_linker_var="CARGO_TARGET_${TARGET^^}_LINKER"
cargo_linker_var="${cargo_linker_var//-/_}"
echo "${cargo_linker_var}=${musl_linker}" >> "$GITHUB_ENV"
echo "CMAKE_C_COMPILER=${cc}" >> "$GITHUB_ENV"
echo "CMAKE_CXX_COMPILER=${cxx}" >> "$GITHUB_ENV"
echo "CMAKE_ARGS=-DCMAKE_HAVE_THREADS_LIBRARY=1" >> "$GITHUB_ENV"
echo "PKG_CONFIG_ALLOW_CROSS=1" >> "$GITHUB_ENV"
pkg_config_path="${libcap_pkgconfig_dir}"
if [[ -n "${PKG_CONFIG_PATH:-}" ]]; then
  pkg_config_path="${pkg_config_path}:${PKG_CONFIG_PATH}"
fi
echo "PKG_CONFIG_PATH=${pkg_config_path}" >> "$GITHUB_ENV"
pkg_config_path_var="PKG_CONFIG_PATH_${TARGET}"
echo "${pkg_config_path_var}=${libcap_pkgconfig_dir}" >> "$GITHUB_ENV"
pkg_config_libdir_var="PKG_CONFIG_LIBDIR_${TARGET}"
echo "${pkg_config_libdir_var}=${libcap_pkgconfig_dir}" >> "$GITHUB_ENV"
if [[ -n "${sysroot}" && "${sysroot}" != "/" ]]; then
  echo "PKG_CONFIG_SYSROOT_DIR=${sysroot}" >> "$GITHUB_ENV"
  pkg_config_sysroot_var="PKG_CONFIG_SYSROOT_DIR_${TARGET}"
  echo "${pkg_config_sysroot_var}=${sysroot}" >> "$GITHUB_ENV"
fi
"#,
    )?;
    for (file, systems) in [
        ("rust-release", &["apple-darwin", "unknown-linux-musl"][..]),
        ("rust-release-windows", &["pc-windows-msvc"][..]),
    ] {
        let mut matrix = String::from("matrix:\n        target:\n");
        let mut primary = String::new();
        let bins = "codex codex-code-mode-host codex-exec-server codex-responses-api-proxy";
        for system in systems {
            for arch in ["aarch64", "x86_64"] {
                let target = format!("{arch}-{system}");
                matrix.push_str(&format!("          - {target}\n"));
                let linux = system.contains("linux");
                let helper = if linux { " bwrap" } else { "" };
                primary.push_str(&format!(
                    "            target: {target}\n            bundle: primary\n            binaries: \"{bins}{helper}\"\n"
                ));
            }
        }
        let skip = if file == "rust-release" {
            "  if [[ \"$binary\" == \"bwrap\" ]]; then\n    continue\n  fi\n"
        } else {
            ""
        };
        let cargo = r#"
CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO: ${{ contains(matrix.target, 'apple-darwin') && 'packed' || 'off' }}
name: Install Zig
    version: 0.13.0
name: Install musl build tools
CODEX_MUSL_RELEASE_LINK_FLAGS: "1"
run: bash "${GITHUB_WORKSPACE}/.github/scripts/install-musl-build-tools.sh"
echo "AWS_LC_SYS_NO_JITTER_ENTROPY=1" >> "$GITHUB_ENV"
target_no_jitter="AWS_LC_SYS_NO_JITTER_ENTROPY_${{ matrix.target }}"
echo "${target_no_jitter}=2" >> "$GITHUB_ENV"
name: Build bwrap and export digest
cargo build --target "$target" --release --timings --bin bwrap
bwrap_path="target/${target}/release/bwrap"
strip --strip-debug --strip-unneeded "$bwrap_path"
digest="$(sha256sum "$bwrap_path" | awk '{print $1}')"
echo "CODEX_BWRAP_SHA256=${digest}" >> "$GITHUB_ENV"
name: Cargo build
if [[ "$target" == "x86_64-pc-windows-msvc" ]]; then
    export LIBSQLITE3_FLAGS=SQLITE_DISABLE_INTRINSIC
fi
build_args=()
for binary in ${{ matrix.binaries }}; do
@SKIP_BWRAP@  build_args+=(--bin "$binary")
done
STABLE_GIT_COMMIT="$(git rev-parse HEAD)"
cargo build --target "$target" --release --timings "${build_args[@]}"
"#;
        let cargo = cargo.replace("@SKIP_BWRAP@", skip);
        fs::write(
            source.join(format!(".github/workflows/{file}.yml")),
            format!("{matrix}        bundle: [primary]\n{primary}{cargo}"),
        )?;
    }
    Ok(())
}

#[test]
fn reports_pinned_release_inputs_and_profile_drift() -> Result<()> {
    let fixture = Fixture::new()?;
    let pin = Pin::load(fixture.root.path())?;
    let input = release::report(&fixture.repo, &pin)?;
    assert_eq!(input["commit"], pin.commit);
    assert_eq!(input["toolchain"]["channel"], "1.2.3");
    assert_eq!(input["profile_diff"], serde_json::json!([]));
    let targets = &input["targets"];
    let darwin = &targets["x86_64-apple-darwin"];
    assert_eq!(darwin["profile"]["split-debuginfo"], "packed");
    assert_eq!(
        darwin["split_debuginfo_source"],
        ".github/workflows/rust-release.yml"
    );
    let arm = &targets["aarch64-pc-windows-msvc"]["platform"];
    assert_eq!(arm["cfg_rustflags"][3], "target-feature=+crt-static");
    assert_eq!(arm["target_rustflags"][3], "link-arg=/arm64hazardfree");
    assert_eq!(arm["CFLAGS"], "-DARM");
    assert!(arm["LIBSQLITE3_FLAGS"].is_null());
    let x64 = &targets["x86_64-pc-windows-msvc"]["platform"];
    assert_eq!(x64["LIBSQLITE3_FLAGS"], "SQLITE_DISABLE_INTRINSIC");
    let host = &targets["x86_64-unknown-linux-musl"];
    assert_eq!(
        host["command"],
        concat!(
            "cargo build --target x86_64-unknown-linux-musl --release --timings --bin codex ",
            "--bin codex-code-mode-host --bin codex-exec-server --bin codex-responses-api-proxy"
        )
    );
    let linux = &host["platform"];
    assert_eq!(linux["rustflags"][1], "-Clink-arg=-fuse-ld=lld");
    let workflow = &linux["workflow_inputs"];
    assert_eq!(workflow["zig_version"], "0.13.0");
    assert_eq!(workflow["AWS_LC_SYS_NO_JITTER_ENTROPY"], "1");
    let aws = "AWS_LC_SYS_NO_JITTER_ENTROPY_x86_64_unknown_linux_musl";
    assert_eq!(workflow[aws], "2");
    let helper = &workflow["bwrap"];
    assert_eq!(
        helper["command"],
        "cargo build --target x86_64-unknown-linux-musl --release --timings --bin bwrap"
    );
    assert_eq!(
        helper["strip"],
        "strip --strip-debug --strip-unneeded target/x86_64-unknown-linux-musl/release/bwrap"
    );
    assert_eq!(
        helper["CODEX_BWRAP_SHA256"],
        "digest=\"$(sha256sum target/x86_64-unknown-linux-musl/release/bwrap | awk '{print $1}')\""
    );
    let native = &linux["native"];
    assert_eq!(native["CC"], "${tool_root}/zigcc");
    assert_eq!(native["CMAKE_C_COMPILER"], native["CC"]);
    assert_eq!(native["CMAKE_CXX_COMPILER"], native["CXX"]);
    assert_eq!(native["CMAKE_ARGS"], "-DCMAKE_HAVE_THREADS_LIBRARY=1");
    assert_eq!(native["CC_x86_64_unknown_linux_musl"], native["CC"]);
    assert_eq!(native["CXX_x86_64_unknown_linux_musl"], native["CXX"]);
    assert_eq!(native["OPENSSL_CC"], "${musl_linker}");
    assert_eq!(native["libcap_CC"], "${musl_linker}");
    let linker = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER";
    assert_eq!(native[linker], "${musl_linker}");
    assert_eq!(linux["linker_candidates"][0], "x86_64-linux-musl-gcc");
    let script = ".github/scripts/install-musl-build-tools.sh";
    assert_eq!(linux["source"], script);
    let deps = &native["dependencies"];
    assert_eq!(deps["source"], script);
    let libcap = &deps["libcap"];
    assert_eq!(libcap["version"], "2.70");
    assert_eq!(libcap["sha256"], "0123456789abcdef".repeat(4));
    assert_eq!(libcap["AR"], "fixture-ar");
    assert_eq!(libcap["RANLIB"], "fixture-ranlib");
    let missing = r#"! -f "${libcap_prefix}/lib/libcap.a""#;
    assert_eq!(libcap["build_when"], missing);
    assert_eq!(libcap["pkgconfig_dir"], "${libcap_prefix}/lib/pkgconfig");
    assert_eq!(deps["PKG_CONFIG_ALLOW_CROSS"], "1");
    let path = &deps["PKG_CONFIG_PATH"];
    assert_eq!(path["initial"], "${libcap_pkgconfig_dir}");
    assert_eq!(path["when"], r#"-n "${PKG_CONFIG_PATH:-}""#);
    assert_eq!(path["append"], "${pkg_config_path}:${PKG_CONFIG_PATH}");
    assert_eq!(path["export"], "${pkg_config_path}");
    assert!(deps["PKG_CONFIG_LIBDIR"].is_null());
    let rules = &native["zig_includes"];
    let when = "if command -v zig >/dev/null; then";
    assert_eq!(native["zig_when"], when);
    for compiler in ["zigcc", "zigcxx"] {
        let split = &rules[compiler]["-I path"];
        let host = r#"if [[ "\${arg}" == /usr/include || "\${arg}" == /usr/include/* ]]; then"#;
        assert_eq!(split["when"], host);
        assert_eq!(split["then"], r#"args+=("-idirafter" "\${arg}")"#);
        assert_eq!(split["else"], r#"args+=("-I" "\${arg}")"#);
        let joined = &rules[compiler]["-Ipath"];
        let rewrite = r#"args+=("-idirafter" "\${arg#-I}")"#;
        assert_eq!(joined["then"], rewrite);
    }
    let c = "-I/usr/include|-I/usr/include/*)";
    let cpp = "-I/usr/include/*|-I/usr/include)";
    assert_eq!(rules["zigcc"]["-Ipath"]["when"], c);
    assert_eq!(rules["zigcxx"]["-Ipath"]["when"], cpp);
    for arch in ["x86_64", "aarch64"] {
        let target = format!("{arch}-unknown-linux-musl");
        let deps = &targets[&target]["platform"]["native"]["dependencies"];
        let root = format!("${{runner_temp}}/fixture-{target}");
        assert_eq!(deps["tool_root"], root);
        assert_eq!(deps["sysroot_initial"], "");
        let probe = deps["sysroot_probe"].as_str().unwrap();
        let arg = format!("-target \"{arch}-linux-musl\" -print-sysroot");
        assert!(probe.contains(&arg));
        for name in ["PKG_CONFIG_PATH", "PKG_CONFIG_LIBDIR"] {
            let key = format!("{name}_{arch}_unknown_linux_musl");
            assert_eq!(deps[key], "${libcap_pkgconfig_dir}");
        }
        for name in ["BORING_BSSL_SYSROOT", "PKG_CONFIG_SYSROOT_DIR"] {
            let key = format!("{name}_{arch}_unknown_linux_musl");
            let guard = r#"-n "${sysroot}" && "${sysroot}" != "/""#;
            assert_eq!(deps[name]["when"], guard);
            assert_eq!(deps[name]["global"], "${sysroot}");
            assert_eq!(deps[name][key], "${sysroot}");
        }
    }
    let other = &targets["aarch64-unknown-linux-musl"]["platform"];
    assert_eq!(other["rustflags"], serde_json::json!([]));
    assert_eq!(other["CFLAGS"], "-pthread -DARM");
    assert_eq!(other["native"]["zig_target"], "aarch64-linux-musl");
    assert_eq!(
        other["native"]["zigcxx"],
        r#"exec "${zig_bin}" c++ -target "aarch64-linux-musl" "\${args[@]}" -fno-sanitize=undefined"#
    );

    let path = fixture.repo.join("codex-rs/Cargo.toml");
    let changed = fs::read_to_string(&path)?.replace("lto='thin'", "lto=false");
    fs::write(&path, changed)?;
    Fixture::commit(&fixture.repo, "profile drift")?;
    let report = release::report(&fixture.repo, &pin)?;
    assert_eq!(
        report["profile_diff"],
        serde_json::json!([{
            "source": "codex-rs/Cargo.toml", "field": "profile.release.lto",
            "pinned": "thin", "patched": false
        }])
    );
    let error = release::check(&fixture.repo, &pin).unwrap_err();
    assert!(error.to_string().contains("profile.release.lto"));
    Ok(())
}
