// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 构建输入和验收证据分别编号。任何未登记的动态输入都只能实编译。
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path};

use super::{Platform, Result, capture, command};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const VERSION: u32 = 1;
type Files = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Unit {
    Host,
    AuthorCli,
    Mod {
        name: String,
    },
    Test {
        package: String,
        target: String,
        kind_name: String,
    },
}

impl Unit {
    pub(super) fn key(&self) -> String {
        match self {
            Self::Host => "host".into(),
            Self::AuthorCli => "aux-cargo-cm".into(),
            Self::Mod { name } => format!("mod-{name}"),
            Self::Test {
                package,
                target,
                kind_name,
            } => format!("test-{package}-{kind_name}-{target}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Fingerprint {
    pub unit: Unit,
    pub dir: String,
    pub version: u32,
    pub digest: String,
    pub files: Files,
    pub inputs: Files,
    pub unknown: BTreeSet<String>,
}

pub(super) fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn hash_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn digest<'a>(
    domain: &str,
    fields: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    let mut hash = Sha256::new();
    for value in
        std::iter::once(domain).chain(fields.into_iter().flat_map(|(key, value)| [key, value]))
    {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

fn relative(path: &Path) -> Option<String> {
    let mut result = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(part) => result.push(part.to_str()?),
            Component::ParentDir => {
                result.pop()?;
            }
            _ => return None,
        }
    }
    Some(result.join("/"))
}

#[derive(Default)]
struct Extra {
    files: Vec<String>,
    vars: Vec<String>,
    dynamic: bool,
}

impl<'ast> syn::visit::Visit<'ast> for Extra {
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        let Some(name) = node.path.segments.last() else {
            return;
        };
        let list = match name.ident.to_string().as_str() {
            "include" | "include_str" | "include_bytes" => &mut self.files,
            "env" | "option_env" => &mut self.vars,
            _ => return,
        };
        match node.parse_body::<syn::LitStr>() {
            Ok(s) => list.push(s.value()),
            Err(_) => self.dynamic = true,
        }
    }
}

impl Extra {
    fn parse(text: &str) -> Self {
        let mut extra = Self::default();
        if text.contains("include") || text.contains("env!") {
            match syn::parse_file(text) {
                Ok(syntax) => syn::visit::Visit::visit_file(&mut extra, &syntax),
                Err(_) => extra.dynamic = true,
            }
        }
        extra
    }
}

struct Sources {
    files: Files,
    extra: BTreeMap<String, Extra>,
    manifests: BTreeMap<String, toml::Table>,
    unknown: BTreeSet<String>,
}

fn inspect(root: &Path) -> Result<Sources> {
    let paths = capture(command(root, "git").args([
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ]))?;
    let mut tree = Sources {
        files: Files::new(),
        extra: BTreeMap::new(),
        manifests: BTreeMap::new(),
        unknown: BTreeSet::new(),
    };
    for path in std::str::from_utf8(&paths.stdout)?.split_terminator('\0') {
        let file = root.join(path);
        let Ok(meta) = file.symlink_metadata() else {
            tree.unknown.insert(path.into());
            continue;
        };
        if !meta.is_file() {
            tree.unknown.insert(path.into());
            continue;
        }
        tree.files.insert(path.into(), hash_file(&file)?);
        if path.ends_with(".rs") {
            tree.extra
                .insert(path.into(), Extra::parse(&fs::read_to_string(&file)?));
        }
        if let Some(dir) = path.strip_suffix("/Cargo.toml") {
            tree.manifests
                .insert(dir.into(), toml::from_str(&fs::read_to_string(file)?)?);
        }
    }
    Ok(tree)
}

fn local_deps(table: &toml::Table, dev: bool) -> Vec<&str> {
    let mut tables = vec![table];
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        tables.extend(targets.values().filter_map(toml::Value::as_table));
    }
    let mut deps = Vec::new();
    for section in tables {
        for key in ["dependencies", "build-dependencies", "dev-dependencies"] {
            if !dev && key == "dev-dependencies" {
                continue;
            }
            if let Some(items) = section.get(key).and_then(toml::Value::as_table) {
                for spec in items.values() {
                    if let Some(path) = spec.get("path").and_then(toml::Value::as_str) {
                        deps.push(path);
                    }
                }
            }
        }
    }
    deps
}

fn approved_script(path: &str, hash: &str) -> bool {
    // 两个脚本的额外输入分别为 upstream.toml 与 native/。变更后须复核读取范围。
    matches!(
        (path, hash),
        (
            "crates/cm-codex/build.rs",
            "23dc0430af5d500136a4dd9c2a6b4e64c29278fdf1c6beb88700af7f94a81c83"
        ) | (
            "crates/cm-runtime/build.rs",
            "6590d9753b57059e1572c1b6daebe027ad93726224006fefd1405d2c37f6460a"
        )
    )
}

impl Sources {
    fn unit(&self, unit: Unit, dir: &str, env: &Files) -> Result<Fingerprint> {
        let mut unknown = self.unknown.clone();
        let mut owners = BTreeSet::new();
        let mut queue = vec![dir.to_owned()];
        let host = unit == Unit::Host;
        let tests = matches!(unit, Unit::Test { .. } | Unit::AuthorCli);
        while let Some(owner) = queue.pop() {
            if !owners.insert(owner.clone()) {
                continue;
            }
            let Some(manifest) = self.manifests.get(&owner) else {
                unknown.insert(owner);
                continue;
            };
            if let Some(custom) = manifest
                .get("package")
                .and_then(|p| p.get("build"))
                .and_then(toml::Value::as_str)
                && custom != "build.rs"
            {
                unknown.insert(format!("{owner}/{custom}"));
            }
            for path in local_deps(manifest, tests && owner == dir) {
                match relative(&Path::new(&owner).join(path)) {
                    Some(p) if host && p.starts_with("target/upstream/codex/codex-rs/") => {}
                    Some(p) => queue.push(p),
                    None => {
                        unknown.insert(format!("{owner}/{path}"));
                    }
                }
            }
        }
        let mut map = Files::new();
        for (path, hash) in &self.files {
            let common = matches!(
                path.as_str(),
                "Cargo.toml"
                    | "rust-toolchain.toml"
                    | "xtask/src/ci/build.rs"
                    | "xtask/src/ci/setup.sh"
            ) || path.starts_with(".cargo/")
                || path.ends_with("/.cargo/config.toml")
                    && dir.starts_with(path.trim_end_matches("/.cargo/config.toml"));
            let upstream = host
                && (matches!(path.as_str(), "upstream.toml" | "integration/codex/series")
                    || path.starts_with("integration/codex/patches/"));
            let workspace = tests
                && (path == "Cargo.lock"
                    || path == "docs/manifest.md" && owners.contains("crates/cm-runtime")
                    || dir == "xtask" && path.starts_with(".github/workflows/"));
            let local = owners.iter().any(|owner| {
                let Some(rel) = path.strip_prefix(owner).and_then(|p| p.strip_prefix('/')) else {
                    return false;
                };
                match rel.split_once('/') {
                    Some(("tests" | "benches" | "examples", _)) => {
                        // 同目录的独立集成目标互不依赖。子目录中的共享夹具保守地纳入。
                        let entry = match &unit {
                            Unit::Test {
                                target, kind_name, ..
                            } if kind_name == "test" => Some(target.as_str()),
                            Unit::AuthorCli => Some("author"),
                            _ => None,
                        };
                        owner == dir
                            && entry.is_some_and(|target| {
                                rel.strip_prefix("tests/").is_some_and(|file| {
                                    file.contains('/')
                                        || !file.ends_with(".rs")
                                        || file == format!("{target}.rs")
                                })
                            })
                    }
                    _ => true,
                }
            });
            if !(common || upstream || workspace || local) {
                continue;
            }
            if local
                && owners
                    .iter()
                    .any(|owner| path == &format!("{owner}/build.rs"))
                && !approved_script(path, hash)
            {
                unknown.insert(path.clone());
            }
            // M1-09a 仅调整了调度和测试。只有经核对、Host 和 mod 编译配方完全
            // 相同的这一个文件版本沿用 M1-09 的输入标识。之后的改动仍按新内容失效。
            let hash = if !tests
                && path == "xtask/src/ci/build.rs"
                && hash == "1e65a968bfb3c4db6d7d026eb6a684fc8075a0b826c7596a8971dd875ab7ef4f"
            {
                "df1e75872e8361797ed3b4ef911c1ea3b9645cbc794a939e37e06559348e5d59"
            } else {
                hash
            };
            map.insert(path.clone(), hash.to_owned());
        }
        let mut inputs = env.clone();
        let mut pending: Vec<String> = map.keys().cloned().collect();
        while let Some(path) = pending.pop() {
            let Some(extra) = self.extra.get(&path) else {
                continue;
            };
            if extra.dynamic {
                unknown.insert(path.clone());
            }
            for spec in &extra.files {
                let include = relative(&Path::new(&path).parent().unwrap().join(spec));
                if let Some(name) = include
                    && let Some(hash) = self.files.get(&name)
                {
                    if map.insert(name.clone(), hash.clone()).is_none() {
                        pending.push(name)
                    }
                } else {
                    unknown.insert(format!("{path}: {spec}"));
                }
            }
            for name in &extra.vars {
                if !name.starts_with("CARGO_")
                    && !matches!(name.as_str(), "CARGO" | "CM_UPSTREAM_VERSION")
                {
                    let value = env::var_os(name)
                        .map_or_else(|| "unset".to_owned(), |s| sha(s.as_encoded_bytes()));
                    inputs.insert(format!("embedded/{name}"), value);
                }
            }
        }
        if tests {
            inputs.remove("checkout");
        }
        inputs.insert("unit".into(), serde_json::to_string(&unit)?);
        inputs.insert("owner".into(), dir.into());
        if !host {
            inputs.retain(|key, _| !key.starts_with("upstream/"))
        }
        let all = inputs
            .iter()
            .map(|(k, v)| (format!("input/{k}"), v))
            .chain(map.iter().map(|(k, v)| (format!("source/{k}"), v)))
            .collect::<Vec<_>>();
        let digest = digest(
            &format!("cm/build/{VERSION}"),
            all.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        );
        Ok(Fingerprint {
            unit,
            dir: dir.to_owned(),
            version: VERSION,
            digest,
            files: map,
            inputs,
            unknown,
        })
    }
}

fn tool(root: &Path, program: &str, flag: &str, chain: Option<&str>) -> Result<String> {
    let mut cmd = command(root, program);
    if let Some(rust) = chain {
        cmd.env("RUSTUP_TOOLCHAIN", rust);
    }
    let output = capture(cmd.arg(flag))?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn environment(
    root: &Path,
    platform: &Platform,
    pipeline: &str,
    upstream: Option<&Path>,
) -> Result<Files> {
    let mut envs = Files::from([
        ("platform".into(), platform.name.into()),
        (
            "environment".into(),
            platform.test_environment().to_string(),
        ),
        ("checkout".into(), root.to_string_lossy().into_owned()),
        ("pipeline".into(), pipeline.into()),
        ("rustc".into(), tool(root, "rustc", "-vV", None)?),
        ("cargo".into(), tool(root, "cargo", "-V", None)?),
        ("features".into(), "default".into()),
        ("profile".into(), "dev,test:line-tables-only".into()),
    ]);
    if pipeline == "mbx" {
        envs.insert("mbx".into(), tool(root, "mbx", "--version", None)?);
    } else if pipeline == "sccache" {
        envs.insert("sccache".into(), platform.sccache_sha256.into());
    }
    if let Some(upstream) = upstream {
        let chain = super::build::upstream_toolchain(upstream)?;
        envs.insert(
            "upstream/rustc".into(),
            tool(upstream, "rustc", "-vV", Some(&chain))?,
        );
        envs.insert(
            "upstream/cargo".into(),
            tool(upstream, "cargo", "-V", Some(&chain))?,
        );
        for file in ["rust-toolchain.toml", "Cargo.lock", "Cargo.toml"] {
            envs.insert(format!("upstream/{file}"), hash_file(&upstream.join(file))?);
        }
        envs.insert(
            "upstream/arguments".into(),
            "--locked --release -p codex-cli --bin cm debug=0 lto=false strip=symbols".into(),
        );
    }
    for (name, value) in env::vars_os() {
        let name = name.to_string_lossy();
        if [
            "CARGO_PROFILE_",
            "CARGO_TARGET_",
            "CARGO_FEATURE_",
            "RUSTFLAGS",
            "RUSTC_",
            "CC_",
            "CXX_",
            "LDFLAGS_",
            "CFLAGS_",
            "AR_",
        ]
        .iter()
        .any(|s| name.starts_with(s))
            || matches!(
                name.as_ref(),
                "ImageOS"
                    | "ImageVersion"
                    | "RUNNER_OS"
                    | "RUNNER_ARCH"
                    | "CARGO_ENCODED_RUSTFLAGS"
                    | "CARGO_INCREMENTAL"
                    | "CARGO_BUILD_TARGET"
                    | "CM_DISTRIBUTION_GH_SHA256"
                    | "CC"
                    | "CXX"
                    | "AR"
                    | "CFLAGS"
                    | "CXXFLAGS"
                    | "LDFLAGS"
                    | "SDKROOT"
                    | "MACOSX_DEPLOYMENT_TARGET"
                    | "VCToolsVersion"
                    | "WindowsSDKVersion"
            )
        {
            envs.insert(format!("env/{name}"), sha(value.as_encoded_bytes()));
        }
    }
    for file in ["/etc/os-release", "/etc/redhat-release"] {
        if Path::new(file).is_file() {
            envs.insert(file.into(), hash_file(Path::new(file))?);
        }
    }
    Ok(envs)
}

pub(super) fn inventory(
    root: &Path,
    platform: &Platform,
    pipeline: &str,
    upstream: Option<&Path>,
) -> Result<Vec<Fingerprint>> {
    let mut tree = inspect(root)?;
    let inputs = environment(root, platform, pipeline, upstream)?;
    if upstream.is_none() {
        tree.unknown.insert("upstream not prepared".into());
    }
    let host = tree.unit(Unit::Host, "crates/cm-codex", &inputs)?;
    tree.unknown.remove("upstream not prepared");
    let mut units = vec![host];
    for dir in tree
        .manifests
        .keys()
        .filter(|dir| dir.starts_with("tests/mods/") && dir.split('/').count() == 3)
    {
        let name = dir.rsplit('/').next().unwrap().into();
        units.push(tree.unit(Unit::Mod { name }, dir, &inputs)?);
    }
    let metadata = capture(command(root, "cargo").args([
        "metadata",
        "--locked",
        "--no-deps",
        "--format-version=1",
    ]))?;
    let metadata: Value = serde_json::from_slice(&metadata.stdout)?;
    let workspace = Path::new(
        metadata["workspace_root"]
            .as_str()
            .ok_or("workspace_root")?,
    );
    for pkg in metadata["packages"].as_array().ok_or("packages")? {
        let package = pkg["name"].as_str().ok_or("package name")?;
        let manifest = Path::new(pkg["manifest_path"].as_str().ok_or("manifest_path")?);
        let dir = relative(
            manifest
                .parent()
                .ok_or("missing parent")?
                .strip_prefix(workspace)?,
        )
        .ok_or("包不在当前工作区")?;
        for target in pkg["targets"].as_array().ok_or("targets")? {
            if target["test"] != true {
                continue;
            }
            let kind = target["kind"][0].as_str().ok_or("target kind")?;
            let unit = Unit::Test {
                package: package.into(),
                target: target["name"].as_str().ok_or("target name")?.into(),
                kind_name: kind.into(),
            };
            units.push(tree.unit(unit, &dir, &inputs)?);
            if package == "cargo-cm" && kind == "test" && target["name"] == "author" {
                units.push(tree.unit(Unit::AuthorCli, &dir, &inputs)?);
            }
        }
    }
    let mut ids = BTreeSet::new();
    for unit in &units {
        let id = unit.unit.key();
        if !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || !ids.insert(id)
        {
            return Err("编译单元名称重复或包含非法字符".into());
        }
    }
    Ok(units)
}

pub(super) fn preview(root: &Path, platform: &Platform) -> Result {
    let upstream = root.join("target/upstream/codex/codex-rs");
    let rows = inventory(
        root,
        platform,
        "none",
        upstream
            .join("Cargo.lock")
            .is_file()
            .then_some(upstream.as_path()),
    )?;
    println!("{}", serde_json::to_string(&rows)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Sources {
        let mut files = Files::new();
        for path in [
            "Cargo.lock",
            "rust-toolchain.toml",
            "upstream.toml",
            "integration/codex/series",
            "integration/codex/patches/a.patch",
            "integration/codex/tests/model_io.py",
            "tests/mods/t/Cargo.lock",
            "crates/cm-codex/src/lib.rs",
            "crates/abi/src/lib.rs",
            "crates/sdk/src/lib.rs",
            "tests/mods/t/src/lib.rs",
            "crates/other/src/lib.rs",
            "crates/cm-codex/build.rs",
        ] {
            files.insert(path.into(), sha(path.as_bytes()));
        }
        files.insert(
            "crates/cm-codex/build.rs".into(),
            "23dc0430af5d500136a4dd9c2a6b4e64c29278fdf1c6beb88700af7f94a81c83".into(),
        );
        let manifests = [
            ("crates/cm-codex", "../abi"),
            ("crates/sdk", "../abi"),
            ("crates/abi", ""),
            ("tests/mods/t", "../../../crates/sdk"),
            ("crates/other", ""),
        ]
        .into_iter()
        .map(|(dir, path)| {
            let toml = if path.is_empty() {
                String::new()
            } else {
                format!("[dependencies.dependency]\npath='{path}'")
            };
            (dir.to_owned(), toml.parse().unwrap())
        })
        .collect();
        Sources {
            files,
            manifests,
            extra: BTreeMap::new(),
            unknown: BTreeSet::new(),
        }
    }

    fn matrix(tree: &Sources, env: &Files) -> Vec<Fingerprint> {
        [
            (Unit::Host, "crates/cm-codex"),
            (Unit::Mod { name: "t".into() }, "tests/mods/t"),
            (
                Unit::Test {
                    package: "other".into(),
                    target: "other".into(),
                    kind_name: "lib".into(),
                },
                "crates/other",
            ),
        ]
        .into_iter()
        .map(|(unit, dir)| tree.unit(unit, dir, env).unwrap())
        .collect()
    }

    #[test]
    fn runner_config_and_compatible_recipe_keep_programs() {
        let mut tree = fixture();
        let path = "xtask/src/ci/build.rs";
        tree.files.insert(
            path.into(),
            "df1e75872e8361797ed3b4ef911c1ea3b9645cbc794a939e37e06559348e5d59".into(),
        );
        let previous = matrix(&tree, &Files::new());
        tree.files.insert(
            path.into(),
            "1e65a968bfb3c4db6d7d026eb6a684fc8075a0b826c7596a8971dd875ab7ef4f".into(),
        );
        let next = matrix(&tree, &Files::new());
        assert_eq!(previous[..2], next[..2]);
        tree.files
            .insert(".config/nextest.toml".into(), sha(b"test group changed"));
        assert_eq!(next, matrix(&tree, &Files::new()));
        tree.files.insert(path.into(), sha(b"new compiler command"));
        assert!(
            next.iter()
                .zip(matrix(&tree, &Files::new()))
                .all(|(a, b)| *a != b)
        );
    }

    #[test]
    fn input_scope_and_unknown_build_scripts() {
        let reference = matrix(&fixture(), &Files::new());
        assert!(reference.iter().all(|u| u.unknown.is_empty()));
        for (path, want) in [
            ("integration/codex/tests/model_io.py", [false, false, false]),
            ("tests/mods/t/src/lib.rs", [false, true, false]),
            ("crates/sdk/src/lib.rs", [false, true, false]),
            ("crates/abi/src/lib.rs", [true, true, false]),
            ("crates/cm-codex/src/lib.rs", [true, false, false]),
            ("crates/cm-codex/build.rs", [true, false, false]),
            ("upstream.toml", [true, false, false]),
            ("integration/codex/series", [true, false, false]),
            ("integration/codex/patches/a.patch", [true, false, false]),
            ("Cargo.lock", [false, false, true]),
            ("tests/mods/t/Cargo.lock", [false, true, false]),
            ("rust-toolchain.toml", [true, true, true]),
        ] {
            let mut changed = fixture();
            changed.files.insert(path.into(), sha(b"changed"));
            let next = matrix(&changed, &Files::new());
            let actual: Vec<_> = reference
                .iter()
                .zip(&next)
                .map(|(a, b)| a.digest != b.digest)
                .collect();
            assert_eq!(actual, want, "{path}");
            if path.ends_with("build.rs") {
                assert!(next[0].unknown.contains(path));
            }
        }
        for name in [
            "features",
            "platform",
            "toolchain",
            "env/CC",
            "env/RUSTFLAGS",
            "pipeline",
        ] {
            let other = matrix(&fixture(), &Files::from([(name.into(), "changed".into())]));
            assert!(
                other
                    .iter()
                    .zip(&reference)
                    .all(|(a, b)| a.digest != b.digest)
            );
        }
        let mut embedded = fixture();
        embedded.extra.insert(
            "crates/sdk/src/lib.rs".into(),
            Extra::parse(r#"const DATA:&str=include_str!(concat!(env!("OUT_DIR"),"/data"));"#),
        );
        let changed = matrix(&embedded, &Files::new());
        assert!(!changed[1].unknown.is_empty());
        assert!(changed[0].unknown.is_empty());
        let mut unknown = fixture();
        unknown.manifests.remove("crates/sdk");
        assert!(!matrix(&unknown, &Files::new())[1].unknown.is_empty());
    }

    #[test]
    fn boundaries_and_algorithm_versions_do_not_collide() {
        assert_ne!(digest("v1", [("ab", "c")]), digest("v1", [("a", "bc")]));
        assert_ne!(digest("v1", [("a", "b")]), digest("v2", [("a", "b")]));
    }
}
