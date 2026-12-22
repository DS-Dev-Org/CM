use super::*;

use crate::efficiency::Input;
use crate::receipts::Ledger;

fn batch(id: &str, mode: &str, start: u64, elapsed: u64, run: u64, limit: usize) -> Value {
    json!({
        "id": id, "mode": mode, "scope": {
            "work": "feature", "complexity": "medium", "baseline": "equivalent-base",
            "acceptance": "same-policy", "platforms": [{"os": "linux", "arch":"x64"}],
            "model": "gpt-6.3-astra", "reasoning": "max", "speed": "standard",
            "accounting": "responses-v1", "rate_card": "same-rates"
        },
        "strategy": "fixture-strategy", "tool_version": "fixture-v1", "event_wait": mode == "new",
        "development_limit": limit, "window": {"start": start, "end": start + 180},
        "closed": true, "requests_complete": true, "intervals": [],
        "units": [{
            "id": format!("{id}-unit"), "tasks": ["m1-90/1.1", "m1-90/1.2", "m1-90/1.3"], "claimed": start,
            "repo": "fixture/cm", "candidate": CANDIDATE, "tested": MERGE,
            "acceptance": {"at": start + elapsed, "author": "worker", "reviewer": "reviewer",
                "review_evidence": "independent-review", "safety_evidence": "required-security",
                "jobs": [{"run": run, "attempt": 1, "job": run * 10}]}
        }]
    })
}

fn usage(id: &str, rate: u64) -> Value {
    json!({"source":"responses", "request":format!("{id}-request"), "session":"parent", "execution":"child",
        "task":"m1-90/1.1", "batch":id, "run":null,
        "tokens":{"input":rate,"cached":0,"output":0,"reasoning":0,"context":rate}})
}

fn job_for(
    batch: &str,
    run: u64,
    attempt: u32,
    job: u64,
    os: &str,
    arch: &str,
    status: &str,
) -> Receipt {
    let started = status != "not_started";
    serde_json::from_value(json!({
        "operation":format!("{batch}-verification"),
        "observed":{"repo":"fixture/cm","base":BASE,"candidate":CANDIDATE,
            "target":{"kind":"workflow","workflow":"ci-test.yml","tested":MERGE,"batch":batch}},
        "reference":{"kind":"job","run":run,"attempt":attempt,"job":job,"platform":os,"arch":arch,
            "started":started,"status":status,"run_complete":true,
            "artifacts":if started {json!([{"id":job,"sha256":SHA256}])} else {json!([])}}
    }))
    .unwrap()
}

fn seed(fixture: &Fixture, rows: &[Receipt]) {
    fixture.change(|state| {
        let mut ledger: Ledger = state
            .get("cm_schedule")
            .map(|value| serde_json::from_value(value.clone()).unwrap())
            .unwrap_or_default();
        ledger.format = Some(1);
        for row in rows {
            ledger
                .intents
                .insert(row.operation.clone(), row.observed.clone());
            assert!(ledger.add_receipt(row.clone()).unwrap());
            assert!(
                !ledger.add_receipt(row.clone()).unwrap(),
                "跨期回执重复时须幂等"
            );
        }
        state["cm_schedule"] = serde_json::to_value(ledger).unwrap();
    });
}

fn input(batches: Vec<Value>, requests: Vec<Value>, comparisons: Vec<Value>) -> Value {
    json!({"version":1,"origin":"fixture",
        "rates":[{"card":"same-rates","uncached":1,"cached":1,"output":1}],
        "batches":batches,"requests":requests,"comparisons":comparisons})
}

fn read_report(fixture: &Fixture, data: &Value) -> Value {
    let path = fixture.dir.path().join("observations.json");
    fs::write(&path, serde_json::to_vec(data).unwrap()).unwrap();
    run(&[
        "--root".into(),
        fixture.dir.path().display().to_string(),
        "summary".into(),
        "--efficiency".into(),
        path.display().to_string(),
    ])
    .unwrap()
}

fn save_report(name: &str, report: &Value) {
    if let Some(directory) = std::env::var_os("CM_EFFICIENCY_EVIDENCE") {
        fs::write(
            PathBuf::from(directory).join(format!("{name}.json")),
            serde_json::to_vec_pretty(report).unwrap(),
        )
        .unwrap();
    }
}

fn pair(fixture: &Fixture, start: u64, limit: usize, new_cost: u64) -> Value {
    let ids = [
        format!("new-{start}"),
        format!("old-{start}"),
        format!("single-{start}"),
    ];
    let batches = vec![
        batch(&ids[0], "new", start, 110, start, limit),
        batch(&ids[1], "old_parallel", start - 800, 95, start + 1, 3),
        batch(&ids[2], "single", start - 400, 100, start + 2, 1),
    ];
    let receipts: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let run = start + i as u64;
            job_for(id, run, 1, run * 10, "linux", "x64", "passed")
        })
        .collect();
    seed(fixture, &receipts);
    input(
        batches,
        vec![
            usage(&ids[0], new_cost),
            usage(&ids[1], 250),
            usage(&ids[2], 100),
        ],
        vec![json!({"id":format!("pair-{start}"),"registered_at":start-1,
            "new":ids[0],"old":ids[1],"single":ids[2]})],
    )
}

#[test]
fn requests_deduplicate_parent_child_and_exclude_unidentified_totals() {
    let fixture = Fixture::new("running");
    let receipt = job_for("set", 100, 1, 1000, "linux", "x64", "passed");
    seed(&fixture, &[receipt]);
    let mut child = usage("set", 1000);
    child["tokens"] = json!({"input":1000,"cached":900,"output":80,"reasoning":20,"context":1200});
    let mut parent = child.clone();
    parent["execution"] = Value::Null;
    parent["task"] = Value::Null;
    parent["tokens"]["context"] = Value::Null;
    let mut anonymous = parent.clone();
    anonymous["request"] = Value::Null;
    let mut data = input(
        vec![batch("set", "new", 100, 80, 100, 2)],
        vec![parent, child, anonymous],
        vec![],
    );
    data["rates"][0] = json!({"card":"same-rates","uncached":3,"cached":1,"output":5});
    let report = read_report(&fixture, &data);
    let facts = &report["batches"][0];
    assert_eq!(facts["unique_requests"], 1);
    assert_eq!(facts["requests"].as_array().unwrap().len(), 1);
    assert_eq!(
        facts["usage"],
        json!({"input":"1000","cached_input":"900","uncached_input":"100",
        "output":"80","reasoning_within_output":"20","peak_context":1200})
    );
    assert_eq!(facts["estimated_rate_numerator"], "1600");
    assert_eq!(
        facts["unidentified_aggregates"].as_array().unwrap().len(),
        1
    );
    assert!(facts["complete_rate_numerator"].is_null());
    save_report("01-requests", &report);
    data["rates"] = json!([]);
    let unknown = read_report(&fixture, &data);
    assert!(unknown["batches"][0]["estimated_rate_numerator"].is_null());
    assert_eq!(unknown["batches"][0]["price_available"], false);
    data["requests"][0]["tokens"]["cached"] = json!(1001);
    assert_eq!(
        read_report(&fixture, &data)["batches"][0]["usage_anomaly"],
        true
    );
    println!(
        "stable requests: 1, uncached: 100, cached: 900, output: 80, estimated numerator: 1600"
    );
}

#[test]
fn one_six_platform_result_keeps_failed_and_unstarted_attempts() {
    let fixture = Fixture::new("running");
    let mut scope = batch("set", "new", 100, 80, 100, 2);
    let platforms = [
        ("linux", "x64"),
        ("linux", "arm64"),
        ("windows", "x64"),
        ("windows", "arm64"),
        ("macos", "x64"),
        ("macos", "arm64"),
    ];
    scope["scope"]["platforms"] = json!(
        platforms
            .iter()
            .map(|(os, arch)| json!({"os":os,"arch":arch}))
            .collect::<Vec<_>>()
    );
    let jobs = &mut scope["units"][0]["acceptance"]["jobs"];
    *jobs = json!(
        platforms
            .iter()
            .enumerate()
            .map(|(i, _)| json!({"run":100,"attempt":1,"job":1000+i}))
            .collect::<Vec<_>>()
    );
    let rows: Vec<_> = platforms
        .iter()
        .enumerate()
        .map(|(i, (os, arch))| {
            job_for(
                "set",
                100,
                1,
                1000 + i as u64,
                os,
                arch,
                if i == 5 { "not_started" } else { "passed" },
            )
        })
        .collect();
    seed(&fixture, &rows);
    let mut retry = usage("set", 40);
    retry["request"] = json!("retry-after-platform-failure");
    let mut data = input(vec![scope], vec![usage("set", 60), retry], vec![]);
    let facts = read_report(&fixture, &data);
    save_report("02-missing-platform", &facts);
    let batch = &facts["batches"][0];
    assert_eq!(
        (
            batch["accepted_units"].as_u64(),
            batch["open_units"].as_u64()
        ),
        (Some(0), Some(1))
    );
    assert_eq!(batch["units"][0]["tasks"], 3);
    assert_eq!(batch["closed"], false);
    assert_eq!(batch["unfinished"]["estimated_rate_numerator"], "100");
    seed(
        &fixture,
        &[
            job_for("set", 100, 2, 1010, "macos", "arm64", "failed"),
            job_for("set", 100, 3, 1011, "macos", "arm64", "passed"),
        ],
    );
    data["batches"][0]["units"][0]["acceptance"]["jobs"][5] =
        json!({"run":100,"attempt":3,"job":1011});
    let facts = read_report(&fixture, &data);
    let batch = &facts["batches"][0];
    assert_eq!(batch["accepted_units"], 1);
    assert_eq!(batch["complete_rate_numerator"], "100");
    assert_eq!(batch["job_receipts"].as_array().unwrap().len(), 8);
    assert!(
        batch["job_receipts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["status"] == "failed")
    );
    assert!(
        batch["job_receipts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["status"] == "not_started")
    );
    assert_eq!(facts, read_report(&fixture, &data));
    let replay = data["batches"][0].clone();
    data["batches"].as_array_mut().unwrap().push(replay);
    assert_eq!(facts, read_report(&fixture, &data));
    save_report("02-completed-platforms", &facts);
    println!(
        "six platforms: 3 tasks, 0 then 1 independent results, failed and missing retained, cost 100"
    );
}

#[test]
fn counts_overlapping_work_queue_approval_and_unallocated_cost_separately() {
    let fixture = Fixture::new("running");
    seed(
        &fixture,
        &[job_for("set", 100, 1, 1000, "linux", "x64", "passed")],
    );
    let mut entry = batch("set", "new", 100, 100, 100, 2);
    entry["intervals"] = json!([
        {"reason":"develop","window":{"start":105,"end":145}},
        {"reason":"develop","window":{"start":120,"end":170}},
        {"reason":"ci_queue","window":{"start":140,"end":180}},
        {"reason":"approval","window":{"start":150,"end":170}}
    ]);
    let mut overhead = usage("set", 50);
    overhead["request"] = json!("coordinator");
    overhead["task"] = Value::Null;
    let data = input(vec![entry], vec![usage("set", 100), overhead], vec![]);
    let report = read_report(&fixture, &data);
    let batch = &report["batches"][0];
    assert_eq!(batch["wall_seconds"], 180);
    assert_eq!(batch["delivery_seconds"], json!([100]));
    assert_eq!(batch["median_delivery_seconds"], 100.0);
    assert_eq!(batch["complete_rate_numerator"], "150");
    assert_eq!(batch["unallocated_rate_numerator"], "50");
    assert_eq!(
        batch["intervals"],
        json!([
            {"reason":"develop","elapsed_seconds":65,"recorded_seconds":"90"},
            {"reason":"ci_queue","elapsed_seconds":40,"recorded_seconds":"40"},
            {"reason":"approval","elapsed_seconds":20,"recorded_seconds":"20"}
        ])
    );
    assert_eq!(report["groups"][0]["event_wait"], true);
    save_report("03-timeline", &report);
    println!(
        "delivery 100s, batch wall 180s, overlapped development 65/90s, queue 40s, approval 20s, unallocated 50"
    );
}

#[test]
fn compares_all_thresholds_including_equal_and_missing_samples() {
    let fixture = Fixture::new("running");
    let data = pair(&fixture, 2000, 3, 100);
    let matched = read_report(&fixture, &data);
    let row = &matched["comparisons"][0];
    assert_eq!(row["status"], "passed");
    assert_eq!(row["samples"], json!([1, 1, 1]));
    for gate in [
        "relative_to_old_parallel",
        "relative_to_single_cost",
        "relative_to_single_delivery",
    ] {
        assert_eq!(row[gate]["actual_ratio"], row[gate]["limit_ratio"]);
    }
    let mut gap = data.clone();
    gap["requests"][2]["tokens"]["input"] = json!(80);
    let gap = read_report(&fixture, &gap);
    assert_eq!(gap["comparisons"][0]["status"], "failed");
    assert_eq!(
        gap["comparisons"][0]["relative_to_old_parallel"]["passed"],
        true
    );
    assert_eq!(
        gap["comparisons"][0]["relative_to_single_cost"]["difference_ratio"],
        0.25
    );
    let mut late = data.clone();
    late["batches"][0]["units"][0]["acceptance"]["at"] = json!(2111);
    let late = read_report(&fixture, &late);
    assert_eq!(
        late["comparisons"][0]["relative_to_single_delivery"]["passed"],
        false
    );
    for (section, row, key, change) in [
        (
            "requests",
            2,
            "tokens",
            json!({"input":0,"cached":0,"output":0,"reasoning":0,"context":0}),
        ),
        ("comparisons", 0, "old", Value::Null),
    ] {
        let mut missing = data.clone();
        missing[section][row][key] = change;
        assert_eq!(
            read_report(&fixture, &missing)["comparisons"][0]["status"],
            "pending"
        );
    }
    let mut unequal = data;
    unequal["batches"][2]["scope"]["acceptance"] = json!("weaker-policy");
    assert_eq!(
        read_report(&fixture, &unequal)["comparisons"][0]["status"],
        "pending"
    );
    save_report(
        "04-thresholds",
        &json!({"boundary":matched,"more_expensive":gap,"too_slow":late,
        "quality_mismatch":read_report(&fixture,&unequal)["comparisons"][0]}),
    );
    println!(
        "three equality gates passed, 25% single-agent excess despite 60% saving, time failure and pending baselines verified"
    );
}

fn observe(fixture: &Fixture, name: &str, data: Value, epoch: u64, upper: usize) -> Value {
    let revision = fixture.root.snapshot().unwrap().revision().unwrap();
    fixture
        .write(
            revision,
            name,
            json!({"action":"observe_efficiency","comparison":data["comparisons"][0]["id"],
        "input":data,"epoch":epoch,"authorized_limit":upper}),
        )
        .unwrap()
}

#[test]
fn admission_requires_distinct_failures_and_rolls_back_without_touching_work() {
    let fixture = Fixture::new("running");
    let (_, base) = repo(&fixture);
    fixture.change(|state| {
        state["tasks"]["occupied-one"] = json!({"owner":"one","phase":"claimed","paths":["one"]});
        state["tasks"]["occupied-two"] = json!({"owner":"two","phase":"claimed","paths":["two"]});
    });
    let before = fixture.root.snapshot().unwrap().state;
    let first = pair(&fixture, 3000, 3, 120);
    let result = observe(&fixture, "first", first.clone(), 0, 3);
    assert!(result["development_efficiency"]["limit"].is_null());
    assert_eq!(
        observe(&fixture, "same-proof", first, 0, 3)["applied"],
        false
    );
    let overlap = pair(&fixture, 3050, 3, 120);
    assert!(
        observe(&fixture, "overlap", overlap, 0, 3)["development_efficiency"]["reduction"]
            .is_null()
    );
    let mut no_control = pair(&fixture, 4000, 3, 120);
    no_control["comparisons"][0]["old"] = Value::Null;
    assert!(
        observe(&fixture, "incomplete", no_control, 0, 3)["development_efficiency"]["limit"]
            .is_null()
    );
    let next = pair(&fixture, 5000, 3, 120);
    assert!(observe(&fixture, "next", next, 0, 3)["development_efficiency"]["limit"].is_null());
    let second = pair(&fixture, 6000, 3, 120);
    let reduced = observe(&fixture, "second", second, 0, 3);
    assert_eq!(reduced["development_efficiency"]["reduction"]["current"], 2);
    let after = fixture.root.snapshot().unwrap().state;
    assert_eq!(before["tasks"], after["tasks"]);
    assert_eq!(before["batches"], after["batches"]);
    let new_claim = claim("m1-90/1.2", &base, &["src/new.rs"]);
    assert_eq!(fixture.check(&new_claim)["allowed"], false);
    assert!(
        fixture
            .write(
                after["revision"].as_u64().unwrap(),
                "blocked-claim",
                json!({"action":"claim","claim":new_claim})
            )
            .is_err()
    );
    let mut review = claim("m1-90/1.2", &base, &[]);
    review.read_only = true;
    assert_eq!(fixture.check(&review)["allowed"], true);
    let first_new = pair(&fixture, 7000, 2, 120);
    assert!(observe(&fixture,"after-change-first",first_new,1,2)["development_efficiency"]["reduction"].is_null());
    let mut changed = pair(&fixture, 8000, 2, 120);
    changed["batches"][0]["event_wait"] = json!(false);
    assert!(observe(&fixture,"change-transport",changed.clone(),1,2)["development_efficiency"]["reduction"].is_null());
    let mut after_change = pair(&fixture, 9000, 2, 120);
    after_change["batches"][0]["event_wait"] = json!(false);
    assert_eq!(
        observe(&fixture, "change-second", after_change, 1, 2)["development_efficiency"]["limit"],
        1
    );
    let revision = fixture.root.snapshot().unwrap().revision().unwrap();
    let reverted = fixture
        .write(
            revision,
            "revert",
            json!({"action":"rollback_efficiency","expected_limit":1,"authorized_limit":3}),
        )
        .unwrap();
    assert_eq!(reverted["development_efficiency"]["to"], 2);
    assert_eq!(
        observe(&fixture, "repeat-after-revert", changed, 3, 2)["applied"],
        false
    );
    let end = fixture.root.snapshot().unwrap();
    assert_eq!(end.state["tasks"], before["tasks"]);
    assert_eq!(end.state["batches"], before["batches"]);
    assert_eq!(end.state["development_efficiency"]["limit"], 2);
    let decisions: Vec<_> = end
        .history
        .iter()
        .filter_map(|event| event.get("development_efficiency"))
        .collect();
    save_report(
        "05-admission",
        &json!({"decisions":decisions,"final":end.state["development_efficiency"],
        "active_work_preserved": true, "independent_review_allowed": true}),
    );
    println!("admission controls: 3 -> 2 -> 1 -> 2, in-flight and independent review retained");
}

#[test]
fn changed_dependency_rules_interrupt_the_failure_sequence() {
    let fixture = Fixture::new("running");
    let first = pair(&fixture, 2000, 3, 120);
    assert!(
        observe(&fixture, "before-rule-change", first, 0, 3)["development_efficiency"]["limit"]
            .is_null()
    );
    fs::write(
        fixture.path("dependencies.yaml"),
        POLICY.replace("有独立输入", "新准入条件"),
    )
    .unwrap();
    let changed = pair(&fixture, 3000, 3, 120);
    assert!(
        observe(&fixture, "first-with-new-rules", changed, 0, 3)["development_efficiency"]["limit"]
            .is_null()
    );
    let second = pair(&fixture, 4000, 3, 120);
    let result = observe(&fixture, "second-with-new-rules", second, 0, 3);
    assert_eq!(result["development_efficiency"]["limit"], 2);
    let revision = fixture.root.snapshot().unwrap().revision().unwrap();
    fixture
        .write(
            revision,
            "restore-user-policy",
            json!({"action":"rollback_efficiency","expected_limit":2,"authorized_limit":3}),
        )
        .unwrap();
    assert!(fixture.root.snapshot().unwrap().state["development_efficiency"]["limit"].is_null());
}

#[test]
fn report_is_read_only_and_accepts_only_structured_fields() {
    let fixture = Fixture::new("running");
    let data = pair(&fixture, 2000, 2, 100);
    let paths = [
        "state.json",
        "history/events.jsonl",
        "dashboard.md",
        "dependencies.yaml",
    ];
    let before = paths.map(|name| fixture.hash(name));
    let output = read_report(&fixture, &data);
    assert_eq!(output["model_requests_by_meter"], 0);
    assert_eq!(paths.map(|name| fixture.hash(name)), before);
    assert!(!fixture.root.locked());
    for private_field in ["prompt", "credential", "transcript", "actual_bill"] {
        let mut invalid = data.clone();
        invalid["requests"][0][private_field] = json!("PRIVATE_VALUE_NOT_FOR_REPORT");
        assert!(serde_json::from_value::<Input>(invalid).is_err());
        assert!(!output.to_string().contains(private_field));
        assert!(!output.to_string().contains("PRIVATE_VALUE_NOT_FOR_REPORT"));
    }
    println!("private fields rejected, no model requests, read-only report");
}

#[test]
fn released_binary_rejects_fixture_for_automatic_admission() {
    let Some(program) = std::env::var_os("CM_EFFICIENCY_PROGRAM") else {
        return;
    };
    let fixture = Fixture::new("running");
    let data = pair(&fixture, 2000, 3, 120);
    let request = fixture.dir.path().join("observe.json");
    fs::write(&request, json!({"action":"observe_efficiency","comparison":"pair-2000","input":data,
        "epoch":0,"authorized_limit":3,"revision":17,"coordinator":"session-a","id":"from-fixture","at":AT}).to_string())
        .unwrap();
    let before = fixture.hash("state.json");
    let result = Command::new(program)
        .arg("--root")
        .arg(fixture.dir.path())
        .arg("record")
        .arg(request)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("合成样本")
    );
    assert_eq!(before, fixture.hash("state.json"));
    assert!(!fixture.root.locked());
    println!("released binary blocks synthetic admission and preserves schedule state");
}
