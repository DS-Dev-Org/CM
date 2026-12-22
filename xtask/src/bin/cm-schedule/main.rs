// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.

mod efficiency;
mod journal;
mod receipts;
mod scope;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use journal::{Root, Snapshot, digest};
use receipts::{Intent, Receipt, Reference, Target};
use scope::{Claim, Policy, Stage, TaskIndex, Worktree, capacity, task_index};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Record {
    coordinator: String,
    revision: u64,
    id: String,
    at: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Claim {
        claim: Claim,
        owner: Option<String>,
    },
    Handoff {
        task: String,
        owner: String,
        candidate: Option<String>,
    },
    Intent {
        intent: Intent,
    },
    Receipt {
        receipt: Receipt,
    },
    Failure {
        code: Failure,
    },
    FinishBatch {
        batch: String,
    },
    ObserveEfficiency {
        input: efficiency::Input,
        comparison: String,
        epoch: u64,
        authorized_limit: usize,
    },
    RollbackEfficiency {
        expected_limit: usize,
        authorized_limit: usize,
    },
    Pause,
    Resume {
        confirmed: bool,
    },
    ConfirmReconciled {
        confirmed: bool,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Rejected,
    Unconfirmed,
    Failed,
}

#[derive(Default, Deserialize)]
struct Reconcile {
    coordinator: Option<String>,
    revision: Option<u64>,
    #[serde(default)]
    receipts: Vec<Receipt>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--version"] {
        println!("cm-schedule {} (记录格式 1)", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(value) => {
            println!("{}", value);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<Value> {
    let [flag, path, command, rest @ ..] = args else {
        return Err("用法 cm-schedule --root <规划根> <summary [起始修订 | --efficiency JSON]|check <JSON>|record <JSON>|reconcile [JSON] [--apply]>".into());
    };
    if flag != "--root" {
        return Err("必须指定 --root 规划根".into());
    }
    let root = Root::open(Path::new(path))?;
    match (command.as_str(), rest) {
        ("summary", []) => summary(&root, None),
        ("summary", [since]) => summary(&root, Some(since.parse()?)),
        ("summary", [flag, input]) if flag == "--efficiency" => {
            efficiency::report(&request(input)?, &root.snapshot()?)
        }
        ("check", [input]) => {
            let request: Claim = request(input)?;
            let policy = Policy::load(&root.dependencies)?;
            let tasks = task_index(&root.planning)?;
            let worktree = Worktree::inspect(&root.planning, &request)?;
            let snapshot = root.snapshot()?;
            policy.check(&root.planning, &tasks, &snapshot.state, &request, &worktree)
        }
        ("record", [input]) => record(&root, request(input)?, |_| Ok(())),
        ("reconcile", []) => reconcile(&root, Reconcile::default(), false),
        ("reconcile", [input]) => reconcile(&root, request(input)?, false),
        ("reconcile", [input, flag]) if flag == "--apply" => {
            reconcile(&root, request(input)?, true)
        }
        _ => Err("参数或子命令无效".into()),
    }
}

fn request<T: DeserializeOwned>(path: &str) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(|_| "请求 JSON 格式无效".into())
}

fn summary(root: &Root, since: Option<u64>) -> Result<Value> {
    let snapshot = root.snapshot()?;
    let policy = Policy::load(&root.dependencies)?;
    let tasks = task_index(&root.planning)?;
    let readiness = policy.readiness(&tasks);
    let mut occupied = Vec::new();
    for (task, row) in object(&snapshot.state, "tasks")? {
        if row["phase"] != "handed_off" {
            occupied.push(
                json!({"task": task, "owner": row["owner"], "phase": row["phase"],
                "paths": row["paths"], "interfaces": row["interfaces"]}),
            );
        }
    }
    let changes: Vec<_> = snapshot.history.iter().filter(|event| {
        since.is_some_and(|since| event["revision"].as_u64().is_some_and(|revision| revision > since))
    }).map(|event| json!({"revision": event["revision"], "event": event["event"], "tasks": event["tasks"]})).collect();
    let status = match snapshot.repair() {
        Ok(repair) => json!({"event_missing": repair.event, "dashboard_stale": repair.dashboard}),
        Err(error) => json!({"blocked": error.to_string()}),
    };
    Ok(json!({
        "revision": snapshot.revision()?, "updated_at": snapshot.state["updated_at"],
        "mode": snapshot.state["mode"], "coordinator": snapshot.state["coordinator"],
        "reconcile_required": snapshot.state["reconcile_required"], "lock_present": root.locked(),
        "dashboard_revision": snapshot.dashboard_revision(), "journal": status,
        "policy_version": policy.version, "limits": policy.limits, "capacity": capacity(&snapshot.state, &policy.limits)?,
        "readiness": readiness, "occupied": occupied, "changes": changes,
        "pending": snapshot.ledger.pending(), "failures": snapshot.ledger.failures,
        "evidence": snapshot.ledger.references(), "development_efficiency": efficiency::Admission::read(&snapshot.state)?,
    }))
}

fn record(root: &Root, request: Record, checkpoint: impl Fn(&str) -> Result<()>) -> Result<Value> {
    if !safe_id(&request.coordinator) || !safe_id(&request.id) || !utc(&request.at) {
        return Err("调度者、操作 ID 或 UTC 时间格式无效".into());
    }
    let work = if let Action::Claim { claim, .. } = &request.action {
        if claim.stage != Stage::Develop || claim.read_only {
            return Err("认领要求可写的开发范围".into());
        }
        Some(Worktree::inspect(&root.planning, claim)?)
    } else {
        None
    };
    if let Action::Handoff {
        task,
        candidate: Some(candidate),
        ..
    } = &request.action
    {
        let before = root.snapshot()?;
        let scope = &before.state["tasks"][task];
        let claim: Claim = serde_json::from_value(json!({
            "task": task, "repo": scope["repo"].as_str().or(before.state["repo"].as_str()),
            "worktree": scope["worktree"], "branch": scope["branch"], "base": scope["base"],
            "paths": scope["paths"], "interfaces": scope["interfaces"].as_array().cloned().unwrap_or_default(),
        })).map_err(|_| "缺少现有认领的工作树范围")?;
        if candidate != &Worktree::inspect(&root.planning, &claim)?.head {
            return Err("交接候选与原工作树当前提交不同".into());
        }
    }
    let lock = root.acquire(&request.coordinator)?;
    let mut snapshot = root.snapshot()?;
    let repair = snapshot.repair()?;
    if repair.event || repair.dashboard {
        return Err("前一修订待恢复，先对账".into());
    }
    let identity = digest(&serde_json::to_vec(&(
        &request.coordinator,
        &request.action,
    ))?);
    let operation = if matches!(&request.action, Action::Receipt { .. }) {
        None
    } else {
        Some(format!("{}/{}", request.action.name(), request.id))
    };
    let matching_actor = snapshot.state["coordinator"] == request.coordinator;
    let valid_resume = matches!(&request.action, Action::Resume { confirmed: true })
        && snapshot.state["mode"] == "paused"
        && snapshot.state["coordinator"].is_null()
        && snapshot.state["reconcile_required"] == true;
    if let Some((prior, revision)) = operation
        .as_ref()
        .and_then(|key| snapshot.ledger.operations.get(key))
    {
        if prior == &identity {
            return Ok(json!({"revision": revision, "applied": false}));
        }
        return Err("同一操作 ID 的内容不同，须对账".into());
    }
    if !matching_actor && !valid_resume {
        return Err("当前调度者身份不符".into());
    }
    let observed = if let Action::Receipt { receipt } = &request.action {
        if receipt.operation != request.id {
            return Err("回执操作 ID 与请求不同".into());
        }
        let mut ledger = snapshot.ledger.clone();
        if !ledger.add_receipt(receipt.clone())? {
            return Ok(json!({"revision": snapshot.revision()?, "applied": false}));
        }
        Some(ledger)
    } else {
        None
    };
    if snapshot.revision()? != request.revision {
        return Err("修订冲突，请重新读取".into());
    }
    let running =
        snapshot.state["mode"] == "running" && snapshot.state["reconcile_required"] == false;
    if !running
        && matches!(
            &request.action,
            Action::Claim { .. }
                | Action::Handoff { .. }
                | Action::Intent { .. }
                | Action::ObserveEfficiency { .. }
                | Action::RollbackEfficiency { .. }
        )
    {
        return Err("暂停或对账期间保留占用，先完成恢复".into());
    }
    let mut affected = Vec::new();
    let mut efficiency_event = None;
    match &request.action {
        Action::Claim { claim, owner } => {
            let policy = Policy::load(&root.dependencies)?;
            let tasks = task_index(&root.planning)?;
            let work = work.as_ref().ok_or("缺少工作树事实")?;
            let owner = owner.as_deref().unwrap_or(&request.coordinator);
            if !safe_id(owner) {
                return Err("执行者身份无效".into());
            }
            apply_claim(
                &root.planning,
                &policy,
                &tasks,
                &mut snapshot,
                claim,
                work,
                owner,
            )?;
            affected.push(claim.task.as_str());
        }
        Action::Handoff {
            task,
            owner,
            candidate,
        } => {
            let entry = snapshot.state["tasks"].get(task).ok_or("任务占用不存在")?;
            if entry["owner"] != *owner || entry["phase"] == "handed_off" {
                return Err("只有已核实的原执行者可以交接当前占用".into());
            }
            if let Some(candidate) = candidate {
                if let Some(batch) = entry["batch"].as_str().map(str::to_string) {
                    bind_candidate(&mut snapshot, &batch, candidate)?;
                }
                snapshot.state["tasks"][task]["head"] = json!(candidate);
                snapshot.state["tasks"][task]["phase"] = json!("awaiting_ci");
            } else {
                let batch = entry["batch"].as_str().map(str::to_string);
                snapshot.state["tasks"][task]["phase"] = json!("handed_off");
                if let Some(batch) = batch {
                    release_unstarted(&mut snapshot, &batch, task)?;
                }
            }
            affected.push(task.as_str());
        }
        Action::Intent { intent } => {
            intent.validate()?;
            if snapshot.ledger.intents.contains_key(&request.id) {
                return Err("外部意图已登记，须先核实现有动作".into());
            }
            if let Target::Workflow {
                batch, automatic, ..
            } = &intent.target
            {
                let existing = &snapshot.state["batches"][batch];
                let repo = existing["repo"]
                    .as_str()
                    .or(snapshot.state["repo"].as_str());
                if repo != Some(intent.repo.as_str()) || existing["head"] != intent.candidate {
                    return Err("批次的仓库或候选与意图不同".into());
                }
                if matches!(
                    existing["phase"].as_str(),
                    Some("queued" | "awaiting_heavy")
                ) {
                    let policy = Policy::load(&root.dependencies)?;
                    let proposed = scope::Batch {
                        id: batch.clone(),
                        product: existing["product"].as_bool().unwrap_or(false),
                    };
                    if capacity(&snapshot.state, &policy.limits)?.admit(
                        &policy.limits,
                        &proposed,
                        &intent.candidate,
                    )? != "reserved"
                    {
                        return Err("待验批次还没有可用重型名额".into());
                    }
                    snapshot.state["batches"][batch]["phase"] = json!("reserved");
                }
                let existing = &mut snapshot.state["batches"][batch];
                if !matches!(
                    existing["phase"].as_str(),
                    Some("reserved" | "auto" | "dispatched" | "running")
                ) {
                    return Err("工作流意图缺少匹配候选的批次预留".into());
                }
                existing["repo"] = json!(intent.repo);
                if *automatic && existing["phase"] == "reserved" {
                    existing["phase"] = json!("auto");
                }
            }
            snapshot
                .ledger
                .intents
                .insert(request.id.clone(), intent.clone());
        }
        Action::Receipt { receipt } => {
            snapshot.ledger = observed.ok_or("缺少已核对的回执")?;
            if let Target::Workflow { batch, .. } = &receipt.observed.target {
                let phase = &mut snapshot.state["batches"][batch]["phase"];
                if let Reference::Job { started: true, .. } = receipt.reference
                    && matches!(phase.as_str(), Some("reserved" | "auto" | "dispatched"))
                {
                    *phase = json!("running");
                } else if matches!(phase.as_str(), Some("reserved" | "auto")) {
                    *phase = json!("dispatched");
                }
            }
        }
        Action::Failure { code } => {
            if !snapshot.ledger.intents.contains_key(&request.id) {
                return Err("失败缺少对应意图".into());
            }
            let code = serde_json::to_value(code)?
                .as_str()
                .ok_or("失败码无效")?
                .to_string();
            snapshot.ledger.failures.insert(request.id.clone(), code);
        }
        Action::FinishBatch { batch } => finish_batch(&mut snapshot, batch)?,
        Action::ObserveEfficiency {
            input,
            comparison,
            epoch,
            authorized_limit,
        } => {
            let policy = Policy::load(&root.dependencies)?;
            efficiency_event = efficiency::observe(
                &mut snapshot,
                input,
                comparison,
                *epoch,
                *authorized_limit,
                policy.limits.active_temporary,
            )?;
            if efficiency_event.is_none() {
                return Ok(json!({"revision": snapshot.revision()?, "applied": false}));
            }
        }
        Action::RollbackEfficiency {
            expected_limit,
            authorized_limit,
        } => {
            let policy = Policy::load(&root.dependencies)?;
            efficiency_event = Some(efficiency::rollback(
                &mut snapshot,
                *expected_limit,
                *authorized_limit,
                policy.limits.active_temporary,
            )?);
        }
        Action::Pause => {
            snapshot.state["mode"] = json!("paused");
            snapshot.state["coordinator"] = Value::Null;
            snapshot.state["reconcile_required"] = json!(true);
        }
        Action::Resume { .. } if valid_resume => {
            snapshot.state["mode"] = json!("reconciling");
            snapshot.state["coordinator"] = json!(request.coordinator);
        }
        Action::ConfirmReconciled { confirmed: true }
            if snapshot.state["mode"] == "reconciling" =>
        {
            snapshot.state["mode"] = json!("running");
            snapshot.state["reconcile_required"] = json!(false);
        }
        _ => return Err("恢复动作或确认不符合当前调度模式".into()),
    }
    let revision = request.revision.checked_add(1).ok_or("修订号已达上限")?;
    if let Some(operation) = operation {
        snapshot
            .ledger
            .operations
            .insert(operation, (identity, revision));
    }
    let mut event = json!({"revision": revision, "at": request.at, "session": request.coordinator,
        "operation_id": request.id, "tasks": affected, "event": request.action.name(), "mode": snapshot.state["mode"]});
    if let Some(detail) = &efficiency_event {
        event["development_efficiency"] = detail.clone();
    }
    root.commit(&lock, &mut snapshot, event, checkpoint)?;
    let mut response = json!({"revision": revision, "applied": true});
    if let Some(detail) = efficiency_event {
        response["development_efficiency"] = detail;
    }
    Ok(response)
}

impl Action {
    fn name(&self) -> &'static str {
        match self {
            Self::Claim { .. } => "claim",
            Self::Handoff { .. } => "handoff",
            Self::Intent { .. } => "intent",
            Self::Receipt { .. } => "receipt",
            Self::Failure { .. } => "failure",
            Self::FinishBatch { .. } => "finish_batch",
            Self::ObserveEfficiency { .. } => "observe_efficiency",
            Self::RollbackEfficiency { .. } => "rollback_efficiency",
            Self::Pause => "pause",
            Self::Resume { .. } => "resume",
            Self::ConfirmReconciled { .. } => "confirm_reconciled",
        }
    }
}

fn apply_claim(
    planning: &Path,
    policy: &Policy,
    tasks: &TaskIndex,
    snapshot: &mut Snapshot,
    claim: &Claim,
    work: &Worktree,
    owner: &str,
) -> Result<()> {
    let result = policy.check(planning, tasks, &snapshot.state, claim, work)?;
    if result["allowed"] != true {
        return Err(format!("认领受阻 {result}").into());
    }
    let previous = &snapshot.state["tasks"][&claim.task];
    let mut next = previous.as_object().cloned().unwrap_or_default();
    next.extend(
        json!({
            "owner": owner, "phase": "claimed", "repo": claim.repo, "worktree": work.root,
            "base": claim.base, "head": work.head, "branch": claim.branch,
            "paths": claim.paths, "interfaces": claim.interfaces, "released": [],
            "batch": claim.batch.as_ref().map(|batch| &batch.id),
        })
        .as_object()
        .ok_or("任务对象无效")?
        .clone(),
    );
    snapshot.state["tasks"][&claim.task] = Value::Object(next);
    if let Some(batch) = &claim.batch {
        let existing = &mut snapshot.state["batches"][&batch.id];
        let reservation = &result["reservation"];
        if existing.is_null() {
            *existing = json!({"weight": "heavy", "phase": reservation, "repo": claim.repo,
                "head": work.head, "product": batch.product, "consumers": [claim.task]});
        } else if existing["repo"] != claim.repo {
            return Err("批次属于其他仓库".into());
        } else {
            if reservation == "reserved" {
                existing["phase"] = json!("reserved");
            }
            let consumers = existing["consumers"]
                .as_array_mut()
                .ok_or("批次消费者需核实")?;
            if !consumers.iter().any(|row| row == &claim.task) {
                consumers.push(json!(claim.task));
            }
        }
    }
    Ok(())
}

fn bind_candidate(snapshot: &mut Snapshot, batch: &str, candidate: &str) -> Result<()> {
    let state = snapshot.state["batches"]
        .get_mut(batch)
        .ok_or("批次不存在")?;
    if state["head"] == candidate {
        return Ok(());
    }
    if !matches!(state["phase"].as_str(), Some("reserved" | "queued"))
        || state["consumers"].as_array().is_none_or(|consumers| consumers.len() != 1)
        || snapshot.ledger.intents.values().any(|intent| {
            matches!(&intent.target, Target::Workflow { batch: known, .. } if known == batch)
        })
    {
        return Err("已登记动作或共享候选需要先对账".into());
    }
    state["head"] = json!(candidate);
    Ok(())
}

fn release_unstarted(snapshot: &mut Snapshot, batch: &str, task: &str) -> Result<()> {
    let state = snapshot.state["batches"]
        .get_mut(batch)
        .ok_or("批次不存在")?;
    if matches!(state["phase"].as_str(), Some("queued" | "reserved"))
        && !snapshot.ledger.intents.values().any(|intent| {
            matches!(&intent.target, Target::Workflow { batch: known, .. } if known == batch)
        })
    {
        let consumers = state["consumers"].as_array_mut().ok_or("批次消费者需核实")?;
        consumers.retain(|consumer| consumer != task);
        if consumers.is_empty() {
            state["phase"] = json!("released");
        }
    }
    Ok(())
}

fn finish_batch(snapshot: &mut Snapshot, batch: &str) -> Result<()> {
    let state = snapshot.state["batches"]
        .get_mut(batch)
        .ok_or("批次不存在")?;
    let actions = snapshot.ledger.intents.iter().filter(|(_, intent)| {
        matches!(&intent.target, Target::Workflow { batch: known, .. } if known == batch)
    }).collect::<Vec<_>>();
    if actions.is_empty() {
        return Err("批次缺少可核实的运行意图".into());
    }
    for (id, _) in actions {
        let newest = snapshot
            .ledger
            .receipts
            .iter()
            .filter(|row| &row.operation == id)
            .filter_map(|row| match row.reference {
                Reference::Job {
                    attempt,
                    run_complete,
                    ..
                } => Some((attempt, run_complete)),
                _ => None,
            })
            .max();
        if !matches!(newest, Some((_, true))) {
            return Err("有未核实或未终态的运行，保留批次占用".into());
        }
    }
    state["phase"] = json!("completed");
    Ok(())
}

fn reconcile(root: &Root, request: Reconcile, apply: bool) -> Result<Value> {
    let snapshot = root.snapshot()?;
    let repair = snapshot.repair()?;
    let mut worktrees = Vec::new();
    for (task, row) in object(&snapshot.state, "tasks")? {
        if row["phase"] == "handed_off" {
            continue;
        }
        let actual = row["worktree"]
            .as_str()
            .and_then(|path| scope::git(&root.planning.join(path), &["rev-parse", "HEAD"]).ok());
        if actual.as_deref() != row["head"].as_str() || actual.is_none() {
            worktrees.push(
                json!({"task": task, "recorded": row["head"], "observed": actual,
                "reason": "核对实际工作树和占用归属"}),
            );
        }
    }
    let mut grouped = BTreeMap::<String, Vec<Receipt>>::new();
    for receipt in request.receipts {
        grouped
            .entry(receipt.operation.clone())
            .or_default()
            .push(receipt);
    }
    let mut proposed = Vec::new();
    let mut conflicts = Vec::new();
    let mut ledger = snapshot.ledger.clone();
    for (operation, receipts) in grouped {
        let mut trial = ledger.clone();
        let mut pending = Vec::new();
        for receipt in receipts {
            match trial.add_receipt(receipt.clone()) {
                Ok(true) => pending.push(receipt),
                Ok(false) => {}
                Err(error) => {
                    conflicts.push(json!({"operation": operation, "reason": error.to_string()}));
                    pending.clear();
                    break;
                }
            }
        }
        if !pending.is_empty() {
            ledger = trial;
            proposed.extend(pending);
        }
    }
    let performed = if apply {
        let actor = request
            .coordinator
            .as_deref()
            .filter(|id| safe_id(id))
            .ok_or("缺少当前调度者身份")?;
        let lock = root.acquire(actor)?;
        let latest = root.snapshot()?;
        let latest_revision = latest.revision()?;
        if request.revision != Some(latest_revision) || snapshot.revision()? != latest_revision {
            return Err("修订冲突，请重新对账".into());
        }
        let paused_actor = latest.state["mode"] == "paused"
            && latest.state["coordinator"].is_null()
            && latest
                .ledger
                .transaction
                .as_ref()
                .is_some_and(|transaction| transaction.event["session"] == actor);
        if latest.state["coordinator"] != actor && !paused_actor {
            return Err("当前调度者身份不符".into());
        }
        let performed = root.recover(&lock, &latest)?;
        json!({"event": performed.event, "dashboard": performed.dashboard})
    } else {
        Value::Null
    };
    Ok(
        json!({"revision": snapshot.revision()?, "lock_present": root.locked(), "worktrees": worktrees,
        "event_missing": repair.event, "dashboard_stale": repair.dashboard, "performed": performed,
        "pending_operations": snapshot.ledger.pending(), "proposed_receipts": proposed, "conflicts": conflicts}),
    )
}

fn object<'a>(state: &'a Value, key: &str) -> Result<&'a Map<String, Value>> {
    state[key]
        .as_object()
        .ok_or_else(|| format!("状态缺少 {key} 对象").into())
}

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn utc(value: &str) -> bool {
    value.len() == 20
        && value.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

#[cfg(test)]
mod tests;
