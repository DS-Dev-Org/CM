// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde::Deserialize;

mod release;
mod rules;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MATERIALIZED: &str = "refs/cm/materialized";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    repository: String,
    tag: String,
    commit: String,
    branch: String,
}

impl Pin {
    fn load(root: &Path) -> Result<Self> {
        let pin: Self = toml::from_str(&fs::read_to_string(root.join("upstream.toml"))?)?;
        if pin.commit.len() != 40
            || !pin
                .commit
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !pin.tag.starts_with("rust-v")
            || pin.repository.is_empty()
            || pin.repository.starts_with('-')
        {
            return Err("upstream.toml 的 repository、tag 或 commit 无效".into());
        }
        git(root, ["check-ref-format", &pin.tag_ref()])?;
        git(root, ["check-ref-format", &pin.branch_ref()])?;
        Ok(pin)
    }

    fn tag_ref(&self) -> String {
        format!("refs/tags/{}", self.tag)
    }

    fn branch_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }
}

fn command(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo).args([
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.longpaths=true",
        "-c",
        "core.quotePath=false",
        "-c",
        "user.name=CM Integration",
        "-c",
        "user.email=cm-integration@users.noreply.github.com",
        "-c",
        "commit.gpgSign=false",
    ]);
    cmd
}

fn checked(output: Output, operation: &str) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(format!(
            "{operation} 失败\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn git(repo: &Path, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Vec<u8>> {
    let mut cmd = command(repo);
    cmd.args(args);
    let operation = format!("{cmd:?}");
    checked(cmd.output()?, &operation)
}

fn revision(repo: &Path, revision: &str) -> Result<Option<String>> {
    let output = command(repo)
        .args(["rev-parse", "--verify", "--quiet", revision])
        .output()?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8(checked(output, revision)?)?
            .trim()
            .to_owned(),
    ))
}

fn fetch_pin(repo: &Path, pin: &Pin) -> Result<()> {
    let tag = pin.tag_ref();
    let peeled = format!("{tag}^{{commit}}");
    if revision(repo, &peeled)?.as_deref() != Some(&pin.commit) {
        git(
            repo,
            [
                "fetch",
                "--depth=1",
                "--no-tags",
                &pin.repository,
                &format!("+{tag}:{tag}"),
            ],
        )?;
    }
    if revision(repo, &peeled)?.as_deref() != Some(&pin.commit) {
        return Err(format!("{} 指向的提交与 upstream.toml 不一致", pin.tag).into());
    }
    Ok(())
}

/// 集成分支的 HEAD 会随补丁重放变化，构建时间只取已锁定的上游提交。
pub(crate) fn pinned_epoch(root: &Path) -> Result<Option<u64>> {
    let repo = root.join("target/upstream/codex");
    // 只有独立 Cargo 夹具同时缺少集成清单、上游锁定文件和上游检出。
    if !root.join("upstream.toml").try_exists()?
        && !root.join("integration/codex/series").try_exists()?
        && !repo.join(".git").try_exists()?
    {
        return Ok(None);
    }
    let pin = Pin::load(root)?;
    let timestamp = git(
        &repo,
        [
            "--git-dir=.git",
            "--no-replace-objects",
            "show",
            "--no-patch",
            "--no-show-signature",
            "--format=%ct",
            &pin.commit,
            "--",
        ],
    )?;
    Ok(Some(std::str::from_utf8(&timestamp)?.trim().parse()?))
}

fn require_clean_checkout(repo: &Path) -> Result<()> {
    if !repo.join(".git").is_dir() {
        return Err(format!("{} 需要独立的 Git 检出", repo.display()).into());
    }
    if repo.join(".git/rebase-apply").exists() {
        return Err(format!("{} 有进行中的 git am，请先继续或中止", repo.display()).into());
    }
    if !git(repo, ["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Err(format!("{} 有未提交的改动", repo.display()).into());
    }
    Ok(())
}

fn read_series(integration: &Path) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for line in fs::read_to_string(integration.join("series"))?.lines() {
        let name = line.trim();
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        if !name.ends_with(".patch")
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
            || !seen.insert(name.to_owned())
            || !integration.join("patches").join(name).is_file()
        {
            return Err(format!("series 中的补丁名无效、重复或不存在 {name}").into());
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn apply_patches(repo: &Path, integration: &Path, series: &[String]) -> Result<()> {
    if series.is_empty() {
        return Ok(());
    }
    let output = command(repo)
        .args([
            "am",
            "--3way",
            "--no-gpg-sign",
            "--committer-date-is-author-date",
            "--",
        ])
        .args(
            series
                .iter()
                .map(|name| integration.join("patches").join(name)),
        )
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let current = fs::read_to_string(repo.join(".git/rebase-apply/next"))
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .and_then(|index| index.checked_sub(1))
        .and_then(|index| series.get(index))
        .map(String::as_str)
        .unwrap_or(&series[0]);
    let conflicts = git(repo, ["diff", "--name-only", "--diff-filter=U"])?;
    Err(format!(
        "应用 {current} 失败\n{}{}{}\n在 {} 处理冲突后运行 git am --continue，或运行 git am --abort",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&conflicts),
        repo.display(),
    ).into())
}

fn render(repo: &Path, base: &str, head: &str) -> Result<Vec<(String, Vec<u8>)>> {
    git(repo, ["merge-base", "--is-ancestor", base, head])?;
    let range = format!("{base}..{head}");
    if !git(repo, ["rev-list", "--merges", &range])?.is_empty() {
        return Err("集成分支含有 merge 提交，请先整理成线性提交".into());
    }
    let output = tempfile::tempdir()?;
    checked(
        command(repo)
            .args([
                "format-patch",
                "--zero-commit",
                "--no-signature",
                "--no-stat",
                "-N",
                "--no-renames",
                "--no-thread",
                "--no-cover-letter",
                "--full-index",
                "--subject-prefix=PATCH",
                "--suffix=.patch",
                "--start-number=1",
                "--output-directory",
            ])
            .arg(output.path())
            .arg(range)
            .output()?,
        "git format-patch",
    )?;
    let mut entries = fs::read_dir(output.path())?
        .map(|entry| Ok(entry?.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    entries
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .ok_or("补丁文件名不是 UTF-8")?;
            Ok((name.to_owned(), fs::read(path)?))
        })
        .collect()
}

fn record_head(repo: &Path, pin: &Pin) -> Result<()> {
    git(repo, ["update-ref", MATERIALIZED, &pin.branch_ref()])?;
    Ok(())
}

fn sync(repo: &Path, pin: &Pin, integration: &Path) -> Result<()> {
    let series = read_series(integration)?;
    if !repo.exists() {
        fs::create_dir(repo)?;
        git(repo, ["init", "--quiet"])?;
        git(repo, ["config", "--local", "core.autocrlf", "false"])?;
        git(repo, ["config", "--local", "core.longpaths", "true"])?;
    }
    require_clean_checkout(repo)?;
    let branch = pin.branch_ref();
    if let Some(head) = revision(repo, &branch)?
        && head != pin.commit
        && Some(head) != revision(repo, MATERIALIZED)?
    {
        return Err(format!(
            "{} 有尚未导出的集成提交，请先运行 upstream export",
            pin.branch
        )
        .into());
    }
    fetch_pin(repo, pin)?;
    // Git 的 am 会话保留在命名分支上，失败时可直接继续剩余的 series。
    git(repo, ["switch", "-C", &pin.branch, &pin.commit])?;
    apply_patches(repo, integration, &series)?;
    record_head(repo, pin)
}

fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut output = tempfile::NamedTempFile::new_in(path.parent().ok_or("缺少输出目录")?)?;
    output.write_all(bytes)?;
    output.persist(path)?;
    Ok(())
}

fn export(repo: &Path, pin: &Pin, integration: &Path) -> Result<()> {
    require_clean_checkout(repo)?;
    let exported = render(repo, &pin.commit, &pin.branch_ref())?;
    let directory = integration.join("patches");
    fs::create_dir_all(&directory)?;
    let mut names = String::new();
    for (name, bytes) in &exported {
        replace_file(&directory.join(name), bytes)?;
        names.push_str(name);
        names.push('\n');
    }
    replace_file(&integration.join("series"), names.as_bytes())?;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if entry.path().extension() == Some(OsStr::new("patch"))
            && !exported
                .iter()
                .any(|(name, _)| entry.file_name() == OsStr::new(name))
        {
            fs::remove_file(entry.path())?;
        }
    }
    record_head(repo, pin)
}

fn check(upstream: &Path, pin: &Pin, integration: &Path) -> Result<()> {
    let series = read_series(integration)?;
    let patches = integration.join("patches");
    if patches.exists() {
        for entry in fs::read_dir(&patches)? {
            let entry = entry?;
            if entry.path().extension() == Some(OsStr::new("patch"))
                && !series
                    .iter()
                    .any(|name| entry.file_name() == OsStr::new(name))
            {
                return Err(format!("series 缺少 {}", entry.path().display()).into());
            }
        }
    }
    let work = tempfile::tempdir_in(upstream)?;
    let repo = work.path();
    git(repo, ["init", "--quiet"])?;
    fetch_pin(repo, pin)?;
    git(repo, ["switch", "-c", &pin.branch, &pin.commit])?;
    apply_patches(repo, integration, &series)?;
    verify_patches(repo, pin, &series, &patches)?;
    rules::check(
        repo,
        &pin.commit,
        &series,
        &integration.join("EXCEPTIONS.md"),
    )?;
    release::check(repo, pin)
}

fn verify_patches(repo: &Path, pin: &Pin, series: &[String], patches: &Path) -> Result<()> {
    let exported = render(repo, &pin.commit, "HEAD")?;
    for (index, name) in series.iter().enumerate() {
        let expected = fs::read(patches.join(name))?;
        if exported.get(index) != Some(&(name.clone(), expected)) {
            return Err(format!("重新导出后与已提交的补丁不同 {name}").into());
        }
    }
    if exported.len() != series.len() {
        return Err("重新导出的补丁数量与 series 不同".into());
    }
    Ok(())
}

pub(crate) fn host_release(root: &Path) -> Result<serde_json::Value> {
    let repo = root.join("target/upstream/codex");
    let pin = Pin::load(root)?;
    require_clean_checkout(&repo)?;
    let head = revision(&repo, "HEAD")?.ok_or("缺少补丁后提交")?;
    if revision(&repo, MATERIALIZED)?.as_ref() != Some(&head) {
        return Err("Codex 工作树与同步提交不符".into());
    }
    let integration = root.join("integration/codex");
    verify_patches(
        &repo,
        &pin,
        &read_series(&integration)?,
        &integration.join("patches"),
    )?;
    let mut data = release::report(&repo, &pin)?;
    if data["profile_diff"] != serde_json::json!([]) || data["patched_commit"] != head {
        return Err("补丁改变了上游发行配置或提交已变动".into());
    }
    data["tree"] = revision(&repo, "HEAD^{tree}")?.ok_or("缺少补丁树")?.into();
    Ok(data)
}

pub(crate) fn run(root: &Path, action: &str) -> Result<()> {
    let pin = Pin::load(root)?;
    let upstream = root.join("target/upstream");
    let integration = root.join("integration/codex");
    fs::create_dir_all(&upstream)?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(upstream.join("operation.lock"))?;
    lock.try_lock()
        .map_err(|error| format!("无法锁定上游工作区 {error}"))?;
    let repo: PathBuf = upstream.join("codex");
    match action {
        "sync" => sync(&repo, &pin, &integration),
        "export" => export(&repo, &pin, &integration),
        "check" => check(&upstream, &pin, &integration),
        _ => Err("用法 cargo xtask upstream <sync|export|check>".into()),
    }
}
