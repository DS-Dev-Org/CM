use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Result, object, safe_id, sha};

#[derive(Deserialize)]
pub struct Policy {
    pub version: u32,
    pub limits: Limits,
    pub rules: Vec<Rule>,
    #[serde(skip)]
    pub fingerprint: String,
    #[serde(default)]
    manual_only: Vec<String>,
    #[serde(default)]
    after_v01: Vec<String>,
    #[serde(default)]
    native_switch: Gate,
    #[serde(default)]
    release: Gate,
}

#[derive(Deserialize, Serialize)]
pub struct Limits {
    pub heavy_batches: usize,
    pub product_reserve: usize,
    pub awaiting_heavy_batches: Option<usize>,
    pub integration_batches: usize,
    pub active_default: Option<usize>,
    pub active_independent: Option<usize>,
    pub active_temporary: Option<usize>,
}

#[derive(Deserialize)]
pub struct Rule {
    tasks: Vec<String>,
    #[serde(default)]
    needs: Vec<String>,
    develop: Option<String>,
    integrate: Option<String>,
}

#[derive(Default, Deserialize)]
struct Gate {
    #[serde(default)]
    requires: Vec<String>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    #[default]
    Develop,
    Integrate,
    NativeSwitch,
    Release,
}

#[derive(Deserialize, Serialize)]
pub struct Claim {
    pub task: String,
    pub repo: String,
    pub worktree: PathBuf,
    pub branch: String,
    pub base: String,
    pub paths: Vec<String>,
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub stage: Stage,
    #[serde(default)]
    pub read_only: bool,
    pub batch: Option<Batch>,
}

#[derive(Deserialize, Serialize)]
pub struct Batch {
    pub id: String,
    pub product: bool,
}

pub struct Worktree {
    pub root: PathBuf,
    pub head: String,
    paths: Vec<Vec<String>>,
}

pub type TaskIndex = BTreeMap<String, Vec<bool>>;

impl Policy {
    pub fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)?;
        let mut policy: Self = yaml_serde::from_str(&contents).map_err(|_| "依赖表格式无效")?;
        let limits = &policy.limits;
        if !matches!(policy.version, 1 | 2)
            || limits.heavy_batches == 0
            || limits.product_reserve > limits.heavy_batches
            || limits.integration_batches == 0
            || (policy.version == 2
                && !matches!(
                    (limits.active_default, limits.active_independent, limits.active_temporary, limits.awaiting_heavy_batches),
                    (Some(1), Some(second), Some(third), Some(_)) if second >= 1 && third >= second
                ))
        {
            return Err("依赖表版本或容量无效".into());
        }
        policy.fingerprint = crate::journal::digest(contents.as_bytes());
        Ok(policy)
    }

    fn rule(&self, id: &str) -> Option<&Rule> {
        let mut rules = self
            .rules
            .iter()
            .filter(|rule| rule.tasks.iter().any(|task| task == id));
        let rule = rules.next()?;
        rules.next().is_none().then_some(rule)
    }

    fn dependency_errors(&self, tasks: &TaskIndex, task: &str, stage: Stage) -> BTreeSet<String> {
        self.task_errors(tasks, task, stage, false)
    }

    fn task_errors(
        &self,
        tasks: &TaskIndex,
        task: &str,
        stage: Stage,
        inspect_done: bool,
    ) -> BTreeSet<String> {
        let mut errors = BTreeSet::new();
        match tasks.get(task).map(Vec::as_slice) {
            Some([true]) if !inspect_done => {
                errors.insert(format!("{task} 已完成"));
            }
            Some([_]) => {}
            _ => {
                errors.insert(format!("{task} 缺少唯一的 OpenSpec 原文编号"));
            }
        }
        let Some(rule) = self.rule(task) else {
            errors.insert(format!("{task} 缺少唯一依赖映射"));
            return errors;
        };
        let (change, _) = task.split_once('/').unwrap_or((task, ""));
        if self.manual_only.iter().any(|id| id == change) {
            errors.insert(format!("{task} 须按手动入口核实"));
        }
        if self.after_v01.iter().any(|id| id == change) {
            errors.insert(format!("{task} 须核实 v0.1 已发布"));
        }
        let requirement = if stage == Stage::Develop {
            &rule.develop
        } else {
            &rule.integrate
        };
        if requirement.as_ref().is_none_or(String::is_empty) {
            errors.insert(format!("{task} 缺少当前阶段的条件"));
        }
        let mut chain = BTreeSet::from([task]);
        let mut checked = BTreeSet::new();
        let stage_gates: &[&Gate] = match stage {
            Stage::Develop | Stage::Integrate => &[],
            Stage::NativeSwitch => &[&self.native_switch],
            Stage::Release => &[&self.native_switch, &self.release],
        };
        for need in rule
            .needs
            .iter()
            .chain(stage_gates.iter().flat_map(|gate| &gate.requires))
        {
            self.visit(tasks, need, &mut chain, &mut checked, &mut errors);
        }
        errors
    }

    fn visit<'a>(
        &'a self,
        tasks: &TaskIndex,
        id: &'a str,
        chain: &mut BTreeSet<&'a str>,
        checked: &mut BTreeSet<&'a str>,
        errors: &mut BTreeSet<String>,
    ) {
        if !chain.insert(id) {
            errors.insert(format!("依赖循环涉及 {id}"));
            return;
        }
        if checked.insert(id) {
            match tasks.get(id).map(Vec::as_slice) {
                Some([true]) => {}
                Some([false]) => {
                    errors.insert(format!("前置 {id} 未完成"));
                }
                _ => {
                    errors.insert(format!("前置 {id} 缺少唯一原文编号"));
                }
            }
            if let Some(rule) = self.rule(id) {
                for need in &rule.needs {
                    self.visit(tasks, need, chain, checked, errors);
                }
            } else if self
                .rules
                .iter()
                .any(|rule| rule.tasks.iter().any(|task| task == id))
            {
                errors.insert(format!("前置 {id} 的依赖映射有歧义"));
            }
        }
        chain.remove(id);
    }

    pub fn readiness(&self, tasks: &TaskIndex) -> Value {
        let mut ready = Vec::new();
        let mut blocked = BTreeMap::new();
        for id in self
            .rules
            .iter()
            .flat_map(|rule| &rule.tasks)
            .collect::<BTreeSet<_>>()
        {
            if tasks.get(id).map(Vec::as_slice) == Some(&[true]) {
                continue;
            }
            let errors = self.dependency_errors(tasks, id, Stage::Develop);
            if errors.is_empty() {
                ready.push(id);
            } else {
                blocked.insert(id, errors);
            }
        }
        json!({"dependency_ready": ready, "dependency_blocked": blocked})
    }

    pub fn check(
        &self,
        planning: &Path,
        tasks: &TaskIndex,
        state: &Value,
        claim: &Claim,
        work: &Worktree,
    ) -> Result<Value> {
        let mut errors = self.dependency_errors(tasks, &claim.task, claim.stage);
        let mut conflicts = Vec::new();
        if !claim.read_only
            && claim.stage == Stage::Develop
            && let Some(limit) = crate::efficiency::Admission::read(state)?.limit
            && object(state, "tasks")?
                .values()
                .filter(|row| row["phase"] == "claimed")
                .count()
                >= limit
        {
            errors.insert("新增开发并发达到当前效率上限".to_string());
        }
        if !claim.read_only {
            if work.paths.is_empty() && claim.interfaces.is_empty() {
                errors.insert("缺少可写路径或接口范围".to_string());
            }
            let integration = &state["integration"];
            let integration_scope = (integration.is_object() && integration_in_use(integration))
                .then_some(("integration", integration));
            let occupied = object(state, "tasks")?
                .iter()
                .map(|(id, record)| (id.as_str(), record))
                .chain(integration_scope);
            for (id, record) in occupied {
                if record["phase"] == "handed_off" {
                    continue;
                }
                let old_repo = record["repo"]
                    .as_str()
                    .or(state["repo"].as_str())
                    .unwrap_or_default();
                if !claim.repo.eq_ignore_ascii_case(old_repo) {
                    continue;
                }
                let old_root = record["worktree"].as_str().map(|path| planning.join(path));
                let same_worktree = old_root
                    .as_ref()
                    .and_then(|path| path.canonicalize().ok())
                    .is_some_and(|old| old == work.root);
                let mut intersections = Vec::new();
                for path in strings(&record["paths"])
                    .filter(|path| !strings(&record["released"]).any(|p| p == *path))
                {
                    let resolved = old_root
                        .as_ref()
                        .and_then(|root| canonical(root, path).ok());
                    let normalized = resolved.or_else(|| relative(path).ok());
                    if normalized
                        .is_some_and(|path| work.paths.iter().any(|new| overlap(new, &path)))
                    {
                        intersections.push(path);
                    }
                }
                let interfaces: Vec<_> = strings(&record["interfaces"])
                    .filter(|intf| claim.interfaces.iter().any(|candidate| candidate == *intf))
                    .collect();
                if !intersections.is_empty()
                    || !interfaces.is_empty()
                    || id == claim.task
                    || same_worktree
                {
                    conflicts.push(
                        json!({"task": id, "owner": record["owner"], "paths": intersections,
                        "interfaces": interfaces, "same_worktree": same_worktree,
                        "reason": "需核实原占用或由原执行者明确交接"}),
                    );
                }
            }
        } else {
            errors.clear();
        }
        let capacity = capacity(state, &self.limits)?;
        let reservation = if claim.read_only {
            None
        } else {
            claim
                .batch
                .as_ref()
                .map(|batch| capacity.admit(&self.limits, batch, &work.head))
                .transpose()?
        };
        if reservation == Some("blocked") {
            errors.insert("重型或待验容量已满".to_string());
        }
        if !claim.read_only
            && claim.stage != Stage::Develop
            && capacity.integration >= self.limits.integration_batches
        {
            errors.insert("集成批次已满".to_string());
        }
        Ok(json!({
            "allowed": errors.is_empty() && conflicts.is_empty(),
            "task": claim.task, "head": work.head, "capacity": capacity,
            "reservation": reservation, "conflicts": conflicts, "blockers": errors,
            "stage_conditions": self.rule(&claim.task).and_then(|rule| if claim.stage == Stage::Develop {
                rule.develop.as_ref()
            } else {
                rule.integrate.as_ref()
            }),
        }))
    }
}

pub fn task_index(root: &Path) -> Result<TaskIndex> {
    let changes = root.join("openspec/changes");
    let mut index = BTreeMap::new();
    for directory in [changes.clone(), changes.join("archive")] {
        if !directory.exists() {
            continue;
        }
        for dir in fs::read_dir(directory)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                continue;
            }
            let tasks = dir.path().join("tasks.md");
            if !tasks.is_file() {
                continue;
            }
            let folder = dir.file_name();
            let folder = folder.to_str().ok_or("变更目录名必须为 UTF-8")?;
            let name = if folder.as_bytes().get(10) == Some(&b'-')
                && folder.as_bytes().get(4) == Some(&b'-')
                && folder.as_bytes().get(7) == Some(&b'-')
                && folder.as_bytes()[..10]
                    .iter()
                    .all(|byte| byte.is_ascii_digit() || *byte == b'-')
            {
                &folder[11..]
            } else {
                folder
            };
            let mut parts = name.splitn(3, '-');
            let kind = parts.next().unwrap_or_default();
            let serial = parts.next().unwrap_or_default();
            let short = if !serial.is_empty() && serial.bytes().all(|byte| byte.is_ascii_digit()) {
                format!("{kind}-{serial}")
            } else {
                name.to_string()
            };
            for line in fs::read_to_string(tasks)?.lines() {
                let line = line.trim_start();
                let (done, text) = if let Some(text) = line.strip_prefix("- [ ] ") {
                    (false, text)
                } else if let Some(text) = line
                    .strip_prefix("- [x] ")
                    .or_else(|| line.strip_prefix("- [X] "))
                {
                    (true, text)
                } else {
                    continue;
                };
                let number = text
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches('.');
                if number.contains('.')
                    && number.split('.').all(|part| {
                        !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                    })
                {
                    index
                        .entry(format!("{short}/{number}"))
                        .or_insert_with(Vec::new)
                        .push(done);
                }
            }
        }
    }
    Ok(index)
}

pub fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

pub fn repo_id(repo: &str) -> bool {
    repo.split_once('/')
        .is_some_and(|(owner, name)| safe_id(owner) && safe_id(name))
}

pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err("无法核对 Git 工作树、分支或基线".into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

impl Worktree {
    pub fn inspect(root: &Path, claim: &Claim) -> Result<Self> {
        if !repo_id(&claim.repo) || !sha(&claim.base) || claim.task.is_empty() {
            return Err("仓库、任务或基线身份无效".into());
        }
        let root = fs::canonicalize(root.join(&claim.worktree))?;
        let git_root = fs::canonicalize(git(&root, &["rev-parse", "--show-toplevel"])?)?;
        let remote = git(&root, &["remote", "get-url", "origin"])?;
        let repo = [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ]
        .into_iter()
        .find_map(|prefix| remote.strip_prefix(prefix))
        .unwrap_or_default();
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        if root != git_root
            || !claim.repo.eq_ignore_ascii_case(repo)
            || git(&root, &["symbolic-ref", "--short", "HEAD"])? != claim.branch
        {
            return Err("工作树归属、仓库或分支不匹配".into());
        }
        git(&root, &["merge-base", "--is-ancestor", &claim.base, "HEAD"])?;
        let head = git(&root, &["rev-parse", "HEAD"])?;
        let paths = claim
            .paths
            .iter()
            .map(|name| canonical(&root, name))
            .collect::<Result<_>>()?;
        Ok(Self { root, head, paths })
    }
}

fn relative(name: &str) -> Result<Vec<String>> {
    let normalized = name.replace('\\', "/");
    if normalized.contains(':') {
        return Err("写入路径必须是仓库相对路径".into());
    }
    let path = Path::new(&normalized);
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) if !part.eq_ignore_ascii_case(".git") => {
                let part = part.to_str().ok_or("写入路径必须为 UTF-8")?;
                if cfg!(windows) && part.ends_with(['.', ' ']) {
                    return Err("Windows 路径段存在歧义".into());
                }
                parts.push(if cfg!(windows) {
                    part.to_lowercase()
                } else {
                    part.to_string()
                });
            }
            _ => return Err("写入路径必须限定在工作树内".into()),
        }
    }
    if parts.is_empty() {
        return Err("写入路径不能为空或指向整个仓库".into());
    }
    Ok(parts)
}

fn canonical(root: &Path, name: &str) -> Result<Vec<String>> {
    relative(name)?;
    let root = fs::canonicalize(root)?;
    let mut candidate = root.join(name.replace('\\', "/"));
    let mut missing = Vec::new();
    let resolved = loop {
        match fs::symlink_metadata(&candidate) {
            Ok(_) => break fs::canonicalize(&candidate)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(
                    candidate
                        .file_name()
                        .ok_or("找不到路径的已存在父目录")?
                        .to_os_string(),
                );
                candidate.pop();
            }
            Err(error) => return Err(error.into()),
        }
    };
    let mut path = resolved.strip_prefix(&root)?.to_path_buf();
    path.extend(missing.into_iter().rev());
    relative(path.to_str().ok_or("写入路径必须为 UTF-8")?)
}

fn overlap(left: &[String], right: &[String]) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

#[derive(Default, Serialize)]
pub struct Capacity {
    active: BTreeSet<String>,
    maintenance: BTreeSet<String>,
    waiting: BTreeSet<String>,
    integration: usize,
    queued_product: BTreeSet<String>,
    known: BTreeMap<String, (bool, Option<String>)>,
}

pub fn capacity(state: &Value, limits: &Limits) -> Result<Capacity> {
    let mut capacity = Capacity::default();
    for (name, row) in object(state, "batches")? {
        if row["weight"] != "heavy" {
            continue;
        }
        let batch = row["batch_id"].as_str().unwrap_or(name).to_string();
        let product = row["product"].as_bool().unwrap_or(false);
        let head = row["head"].as_str().map(str::to_string);
        let phase = row["phase"].as_str().unwrap_or_default();
        if matches!(
            phase,
            "reserved" | "auto" | "dispatched" | "running" | "in_progress"
        ) {
            capacity.active.insert(batch.clone());
            if !product {
                capacity.maintenance.insert(batch.clone());
            }
        } else if matches!(phase, "queued" | "awaiting_heavy") {
            capacity.waiting.insert(batch.clone());
            if product {
                capacity.queued_product.insert(batch.clone());
            }
        } else {
            continue;
        }
        let known = (product, head);
        if let Some(prior) = capacity.known.insert(batch, known.clone())
            && prior != known
        {
            return Err("同批观测的仓库候选或产品归类不同，须对账".into());
        }
    }
    capacity.waiting.retain(|id| !capacity.active.contains(id));
    capacity
        .queued_product
        .retain(|id| capacity.waiting.contains(id));
    if integration_in_use(&state["integration"]) {
        capacity.integration = limits.integration_batches;
    }
    Ok(capacity)
}

fn integration_in_use(integration: &Value) -> bool {
    !integration.is_null()
        && !matches!(
            integration["phase"].as_str().unwrap_or_default(),
            "idle" | "passed" | "completed" | "failed" | "stale" | "cancelled"
        )
}

impl Capacity {
    pub fn admit(&self, limits: &Limits, batch: &Batch, head: &str) -> Result<&'static str> {
        if !safe_id(&batch.id) {
            return Err("批次身份无效".into());
        }
        if let Some((product, old_head)) = self.known.get(&batch.id) {
            if *product != batch.product || old_head.as_deref().is_some_and(|old| old != head) {
                return Err("批次归类或候选变化，须先对账".into());
            }
            if self.active.contains(&batch.id) {
                return Ok("existing");
            }
        }
        let maintenance_room =
            self.maintenance.len() < limits.heavy_batches - limits.product_reserve;
        if self.active.len() < limits.heavy_batches && (batch.product || maintenance_room) {
            let pending_can_start =
                !self.queued_product.is_empty() || (maintenance_room && !self.waiting.is_empty());
            if !pending_can_start || self.waiting.contains(&batch.id) {
                return Ok("reserved");
            }
        }
        if self.waiting.contains(&batch.id) {
            return Ok("existing");
        }
        if limits
            .awaiting_heavy_batches
            .is_some_and(|limit| self.waiting.len() < limit)
        {
            return Ok("queued");
        }
        Ok("blocked")
    }
}
