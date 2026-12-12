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
}

impl Index {
    pub(super) fn from_env() -> Result<Option<Self>> {
        let Ok(raw) = env::var("CM_PLAN") else {
            return Ok(None);
        };
        let plan: Value = serde_json::from_str(&raw)?;
        if plan["schema"] != 2 {
            return Ok(None);
        }
        if plan["worker"]["branch"] != "ci-test"
            || plan["cache"]["write"] != false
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
        let copy = dir.join(format!("{key}.bin"));
        if fs::hard_link(&file, &copy).is_err() {
            fs::copy(&file, &copy)?;
        }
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
    report["source"] = plan["source"].clone();
    report["worker"] = plan["worker"].clone();
    report["dispatch"] = plan["dispatch"].clone();
    report["reuse"] = plan["reuse"].clone();
    report["run_id"] = json!(run);
    report["attempt"] = json!(attempt);
    report["artifact"] = json!({"name":format!("cm-units-{run}-{attempt}"),"status":outcome,"id":id,
        "sha256":digest,"reusable":uploaded,"retention_days":7});
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci::fingerprint::{Fingerprint, Unit, hash_file};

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
                inputs: Default::default(),
                unknown: Default::default(),
            },
            file: disk.into(),
            sha256: hash_file(&root.join(disk)).unwrap(),
            size: 4,
            restored: None,
        };
        let mut index = Index {
            version: 1,
            run_id: 123,
            attempt: 2,
            plan: json!({"source":{"sha":"b".repeat(40)},"worker":{"branch":"ci-test"},"platform":"windows-x64","pipeline":"standard"}),
            programs: Programs::new(),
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
    }
}
