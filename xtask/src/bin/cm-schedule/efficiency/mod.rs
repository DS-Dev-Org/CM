// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.

mod admission;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::journal::{Snapshot, digest};
use crate::receipts::{Reference, Status, Target};
use crate::{Result, safe_id, scope::repo_id, sha};

pub use admission::{Admission, observe, rollback};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    version: u32,
    origin: Origin,
    rates: Vec<Rate>,
    batches: Vec<Batch>,
    requests: Vec<Request>,
    comparisons: Vec<Comparison>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Fixture,
    Natural,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    card: String,
    uncached: u64,
    cached: u64,
    output: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    id: String,
    mode: Mode,
    scope: Scope,
    strategy: String,
    tool_version: String,
    event_wait: bool,
    development_limit: usize,
    window: Window,
    closed: bool,
    requests_complete: bool,
    units: Vec<Unit>,
    intervals: Option<Vec<Interval>>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Single,
    OldParallel,
    New,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Scope {
    work: Work,
    complexity: String,
    baseline: String,
    acceptance: String,
    platforms: BTreeSet<Platform>,
    model: String,
    reasoning: String,
    speed: String,
    accounting: String,
    rate_card: String,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Work {
    Feature,
    HistoricalAcceptance,
    Infrastructure,
    Observation,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct Platform {
    os: String,
    arch: String,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Window {
    start: u64,
    end: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    id: String,
    tasks: BTreeSet<String>,
    claimed: u64,
    repo: String,
    candidate: String,
    tested: String,
    #[serde(default)]
    abandoned: bool,
    acceptance: Option<Acceptance>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Acceptance {
    at: u64,
    author: String,
    reviewer: String,
    review_evidence: String,
    safety_evidence: String,
    jobs: BTreeSet<JobId>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct JobId {
    run: u64,
    attempt: u32,
    job: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Interval {
    reason: Reason,
    window: Window,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Reason {
    Develop,
    CiQueue,
    CiRun,
    Approval,
    Review,
    Conflict,
    Rework,
    Revalidation,
    Handoff,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    source: String,
    request: Option<String>,
    session: Option<String>,
    execution: Option<String>,
    task: Option<String>,
    batch: String,
    run: Option<u64>,
    tokens: Tokens,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Tokens {
    input: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
    reasoning: Option<u64>,
    context: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Comparison {
    id: String,
    registered_at: u64,
    new: String,
    old: Option<String>,
    single: Option<String>,
}

struct Verdict {
    id: String,
    scope: String,
    strategy: String,
    limit: usize,
    window: Window,
    members: [String; 3],
    passed: Option<bool>,
    detail: Value,
}

struct Metric<'a> {
    batch: &'a Batch,
    units: usize,
    cost: Option<u128>,
    median_twice: Option<u128>,
    usable: bool,
    detail: Value,
}

fn key(value: &str) -> String {
    digest(value.as_bytes())
}

fn valid_task(task: &str) -> bool {
    task.split_once('/').is_some_and(|(change, number)| {
        safe_id(change)
            && number.contains('.')
            && number
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

impl Tokens {
    fn valid(&self) -> bool {
        !self
            .cached
            .zip(self.input)
            .is_some_and(|(cache, input)| cache > input)
            && !self
                .reasoning
                .zip(self.output)
                .is_some_and(|(reasoning, output)| reasoning > output)
    }

    fn uncached(&self) -> Option<u64> {
        self.input?.checked_sub(self.cached?)
    }

    fn cost(&self, rate: &Rate) -> Option<u128> {
        let uncached = u128::from(self.uncached()?) * u128::from(rate.uncached);
        let cached = u128::from(self.cached?) * u128::from(rate.cached);
        let output = u128::from(self.output?) * u128::from(rate.output);
        uncached.checked_add(cached)?.checked_add(output)
    }
}

fn merge<T: Clone + Eq>(known: &mut Option<T>, observed: &Option<T>) -> bool {
    match (known.as_ref(), observed) {
        (Some(prior), Some(next)) => prior == next,
        (None, Some(next)) => {
            *known = Some(next.clone());
            true
        }
        _ => true,
    }
}

impl Request {
    fn merge(&mut self, other: &Self) -> bool {
        self.batch == other.batch
            && [
                merge(&mut self.session, &other.session),
                merge(&mut self.execution, &other.execution),
                merge(&mut self.task, &other.task),
                merge(&mut self.run, &other.run),
                merge(&mut self.tokens.input, &other.tokens.input),
                merge(&mut self.tokens.cached, &other.tokens.cached),
                merge(&mut self.tokens.output, &other.tokens.output),
                merge(&mut self.tokens.reasoning, &other.tokens.reasoning),
                merge(&mut self.tokens.context, &other.tokens.context),
            ]
            .into_iter()
            .all(|agrees| agrees)
    }
}

fn validate(input: &Input) -> Result<BTreeMap<&str, &Batch>> {
    if input.version != 1 {
        return Err("计量记录版本不受支持".into());
    }
    let mut batches: BTreeMap<&str, &Batch> = BTreeMap::new();
    for batch in &input.batches {
        let scope = &batch.scope;
        if !safe_id(&batch.id)
            || batch.development_limit == 0
            || batch.window.start >= batch.window.end
            || scope.platforms.is_empty()
            || scope.platforms.iter().any(|p| {
                !matches!(p.os.as_str(), "linux" | "windows" | "macos")
                    || !matches!(p.arch.as_str(), "x64" | "arm64")
            })
            || [
                &batch.strategy,
                &batch.tool_version,
                &scope.complexity,
                &scope.baseline,
                &scope.acceptance,
                &scope.model,
                &scope.reasoning,
                &scope.speed,
                &scope.accounting,
                &scope.rate_card,
            ]
            .into_iter()
            .any(|v| !safe_id(v))
        {
            return Err("批次或可比性字段无效".into());
        }
        if let Some(prior) = batches.insert(&batch.id, batch)
            && serde_json::to_vec(prior)? != serde_json::to_vec(batch)?
        {
            return Err("同批次存在不同汇总，请对账原始记录".into());
        }
        let mut tasks = BTreeSet::new();
        if batch.units.iter().any(|u| {
            !safe_id(&u.id)
                || !repo_id(&u.repo)
                || !sha(&u.candidate)
                || !sha(&u.tested)
                || u.tasks.is_empty()
                || u.tasks.iter().any(|task| !valid_task(task))
                || u.tasks.iter().any(|task| !tasks.insert(task))
                || !(batch.window.start..batch.window.end).contains(&u.claimed)
                || u.acceptance.as_ref().is_some_and(|a| {
                    u.abandoned
                        || a.at <= u.claimed
                        || a.at > batch.window.end
                        || [
                            &a.author,
                            &a.reviewer,
                            &a.review_evidence,
                            &a.safety_evidence,
                        ]
                        .into_iter()
                        .any(|v| !safe_id(v))
                })
        }) {
            return Err("验收单元身份或时间无效".into());
        }
        if batch.intervals.iter().flatten().any(|i| {
            i.window.start < batch.window.start
                || i.window.start >= i.window.end
                || i.window.end > batch.window.end
        }) {
            return Err("耗时区间超出批次".into());
        }
    }
    let mut cards = BTreeSet::new();
    if input
        .rates
        .iter()
        .any(|r| !safe_id(&r.card) || !cards.insert(&r.card))
    {
        return Err("费率身份无效或重复".into());
    }
    if input.requests.iter().any(|r| {
        !batches.contains_key(r.batch.as_str())
            || !safe_id(&r.source)
            || [&r.request, &r.session, &r.execution]
                .into_iter()
                .flatten()
                .any(|id| !safe_id(id))
            || r.task.as_ref().is_some_and(|task| !valid_task(task))
            || r.run == Some(0)
    }) {
        return Err("请求的来源或归属无效".into());
    }
    let mut comparisons = BTreeSet::new();
    if input.comparisons.iter().any(|c| {
        !safe_id(&c.id)
            || !comparisons.insert(&c.id)
            || !batches.contains_key(c.new.as_str())
            || [&c.old, &c.single]
                .into_iter()
                .flatten()
                .any(|v| !safe_id(v))
    }) {
        return Err("对照登记无效或重复".into());
    }
    Ok(batches)
}

fn job_facts<'a>(
    snapshot: &'a Snapshot,
    batch: &Batch,
) -> Vec<(&'a crate::receipts::Receipt, JobId)> {
    let mut seen = BTreeSet::new();
    snapshot
        .ledger
        .receipts
        .iter()
        .rev()
        .filter_map(|row| {
            let Target::Workflow { batch: bound, .. } = &row.observed.target else {
                return None;
            };
            let Reference::Job {
                run, attempt, job, ..
            } = &row.reference
            else {
                return None;
            };
            let id = JobId {
                run: *run,
                attempt: *attempt,
                job: *job,
            };
            (bound == &batch.id && seen.insert((&row.observed.repo, *run, *attempt, *job)))
                .then_some((row, id))
        })
        .collect()
}

fn accepted(unit: &Unit, batch: &Batch, jobs: &[(&crate::receipts::Receipt, JobId)]) -> bool {
    let Some(acceptance) = &unit.acceptance else {
        return false;
    };
    if acceptance.author == acceptance.reviewer
        || acceptance.jobs.len() != batch.scope.platforms.len()
    {
        return false;
    }
    let platforms = jobs
        .iter()
        .filter_map(|(row, id)| {
            let Target::Workflow { tested, .. } = &row.observed.target else {
                return None;
            };
            let Reference::Job {
                platform,
                arch,
                status: Status::Passed,
                started: true,
                run_complete: true,
                artifacts,
                ..
            } = &row.reference
            else {
                return None;
            };
            if !acceptance.jobs.contains(id)
                || row.observed.repo != unit.repo
                || row.observed.candidate != unit.candidate
                || tested != &unit.tested
                || artifacts.is_empty()
                || jobs.iter().any(|(later, next)| {
                    let Reference::Job {
                        platform: next_os,
                        arch: next_arch,
                        ..
                    } = &later.reference
                    else {
                        return false;
                    };
                    later.operation == row.operation
                        && next.run == id.run
                        && next.attempt > id.attempt
                        && next_os == platform
                        && next_arch == arch
                })
            {
                return None;
            }
            Some(Platform {
                os: platform.clone(),
                arch: arch.clone(),
            })
        })
        .collect::<BTreeSet<_>>();
    platforms == batch.scope.platforms
}

fn intervals(batch: &Batch) -> Option<Vec<Value>> {
    let mut groups = BTreeMap::<Reason, Vec<Window>>::new();
    for interval in batch.intervals.as_ref()? {
        groups
            .entry(interval.reason)
            .or_default()
            .push(interval.window);
    }
    Some(groups.into_iter().map(|(reason, mut windows)| {
        windows.sort_by_key(|w| w.start);
        let spent: u128 = windows.iter().map(|w| u128::from(w.end - w.start)).sum();
        let mut to = 0;
        let elapsed: u64 = windows.iter().map(|w| {
            let additional = w.end.saturating_sub(w.start.max(to));
            to = to.max(w.end);
            additional
        }).sum();
        json!({"reason": reason, "elapsed_seconds": elapsed, "recorded_seconds": spent.to_string()})
    }).collect())
}

fn measure<'a>(input: &'a Input, snapshot: &Snapshot) -> Result<BTreeMap<&'a str, Metric<'a>>> {
    let batches = validate(input)?;
    let mut seen_units = BTreeSet::new();
    let duplicate_units: BTreeSet<_> = batches
        .values()
        .flat_map(|b| &b.units)
        .filter_map(|u| (!seen_units.insert(&u.id)).then_some(&u.id))
        .collect();
    let mut identified = BTreeMap::<_, Request>::new();
    let mut unresolved = BTreeMap::<_, Vec<Value>>::new();
    let mut conflicts = BTreeSet::new();
    for row in &input.requests {
        let Some(id) = &row.request else {
            unresolved
                .entry(&row.batch)
                .or_default()
                .push(json!({"source": key(&row.source), "tokens": row.tokens}));
            continue;
        };
        let known = identified
            .entry((&row.source, id))
            .or_insert_with(|| row.clone());
        if !known.merge(row) {
            conflicts.extend([known.batch.clone(), row.batch.clone()]);
        }
    }
    let mut grouped = BTreeMap::<_, Vec<&Request>>::new();
    for row in identified.values() {
        grouped.entry(&row.batch).or_default().push(row);
    }
    let mut metrics = BTreeMap::new();
    for (batch_id, batch) in batches {
        let jobs = job_facts(snapshot, batch);
        let rate = input.rates.iter().find(|r| r.card == batch.scope.rate_card);
        let rows = grouped
            .get(&batch.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let unidentified = unresolved
            .get(&batch.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let bad_counts = conflicts.contains(&batch.id) || rows.iter().any(|r| !r.tokens.valid());
        let sum = |field: fn(&Tokens) -> Option<u64>| {
            (!bad_counts && (!rows.is_empty() || batch.requests_complete))
                .then(|| {
                    rows.iter()
                        .try_fold(0_u128, |total, r| {
                            total.checked_add(u128::from(field(&r.tokens)?))
                        })
                        .map(|n| n.to_string())
                })
                .flatten()
        };
        let estimate = if let Some(rate) =
            rate.filter(|_| !bad_counts && (!rows.is_empty() || batch.requests_complete))
        {
            rows.iter()
                .try_fold(0_u128, |total, r| total.checked_add(r.tokens.cost(rate)?))
        } else {
            None
        };
        let unallocated: Vec<_> = rows
            .iter()
            .filter(|r| {
                r.task
                    .as_ref()
                    .is_none_or(|task| !batch.units.iter().any(|unit| unit.tasks.contains(task)))
            })
            .collect();
        let mut durations = Vec::new();
        let mut open = 0;
        let mut unfinished_tasks = BTreeSet::new();
        let mut abandoned_tasks = BTreeSet::new();
        let mut units = Vec::new();
        for unit in &batch.units {
            let won = !duplicate_units.contains(&unit.id) && accepted(unit, batch, &jobs);
            let delivery = unit
                .acceptance
                .as_ref()
                .filter(|_| won)
                .map(|a| a.at - unit.claimed);
            durations.extend(delivery);
            if !won && !unit.abandoned {
                open += 1;
                unfinished_tasks.extend(&unit.tasks);
            }
            if unit.abandoned {
                abandoned_tasks.extend(&unit.tasks);
            }
            units.push(
                json!({"unit": key(&unit.id), "tasks": unit.tasks.len(), "accepted": won,
                "abandoned": unit.abandoned, "delivery_seconds": delivery}),
            );
        }
        durations.sort_unstable();
        let median_twice = (!durations.is_empty()).then(|| {
            u128::from(durations[(durations.len() - 1) / 2])
                + u128::from(durations[durations.len() / 2])
        });
        let closed = batch.closed && open == 0;
        let cost = estimate.filter(|_| batch.requests_complete && unidentified.is_empty());
        let contribution = |tasks: &BTreeSet<&String>| {
            let mut count = 0;
            let mut amount = rate.filter(|_| !bad_counts).map(|_| 0_u128);
            for row in rows
                .iter()
                .filter(|r| r.task.as_ref().is_some_and(|id| tasks.contains(id)))
            {
                count += 1;
                amount = amount
                    .zip(rate.and_then(|r| row.tokens.cost(r)))
                    .and_then(|(a, b)| a.checked_add(b));
            }
            json!({"verified_requests": count, "estimated_rate_numerator": amount.map(|n| n.to_string())})
        };
        let jobs: Vec<_> = jobs.iter().map(|(row, id)| {
            let Reference::Job { platform, arch, status, started, run_complete, artifacts, .. } = &row.reference
                else { unreachable!("job_facts 只返回作业回执") };
            json!({"operation": key(&row.operation), "repository": key(&row.observed.repo), "id": id,
                "platform": platform, "arch": arch, "status": status, "started": started,
                "run_complete": run_complete, "artifacts": artifacts})
        }).collect();
        let request_rows: Vec<_> = rows.iter().map(|r| json!({
            "source": key(&r.source), "request": r.request.as_deref().map(key), "session": r.session.as_deref().map(key),
            "execution": r.execution.as_deref().map(key), "task": r.task.as_deref().map(key), "run": r.run,
            "tokens": r.tokens, "uncached_input": r.tokens.uncached(),
        })).collect();
        let detail = json!({
            "batch": key(&batch.id), "mode": batch.mode, "work": batch.scope.work,
            "scope": digest(&serde_json::to_vec(&batch.scope)?), "strategy": key(&batch.strategy),
            "tool_version": key(&batch.tool_version), "event_wait": batch.event_wait, "window": batch.window,
            "model": if batch.scope.model == "gpt-6.3-astra" { json!("gpt-6.3-astra") } else { json!(key(&batch.scope.model)) },
            "reasoning": if batch.scope.reasoning == "max" { json!("max") } else { json!(key(&batch.scope.reasoning)) },
            "speed": key(&batch.scope.speed),
            "rate_card": key(&batch.scope.rate_card), "wall_seconds": batch.window.end - batch.window.start,
            "unique_requests": rows.len(), "requests": request_rows, "unidentified_aggregates": unidentified,
            "usage": {"input": sum(|t| t.input), "cached_input": sum(|t| t.cached), "uncached_input": sum(Tokens::uncached),
                "output": sum(|t| t.output), "reasoning_within_output": sum(|t| t.reasoning),
                "peak_context": rows.iter().filter_map(|r| r.tokens.context).max()},
            "closed": closed, "open_units": open, "units": units, "job_receipts": jobs,
            "accepted_units": durations.len(), "delivery_seconds": durations,
            "median_delivery_seconds": median_twice.map(|n| n as f64 / 2.0),
            "estimated_rate_numerator": estimate.map(|n| n.to_string()),
            "complete_rate_numerator": cost.map(|n| n.to_string()),
            "unallocated_requests": unallocated.len(),
            "unallocated_rate_numerator": rate.filter(|_| !bad_counts).and_then(|r| {
                unallocated.iter().try_fold(0_u128, |total, row| total.checked_add(row.tokens.cost(r)?))
            }).map(|n| n.to_string()),
            "unfinished": contribution(&unfinished_tasks), "abandoned": contribution(&abandoned_tasks),
            "usage_anomaly": bad_counts, "price_available": rate.is_some(), "requests_complete": batch.requests_complete,
            "intervals": intervals(batch),
        });
        metrics.insert(
            batch_id,
            Metric {
                batch,
                units: durations.len(),
                cost,
                median_twice,
                usable: closed && open == 0 && !durations.is_empty(),
                detail,
            },
        );
    }
    Ok(metrics)
}

fn limit(numerator: u128, denominator: u128, max: u128, scale: u128) -> Option<Value> {
    let threshold = denominator.checked_mul(max)?;
    let actual = numerator.checked_mul(scale)?;
    (denominator != 0).then(|| {
        json!({
            "passed": actual <= threshold, "actual_ratio": numerator as f64 / denominator as f64,
            "limit_ratio": max as f64 / scale as f64,
            "difference_ratio": numerator as f64 / denominator as f64 - max as f64 / scale as f64,
            "numerator": numerator.to_string(), "denominator": denominator.to_string(),
        })
    })
}

fn compare_cost(new: &Metric<'_>, base: &Metric<'_>, max: u128, scale: u128) -> Option<Value> {
    limit(
        new.cost?.checked_mul(base.units as u128)?,
        base.cost?.checked_mul(new.units as u128)?,
        max,
        scale,
    )
}

fn compare(pair: &Comparison, metrics: &BTreeMap<&str, Metric<'_>>) -> Result<Verdict> {
    let new = metrics.get(pair.new.as_str()).ok_or("缺少新方案批次")?;
    let single = pair.single.as_deref().and_then(|id| metrics.get(id));
    let old = pair.old.as_deref().and_then(|id| metrics.get(id));
    let scope = &new.batch.scope;
    let verified = scope.model == "gpt-6.3-astra"
        && scope.reasoning == "max"
        && pair.registered_at != 0
        && pair.registered_at <= new.batch.window.start
        && new.batch.mode == Mode::New
        && single.is_some_and(|m| {
            m.batch.mode == Mode::Single
                && m.batch.development_limit == 1
                && m.batch.scope == *scope
        })
        && old.is_some_and(|m| m.batch.mode == Mode::OldParallel && m.batch.scope == *scope);
    let ready =
        verified && new.usable && single.is_some_and(|m| m.usable) && old.is_some_and(|m| m.usable);
    let gates = if ready {
        let single = single.ok_or("缺少单代理批次")?;
        let old = old.ok_or("缺少旧并行批次")?;
        [
            compare_cost(new, old, 2, 5),
            compare_cost(new, single, 1, 1),
            new.median_twice
                .zip(single.median_twice)
                .and_then(|(n, s)| limit(n, s, 11, 10)),
        ]
    } else {
        [None, None, None]
    };
    let passed = gates.iter().all(Option::is_some).then(|| {
        gates
            .iter()
            .all(|gate| gate.as_ref().is_some_and(|value| value["passed"] == true))
    });
    let members = [
        key(&pair.new),
        pair.old.as_deref().map(key).unwrap_or_default(),
        pair.single.as_deref().map(key).unwrap_or_default(),
    ];
    Ok(Verdict {
        id: key(&pair.id),
        scope: digest(&serde_json::to_vec(scope)?),
        strategy: digest(&serde_json::to_vec(&(
            &new.batch.strategy,
            &new.batch.tool_version,
            new.batch.event_wait,
        ))?),
        limit: new.batch.development_limit,
        window: new.batch.window,
        members: members.clone(),
        passed,
        detail: json!({"comparison": key(&pair.id), "batches": members, "work": scope.work,
            "samples": [Some(new.units), old.map(|m| m.units), single.map(|m| m.units)],
            "status": match passed { Some(true) => "passed", Some(false) => "failed", None => "pending" },
            "missing": match (verified, ready, passed) {
                (false, _, _) => Some("缺少相同模型、原验收范围或事先登记的对照"),
                (_, false, _) => Some("成果分母、独审、原始作业证据或批次尚未闭合"),
                (_, _, None) => Some("存在未知消耗、溢出或零基准"),
                _ => None,
            },
            "relative_to_old_parallel": gates[0], "relative_to_single_cost": gates[1],
            "relative_to_single_delivery": gates[2]}),
    })
}

pub fn report(input: &Input, snapshot: &Snapshot) -> Result<Value> {
    let metrics = measure(input, snapshot)?;
    let comparisons = input
        .comparisons
        .iter()
        .map(|pair| compare(pair, &metrics).map(|verdict| verdict.detail))
        .collect::<Result<Vec<_>>>()?;
    let mut groups = BTreeMap::<_, (usize, usize, usize)>::new();
    for metric in metrics.values() {
        let batch = metric.batch;
        let (batches, accepted, ready) = groups
            .entry((batch.scope.work, batch.mode, batch.event_wait))
            .or_default();
        *batches += 1;
        *accepted += metric.units;
        *ready += usize::from(metric.usable);
    }
    let groups: Vec<_> = groups
        .into_iter()
        .map(|((work, mode, event_wait), (batches, accepted, ready))| {
            json!({"work": work, "mode": mode, "event_wait": event_wait, "batches": batches,
            "accepted_units": accepted, "closed_with_accepted_units": ready})
        })
        .collect();
    Ok(
        json!({"version": 1, "origin": input.origin, "schedule_revision": snapshot.revision()?,
        "model_requests_by_meter": 0, "cost_divisor": 1_000_000,
        "cost_basis": "统一费率折算", "batches": metrics.into_values().map(|m| m.detail).collect::<Vec<_>>(),
        "groups": groups, "comparisons": comparisons}),
    )
}
