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

const VERSION: u32 = 2;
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

pub(super) mod git;
mod inputs;
use inputs::Extra;

impl Fingerprint {
    pub(super) fn differences(&self, previous: &Self) -> BTreeSet<String> {
        let mut result = BTreeSet::new();
        if previous.version != self.version {
            result.insert("version".to_owned());
        }
        for (prefix, old, new) in [
            ("input", &previous.inputs, &self.inputs),
            ("source", &previous.files, &self.files),
        ] {
            for key in old.keys().chain(new.keys()) {
                if old.get(key) != new.get(key) {
                    result.insert(format!("{prefix}/{key}"));
                }
            }
        }
        result.extend(
            self.unknown
                .union(&previous.unknown)
                .map(|k| format!("unknown/{k}")),
        );
        result
    }
}

#[derive(Default)]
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
        let recipe = match unit {
            Unit::Host => "xtask/src/ci/build/recipe/host.rs",
            Unit::Mod { .. } => "xtask/src/ci/build/recipe/mods.rs",
            _ => "xtask/src/ci/build/recipe/tests.rs",
        };
        let mut excluded = BTreeSet::new();
        for (path, extra) in &self.extra {
            for owner in &owners {
                if !path.starts_with(&format!("{owner}/src/")) {
                    continue;
                }
                if owner == dir && matches!(&unit, Unit::Test{kind_name,..} if kind_name != "test")
                {
                    continue;
                }
                for file in extra.test_files(path) {
                    if file.starts_with(&format!("{owner}/src/"))
                        && !self.extra.iter().any(|(source, info)| {
                            source.starts_with(&format!("{owner}/src/"))
                                && info.possible_module(&file)
                        })
                    {
                        excluded.insert(file);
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
                    | "xtask/src/ci/build/recipe.rs"
                    | "xtask/src/ci/setup.sh"
            ) || path == recipe
                || path.starts_with(".cargo/")
                || path.ends_with("/.cargo/config.toml")
                    && dir.starts_with(path.trim_end_matches("/.cargo/config.toml"));
            let upstream = host
                && (matches!(path.as_str(), "upstream.toml" | "integration/codex/series")
                    || path.starts_with("integration/codex/patches/"));
            let workspace = tests && path == "Cargo.lock";
            let local = owners.iter().any(|owner| {
                let Some(rel) = path.strip_prefix(owner).and_then(|p| p.strip_prefix('/')) else {
                    return false;
                };
                if excluded.contains(path)
                    || (owner == "xtask" && rel.starts_with("src/") && !rel.ends_with(".rs"))
                {
                    return false;
                }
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
            map.insert(path.clone(), hash.clone());
        }
        let mut inputs = env.clone();
        inputs.insert("recipe".into(), recipe.into());
        inputs.insert(
            "profile".into(),
            if host {
                "release"
            } else if tests {
                "test"
            } else {
                "dev"
            }
            .into(),
        );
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
                if !name.starts_with("CARGO_PKG_")
                    && !name.starts_with("CARGO_BIN_EXE_")
                    && !matches!(
                        name.as_str(),
                        "CARGO" | "CARGO_MANIFEST_DIR" | "CARGO_TARGET_DIR" | "CM_UPSTREAM_VERSION"
                    )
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
        } else {
            inputs.retain(|key, _| {
                !key.starts_with("env/CARGO_PROFILE_DEV_")
                    && !key.starts_with("env/CARGO_PROFILE_TEST_")
            });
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
        ("triple".into(), platform.workspace_target().into()),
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
                    | "LINK"
                    | "_LINK_"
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
    inventory_with_host(root, platform, pipeline, upstream, Files::new())
}

pub(super) fn inventory_with_host(
    root: &Path,
    platform: &Platform,
    pipeline: &str,
    upstream: Option<&Path>,
    host_inputs: Files,
) -> Result<Vec<Fingerprint>> {
    let mut tree = inspect(root)?;
    let inputs = environment(root, platform, pipeline, upstream)?;
    if host_inputs.is_empty() && root.join("upstream.toml").try_exists()? {
        tree.unknown.insert("host recipe not prepared".into());
    }
    if upstream.is_none() {
        tree.unknown.insert("upstream not prepared".into());
    }
    let mut release = inputs.clone();
    release.extend(host_inputs);
    release.insert("triple".into(), platform.reference.into());
    release.insert("features".into(), "shared-host".into());
    let host = tree.unit(Unit::Host, "crates/cm-codex", &release)?;
    tree.unknown.remove("host recipe not prepared");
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
    let rows = if upstream.join("Cargo.lock").is_file() {
        let inputs = super::build::preview_host(root, &upstream, platform)?;
        inventory_with_host(root, platform, "none", Some(&upstream), inputs)?
    } else {
        inventory(root, platform, "none", None)?
    };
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
        let previous = matrix(&tree, &Files::new());
        for path in [
            "xtask/src/ci/build.rs",
            "xtask/src/ci/monitor.py",
            ".config/nextest.toml",
            "xtask/src/ci/test-worker.yml",
            "xtask/src/ci/tools.rs",
        ] {
            tree.files
                .insert(path.into(), sha(b"new scheduling or reporting"));
            assert_eq!(previous, matrix(&tree, &Files::new()), "{path}");
        }
        for (field, want) in [
            ("upstream/rustc", [true, false, false]),
            ("upstream/STABLE_GIT_COMMIT", [true, false, false]),
            ("upstream/command", [true, false, false]),
            ("upstream/cargo_home", [true, false, false]),
            ("upstream/epoch_wrapper", [true, false, false]),
            ("upstream/link", [true, false, false]),
            ("upstream/.cargo/config.toml", [true, false, false]),
            ("env/CARGO_PROFILE_TEST_DEBUG", [false, true, true]),
            ("upstream/Cargo.lock", [true, false, false]),
            ("env/LDFLAGS", [true, true, true]),
            ("triple", [true, true, true]),
            ("env/CM_DISTRIBUTION_GH_SHA256", [true, true, true]),
        ] {
            let next = matrix(&tree, &Files::from([(field.into(), "changed".into())]));
            for ((a, b), changed) in previous.iter().zip(next).zip(want) {
                assert_eq!(a.digest != b.digest, changed, "{field}");
                assert_eq!(
                    b.differences(a).contains(&format!("input/{field}")),
                    changed
                );
            }
        }
    }

    #[test]
    fn input_scope_and_unknown_build_scripts() {
        let reference = matrix(&fixture(), &Files::new());
        assert!(reference.iter().all(|u| u.unknown.is_empty()));
        for (path, want) in [
            ("integration/codex/tests/model_io.py", [false, false, false]),
            ("tests/mods/t/src/lib.rs", [false, true, false]),
            ("xtask/src/ci/build/recipe/host.rs", [true, false, false]),
            ("xtask/src/ci/build/recipe/mods.rs", [false, true, false]),
            ("xtask/src/ci/build/recipe/tests.rs", [false, false, true]),
            ("xtask/src/ci/build/recipe.rs", [true, true, true]),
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
            for ((new, old), changed) in next.iter().zip(&reference).zip(want) {
                assert_eq!(
                    new.differences(old).contains(&format!("source/{path}")),
                    changed
                );
            }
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
        let runtime = Extra::parse(r#"fn read() { let _ = std::env::var("ImageVersion"); }"#);
        assert_eq!(runtime.runtime, ["ImageVersion"]);
        assert!(runtime.vars.is_empty());
        embedded.extra.insert(
            "crates/sdk/src/lib.rs".into(),
            Extra::parse(r#"const BUILD:Option<&str>=option_env!("ImageVersion");"#),
        );
        let units = matrix(&embedded, &Files::new());
        assert_eq!(
            units
                .iter()
                .map(|fp| fp.inputs.contains_key("embedded/ImageVersion"))
                .collect::<Vec<_>>(),
            [false, true, false]
        );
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
    fn production_reads_and_uncertain_inputs_override_test_exclusions() {
        let entry = "crates/cm-codex/src/lib.rs";
        let test = "crates/cm-codex/src/checks.rs";
        let fixture_file = "crates/cm-codex/tests/input.rs";
        let external = r#"#[cfg(all(test, windows))] #[path="checks.rs"] mod tests;"#;
        let mut tree = fixture();
        tree.files.insert(test.into(), sha(b"assertion"));
        tree.files.insert(fixture_file.into(), sha(b"fixture"));
        tree.extra.insert(entry.into(), Extra::parse(external));
        let first = matrix(&tree, &Files::new());
        assert!(!first[0].files.contains_key(test));
        let lib = |tree: &Sources| {
            tree.unit(
                Unit::Test {
                    package: "cm-codex".into(),
                    target: "cm_codex".into(),
                    kind_name: "lib".into(),
                },
                "crates/cm-codex",
                &Files::new(),
            )
            .unwrap()
        };
        let before = lib(&tree);
        tree.files.insert(test.into(), sha(b"updated assertion"));
        assert_eq!(first, matrix(&tree, &Files::new()));
        assert_ne!(before.digest, lib(&tree).digest);
        for (source, want) in [
            (r#"include!("../tests/input.rs");"#, fixture_file),
            (
                r#"#[cfg(unix)] #[path="../tests/input.rs"] mod io;"#,
                fixture_file,
            ),
            (r#"fn f(){println!("{}",include_str!("checks.rs"));}"#, test),
            (
                r#"#[cfg(any(test,windows))] #[path="checks.rs"] mod real;"#,
                test,
            ),
            ("mod checks;", test),
        ] {
            tree.extra
                .insert(entry.into(), Extra::parse(&format!("{external}\n{source}")));
            let units = matrix(&tree, &Files::new());
            assert!(units[0].files.contains_key(want), "{source}");
            assert!(units[0].unknown.is_empty(), "{source}");
            assert_eq!(first[1..], units[1..]);
        }
        for unknown in [
            r#"include!(concat!(env!("OUT_DIR"), "/generated.rs"));"#,
            r#"load_generated!("input.txt");"#,
            r#"#[cfg_attr(windows,path = "checks.rs")] mod generated;"#,
        ] {
            tree.extra.insert(entry.into(), Extra::parse(unknown));
            let items = matrix(&tree, &Files::new());
            assert!(items[0].unknown.contains(entry), "{unknown}");
            assert_eq!(items[1..], first[1..]);
        }
    }

    #[test]
    fn boundaries_and_algorithm_versions_do_not_collide() {
        assert_ne!(digest("v1", [("ab", "c")]), digest("v1", [("a", "bc")]));
        assert_ne!(digest("v1", [("a", "b")]), digest("v2", [("a", "b")]));
    }
}
