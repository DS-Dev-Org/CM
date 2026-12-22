// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Input, Origin, Verdict, compare, measure};
use crate::Result;
use crate::journal::Snapshot;
use crate::scope::Policy;

#[derive(Default, Deserialize, Serialize)]
pub struct Admission {
    pub limit: Option<usize>,
    epoch: u64,
    observed_through: u64,
    last_failure: Option<Failure>,
    last_reduction: Option<Reduction>,
}

#[derive(Deserialize, Serialize)]
struct Failure {
    id: String,
    scope: String,
    strategy: String,
    #[serde(default)]
    policy: String,
    limit: usize,
    members: [String; 3],
}

#[derive(Deserialize, Serialize)]
struct Reduction {
    previous: usize,
    previous_cap: Option<usize>,
    current: usize,
    revision: u64,
    evidence: [String; 2],
}

impl Admission {
    pub fn read(state: &Value) -> Result<Self> {
        state.get("development_efficiency").map_or_else(
            || Ok(Self::default()),
            |row| serde_json::from_value(row.clone()).map_err(|_| "开发准入记录无法核实".into()),
        )
    }

    fn store(&self, snapshot: &mut Snapshot) -> Result<()> {
        snapshot.state["development_efficiency"] = serde_json::to_value(self)?;
        Ok(())
    }
}

pub fn observe(
    snapshot: &mut Snapshot,
    input: &Input,
    comparison: &str,
    epoch: u64,
    authorized_limit: usize,
    policy: &Policy,
) -> Result<Option<Value>> {
    if input.origin != Origin::Natural && !cfg!(test) {
        return Err("合成样本只用于报告与托管回放".into());
    }
    if authorized_limit == 0
        || policy
            .limits
            .active_temporary
            .is_none_or(|limit| authorized_limit > limit)
    {
        return Err("开发上限超出当前调度策略".into());
    }
    let mut state = Admission::read(&snapshot.state)?;
    if epoch != state.epoch {
        return Err("准入策略代次变化，重新登记观察".into());
    }
    let pair = input
        .comparisons
        .iter()
        .find(|row| row.id == comparison)
        .ok_or("对照未登记")?;
    let metrics = measure(input, snapshot)?;
    let verdict = compare(pair, &metrics)?;
    if verdict.window.end <= state.observed_through {
        return Ok(None);
    }
    let current = state
        .limit
        .map_or(authorized_limit, |limit| authorized_limit.min(limit));
    let sequential_failure = verdict.passed == Some(false) && verdict.limit == current;
    let reduced = state.last_failure.take().filter(|prior| {
        sequential_failure
            && current > 1
            && verdict.window.start >= state.observed_through
            && prior.scope == verdict.scope
            && prior.strategy == verdict.strategy
            && prior.policy == policy.fingerprint
            && prior.limit == current
            && !prior.members.iter().any(|id| verdict.members.contains(id))
    });
    state.observed_through = verdict.window.end;
    let change = if let Some(prior) = reduced {
        let current = current - 1;
        let entry = Reduction {
            previous: current + 1,
            previous_cap: state.limit,
            current,
            revision: snapshot
                .revision()?
                .checked_add(1)
                .ok_or("修订号已达上限")?,
            evidence: [prior.id, verdict.id.clone()],
        };
        let detail = json!(entry);
        state.limit = Some(current);
        state.epoch = state.epoch.checked_add(1).ok_or("准入策略代次已达上限")?;
        state.last_reduction = Some(entry);
        Some(detail)
    } else {
        state.last_failure = sequential_failure.then(|| failure(&verdict, &policy.fingerprint));
        None
    };
    state.store(snapshot)?;
    Ok(Some(
        json!({"comparison": verdict.id, "status": verdict.detail["status"],
        "limit": state.limit, "epoch": state.epoch, "reduction": change}),
    ))
}

fn failure(verdict: &Verdict, policy: &str) -> Failure {
    Failure {
        id: verdict.id.clone(),
        scope: verdict.scope.clone(),
        strategy: verdict.strategy.clone(),
        policy: policy.into(),
        limit: verdict.limit,
        members: verdict.members.clone(),
    }
}

pub fn rollback(
    snapshot: &mut Snapshot,
    expected_limit: usize,
    authorized_limit: usize,
    policy_limit: Option<usize>,
) -> Result<Value> {
    let mut state = Admission::read(&snapshot.state)?;
    let reduction = state.last_reduction.take().ok_or("缺少可回退的收缩")?;
    if state.limit != Some(expected_limit)
        || reduction.current != expected_limit
        || authorized_limit == 0
        || policy_limit.is_none_or(|limit| authorized_limit > limit)
    {
        return Err("现行上限或回退授权不符".into());
    }
    let restored = reduction.previous.min(authorized_limit);
    state.limit = reduction.previous_cap.map(|prior| prior.min(restored));
    if state.limit.is_none() && restored < reduction.previous {
        state.limit = Some(restored);
    }
    state.epoch = state.epoch.checked_add(1).ok_or("准入策略代次已达上限")?;
    state.last_failure = None;
    state.store(snapshot)?;
    Ok(
        json!({"from": expected_limit, "to": restored, "epoch": state.epoch,
        "reversed_revision": reduction.revision}),
    )
}
