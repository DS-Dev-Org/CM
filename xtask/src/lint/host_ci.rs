// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 只扫描主仓库工作流能到达的命令，不把构建库模板当作主仓库入口。
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn words(line: &str) -> Vec<&str> {
    line.split(|ch: char| ch.is_whitespace() || "'\"\x60,()[];|&=".contains(ch))
        .filter(|s| !s.is_empty())
        .collect()
}

fn builds_host(tokens: &[&str]) -> bool {
    let has = |name: &str| {
        tokens
            .iter()
            .any(|word| word.rsplit('/').next() == Some(name))
    };
    if has("xtask") || has("xtask.exe") {
        for pair in tokens.windows(2) {
            if pair[0] == "ci"
                && (pair[1].starts_with('$')
                    || matches!(
                        pair[1].split_once('-'),
                        Some(("linux" | "windows" | "macos", "x64" | "arm64"))
                    ))
            {
                return true;
            }
        }
    }
    (has("cargo")
        || has("cargo.exe")
        || has("mbx")
        || has("cargo-nextest")
        || has("cargo-nextest.exe"))
        && [
            "build", "run", "rustc", "test", "nextest", "list", "install", "b", "r",
        ]
        .iter()
        .any(|w| has(w))
        && (has("codex-cli")
            || has("-pcodex-cli")
            || tokens.windows(2).any(|w| w == ["--bin", "cm"])
            || tokens.iter().any(|w| w.contains("codex-rs/cli/Cargo.toml")))
}

fn script(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|v| v.to_str()),
        Some("sh" | "bash" | "py" | "ps1" | "cmd" | "bat" | "js" | "mjs" | "cjs")
    )
}

fn follow(root: &Path, file: &Path, word: &str) -> Option<PathBuf> {
    let base = file.parent()?;
    let name = word.trim_end_matches([':', '}', ';']);
    let path = if let Some(name) = name
        .strip_prefix("$GITHUB_ACTION_PATH/")
        .or_else(|| name.strip_prefix("$PSScriptRoot/"))
    {
        base.join(name)
    } else {
        let name = name.strip_prefix("$GITHUB_WORKSPACE/").unwrap_or(name);
        if name.starts_with('-')
            || name.starts_with('$')
            || name.contains('@')
            || name.contains("://")
        {
            return None;
        }
        let p = Path::new(name);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return None;
        }
        if name.starts_with("./.github/") || root.join(p).is_file() {
            root.join(p)
        } else {
            base.join(p)
        }
    };
    let path = if path.is_dir() && name.starts_with("./") {
        ["action.yml", "action.yaml"]
            .iter()
            .map(|name| path.join(name))
            .find(|p| p.is_file())?
    } else {
        path
    };
    if !script(&path) && !matches!(path.extension()?.to_str(), Some("yml" | "yaml")) {
        return None;
    }
    let real = path.canonicalize().ok()?;
    (real.starts_with(root) && real.is_file()).then_some(real)
}

fn inspect(
    root: &Path,
    file: &Path,
    chain: &mut Vec<String>,
    seen: &mut BTreeSet<PathBuf>,
    issues: &mut Vec<String>,
) -> std::io::Result<()> {
    if !seen.insert(file.to_owned()) {
        return Ok(());
    }
    let name = file
        .strip_prefix(root)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    let yaml = !script(file);
    let contents = fs::read_to_string(file)?
        .replace("\r\n", "\n")
        .replace("\x60\n", " ")
        .replace("\\\n", " ")
        .replace("${{ github.action_path }}", "$GITHUB_ACTION_PATH");
    let mut block = None;
    for (idx, line) in contents.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let depth = line.len() - trimmed.len();
        if block.is_some_and(|level| level >= depth) {
            block = None;
        }
        if yaml && block.is_none() {
            let Some((key, value)) = trimmed.trim_start_matches("- ").split_once(':') else {
                continue;
            };
            if !matches!(
                key.trim_matches(['\'', '"']),
                "uses" | "run" | "main" | "pre" | "post" | "script"
            ) {
                continue;
            }
            if value.trim().starts_with(['|', '>']) {
                block = Some(depth);
                continue;
            }
        }
        let normalized = trimmed.split(" #").next().unwrap_or("").replace('\\', "/");
        let tokens = words(&normalized);
        chain.push(format!("{name}:{}", idx + 1));
        if builds_host(&tokens) {
            issues.push(format!(
                "{} 主仓库工作流直接编译 Codex CLI",
                chain.join(" -> ")
            ));
        }
        for word in tokens {
            if let Some(path) = follow(root, file, word) {
                inspect(root, &path, chain, seen, issues)?;
            }
        }
        chain.pop();
    }
    Ok(())
}

pub(super) fn check(root: &Path, issues: &mut Vec<String>) -> std::io::Result<()> {
    let root = root.canonicalize()?;
    for entry in fs::read_dir(root.join(".github/workflows"))? {
        let file = entry?.path();
        if matches!(
            file.extension().and_then(|s| s.to_str()),
            Some("yml" | "yaml")
        ) {
            let real = file.canonicalize()?;
            if !real.starts_with(&root) {
                issues.push(format!("{} 工作流路径超出仓库", file.display()));
                continue;
            }
            inspect(&root, &real, &mut Vec::new(), &mut BTreeSet::new(), issues)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nextest_uses_the_same_host_boundaries() {
        for line in [
            "cargo nextest run -p codex-cli",
            "cargo-nextest.exe nextest list --bin cm",
            "cargo nextest list --manifest-path integration/codex-rs/cli/Cargo.toml",
        ] {
            assert!(super::builds_host(&super::words(line)), "{line}");
        }
        for line in [
            "cargo nextest run --workspace",
            "cargo xtask ci rust-tests windows-x64",
        ] {
            assert!(!super::builds_host(&super::words(line)));
        }
    }
    #[test]
    fn follows_local_uses_and_scripts_but_not_worker_templates() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let put = |name: &str, body: &str| {
            let file = root.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, body).unwrap();
        };
        let entry = ".github/workflows/pr.yml";
        let audit = || {
            let mut issues = vec![];
            check(root, &mut issues).unwrap();
            issues.join("\n")
        };
        put("xtask/src/ci/worker.yml", "run: cargo xtask ci linux-x64");
        put(
            entry,
            "- run: cargo test --workspace\n- run: cargo xtask ci test-mods linux-x64\n- run: cargo xtask ci dispatch linux-x64 standard\n- uses: owner/tool@v1",
        );
        assert!(audit().is_empty());
        put(entry, "- run: cargo xtask ci linux-x64");
        assert!(audit().contains("pr.yml:1"));
        put(entry, "- uses: ./.github/workflows/local.yml");
        put(
            ".github/workflows/local.yml",
            "- uses: ./.github/actions/demo",
        );
        put(
            ".github/actions/demo/action.yaml",
            "- run: bash $GITHUB_ACTION_PATH/go.sh",
        );
        put(".github/actions/demo/go.sh", "bash scripts/next.sh");
        put(
            "scripts/next.sh",
            "cargo +stable build --release \\\n -p codex-cli --bin cm",
        );
        assert!(audit().contains("pr.yml:1 -> .github/workflows/local.yml:1 -> .github/actions/demo/action.yaml:1 -> .github/actions/demo/go.sh:1 -> scripts/next.sh:1"));
        put("scripts/next.sh", "cargo xtask ci worker-names standard");
        assert!(audit().is_empty());
        put("scripts/next.sh", "cargo run -p xtask -- ci windows-arm64");
        assert!(audit().contains("scripts/next.sh:1"));
        put(entry, "- run: |\n    python scripts/a.py\n- run: cargo fmt");
        put(
            "scripts/a.py",
            "subprocess.run(['mbx','build','--package=codex-cli'])",
        );
        assert!(audit().contains("pr.yml:2 -> scripts/a.py:1"));
    }
}
