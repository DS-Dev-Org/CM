// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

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
rustflags = ["crt"]
[target.aarch64-pc-windows-msvc]
rustflags = ["arm"]
"#,
    )?;
    fs::write(
        source.join(".github/scripts/install-musl-build-tools.sh"),
        r#"x86_64-unknown-linux-musl)
    arch="x86_64"
aarch64-unknown-linux-musl)
    arch="aarch64"
if command -v "${arch}-linux-musl-gcc" >/dev/null; then
elif command -v musl-gcc >/dev/null; then
cflags="-pthread"
cxxflags="-pthread"
if [[ "${TARGET}" == "aarch64-unknown-linux-musl" ]]; then
    cflags="${cflags} -DARM"
    cxxflags="${cxxflags} -DARM"
fi
if [[ "${TARGET}" == "x86_64-unknown-linux-musl" && "${CODEX_MUSL_RELEASE_LINK_FLAGS:-}" == "1" ]]; then
    link_flags=(-Clink-arg=target)
fi
"#,
    )?;
    for (file, systems) in [
        ("rust-release", &["apple-darwin", "unknown-linux-musl"][..]),
        ("rust-release-windows", &["pc-windows-msvc"][..]),
    ] {
        let mut matrix = String::from("matrix:\n        target:\n");
        let mut primary = String::new();
        for system in systems {
            for arch in ["aarch64", "x86_64"] {
                let target = format!("{arch}-{system}");
                matrix.push_str(&format!("          - {target}\n"));
                primary.push_str(&format!(
                    "            target: {target}\n            bundle: primary\n            binaries: \"codex\"\n"
                ));
            }
        }
        let cargo = r#"
CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO: ${{ contains(matrix.target, 'apple-darwin') && 'packed' || 'off' }}
CODEX_MUSL_RELEASE_LINK_FLAGS: "1"
if [[ "$target" == "x86_64-pc-windows-msvc" ]]; then
    export LIBSQLITE3_FLAGS=SQLITE_DISABLE_INTRINSIC
fi
STABLE_GIT_COMMIT="$(git rev-parse HEAD)"
cargo build --target "$target" --release --timings "${build_args[@]}"
"#;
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
    assert_eq!(arm["cfg_rustflags"][0], "crt");
    assert_eq!(arm["target_rustflags"][0], "arm");
    assert_eq!(arm["CFLAGS"], "-DARM");
    assert!(arm["LIBSQLITE3_FLAGS"].is_null());
    let linux = &targets["x86_64-unknown-linux-musl"]["platform"];
    assert_eq!(linux["rustflags"][0], "-Clink-arg=target");
    let script = ".github/scripts/install-musl-build-tools.sh";
    assert_eq!(linux["source"], script);
    let other = &targets["aarch64-unknown-linux-musl"]["platform"];
    assert_eq!(other["rustflags"], serde_json::json!([]));
    assert_eq!(other["CFLAGS"], "-pthread -DARM");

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
