use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Result, object, receipts::Ledger, scope::strings};

const DASHBOARD_HISTORY: &str = "\n<!-- cm-schedule:legacy-dashboard -->\n";

pub struct Root {
    pub planning: PathBuf,
    pub dependencies: PathBuf,
    state: PathBuf,
    history: PathBuf,
    dashboard: PathBuf,
    lock: PathBuf,
}

pub struct Snapshot {
    pub state: Value,
    pub ledger: Ledger,
    pub history: Vec<Value>,
    history_bytes: Vec<u8>,
    dashboard: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Repair {
    pub event: bool,
    pub dashboard: bool,
}

pub struct Lock {
    path: PathBuf,
    owner: String,
}

impl Root {
    pub fn open(planning: &Path) -> Result<Self> {
        let planning = fs::canonicalize(planning)?;
        let scheduling = planning.join("openspec/scheduling");
        let directory = fs::canonicalize(&scheduling)?;
        if !directory.starts_with(&planning) {
            return Err("调度目录位于规划根之外".into());
        }
        let protected_file = |name: &str| -> Result<PathBuf> {
            let path = directory.join(name);
            if !fs::symlink_metadata(&path)?.is_file()
                || !path.canonicalize()?.starts_with(&directory)
            {
                return Err("调度输入必须是规划根内的普通文件".into());
            }
            Ok(path)
        };
        Ok(Self {
            planning,
            dependencies: protected_file("dependencies.yaml")?,
            state: protected_file("state.json")?,
            history: protected_file("history/events.jsonl")?,
            dashboard: protected_file("dashboard.md")?,
            lock: directory.join(".write-lock"),
        })
    }

    pub fn locked(&self) -> bool {
        !matches!(fs::symlink_metadata(&self.lock), Err(error) if error.kind() == ErrorKind::NotFound)
    }

    pub fn acquire(&self, actor: &str) -> Result<Lock> {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.lock)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                return Err("写锁由他人持有或需核实，保留原锁并重新对账".into());
            }
            Err(error) => return Err(error.into()),
        };
        let owner = format!(
            "cm-schedule/v1 {actor} {} {}\n",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        file.write_all(owner.as_bytes())?;
        file.sync_all()?;
        Ok(Lock {
            path: self.lock.clone(),
            owner,
        })
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let state = fs::read(&self.state)?;
        let state: Value =
            serde_json::from_slice(strip_bom(&state)).map_err(|_| "状态 JSON 无法核实")?;
        let ledger = if let Some(ledger) = state.get("cm_schedule") {
            let ledger: Ledger =
                serde_json::from_value(ledger.clone()).map_err(|_| "工具记录格式无效")?;
            if ledger.format != Some(1) {
                return Err("工具记录版本不受支持".into());
            }
            ledger
        } else {
            Ledger::default()
        };
        let history_bytes = fs::read(&self.history)?;
        let history = std::str::from_utf8(strip_bom(&history_bytes))?
            .lines()
            .map(|line| serde_json::from_str(line).map_err(|_| "历史含不完整或无效事件"))
            .collect::<std::result::Result<Vec<Value>, _>>()?;
        let dashboard = fs::read_to_string(&self.dashboard)?;
        let snapshot = Snapshot {
            state,
            ledger,
            history,
            history_bytes,
            dashboard,
        };
        snapshot.revision()?;
        if !matches!(
            snapshot.state["mode"].as_str(),
            Some("paused" | "reconciling" | "running")
        ) {
            return Err("调度模式无法核实".into());
        }
        object(&snapshot.state, "tasks")?;
        object(&snapshot.state, "batches")?;
        Ok(snapshot)
    }

    pub fn commit(
        &self,
        lock: &Lock,
        snapshot: &mut Snapshot,
        event: Value,
        checkpoint: impl Fn(&str) -> Result<()>,
    ) -> Result<()> {
        lock.verify()?;
        if snapshot.repair()?
            != (Repair {
                event: false,
                dashboard: false,
            })
        {
            return Err("前一修订待恢复，先对账".into());
        }
        let revision = snapshot
            .revision()?
            .checked_add(1)
            .ok_or("修订号已达上限")?;
        if event["revision"].as_u64() != Some(revision) {
            return Err("事件修订号不匹配".into());
        }
        snapshot.ledger.format = Some(1);
        snapshot.ledger.transaction = Some(crate::receipts::Transaction {
            previous_history: digest(&snapshot.history_bytes),
            event: event.clone(),
        });
        snapshot.state["revision"] = json!(revision);
        snapshot.state["updated_at"] = event["at"].clone();
        snapshot.state["cm_schedule"] = serde_json::to_value(&snapshot.ledger)?;
        let bytes = serde_json::to_vec_pretty(&snapshot.state)?;
        checkpoint("before_state")?;
        replace(&self.state, &bytes)?;
        checkpoint("after_state")?;
        lock.verify()?;
        self.append(&event)?;
        checkpoint("after_event")?;
        lock.verify()?;
        replace(&self.dashboard, snapshot.render()?.as_bytes())?;
        Ok(())
    }

    pub fn recover(&self, lock: &Lock, snapshot: &Snapshot) -> Result<Repair> {
        lock.verify()?;
        let repair = snapshot.repair()?;
        if repair.event {
            let transaction = snapshot.ledger.transaction.as_ref().ok_or("缺少事务")?;
            self.append(&transaction.event)?;
        }
        if repair.dashboard {
            lock.verify()?;
            replace(&self.dashboard, snapshot.render()?.as_bytes())?;
        }
        Ok(repair)
    }

    fn append(&self, event: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(event)?;
        bytes.push(b'\n');
        let mut file = OpenOptions::new().append(true).open(&self.history)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    }
}

impl Lock {
    fn verify(&self) -> Result<()> {
        if fs::read_to_string(&self.path).ok().as_deref() != Some(self.owner.as_str()) {
            return Err("写锁归属变化，停止写入".into());
        }
        Ok(())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if self.verify().is_ok() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Snapshot {
    pub fn revision(&self) -> Result<u64> {
        self.state["revision"]
            .as_u64()
            .ok_or_else(|| "状态缺少有效修订号".into())
    }

    pub fn dashboard_revision(&self) -> Option<u64> {
        self.dashboard.lines().find_map(|line| {
            line.strip_prefix("修订 ")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }

    pub fn repair(&self) -> Result<Repair> {
        if !self.history_bytes.ends_with(b"\n") || self.history.is_empty() {
            return Err("历史末尾不完整，保留现场".into());
        }
        let mut prior = None::<u64>;
        for event in &self.history {
            let revision = event["revision"].as_u64().ok_or("历史缺少修订号")?;
            if prior.is_some_and(|previous| previous.checked_add(1) != Some(revision)) {
                return Err("历史修订不连续，保留现场".into());
            }
            prior = Some(revision);
        }
        let revision = self.revision()?;
        let last = prior.ok_or("没有可核实的历史")?;
        let board = self.dashboard_revision().ok_or("看板修订无法核实")?;
        let transaction = self.ledger.transaction.as_ref();
        let event = if last == revision {
            if transaction.is_some_and(|entry| !self.history.contains(&entry.event)) {
                return Err("已落地事件与事务不同，保留现场".into());
            }
            false
        } else if last.checked_add(1) == Some(revision)
            && transaction.is_some_and(|entry| {
                entry.event["revision"].as_u64() == Some(revision)
                    && entry.previous_history == digest(&self.history_bytes)
            })
        {
            true
        } else {
            return Err("状态和历史无法唯一对账，保留现场".into());
        };
        if board > revision || (event && board == revision) {
            return Err("看板先于可核实的历史，保留现场".into());
        }
        Ok(Repair {
            event,
            dashboard: board < revision,
        })
    }

    fn render(&self) -> Result<String> {
        let revision = self.revision()?;
        let mode = self.state["mode"].as_str().ok_or("缺少调度模式")?;
        let mut lines = vec![
            "# CM 并行开发看板".to_string(),
            String::new(),
            format!("修订 {revision} · {mode}"),
            String::new(),
            "## 占用".to_string(),
        ];
        for (id, task) in object(&self.state, "tasks")? {
            let phase = task["phase"].as_str().unwrap_or("待核实");
            if phase != "handed_off" {
                lines.push(format!(
                    "- {id} · {phase} · {}",
                    strings(&task["paths"]).collect::<Vec<_>>().join(", ")
                ));
            }
        }
        lines.push(String::new());
        lines.push("## 外部动作".to_string());
        for (id, intent) in &self.ledger.intents {
            let observations = self
                .ledger
                .receipts
                .iter()
                .filter(|entry| &entry.operation == id)
                .count();
            lines.push(format!(
                "- {id} · {} · {observations} 条已核实回执",
                intent.repo
            ));
        }
        let original = self
            .dashboard
            .split_once(DASHBOARD_HISTORY)
            .map_or(self.dashboard.as_str(), |(_, history)| history);
        Ok(format!(
            "{}\n{DASHBOARD_HISTORY}{original}",
            lines.join("\n")
        ))
    }
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes)
}

fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("文件没有父目录")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(path)?;
    if cfg!(unix) {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
