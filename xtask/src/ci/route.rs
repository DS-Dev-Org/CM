// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 调度端对实际合并差异分流。重命名按删除和新增两侧分别计算。
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::plan::candidate::is_sha;
use super::{PLATFORMS, Result, capture, command};
use serde::Serialize;

pub(super) const FULL: &[&str] = &["cli", "extensions", "model-io"];

#[derive(Debug, Serialize)]
pub(super) struct Target {
    pub platform: &'static str,
    pub suites: BTreeSet<&'static str>,
    pub blocked_by: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub(super) struct Route {
    pub targets: Vec<Target>,
    pub reasons: BTreeSet<&'static str>,
    pub author_inputs: BTreeSet<&'static str>,
    pub excluded: BTreeMap<&'static str, BTreeSet<&'static str>>,
}

fn author_input(path: &str) -> Option<&'static str> {
    if path.starts_with("templates/mod/") {
        Some("template")
    } else if path.starts_with("crates/cargo-cm/src/")
        || matches!(
            path,
            "crates/cargo-cm/Cargo.toml" | "crates/cargo-cm/build.rs"
        )
    {
        Some("tool")
    } else if path.starts_with("crates/codex-modloader/")
        || path.starts_with("crates/codex-modloader-abi/")
        || path.starts_with("crates/codex-modloader-macros/")
    {
        Some("sdk")
    } else if matches!(
        path,
        "Cargo.lock" | "Cargo.toml" | "rust-toolchain.toml" | "crates/cm-runtime/Cargo.toml"
    ) || path.starts_with(".cargo/")
    {
        Some("dependency")
    } else if matches!(
        path,
        "xtask/src/ci/author_deps.py"
            | "xtask/src/ci/cache.rs"
            | "xtask/src/ci/standard.yml"
            | "xtask/src/ci/test-worker.yml"
            | "xtask/src/ci/worker.yml"
    ) {
        Some("cache")
    } else {
        None
    }
}

fn scope(path: &str) -> (&'static str, &'static [&'static str]) {
    if path.starts_with("docs/")
        || (!path.contains('/') && path.ends_with(".md"))
        || matches!(
            path,
            ".gitignore" | ".git-blame-ignore-revs" | "clippy.toml" | "deny.toml"
        )
        || path.starts_with("benchmarks/")
        || path.starts_with("fuzz/")
    {
        return ("workspace", &[]);
    }
    let file = path.rsplit('/').next().unwrap_or("");
    let stem = file.split('.').next().unwrap_or("");
    let specific = path.starts_with("tests/")
        || path.starts_with("crates/cm-runtime/src/")
        || path.starts_with("xtask/src/ci/")
        || path.starts_with("integration/codex/tests/");
    for platform in PLATFORMS {
        if specific
            && (path.split('/').any(|part| part == platform.name)
                || stem == platform.name
                || stem.replace('_', "-") == platform.name)
        {
            return (platform.name, FULL);
        }
    }
    for os in ["windows", "linux", "macos"] {
        if specific
            && (stem == os
                || path.split('/').any(|p| p == os)
                || matches!(
                    (os, stem),
                    ("linux", "elf") | ("windows", "pe") | ("macos", "macho")
                ))
        {
            return (os, FULL);
        }
    }
    if path == "integration/codex/tests/model_io.py"
        || matches!(
            path,
            "crates/cm-runtime/src/ext/input.rs"
                | "crates/cm-runtime/src/ext/content.rs"
                | "crates/cm-runtime/src/ext/model_request.rs"
                | "crates/cm-runtime/src/ext/display.rs"
                | "tests/mods/example-tool/src/translation.rs"
        )
    {
        return ("linux-x64", &["model-io"]);
    }
    if path == "upstream.toml"
        || path.starts_with("integration/")
        || path.starts_with("crates/cm-codex/")
        || path.starts_with("crates/cm-runtime/src/ui/")
        || path.starts_with("tests/mods/")
        || path.starts_with("crates/cm-runtime/tests/fixture/")
    {
        return ("linux-x64", FULL);
    }
    if [
        "crates/cm-runtime/src/fs/sys/",
        "crates/cm-runtime/src/loader/dl/",
        "crates/cm-runtime/src/crash/sys/",
        "xtask/src/ci/",
        "crates/codex-modloader-abi/",
        ".cargo/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
        || matches!(
            path,
            "Cargo.toml" | "Cargo.lock" | "rust-toolchain.toml" | "crates/cm-runtime/Cargo.toml"
        )
    {
        return ("cross-platform", FULL);
    }
    if [
        "crates/cm-runtime/src/",
        "crates/cm-runtime/tests/",
        "crates/cargo-cm/",
        "xtask/src/lint/",
        "xtask/src/gen/",
        "schemas/",
        "templates/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
    {
        return ("workspace", &[]);
    }
    ("unknown", FULL)
}

pub(super) fn classify(diff: &[u8]) -> Route {
    let mut tasks = BTreeMap::<_, BTreeSet<_>>::new();
    let mut reasons = BTreeSet::new();
    let mut author_inputs = BTreeSet::new();
    for file in diff.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        if let Some(kind) = std::str::from_utf8(file).ok().and_then(author_input) {
            author_inputs.insert(kind);
            tasks.entry("linux-x64").or_default().insert("cli");
        }
        let (area, suites) = std::str::from_utf8(file).map_or(("unknown", FULL), scope);
        reasons.insert(area);
        for platform in PLATFORMS {
            if suites.is_empty() {
                continue;
            }
            if matches!(area, "unknown" | "cross-platform")
                || area == platform.name
                || platform.name.split_once('-').unwrap().0 == area
            {
                tasks
                    .entry(platform.name)
                    .or_default()
                    .extend(suites.iter().copied());
            }
        }
    }
    if reasons.is_empty() {
        reasons.insert("empty-diff");
    }
    let excluded = PLATFORMS
        .iter()
        .filter(|p| !tasks.contains_key(p.name))
        .map(|p| (p.name, reasons.clone()))
        .collect();
    Route {
        reasons,
        author_inputs,
        excluded,
        targets: tasks
            .into_iter()
            .map(|(platform, suites)| Target {
                platform,
                suites,
                blocked_by: None,
            })
            .collect(),
    }
}

pub(super) fn diff(root: &Path, base: &str, merge: &str) -> Result<Route> {
    if !is_sha(base) || !is_sha(merge) {
        return Err("差异计算需要完整的目标和模拟合并 SHA".into());
    }
    let changed = capture(command(root, "git").args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--name-only",
        "--no-renames",
        "-z",
        base,
        merge,
        "--",
    ]))?;
    Ok(classify(&changed.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platforms(files: &str) -> Vec<&'static str> {
        classify(files.as_bytes())
            .targets
            .iter()
            .map(|t| t.platform)
            .collect()
    }

    #[test]
    fn author_inputs_add_the_clean_cli_without_narrowing_other_routes() {
        for (path, kind) in [
            ("templates/mod/src/lib.rs", "template"),
            ("crates/cargo-cm/src/new.rs", "tool"),
            ("crates/codex-modloader-macros/src/lib.rs", "sdk"),
            ("crates/codex-modloader/src/lib.rs", "sdk"),
            ("Cargo.lock", "dependency"),
            ("xtask/src/ci/author_deps.py", "cache"),
        ] {
            let route = classify(path.as_bytes());
            assert_eq!(route.author_inputs, BTreeSet::from([kind]));
            let linux = route.targets.iter().find(|t| t.platform == "linux-x64");
            assert!(linux.unwrap().suites.contains("cli"));
            if matches!(kind, "template" | "tool") {
                assert_eq!(route.targets.len(), 1);
                assert_eq!(route.targets[0].suites, BTreeSet::from(["cli"]));
            } else {
                assert_eq!(route.targets.len(), 6);
            }
        }
        let moved = classify(b"templates/mod/Cargo.toml.in\0tests/windows-arm64/old.py\0");
        assert_eq!(moved.targets.len(), 2);
        assert_eq!(moved.author_inputs, BTreeSet::from(["template"]));
        assert!(classify(b"docs/author-guide.md").author_inputs.is_empty());
    }

    #[test]
    fn routes_only_affected_platforms_and_never_loses_old_paths() {
        for path in [
            "README.md",
            "docs/author-guide.md",
            "crates/cm-runtime/src/manifest/mod.rs",
        ] {
            assert!(platforms(path).is_empty());
        }
        for path in [
            "integration/codex/patches/0001.patch",
            "upstream.toml",
            "crates/cm-runtime/src/ui/stream.rs",
            "integration/codex/tests/extensions.py",
            "crates/cm-codex/src/model_io/ui.rs",
        ] {
            assert_eq!(platforms(path), ["linux-x64"]);
        }
        assert_eq!(
            platforms("tests/windows-arm64/fixture.py"),
            ["windows-arm64"]
        );
        assert_eq!(
            platforms("crates/cm-runtime/src/fs/sys/windows.rs"),
            ["windows-arm64", "windows-x64"]
        );
        let linux = classify(b"crates/cm-runtime/src/fs/sys/linux.rs");
        assert_eq!(
            linux.targets.iter().map(|p| p.platform).collect::<Vec<_>>(),
            ["linux-arm64", "linux-x64"]
        );
        assert_eq!(linux.excluded.len(), 4);
        for file in [
            "crates/cm-runtime/src/fs/sys/macos.rs",
            "crates/cm-runtime/src/loader/dl/macho.rs",
        ] {
            assert_eq!(platforms(file), ["macos-arm64", "macos-x64"]);
        }
        assert_eq!(linux.excluded["windows-x64"], BTreeSet::from(["linux"]));
        assert_eq!(classify(b"docs/example.md").excluded.len(), 6);
        let translation = classify(b"integration/codex/tests/model_io.py");
        assert_eq!(translation.targets[0].suites, BTreeSet::from(["model-io"]));
        let both = platforms("tests/windows-arm64/old.py\0tests/linux-arm64/new.py\0");
        assert_eq!(both, ["linux-arm64", "windows-arm64"]);
        assert_eq!(
            platforms("integration/codex/series\0docs/moved.md\0"),
            ["linux-x64"]
        );
        for paths in [
            b"Cargo.lock".as_slice(),
            b"crates/cm-runtime/src/loader/dl/mod.rs",
            b"unexpected.input",
            b"unknown-generator/linux/generated.rs",
            b"\xff",
        ] {
            let route = classify(paths);
            assert_eq!(route.targets.len(), 6);
            assert!(route.targets.iter().all(|p| p.blocked_by.is_none()));
        }
    }
}
