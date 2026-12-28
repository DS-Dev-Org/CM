// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 每次编译只发布新增的程序。工件 ID 与下载摘要由上传步骤回填。
use std::env;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Result;
use super::programs::{Program, Programs};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Index {
    pub version: u32,
    pub run_id: u64,
    pub attempt: u32,
    pub plan: Value,
    pub programs: Programs,
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub environment: Value,
}

impl Index {
    pub(super) fn from_env() -> Result<Option<Self>> {
        let Ok(raw) = env::var("CM_PLAN") else {
            return Ok(None);
        };
        let plan: Value = serde_json::from_str(&raw)?;
        if plan["schema"] != 2 && plan["schema"] != 3 {
            return Ok(None);
        }
        if !crate::ci::plan::candidate::read_only_entry(&plan)
            || plan["worker"]["repository"] != env::var("GITHUB_REPOSITORY")?
            || plan["worker"]["sha"] != env::var("GITHUB_SHA")?
        {
            return Err("测试产物来源和工作流不匹配".into());
        }
        Ok(Some(Self {
            version: 1,
            run_id: env::var("GITHUB_RUN_ID")?.parse()?,
            attempt: env::var("GITHUB_RUN_ATTEMPT")?.parse()?,
            plan,
            programs: Programs::new(),
            required: vec![],
            environment: Value::Null,
        }))
    }

    pub(super) fn stage(&mut self, root: &Path, program: &Program) -> Result {
        if program.restored.is_some() || !program.fingerprint.unknown.is_empty() {
            return Ok(());
        }
        let dir = root.join(format!("target/ci-upload/{}-{}", self.run_id, self.attempt));
        fs::create_dir_all(&dir)?;
        let key = program.fingerprint.unit.key();
        let file = program.verify(root)?;
        // Windows 的 Host 身份校验拒绝多链接程序。上传的快照也不能随源文件变化。
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        let size = std::io::copy(&mut fs::File::open(&file)?, &mut staged)?;
        if size != program.size
            || crate::ci::fingerprint::hash_file(staged.path())? != program.sha256
        {
            return Err(format!("暂存的程序与编译清单不一致 {key}").into());
        }
        staged.persist(dir.join(format!("{key}.bin")))?;
        self.programs.insert(key, program.clone());
        let mut index = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut index, self)?;
        index.persist(dir.join("programs.json"))?;
        Ok(())
    }
}

pub(super) fn publish_output(index: &Index) -> Result {
    if index.programs.len() == 1
        && let Some(output) = env::var_os("GITHUB_OUTPUT")
    {
        writeln!(
            fs::OpenOptions::new().append(true).open(output)?,
            "cm_units=true"
        )?;
    }
    Ok(())
}

pub(super) fn annotate(report: &mut Value, plan: &Value) -> Result {
    let id = env::var("CM_UNITS_ID")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let digest = env::var("CM_UNITS_DIGEST").unwrap_or_default();
    let outcome = env::var("CM_UNITS_OUTCOME").unwrap_or_default();
    let uploaded = outcome == "success"
        && id.is_some_and(|id| id > 0)
        && digest.len() == 64
        && digest.bytes().all(|b| b.is_ascii_hexdigit());
    let run = env::var("GITHUB_RUN_ID")?.parse::<u64>()?;
    let attempt = env::var("GITHUB_RUN_ATTEMPT")?.parse::<u32>()?;
    report["cache_policy"] = json!({
        "reason":env::var("CM_CACHE_DECISION").unwrap_or_default(),
        "dependencies":env::var("CM_DEPS_OUTCOME").unwrap_or_default(),
        "compiler":env::var("CM_COMPILER_OUTCOME").unwrap_or_default(),
        "write":false
    });
    report["source"] = plan["source"].clone();
    report["worker"] = plan["worker"].clone();
    report["dispatch"] = plan["dispatch"].clone();
    report["reuse"] = plan["reuse"].clone();
    report["run_id"] = json!(run);
    report["attempt"] = json!(attempt);
    report["artifact"] = json!({"name":format!("cm-units-{run}-{attempt}"),"status":outcome,"id":id,
        "sha256":digest,"reusable":uploaded,"retention_days":7});
    report["required_stages_passed"] =
        json!(crate::ci::reports::test_stages_complete(plan, report));
    Ok(())
}

fn compatible(plan: &Value, old: &Value) -> bool {
    plan["schema"] == 2
        && plan["purpose"] == "pr"
        && plan["reuse"] == "auto"
        && plan["worker"]["branch"] == "ci-test"
        && plan["cache"]["write"] == false
        && plan["source"]["pr"].as_u64().is_some_and(|n| n > 0)
        && [
            "schema",
            "purpose",
            "worker",
            "platform",
            "pipeline",
            "environment",
        ]
        .iter()
        .all(|key| plan[*key] == old[*key])
        && ["pr", "repository", "base_ref"]
            .iter()
            .all(|key| plan["source"][*key] == old["source"][*key])
}

// 只有固定入口在检出候选前用只读权限取得的目录可作为输入。
pub(super) fn recover(
    root: &Path,
    units: &[crate::ci::fingerprint::Fingerprint],
    report: &mut Value,
) -> Result<Programs> {
    let Some(current) = Index::from_env()? else {
        return Ok(Programs::new());
    };
    let staging = root.parent().ok_or("测试根目录缺失")?.join("cm-verified");
    verified(root, units, report, &current.plan, &staging)
}

pub(super) fn verified(
    root: &Path,
    units: &[crate::ci::fingerprint::Fingerprint],
    report: &mut Value,
    plan: &Value,
    staging: &Path,
) -> Result<Programs> {
    let mut available = Programs::new();
    let split = plan["schema"] == 3;
    if (split && plan["role"] != "accept")
        || (!split && (plan["schema"] != 2 || plan["purpose"] != "pr" || plan["reuse"] != "auto"))
    {
        report["binary_restore"] = json!({"reason":"binary reuse disabled","sources":[]});
        return Ok(available);
    }
    let catalog: Value = serde_json::from_slice(&fs::read(staging.join("sources.json"))?)?;
    let decisions = if split && report["environments"]["worker"].is_object() {
        let rows = crate::ci::environment::restore(
            root,
            staging,
            plan,
            units,
            &report["environments"]["worker"],
        )?;
        report["environment_checks"] = rows.clone();
        Some(rows)
    } else {
        None
    };
    for origin in catalog["sources"].as_array().ok_or("缺少测试产物索引")? {
        let id = origin["run"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("工件运行身份无效")?;
        let artifact = origin["id"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or("工件编号无效")?;
        let dir = staging.join(if split { artifact } else { id }.to_string());
        let index: Index = serde_json::from_slice(&fs::read(dir.join("programs.json"))?)?;
        if split {
            let refs = plan["origins"].as_array().ok_or("缺少已核对来源")?;
            let authorized = refs
                .iter()
                .find(|entry| entry["id"] == artifact)
                .ok_or("工件未获准")?;
            if authorized["run"] != id
                || authorized["attempt"] != index.attempt
                || authorized["digest"] != origin["digest"]
                || authorized["source"] != origin["sha"]
                || index.plan["worker"]["sha"] != authorized["worker"]
                || index.plan["worker"]["sha256"] != authorized["template"]
                || index.plan["pipeline"] != plan["pipeline"]
                || index.plan["platform"] != plan["platform"]
                || index.plan["worker"]["repository"] != plan["worker"]["repository"]
            {
                return Err("生产记录不符".into());
            }
            if index.version == 2 {
                if index.plan["schema"] != 3
                    || index.plan["role"] != "produce"
                    || index.plan["scope"] != plan["scope"]
                {
                    return Err("生产权限不符".into());
                }
            } else if index.version != 1
                || index.plan["schema"] != 2
                || authorized["name"] != "units"
            {
                return Err("未知工件格式".into());
            }
            let selected = authorized["programs"]
                .as_object()
                .ok_or("缺少核验过的程序")?;
            if selected.len() != index.programs.len()
                || index.programs.iter().any(|(key, p)| {
                    let expected = &authorized["programs"][key];
                    p.restored.is_some()
                        || p.fingerprint.unit.key() != *key
                        || expected["fingerprint"] != p.fingerprint.digest
                        || expected["sha256"] != p.sha256
                        || expected["size"] != p.size
                })
            {
                return Err("程序与原始证据不符".into());
            }
        }
        if (!split && (!compatible(plan, &index.plan) || index.version != 1))
            || index.run_id != id
            || origin["attempt"] != index.attempt
            || index.plan["source"]["sha"] != origin["sha"]
            || !origin["id"].is_u64()
        {
            return Err("不能使用此来源的测试程序".into());
        }
        for fp in units {
            let key = fp.unit.key();
            if available.contains_key(&key) || !fp.unknown.is_empty() {
                continue;
            }
            let Some(program) = index.programs.get(&key) else {
                continue;
            };
            if program.nextest.is_none()
                && matches!(fp.unit, crate::ci::fingerprint::Unit::Test { .. })
            {
                if index.version >= 2 {
                    return Err(format!("新格式程序缺少 nextest 清单 {key}").into());
                }
                report["test_misses"][&key] = json!("legacy: missing nextest metadata");
            }
            let source = dir.join(format!("{key}.bin"));
            if !source.symlink_metadata()?.is_file()
                || source.metadata()?.len() != program.size
                || crate::ci::fingerprint::hash_file(&source)? != program.sha256
            {
                return Err(format!("恢复文件校验失败 {key}").into());
            }
            if program.fingerprint != *fp {
                report["input_changes"][&key][id.to_string()] =
                    json!(fp.differences(&program.fingerprint));
            }
            if !decisions.as_ref().map_or_else(
                || program.fingerprint == *fp,
                |rows| rows[&key]["allowed"] == true && rows[&key]["artifact"] == artifact,
            ) {
                continue;
            }
            let target = program.path(root)?;
            let parent = target.parent().ok_or("程序目录无效")?;
            fs::create_dir_all(parent)?;
            if !parent.canonicalize()?.starts_with(root.canonicalize()?) {
                return Err("程序目录不在当前工作区".into());
            }
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            std::io::copy(&mut fs::File::open(&source)?, &mut tmp)?;
            if env::consts::OS != "windows" {
                crate::ci::run_command(
                    crate::ci::command(root, "chmod").arg("700").arg(tmp.path()),
                )?;
            }
            tmp.persist(&target)?;
            let mut ready = program.clone();
            ready.restored = Some(origin.clone());
            ready.verify(root)?;
            available.insert(key, ready);
        }
    }
    report["binary_restore"] = json!({"reason":catalog["reason"],"sources":catalog["sources"]});
    Ok(available)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::fingerprint::{Fingerprint, Unit, hash_file};

    #[test]
    fn rejects_cross_pipeline_even_with_identical_host_sources() {
        let mut plan = json!({"schema":2,"purpose":"pr","reuse":"auto",
            "worker":{"branch":"ci-test"},"cache":{"write":false},
            "source":{"pr":1,"repository":"CM","base_ref":"main"},
            "platform":"linux-x64","pipeline":"standard"});
        assert!(compatible(&plan, &plan));
        let old = plan.clone();
        plan["pipeline"] = json!("mbx");
        assert!(!compatible(&plan, &old));
        assert!(!compatible(&old, &plan));
    }

    #[test]
    fn staged_unit_index_excludes_recovered_files_and_release_packages() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let disk = "target/cm-test-mods/debug/fixture.dll";
        fs::create_dir_all(root.join("target/cm-test-mods/debug")).unwrap();
        fs::write(root.join(disk), b"unit").unwrap();
        let mut program = Program {
            fingerprint: Fingerprint {
                unit: Unit::Mod {
                    name: "fixture".into(),
                },
                dir: "tests/mods/fixture".into(),
                version: 1,
                digest: "1".repeat(64),
                files: Default::default(),
                inputs: [("platform".to_string(), "windows-x64".to_string())].into(),
                unknown: Default::default(),
            },
            file: disk.into(),
            sha256: hash_file(&root.join(disk)).unwrap(),
            size: 4,
            restored: None,
            nextest: None,
        };
        let mut index = Index {
            version: 1,
            run_id: 123,
            attempt: 2,
            plan: json!({"source":{"sha":"b".repeat(40)},"worker":{"branch":"ci-test"},"platform":"windows-x64","pipeline":"standard"}),
            programs: Programs::new(),
            required: vec![],
            environment: Value::Null,
        };
        index.stage(root, &program).unwrap();
        program.restored = Some(json!({"run":122}));
        program.fingerprint.unit = Unit::Mod {
            name: "restored".into(),
        };
        index.stage(root, &program).unwrap();
        let path = root.join("target/ci-upload/123-2");
        let data: Index =
            serde_json::from_slice(&fs::read(path.join("programs.json")).unwrap()).unwrap();
        assert_eq!(data.programs.len(), 1);
        assert_eq!(
            data.programs["mod-fixture"].sha256,
            hash_file(&path.join("mod-fixture.bin")).unwrap()
        );
        assert!(!root.join("target/ci-output").exists());
        assert!(!path.join("mod-restored.bin").exists());

        fs::write(root.join(disk), b"recompiled").unwrap();
        assert_eq!(fs::read(path.join("mod-fixture.bin")).unwrap(), b"unit");
        fs::write(path.join("mod-fixture.bin"), b"separate upload").unwrap();
        assert_eq!(fs::read(root.join(disk)).unwrap(), b"recompiled");
    }
}
