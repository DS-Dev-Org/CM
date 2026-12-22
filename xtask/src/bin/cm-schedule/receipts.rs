use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Result, safe_id, scope::repo_id, sha};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Ledger {
    pub format: Option<u32>,
    pub intents: BTreeMap<String, Intent>,
    pub receipts: Vec<Receipt>,
    pub failures: BTreeMap<String, String>,
    pub operations: BTreeMap<String, (String, u64)>,
    pub transaction: Option<Transaction>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Transaction {
    pub previous_history: String,
    pub event: Value,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Intent {
    pub repo: String,
    pub base: String,
    pub candidate: String,
    pub target: Target,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    DraftPr {
        branch: String,
    },
    Workflow {
        workflow: String,
        tested: String,
        batch: String,
        #[serde(default)]
        automatic: bool,
    },
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Receipt {
    pub operation: String,
    pub observed: Intent,
    pub reference: Reference,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reference {
    DraftPr {
        number: u64,
        draft: bool,
    },
    Job {
        run: u64,
        attempt: u32,
        job: u64,
        platform: String,
        arch: String,
        started: bool,
        status: Status,
        #[serde(default)]
        run_complete: bool,
        #[serde(default)]
        artifacts: Vec<Artifact>,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    NotStarted,
    Skipped,
    Failed,
    Passed,
    Cancelled,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Artifact {
    pub id: u64,
    pub sha256: String,
}

impl Intent {
    pub fn validate(&self) -> Result<()> {
        if !repo_id(&self.repo) || !sha(&self.base) || !sha(&self.candidate) {
            return Err("外部意图须标明仓库、基线和候选".into());
        }
        match &self.target {
            Target::DraftPr { branch } => {
                if !branch.split('/').all(safe_id) {
                    return Err("PR 意图分支身份无效".into());
                }
            }
            Target::Workflow {
                tested,
                workflow,
                batch,
                ..
            } => {
                if !sha(tested) || !safe_id(workflow) || !safe_id(batch) {
                    return Err("运行意图须标明受测结果、工作流和批次".into());
                }
            }
        }
        Ok(())
    }
}

impl Receipt {
    fn validate(&mut self) -> Result<()> {
        if !safe_id(&self.operation) {
            return Err("回执操作身份无效".into());
        }
        self.observed.validate()?;
        match (&self.observed.target, &mut self.reference) {
            (Target::DraftPr { .. }, Reference::DraftPr { number, draft })
                if *number > 0 && *draft => {}
            (
                Target::Workflow { .. },
                Reference::Job {
                    run,
                    attempt,
                    job,
                    platform,
                    arch,
                    started,
                    status,
                    run_complete,
                    artifacts,
                },
            ) if *run > 0 && *attempt > 0 && *job > 0 && safe_id(platform) && safe_id(arch) => {
                if matches!(
                    status,
                    Status::Queued | Status::NotStarted | Status::Skipped
                ) && *started
                    || matches!(status, Status::Running | Status::Passed) && !*started
                    || !*started && !artifacts.is_empty()
                    || *run_complete && matches!(status, Status::Queued | Status::Running)
                {
                    return Err("作业状态、启动标记与工件冲突".into());
                }
                if artifacts.iter().any(|artifact| {
                    artifact.id == 0
                        || artifact.sha256.len() != 64
                        || !artifact.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                }) {
                    return Err("工件身份或摘要无效".into());
                }
                artifacts
                    .iter_mut()
                    .for_each(|artifact| artifact.sha256.make_ascii_lowercase());
                artifacts.sort_unstable();
                artifacts.dedup();
                if artifacts.windows(2).any(|pair| pair[0].id == pair[1].id) {
                    return Err("同一工件的摘要不同".into());
                }
            }
            _ => return Err("回执种类或来源身份无效".into()),
        }
        Ok(())
    }
}

impl Ledger {
    pub fn add_receipt(&mut self, mut row: Receipt) -> Result<bool> {
        row.validate()?;
        if self.intents.get(&row.operation) != Some(&row.observed) {
            return Err("回执与已登记的仓库、候选或操作身份不符".into());
        }
        if self.receipts.contains(&row) {
            return Ok(false);
        }
        for old in self
            .receipts
            .iter()
            .rev()
            .filter(|old| old.observed.repo == row.observed.repo)
        {
            match (&old.reference, &row.reference) {
                (Reference::DraftPr { number, .. }, Reference::DraftPr { number: new, .. }) => {
                    if (old.operation == row.operation) != (number == new) {
                        return Err("PR 与意图的对应关系冲突，须对账".into());
                    }
                }
                (
                    Reference::Job {
                        run,
                        attempt,
                        job,
                        platform,
                        arch,
                        started,
                        status,
                        run_complete,
                        artifacts,
                    },
                    Reference::Job {
                        run: new_run,
                        attempt: new_attempt,
                        job: new_job,
                        platform: new_platform,
                        arch: new_arch,
                        started: new_started,
                        status: new_status,
                        run_complete: new_complete,
                        artifacts: new_artifacts,
                    },
                ) => {
                    if (old.operation == row.operation) != (run == new_run) {
                        return Err("运行与意图的对应关系冲突，须对账".into());
                    }
                    if run != new_run || attempt != new_attempt || job != new_job {
                        continue;
                    }
                    if platform != new_platform
                        || arch != new_arch
                        || (*started && !*new_started)
                        || (*run_complete && !*new_complete)
                        || !status.allows(*new_status)
                        || artifacts
                            .iter()
                            .any(|artifact| !new_artifacts.contains(artifact))
                    {
                        return Err("平台、作业状态或工件变更冲突，须对账".into());
                    }
                    break;
                }
                _ => {}
            }
        }
        self.receipts.push(row);
        Ok(true)
    }

    pub fn references(&self) -> Value {
        let mut visited = BTreeSet::new();
        let mut references = Vec::new();
        for receipt in self.receipts.iter().rev() {
            let key = match &receipt.reference {
                Reference::DraftPr { number, .. } => {
                    format!("{}/pr/{number}", receipt.observed.repo)
                }
                Reference::Job {
                    run, attempt, job, ..
                } => format!("{}/{run}/{attempt}/{job}", receipt.observed.repo),
            };
            if visited.insert(key) {
                let mut value = json!(receipt);
                if matches!(&receipt.reference, Reference::Job { status: Status::Passed, artifacts, .. } if artifacts.is_empty())
                {
                    value["evidence"] = json!("待采集");
                }
                references.push(value);
            }
        }
        json!(references)
    }

    pub fn pending(&self) -> Vec<&String> {
        self.intents
            .keys()
            .filter(|id| !self.receipts.iter().any(|row| &row.operation == *id))
            .collect()
    }
}

impl Status {
    fn allows(self, next: Self) -> bool {
        self == next
            || self == Self::Queued
            || (self == Self::Running
                && matches!(next, Self::Failed | Self::Passed | Self::Cancelled))
    }
}
