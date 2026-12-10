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
    fs::create_dir(fixture.repo.join("codex-rs"))?;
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
