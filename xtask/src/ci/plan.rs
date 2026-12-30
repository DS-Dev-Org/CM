// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

pub(super) mod candidate;

use std::env;
use std::path::Path;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::workers::{Kind, release_version};
use super::{CACHE_GENERATION, MBX_VERSION, Platform, Result, SCCACHE_DIR, capture, command};

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Trigger {
    Push,
    Tag,
    Backfill,
    Warmup,
    MbxUpgrade,
    Manual,
}

impl std::str::FromStr for Trigger {
    type Err = Box<dyn std::error::Error>;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "push" => Ok(Self::Push),
            "tag" => Ok(Self::Tag),
            "backfill" => Ok(Self::Backfill),
            "warmup" => Ok(Self::Warmup),
            "mbx-upgrade" => Ok(Self::MbxUpgrade),
            "manual" => Ok(Self::Manual),
            _ => Err(format!("未知派发触发方式 {value}").into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Stage {
    Setup,
    Compile,
    Test,
    Smoke,
    Package,
    Report,
}

impl Stage {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Compile => "compile",
            Self::Test => "test",
            Self::Smoke => "smoke",
            Self::Package => "package",
            Self::Report => "report",
        }
    }
}

// 已部署的正式模板按 v1 排列。运行时把 test 后的 smoke 单独计时。
const PRODUCTION: &[Stage] = &[
    Stage::Setup,
    Stage::Compile,
    Stage::Test,
    Stage::Package,
    Stage::Report,
];

const STAGES: &[Stage] = &[
    Stage::Setup,
    Stage::Compile,
    Stage::Test,
    Stage::Smoke,
    Stage::Package,
    Stage::Report,
];

pub(super) fn stages(spec: Option<&str>) -> Result<Vec<Stage>> {
    let Some(spec) = spec else {
        return Ok(STAGES.to_vec());
    };
    let stages: Vec<_> = STAGES
        .iter()
        .copied()
        .filter(|stage| spec.split(',').any(|name| stage.name() == name))
        .collect();
    if !stages.iter().map(|stage| stage.name()).eq(spec.split(',')) {
        return Err("阶段须按 setup,compile,test,smoke,package,report 顺序选择且不得重复".into());
    }
    Ok(stages)
}

pub(super) struct Options {
    trigger: Trigger,
    reference: String,
    write: bool,
    inject_failure: bool,
}

impl Options {
    pub(super) fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self {
            trigger: Trigger::Manual,
            reference: env::var("GITHUB_REF").unwrap_or_else(|_| "refs/heads/main".to_owned()),
            write: false,
            inject_failure: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--trigger" => options.trigger = args.next().ok_or("--trigger 缺少值")?.parse()?,
                "--ref" => options.reference = args.next().ok_or("--ref 缺少值")?.clone(),
                "--write" => options.write = true,
                "--inject-failure" if args.next().is_some_and(|stage| stage == "test") => {
                    options.inject_failure = true;
                }
                _ => return Err(format!("无效的派发计划参数 {arg}").into()),
            }
        }
        if (options.write || options.inject_failure) && options.trigger != Trigger::Manual {
            return Err("--write 和 --inject-failure test 只用于手动排查".into());
        }
        Ok(options)
    }

    pub(super) fn for_workflow() -> Result<Self> {
        let reference = env::var("GITHUB_REF")?;
        let trigger = match env::var("CM_CI_TRIGGER").as_deref() {
            Ok("warmup") => Trigger::Warmup,
            Ok("mbx-upgrade") => Trigger::MbxUpgrade,
            Ok("") | Err(_) if env::var("GITHUB_EVENT_NAME").as_deref() == Ok("push") => {
                if reference.starts_with("refs/tags/v") {
                    Trigger::Tag
                } else {
                    Trigger::Push
                }
            }
            _ => return Err("当前工作流事件不能派发构建库".into()),
        };
        Ok(Self {
            trigger,
            reference,
            write: false,
            inject_failure: false,
        })
    }

    fn write_cache(&self, line: &str, latest: Option<&str>) -> bool {
        match self.trigger {
            Trigger::Push => line == "main" || Some(line) == latest,
            Trigger::Warmup => line == "main",
            Trigger::Manual => false,
            Trigger::Tag | Trigger::Backfill | Trigger::MbxUpgrade => false,
        }
    }
}

#[derive(Serialize)]
pub(super) struct Plan {
    schema: u8,
    sha: String,
    platform: &'static str,
    pipeline: &'static str,
    trigger: Trigger,
    line: String,
    stages: &'static [Stage],
    inject_failure: Option<Stage>,
    cache: Cache,
    mbx: Option<Mbx>,
}

#[derive(Serialize)]
struct Cache {
    write: bool,
    generation: &'static str,
    sccache: Option<Sccache>,
    deps: Dependencies,
}

#[derive(Serialize)]
struct Sccache {
    dir: String,
    size: &'static str,
    key_prefix: String,
    restore_keys: String,
}

#[derive(Serialize)]
struct Dependencies {
    paths: String,
    key: String,
    restore_keys: String,
}

#[derive(Serialize)]
struct Mbx {
    version: String,
    generation: &'static str,
    toolchain: String,
}

fn branch(reference: &str) -> Option<&str> {
    let line = reference.strip_prefix("refs/heads/")?;
    (line == "main" || line.starts_with("release/")).then_some(line)
}

fn version_line(root: &Path, options: &Options) -> Result<String> {
    let reference = &options.reference;
    if matches!(options.trigger, Trigger::Tag | Trigger::Backfill) {
        if !reference.starts_with("refs/tags/v") {
            return Err("tag 派发要求 refs/tags/v*".into());
        }
        let output = capture(command(root, "git").args([
            "for-each-ref",
            "--contains=HEAD",
            "--sort=-version:refname",
            "--format=%(refname:strip=3)",
            "refs/remotes/origin/release/",
        ]))?;
        return Ok(std::str::from_utf8(&output.stdout)?
            .lines()
            .next()
            .unwrap_or("main")
            .to_owned());
    }
    let line = branch(reference).ok_or("派发计划要求 main 或 release/* 的完整引用")?;
    if matches!(options.trigger, Trigger::Warmup | Trigger::MbxUpgrade) && line != "main" {
        return Err("预热和 mbx 升级检查只从 main 派发".into());
    }
    Ok(line.to_owned())
}

fn sccache(platform: &Platform, line: &str, toolchain: &str) -> Sccache {
    let prefix = format!(
        "cm-{CACHE_GENERATION}-sccache-{}-{toolchain}-",
        platform.name
    );
    let key_prefix = format!("{prefix}{}-", line.replace('/', "-"));
    let mut restore_keys = key_prefix.clone();
    if line != "main" {
        restore_keys.push_str(&format!("\n{prefix}main-"));
    }
    Sccache {
        dir: format!("cm/{SCCACHE_DIR}"),
        size: platform.sccache_size,
        key_prefix,
        restore_keys,
    }
}

fn tracked(root: &Path, revision: &str, file: &str) -> Result<Vec<u8>> {
    let object = format!("{revision}:{file}");
    Ok(capture(command(root, "git").args(["show", &object]))?.stdout)
}

fn dependencies(
    root: &Path,
    revision: &str,
    platform: &Platform,
    version: Option<&str>,
) -> Result<Dependencies> {
    let tracked_files =
        capture(command(root, "git").args(["ls-tree", "-r", "-z", "--name-only", revision]))?;
    let mut hash = Sha256::new();
    let tool = version.map_or_else(
        || {
            format!(
                "{} {}",
                platform.sccache_filename(),
                platform.sccache_sha256
            )
        },
        |version| format!("mbx {version}"),
    );
    hash.update(tool.as_bytes());
    for path in std::str::from_utf8(&tracked_files.stdout)?.split_terminator('\0') {
        let lock = matches!(
            path.rsplit('/').next(),
            Some("Cargo.lock" | "rust-toolchain.toml")
        ) || path == "upstream.toml";
        if !lock && !path.starts_with("integration/codex/patches/") {
            continue;
        }
        let bytes = tracked(root, revision, path)?;
        // 上游锁文件由固定提交及修改 Cargo.lock 的补丁共同确定。
        if lock
            || bytes
                .split(|byte| *byte == b'\n')
                .any(|line| line.starts_with(b"diff --git ") && line.ends_with(b"/Cargo.lock"))
        {
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(&bytes);
        }
    }
    let prefix = format!("cm-{CACHE_GENERATION}-deps-{}-", platform.name);
    Ok(Dependencies {
        paths: platform.dependency_paths(),
        key: format!("{prefix}{:x}", hash.finalize()),
        restore_keys: prefix,
    })
}

pub(super) fn make(
    root: &Path,
    platform: &Platform,
    kind: Kind,
    options: &Options,
) -> Result<Plan> {
    let line = version_line(root, options)?;
    if (kind == Kind::Mbx
        && (matches!(options.trigger, Trigger::Tag | Trigger::Backfill) || line != "main"))
        || (options.trigger == Trigger::MbxUpgrade && kind != Kind::Mbx)
    {
        return Err("实验库只接受 main 实验、预热或独立升级，禁止代发".into());
    }
    let revision = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    let sha = std::str::from_utf8(&revision.stdout)?.trim();
    if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("HEAD 必须是完整提交 SHA".into());
    }
    if options.trigger == Trigger::Backfill {
        if kind != Kind::Standard {
            return Err("正式补发只允许指定标准库".into());
        }
        let tag = &options.reference;
        capture(command(root, "git").args(["check-ref-format", tag]))?;
        let revision = capture(command(root, "git").args([
            "rev-parse",
            "--verify",
            &format!("{tag}^{{commit}}"),
        ]))?;
        if std::str::from_utf8(&revision.stdout)?.trim() != sha {
            return Err("补发提交与原始标签不符".into());
        }
    }
    let latest = env::var("CM_LATEST_MAINTENANCE_BRANCH").ok();
    let (_, mut cache, mbx) = cache_inputs(root, sha, platform, kind, &line)?;
    cache.write = options.write_cache(&line, latest.as_deref());
    Ok(Plan {
        schema: 1,
        sha: sha.to_owned(),
        platform: platform.name,
        pipeline: if kind == Kind::Standard {
            "sccache"
        } else {
            "mbx"
        },
        trigger: if options.trigger == Trigger::Backfill {
            Trigger::Tag
        } else {
            options.trigger
        },
        line,
        stages: if options.trigger == Trigger::Warmup {
            &PRODUCTION[..2]
        } else {
            PRODUCTION
        },
        inject_failure: options.inject_failure.then_some(Stage::Test),
        cache,
        mbx,
    })
}

fn cache_inputs(
    root: &Path,
    sha: &str,
    platform: &Platform,
    kind: Kind,
    line: &str,
) -> Result<(String, Cache, Option<Mbx>)> {
    let file = tracked(root, sha, "rust-toolchain.toml")?;
    let table = toml::from_str::<toml::Table>(std::str::from_utf8(&file)?)?;
    let toolchain = table
        .get("toolchain")
        .and_then(|value| value.get("channel"))
        .and_then(toml::Value::as_str)
        .filter(|version| release_version(version))
        .ok_or("rust-toolchain.toml 必须固定完整 Rust 版本")?;
    let cache_sccache = (kind == Kind::Standard).then(|| sccache(platform, line, toolchain));
    let mbx = if kind == Kind::Mbx {
        let version = env::var("CM_CI_MBX_VERSION")
            .ok()
            .filter(|version| !version.is_empty())
            .unwrap_or_else(|| MBX_VERSION.trim().to_owned());
        if !release_version(&version) {
            return Err("mbx 版本应为正式版 x.y.z".into());
        }
        Some(Mbx {
            version,
            generation: CACHE_GENERATION,
            toolchain: toolchain.to_owned(),
        })
    } else {
        None
    };
    let cache = Cache {
        write: false,
        generation: CACHE_GENERATION,
        sccache: cache_sccache,
        deps: dependencies(
            root,
            sha,
            platform,
            mbx.as_ref().map(|mbx| mbx.version.as_str()),
        )?,
    };
    Ok((toolchain.to_owned(), cache, mbx))
}

// 只由构建端在交接前固定。接收端不得根据待恢复的文件重建这份计划。
fn musl(root: &Path, platform: &Platform, kind: Kind) -> Result<serde_json::Value> {
    use super::fingerprint::{digest, hash_file};
    use serde_json::json;

    let target = platform.reference;
    if !target.ends_with("-linux-musl") {
        return Err("仅支持 Linux musl 目标".into());
    }
    let head = capture(command(root, "git").args(["rev-parse", "HEAD"]))?;
    let source = std::str::from_utf8(&head.stdout)?.trim();
    if !candidate::is_sha(source) {
        return Err("交付来源不完整".into());
    }
    let worker = kind.worker(super::workers::owner(candidate::REPOSITORY)?, platform);
    let component = |role: &str, dir: &str| -> Result<serde_json::Value> {
        let report = hash_file(&root.join("target").join(dir).join("verified.json"))?;
        let key = digest(
            "cm.linux.musl.v1",
            [
                ("source", source),
                ("target", target),
                ("worker", worker.as_str()),
                ("role", role),
                ("report", report.as_str()),
            ],
        );
        Ok(json!({"report": report, "fingerprint": key}))
    };
    Ok(json!({
        "schema": "cm.linux.musl.v1", "purpose": "verification-only",
        "source": source, "platform": platform.name, "target": target,
        "pipeline": kind, "worker": worker,
        "host": component("host", "musl-host")?,
        "dynamic": component("dynamic", "musl")?,
    }))
}

pub(super) fn print(root: &Path, platform: &Platform, kind: Kind, args: &[String]) -> Result {
    if args == ["--musl"] {
        println!("{}", musl(root, platform, kind)?);
        return Ok(());
    }
    if let [flag, file] = args
        && flag == "--test"
    {
        let request = serde_json::from_slice(&std::fs::read(file)?)?;
        println!("{}", candidate::make(root, platform, kind, request)?);
        return Ok(());
    }
    let plan = make(root, platform, kind, &Options::parse(args)?)?;
    println!("{}", serde_json::to_string(&plan)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::{PLATFORMS, SCCACHE_VERSION};

    #[test]
    fn release_targets_match_the_author_support_table() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/manifest.md");
        let doc = std::fs::read_to_string(path).unwrap();
        let table = doc.split_once("| 平台 | target | cpu | 后缀 |").unwrap().1;
        let rows = table.lines().skip(2).take_while(|s| s.starts_with('|'));
        assert_eq!(rows.clone().count(), PLATFORMS.len());
        for p in PLATFORMS {
            let prefix = format!("| {} | {} |", p.name, p.reference);
            assert!(rows.clone().any(|row| row.starts_with(&prefix)), "{prefix}");
        }
    }

    #[test]
    fn cache_settings_cover_all_workers() {
        assert_eq!(PLATFORMS.len(), 6);
        assert!(release_version(MBX_VERSION.trim()));
        assert!(release_version(SCCACHE_VERSION));
        assert_eq!(
            PLATFORMS[4].sccache_filename(),
            PLATFORMS[5].sccache_filename()
        );
        for platform in PLATFORMS {
            let file = platform.sccache_filename();
            assert!(file.contains(platform.sccache_target));
            assert_eq!(platform.sccache_sha256.len(), 64);
            assert!(
                platform
                    .sccache_sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            );
            assert_eq!(platform.dependency_paths().lines().count(), 4);
            let cache = sccache(platform, "main", "1.95.0");
            assert_eq!(cache.dir, "cm/target/ci-sccache");
            assert_eq!(cache.size, platform.sccache_size);
            assert_eq!(
                cache.key_prefix,
                format!("cm-g2-sccache-{}-1.95.0-main-", platform.name)
            );
            assert_eq!(cache.restore_keys, cache.key_prefix);
        }
    }

    #[test]
    fn cache_policy_and_restore_order() {
        use Trigger::*;
        for (trigger, line, explicit, expected) in [
            (Push, "main", false, true),
            (Push, "release/0.175", false, true),
            (Push, "release/0.174", false, false),
            (Tag, "release/0.175", false, false),
            (Warmup, "main", false, true),
            (MbxUpgrade, "main", false, false),
            (Manual, "main", false, false),
            (Manual, "main", true, false),
        ] {
            let options = Options {
                trigger,
                reference: format!("refs/heads/{line}"),
                write: explicit,
                inject_failure: false,
            };
            assert_eq!(options.write_cache(line, Some("release/0.175")), expected);
        }
        let cache = sccache(&PLATFORMS[0], "release/0.175", "1.95.0");
        assert_eq!(
            cache.key_prefix,
            "cm-g2-sccache-linux-x64-1.95.0-release-0.175-"
        );
        assert_eq!(
            cache.restore_keys.lines().collect::<Vec<_>>(),
            [
                cache.key_prefix.as_str(),
                "cm-g2-sccache-linux-x64-1.95.0-main-"
            ],
        );
        assert!(branch("refs/pull/1/merge").is_none());
    }
}
